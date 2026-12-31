//! Readium excludes non-linear EPUB entries. The browser and existing
//! bookmarks continue to address the raw spine, including auxiliary pages.
use super::*;
use anyhow::{Result, ensure};
use pagehound_trial::text::words_for_index;
use std::collections::HashMap;

fn profile(package: &mut media::Package) -> Result<String> {
    let mut spine = vec![];
    let mut count = 0;
    let mut bytes = 0;
    for raw in package.linear.clone() {
        let rows = package.paragraphs(raw)?;
        bytes += rows.iter().map(String::len).sum::<usize>();
        ensure!(bytes <= 32 * 1024 * 1024, "text too large");
        let words = words_for_index(&rows.join(" "), true);
        count += words.len();
        ensure!(count < 800000, "word index too large");
        spine.push(json!({"words":words.len(),"sha256":digest(&words.join(" "))}));
    }
    ensure!(count > 0, "empty profile");
    Ok(json!({"version":1,"spine":spine}).to_string())
}

// Background indexing reads every active edition, with the same media root
// that readers get. It never depends on one account's grants.
pub(in crate::http::web) const EDITIONS: &str = "SELECT i.id,i.library,i.title,i.author,i.kind,i.tracks,i.added,
        coalesce((SELECT root FROM reading_copies WHERE item=i.id),(SELECT root FROM uploaded_books WHERE item=i.id),
            (SELECT root FROM pinned_media WHERE item=i.id),l.root),'{}'
        FROM items i JOIN libraries l ON i.library=l.id WHERE i.active=1";

pub(crate) fn index_next(c: &Connection) -> Result<bool> {
    let b = c
        .query_row(
            &format!(
                "{EDITIONS} AND i.kind='epub'
                AND (NOT EXISTS(SELECT 1 FROM native_text WHERE item=i.id)
                OR EXISTS(SELECT 1 FROM native_profile_retry WHERE item=i.id)) LIMIT 1"
            ),
            [],
            Book::from_row,
        )
        .optional()?;
    let Some(b) = b else { return Ok(false) };
    let (order, data, description) = match media::Package::open(&b) {
        Ok(mut package) => (
            serde_json::to_string(&package.linear)?,
            profile(&mut package).ok(),
            package.description,
        ),
        Err(_) => ("[]".into(), None, String::new()),
    };
    // A replacement receives a new item ID. Managed copies have namespaced
    // scanner digests, so always derive the wire generation from tracks.
    let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
    // A scan can mark this item unavailable while we read the EPUB. Keep the
    // retry until the same item is back online.
    if !tx
        .prepare("SELECT 1 FROM items WHERE id=? AND active=1")?
        .exists([&b.id])?
    {
        return Ok(true);
    }
    // A failed retry keeps the previous reading order and description. A
    // successful retry uses the normal profile update trigger for device sync.
    tx.execute(
        "INSERT INTO native_text(item,generation,reading_order,profile,description) VALUES(?,?,?,?,?)
         ON CONFLICT(item) DO UPDATE SET reading_order=excluded.reading_order,
            profile=excluded.profile,description=excluded.description
         WHERE native_text.profile IS NULL AND excluded.profile IS NOT NULL
            AND native_text.generation=excluded.generation",
        params![b.id, recording(&b.tracks), order, data, description],
    )?;
    tx.execute("DELETE FROM native_profile_retry WHERE item=?", [&b.id])?;
    tx.commit()?;
    Ok(true)
}
// A shorter text says too little. Picture books and scans can hold nothing
// but the same legal page.
const ENOUGH: u64 = 1000;

struct Text {
    sections: HashMap<String, u64>,
    words: u64,
}
impl Text {
    fn read(profile: &str) -> Option<Self> {
        let profile: Value = serde_json::from_str(profile).ok()?;
        let mut sections = HashMap::new();
        for s in profile["spine"].as_array()? {
            *sections
                .entry(s["sha256"].as_str()?.to_owned())
                .or_default() += s["words"].as_u64()?;
        }
        Some(Self {
            words: sections.values().sum(),
            sections,
        })
    }
    fn keys(&self) -> Vec<&str> {
        let mut long: Vec<_> = self.sections.iter().filter(|s| *s.1 > 0).collect();
        long.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        long.into_iter().take(5).map(|s| s.0.as_str()).collect()
    }
    // A corrected word or an extra notice leaves nearly every section alone.
    // Another translation shares none, and a collection holds far more text.
    fn same(&self, other: &Self) -> bool {
        let shared: u64 = self
            .sections
            .iter()
            .filter_map(|(sha, n)| other.sections.get(sha).map(|m| n.min(m)))
            .sum();
        self.words.min(other.words) >= ENOUGH && shared * 10 >= self.words.max(other.words) * 9
    }
}

/// Link the next indexed EPUB to others with the same text.
pub(crate) fn compare_next(c: &Connection) -> Result<bool> {
    let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
    let next = tx
        .query_row(
            "SELECT item,profile FROM native_text WHERE profile IS NOT NULL
            AND item NOT IN (SELECT item FROM text_compared) LIMIT 1",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((item, profile)) = next else {
        return Ok(false);
    };
    if let Some(text) = Text::read(&profile).filter(|t| t.words >= ENOUGH) {
        let keys = text.keys();
        let near = tx
            .prepare(
                "SELECT item,profile FROM native_text WHERE profile IS NOT NULL AND item<>?1 AND item IN
                (SELECT item FROM text_keys WHERE sha256 IN (SELECT value FROM json_each(?2)))",
            )?
            .query_map(params![item, json!(keys).to_string()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (twin, profile) in near {
            if Text::read(&profile).is_some_and(|other| text.same(&other)) {
                tx.execute(
                    "INSERT OR IGNORE INTO same_text VALUES(?1,?2),(?2,?1)",
                    [&item, &twin],
                )?;
            }
        }
        for sha in keys {
            tx.execute("INSERT OR IGNORE INTO text_keys VALUES(?,?)", [sha, &item])?;
        }
    }
    tx.execute("INSERT INTO text_compared VALUES(?)", [&item])?;
    tx.commit()?;
    Ok(true)
}

// Only copies this reader can open. A link goes both ways, so whichever
// edition arrives last tells the client about the other.
pub(super) fn copies(c: &Connection, u: &User, b: &Book) -> Api<Vec<String>> {
    Ok(c.prepare_cached(
        "SELECT s.twin FROM same_text s JOIN items i ON i.id=s.twin AND i.active=1
        WHERE s.item=?2 AND EXISTS(SELECT 1 FROM library_access g WHERE g.user=?1 AND g.library=i.library)
        ORDER BY s.twin",
    )?
    .query_map(params![u.id, b.id], |r| r.get(0))?
    .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn order(c: &Connection, b: &Book) -> Api<Vec<usize>> {
    let cached = c
        .query_row(
            "SELECT reading_order FROM native_text WHERE item=? AND generation=?",
            params![b.id, recording(&b.tracks)],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if let Some(linear) = cached {
        let order: Vec<usize> = serde_json::from_str(&linear).map_err(|_| CONFLICT)?;
        if !order.is_empty() {
            return Ok(order);
        }
    }
    Ok(media::Package::open(b)
        .map(|p| p.linear)
        .unwrap_or_default())
}
pub(super) fn raw(c: &Connection, b: &Book, spine: i64) -> Api<i64> {
    if b.kind == "audio" {
        return Ok(0);
    }
    order(c, b)?
        .get(spine as usize)
        .map(|&i| i as i64)
        .ok_or(CONFLICT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(sections: &[(&str, u64)]) -> String {
        let spine: Vec<_> = sections
            .iter()
            .map(|(sha, n)| json!({"words":n,"sha256":sha}))
            .collect();
        json!({"version":1,"spine":spine}).to_string()
    }

    #[test]
    fn copies_need_nearly_all_of_a_substantial_text() {
        let same = |a: &[(&str, u64)], b: &[(&str, u64)]| {
            let (a, b) = (Text::read(&text(a)).unwrap(), Text::read(&text(b)).unwrap());
            assert_eq!(a.same(&b), b.same(&a));
            a.same(&b)
        };
        let book = [("one", 5000), ("two", 4500), ("three", 500), ("", 0)];
        assert!(same(&book, &book));
        assert!(same(&book, &[("one", 5000), ("two", 4500), ("fixed", 501)]));
        // Another translation, half a book and a collection.
        assert!(!same(
            &book,
            &[("uno", 5000), ("dos", 4500), ("three", 500)]
        ));
        assert!(!same(&book, &[("one", 5000), ("three", 500)]));
        assert!(!same(
            &book,
            &[("one", 5000), ("two", 4500), ("three", 500), ("next", 9000)]
        ));
        // Repeated sections count as often as both have them.
        assert!(!same(&[("one", 5000); 3], &[("one", 5000)]));
        assert!(!same(&[("legal", 300)], &[("legal", 300)]));
    }

    #[test]
    fn indexed_texts_are_compared_once() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE native_text(item TEXT,profile TEXT); CREATE TABLE text_compared(item TEXT PRIMARY KEY);
            CREATE TABLE same_text(item TEXT,twin TEXT,PRIMARY KEY(item,twin));
            CREATE TABLE text_keys(sha256 TEXT,item TEXT,PRIMARY KEY(sha256,item));",
        )
        .unwrap();
        let add = |item: &str, profile: Option<String>| {
            c.execute("DELETE FROM native_text WHERE item=?", [item])
                .unwrap();
            c.execute(
                "INSERT INTO native_text VALUES(?,?)",
                params![item, profile],
            )
            .unwrap();
        };
        let links = || {
            c.prepare("SELECT item||twin FROM same_text ORDER BY 1")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        let book = [("one", 5000), ("two", 4500), ("three", 100)];
        add("a", Some(text(&book)));
        add("b", None);
        add("c", Some(text(&[("one", 5000), ("other", 4500)])));
        while compare_next(&c).unwrap() {}
        assert!(links().is_empty());
        // An unreadable EPUB is compared once a retry succeeds.
        add(
            "b",
            Some(text(&[("one", 5000), ("two", 4500), ("new", 90)])),
        );
        assert!(compare_next(&c).unwrap() && !compare_next(&c).unwrap());
        assert_eq!(links(), ["ab", "ba"]);
    }
}
