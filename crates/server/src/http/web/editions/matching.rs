use super::*;
use evidence::Evidence;
use std::collections::{HashMap, HashSet};

struct Edition {
    id: String,
    library: String,
    owner: Option<String>,
    epub: bool,
    evidence: Option<Evidence>,
}

impl Edition {
    fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let data = serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default();
        Ok(Self {
            id: r.get(0)?,
            library: r.get(1)?,
            owner: r.get(2)?,
            epub: r.get::<_, String>(3)? == "epub",
            evidence: Evidence::read(&r.get::<_, String>(4)?, &r.get::<_, String>(5)?, &data),
        })
    }
    fn agrees(&self, mate: &Self) -> bool {
        self.epub != mate.epub
            && self
                .evidence
                .as_ref()
                .zip(mate.evidence.as_ref())
                .is_some_and(|(a, b)| a.agrees(b))
    }
}

const CATALOG: &str = "SELECT i.id,i.library,p.owner,i.kind,i.title,i.author,i.data
 FROM editions i LEFT JOIN private_libraries p ON p.library=i.library
 WHERE i.active=1 AND i.kind IN ('epub','audio')";

pub(in crate::http::web) fn suggestion(
    c: &Connection,
    user: &str,
    kind: &str,
    title: &str,
    author: &str,
    data: &Value,
) -> Api<Option<String>> {
    let Some(evidence) = Evidence::read(title, author, data) else {
        return Ok(None);
    };
    if !matches!(kind, "epub" | "audio")
        || !c
            .prepare("SELECT 1 FROM effective_permissions WHERE id=? AND upload")?
            .exists([user])?
    {
        return Ok(None);
    }
    let mut stmt=c.prepare(&format!("{CATALOG} AND p.owner IS NULL AND EXISTS(SELECT 1 FROM grants g WHERE g.user=? AND g.library=i.library)"))?;
    let mut found = None;
    for row in stmt.query_map([user], Edition::from_row)? {
        let b = row?;
        if b.evidence.is_some_and(|e| e.agrees(&evidence)) {
            // A same-format match would be a second edition, not the
            // missing half of a pair. Never pick among destinations.
            if b.epub == (kind == "epub") || found.is_some() {
                return Ok(None);
            }
            found = Some(b.id);
        }
    }
    Ok(found)
}

// A second copy of a joined book has its other format, even though each file
// joins at most one mate. Never let a spare EPUB report a missing audiobook.
// A different translation, language or volume still counts as its own book.
pub(in crate::http::web) fn spares(c: &Connection, user: &str) -> Api<Vec<String>> {
    let joined = c
        .prepare(
            "SELECT ebook FROM joined_books WHERE user=?1
            UNION SELECT audio FROM joined_books WHERE user=?1",
        )?
        .query_map([user], |r| r.get(0))?
        .collect::<rusqlite::Result<HashSet<String>>>()?;
    let (paired, loose): (Vec<_>, Vec<_>) = c
        .prepare(&format!(
            "{CATALOG} AND EXISTS(SELECT 1 FROM library_access g WHERE g.user=?1 AND g.library=i.library)"
        ))?
        .query_map([user], Edition::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .partition(|b| joined.contains(&b.id));
    let mut titles = HashMap::<_, Vec<_>>::new();
    for e in paired.iter().filter_map(|b| b.evidence.as_ref()) {
        titles.entry(&e.key.0).or_default().push(e);
    }
    Ok(loose
        .into_iter()
        .filter(|b| {
            b.evidence.as_ref().is_some_and(|e| {
                titles
                    .get(&e.key.0)
                    .is_some_and(|t| t.iter().any(|other| e.copies(other)))
            })
        })
        .map(|b| b.id)
        .collect())
}

// Only a reciprocal, unambiguous match may be made automatically. Neither
// title order nor insertion order gets to settle a choice between editions.
fn matches(group: &[&Edition], mut insert: impl FnMut(&Edition, &Edition) -> Api<()>) -> Api<()> {
    for e in group.iter().filter(|i| i.epub) {
        let mut candidates = group.iter().filter(|i| e.agrees(i));
        if let Some(a) = candidates.next()
            && candidates.next().is_none()
            && !group
                .iter()
                .any(|other| other.id != e.id && a.agrees(other))
        {
            insert(e, a)?;
        }
    }
    Ok(())
}

pub(super) fn resolve(c: &Connection, auto: bool) -> Api<()> {
    c.execute("DELETE FROM pairs WHERE EXISTS(SELECT 1 FROM items WHERE active=0 AND id IN (ebook,audio))",[])?;
    c.execute("DELETE FROM user_pairs WHERE EXISTS(SELECT 1 FROM items WHERE active=0 AND id IN (ebook,audio))",[])?;
    let mut books = HashMap::new();
    for row in c.prepare(CATALOG)?.query_map([], Edition::from_row)? {
        let b = row?;
        books.insert(b.id.clone(), b);
    }
    // New competitors never displace an existing match. A direct
    // contradiction invalidates automatic decisions, not a manual join.
    let prior = c
        .prepare(
            "SELECT NULL,p.ebook,p.audio FROM pairs p JOIN automatic_pairs a ON a.ebook=p.ebook
        UNION ALL SELECT user,ebook,audio FROM user_pairs WHERE NOT manual",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (user, e, a) in prior {
        if let (Some(ebook), Some(audio)) = (books.get(&e), books.get(&a))
            && !ebook.agrees(audio)
        {
            if let Some(user) = user {
                c.execute(
                    "DELETE FROM user_pairs WHERE user=? AND ebook=?",
                    params![user, e],
                )?;
            } else {
                c.execute("DELETE FROM pairs WHERE ebook=?", [e])?;
            }
        }
    }
    if !auto {
        return Ok(());
    }
    let mut groups = HashMap::<_, Vec<_>>::new();
    for b in books.values() {
        if let Some(ref d) = b.evidence {
            groups.entry(&d.key).or_default().push(b);
        }
    }
    let mut baseline = c.prepare_cached(
        "INSERT OR IGNORE INTO pairs(ebook,audio,joined)
        SELECT ?1,?2,?3 WHERE NOT EXISTS(SELECT 1 FROM separated WHERE ebook=?1 AND audio=?2)
        AND NOT EXISTS(SELECT 1 FROM pairs WHERE ebook=?1 OR audio=?2)",
    )?;
    for group in groups.values() {
        let shared = group
            .iter()
            .copied()
            .filter(|i| i.owner.is_none())
            .collect::<Vec<_>>();
        matches(&shared, |e, a| {
            if baseline.execute(params![e.id, a.id, now()])? == 1 {
                c.execute("INSERT INTO automatic_pairs VALUES(?)", [&e.id])?;
            }
            Ok(())
        })?;
    }
    // During promotion the existing preference protects the reader's
    // pairing. Once the identical baseline exists, the preference is redundant.
    c.execute("DELETE FROM user_pairs WHERE EXISTS(SELECT 1 FROM pairs p WHERE p.ebook=user_pairs.ebook AND p.audio=user_pairs.audio)",[])?;
    let mut access = HashMap::<String, HashSet<String>>::new();
    for row in c
        .prepare("SELECT user,library FROM grants")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
    {
        let (user, lib) = row?;
        access.entry(user).or_default().insert(lib);
    }
    let mut prefer=c.prepare_cached("INSERT OR IGNORE INTO user_pairs(user,ebook,audio,manual)
        SELECT ?1,?2,?3,0 WHERE NOT EXISTS(SELECT 1 FROM user_separated WHERE user=?1 AND ebook=?2 AND audio=?3)
        AND NOT EXISTS(SELECT 1 FROM main.joined_books WHERE user=?1 AND (ebook=?2 OR audio=?3))")?;
    for group in groups.values() {
        let owners = group
            .iter()
            .filter_map(|i| i.owner.as_ref())
            .collect::<HashSet<_>>();
        for owner in owners {
            let visible = group
                .iter()
                .copied()
                .filter(|i| match &i.owner {
                    Some(id) => id == owner,
                    None => access
                        .get(owner)
                        .is_some_and(|libs| libs.contains(&i.library)),
                })
                .collect::<Vec<_>>();
            matches(&visible, |e, a| {
                if e.owner.is_some() || a.owner.is_some() {
                    prefer.execute(params![owner, e.id, a.id])?;
                }
                Ok(())
            })?;
        }
    }
    Ok(())
}
