use super::*;

mod evidence;
mod matching;
pub(super) use matching::{spares, suggestion};
#[cfg(test)]
mod tests;

pub(super) fn admin(u: &User) -> bool {
    matches!(u.role.as_str(), "admin" | "root")
}
pub(super) fn manager(c: &Connection, u: &User) -> Api<bool> {
    Ok(rights(c, u)?.manage_shared)
}
pub(super) fn setting(c: &Connection, name: &str, default: &str) -> Api<String> {
    Ok(c.query_row(
        "SELECT value FROM server_options WHERE name=?",
        [name],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or_else(|| default.into()))
}
// Resolve the pair at request time, using only active editions this reader can open.
pub(super) fn companion(c: &Connection, u: &User, b: &Book) -> Api<Option<String>> {
    Ok(c.query_row(
        "SELECT CASE WHEN ebook=?2 THEN audio ELSE ebook END FROM joined_books
        WHERE user=?1 AND ?2 IN (ebook,audio)",
        params![u.id, b.id],
        |r| r.get(0),
    )
    .optional()?)
}
pub(super) fn other(c: &Connection, u: &User, b: &Book) -> Api<Option<Book>> {
    companion(c, u, b)?
        .map(|id| book(c, &u.id, &id))
        .transpose()
}

pub(super) fn legacy(c: &Connection) -> Api<bool> {
    Ok(
        c.prepare("SELECT 1 FROM sqlite_temp_master WHERE name='legacy_scope'")?
            .exists([])?,
    )
}

pub(super) fn hidden_pair(c: &Connection, user: &str, item: &str) -> Api<bool> {
    Ok(legacy(c)?
        && c.prepare(
            "SELECT 1 FROM main.joined_books WHERE user=?1 AND ?2 IN (ebook,audio)
         AND NOT EXISTS(SELECT 1 FROM joined_books WHERE user=?1 AND ?2 IN (ebook,audio))",
        )?
        .exists(params![user, item])?)
}

// A suspended relationship retains its revision for a later return. It
// must not allow replay of a receipt that contains the unavailable side.
// Legacy clients have never seen mixed pairs, including before suspension.
pub(super) fn suspended(c: &Connection, user: &str, item: &str) -> Api<bool> {
    Ok(c.prepare("SELECT 1 FROM native_pair_state s
        WHERE s.user=?1 AND (s.ebook=?2 OR s.audio=?2) AND (s.shared OR NOT ?3)
        AND NOT EXISTS(SELECT 1 FROM joined_books j WHERE j.user=?1 AND j.ebook=s.ebook AND j.audio=s.audio)")?
        .exists(params![user,item,legacy(c)?])?)
}

fn revision(c: &Connection, user: &str, item: &str, kind: &str) -> Api<i64> {
    Ok(c.query_row(
        "SELECT rev FROM native_versions WHERE kind=? AND user=? AND item=?",
        params![kind, user, item],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or_default())
}

// The wire clock follows this client's projection. Stored ties and maps
// follow the underlying reader even when a legacy client sees the same pair.
pub(super) fn pair_rev(c: &Connection, user: &str, item: &str) -> Api<i64> {
    revision(
        c,
        user,
        item,
        if legacy(c)? { "shared_pair" } else { "pair" },
    )
}
pub(super) fn binding_rev(c: &Connection, user: &str, item: &str) -> Api<i64> {
    revision(c, user, item, "pair")
}

fn refresh_jobs(c: &Connection) -> Api<()> {
    // Only cancel this reader's obsolete request. Other readers can still
    // have a valid demand for exactly the same recording and text.
    c.execute("UPDATE work SET state='canceled',claim='',updated=? WHERE kind='align'
        AND state IN ('queued','running','paused','requested','stopping')
        AND NOT EXISTS(SELECT 1 FROM main.joined_books j WHERE j.user=work.owner AND j.ebook=work.ebook AND j.audio=work.item)",[now()])?;
    jobs::bind_cached(c)
}

pub(super) fn reconcile(c: &Connection) -> Api<()> {
    // Scans and service startup call us directly. Uploads and moves already own the writer.
    let tx = c
        .is_autocommit()
        .then(|| rusqlite::Transaction::new_unchecked(c, TransactionBehavior::Immediate))
        .transpose()?;
    matching::resolve(c, setting(c, "pair", "yes")? == "yes")?;
    refresh_jobs(c)?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(())
}

fn private(c: &Connection, u: &User, b: &Book) -> Api<bool> {
    let owner = c
        .query_row(
            "SELECT owner FROM private_libraries WHERE library=?",
            [&b.library],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    match owner {
        None => Ok(false),
        Some(id) if id == u.id && !legacy(c)? => Ok(true),
        _ => Err(FORBIDDEN),
    }
}

pub(super) fn can_join(c: &Connection, u: &User, b: &Book) -> Api<bool> {
    if private(c, u, b)? {
        return Ok(true);
    }
    if manager(c, u)? && companion(c, u, b)?.is_none() {
        return Ok(true);
    }
    Ok(!legacy(c)? && c.prepare("SELECT 1 FROM items i JOIN private_libraries p ON i.library=p.library
        WHERE p.owner=?1 AND i.active=1 AND i.kind=?2
        AND NOT EXISTS(SELECT 1 FROM joined_books WHERE user=?1 AND ?3 IN (ebook,audio) AND i.id IN (ebook,audio))")?
        .exists(params![u.id,if b.kind=="epub"{"audio"}else{"epub"},b.id])?)
}

pub(super) fn personal(c: &Connection, u: &User, b: &Book, m: &Book) -> Api<bool> {
    let private_book = private(c, u, b)?;
    let private_mate = private(c, u, m)?;
    Ok(private_book
        || private_mate
        || c.prepare(
            "SELECT 1 FROM user_pairs
        WHERE user=?1 AND ebook IN (?2,?3) AND audio IN (?2,?3)",
        )?
        .exists(params![u.id, b.id, m.id])?)
}

pub(super) fn can_split(c: &Connection, u: &User, b: &Book, m: &Book) -> Api<bool> {
    Ok(personal(c, u, b, m)? || manager(c, u)?)
}

// Bind the web choice with the reviewed audience and current pairing of
// each endpoint. A form left open through a move cannot change the baseline.
pub(super) fn choice(c: &Connection, u: &User, b: &Book, m: &Book) -> Api<String> {
    let stamp = digest(
        &json!([
            u.login,
            b.id,
            m.id,
            jobs::audience(c, b)?,
            jobs::audience(c, m)?,
            pair_rev(c, &u.id, &b.id)?,
            pair_rev(c, &u.id, &m.id)?
        ])
        .to_string(),
    );
    Ok(format!("{}.{}", m.id, stamp))
}
pub(super) fn web_join(c: &Connection, u: &User, b: &Book, key: &str, split: bool) -> Api<()> {
    if !key.contains('.') && !libraries::activated(c)? {
        return join(c, u, b, key, split);
    }
    let (id, _) = key.rsplit_once('.').ok_or(CONFLICT)?;
    let m = book(c, &u.id, id)?;
    if choice(c, u, b, &m)? != key {
        return Err(CONFLICT);
    }
    join(c, u, b, id, split)
}

pub(super) fn join(c: &Connection, u: &User, b: &Book, key: &str, split: bool) -> Api<()> {
    let mate = book(c, &u.id, key)?;
    let (e, a) = if b.kind == "epub" {
        (b, &mate)
    } else {
        (&mate, b)
    };
    if e.kind != "epub" || a.kind != "audio" {
        return Err(BAD);
    }
    let own = personal(c, u, e, a)?;
    if !own && !manager(c, u)? {
        return Err(FORBIDDEN);
    }
    if hidden_pair(c, &u.id, &e.id)? || hidden_pair(c, &u.id, &a.id)? {
        return Err(CONFLICT);
    }
    let current = companion(c, u, e)?;
    if (current.as_deref() == Some(&a.id)) != split {
        return Err(CONFLICT);
    }
    if own {
        if split {
            c.execute(
                "INSERT OR IGNORE INTO user_separated VALUES(?,?,?)",
                params![u.id, e.id, a.id],
            )?;
            if c.execute(
                "DELETE FROM user_pairs WHERE user=? AND ebook=? AND audio=?",
                params![u.id, e.id, a.id],
            )? != 1
            {
                return Err(CONFLICT);
            }
        } else {
            // Explicitly using a private edition affects only this account.
            // A replacement must not momentarily restore the shared
            // baseline. That would invalidate its untouched endpoint.
            let args = params![u.id, e.id, a.id];
            let count: i64 = c.query_row(
                "SELECT count(*) FROM user_pairs WHERE user=? AND (ebook=? OR audio=?)",
                args,
                |r| r.get(0),
            )?;
            if count == 2 {
                // Free the private endpoint first. Only the shared
                // endpoint can momentarily resurrect the old baseline.
                if private(c, u, e)? {
                    c.execute(
                        "DELETE FROM user_pairs WHERE user=? AND ebook=?",
                        params![u.id, e.id],
                    )?;
                } else {
                    c.execute(
                        "DELETE FROM user_pairs WHERE user=? AND audio=?",
                        params![u.id, a.id],
                    )?;
                }
            }
            if count == 0 {
                c.execute("INSERT INTO user_pairs VALUES(?,?,?,1)", args)?;
            } else {
                c.execute("UPDATE user_pairs SET ebook=?2,audio=?3,manual=1 WHERE user=?1 AND (ebook=?2 OR audio=?3)",args)?;
            }
            c.execute(
                "DELETE FROM user_separated WHERE user=? AND ebook=? AND audio=?",
                params![u.id, e.id, a.id],
            )?;
        }
    } else if split {
        if c.execute(
            "DELETE FROM pairs WHERE ebook=? AND audio=?",
            params![e.id, a.id],
        )? != 1
        {
            return Err(CONFLICT);
        }
        c.execute(
            "INSERT OR IGNORE INTO separated VALUES(?,?)",
            params![e.id, a.id],
        )?;
    } else {
        // Replacing a shared match requires reviewing a separation first.
        if current.is_some()
            || companion(c, u, a)?.is_some()
            || c.execute(
                "INSERT OR IGNORE INTO pairs VALUES(?,?,?)",
                params![e.id, a.id, now()],
            )? != 1
        {
            return Err(CONFLICT);
        }
        c.execute(
            "DELETE FROM separated WHERE ebook=? AND audio=?",
            params![e.id, a.id],
        )?;
        c.execute(
            "DELETE FROM user_separated WHERE user=? AND ebook=? AND audio=?",
            params![u.id, e.id, a.id],
        )?;
    }
    refresh_jobs(c)
}

pub(super) fn chooser(c: &Connection, u: &User, b: &Book, key: &str, q: &Options) -> Api<Markup> {
    if !can_join(c, u, b)? {
        return Err(FORBIDDEN);
    }
    let target = if b.kind == "epub" { "audio" } else { "epub" };
    let term = if q.q.is_empty() { &b.title } else { &q.q };
    let current = companion(c, u, b)?;
    let own = private(c, u, b)?;
    let shared = manager(c, u)?
        && current.is_none()
        && !c
            .prepare("SELECT 1 FROM pairs WHERE ?1 IN (ebook,audio)")?
            .exists([&b.id])?;
    let mut st=c.prepare(&format!("{SELECT} AND i.kind=?2 AND (instr(lower(i.title),lower(?3)) OR instr(lower(i.author),lower(?3)))
        AND i.id IS NOT ?4 AND (?5 OR i.library IN (SELECT library FROM private_libraries WHERE owner=?1)
        OR (?6 AND NOT EXISTS(SELECT 1 FROM pairs WHERE i.id IN (ebook,audio))
        AND NOT EXISTS(SELECT 1 FROM joined_books WHERE user=?1 AND i.id IN (ebook,audio))))
        ORDER BY i.title,i.id LIMIT 30"))?;
    let list = st
        .query_map(
            params![u.id, target, term, current, own, shared],
            Book::from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(html! {section.panel{
        a.back href=(format!("/book/{}",b.id)){(b.title)}
        h1{"Join editions"}
        p{"Choose the "(if target=="epub"{"ebook"}else{"audiobook"})" that matches “"(b.title)"” by "(b.author)"."}
        form.row{label.grow{"Title or author" input type="search" name="q" value=(term) required;}button{"Search"}}
        @if list.is_empty(){p{"No available editions found. Try part of the title or the author’s name."}}
        @for candidate in list{
            @let mine=private(c,u,&candidate)?;
            @let library=if mine {"Private".to_owned()}else{c.query_row("SELECT name FROM shared_libraries WHERE id=?",[&candidate.library],|r|r.get::<_,String>(0))?};
            @let replacing=current.is_some() || companion(c,u,&candidate)?.is_some();
            details name="candidate"{
                summary{(candidate.title)" by "(candidate.author)" in "(library)}
                @if let Some(track)=candidate.tracks.first(){p{(track.filename())}}
                @if candidate.title!=b.title || candidate.author!=b.author{p.error{"The title or author differs. Check the edition before joining."}}
                @if own||mine{
                    @if replacing{p{"This replaces your current match. Other readers keep theirs."}}
                    @else{p{"Only you will see these editions together."}}
                }@else{p{"Everyone with access to both editions will see one book unless they chose a different match."}}
                p{"Saved places and bookmarks stay with each edition."}
                form method="post" action="/web/change"{(field("csrf",key))(field("item",&b.id))(field("key",&choice(c,u,b,&candidate)?))
                    button.primary name="op" value="join"{(if replacing{"Use my edition"}else{"Join these editions"})}}
            }
        }
    }})
}

// SQLite resolves a permanent view's dependencies in main, even when the
// request has narrowed library_access and joined_books in temp. Recreate
// the identical view in the request schema so filtering always comes first.
pub(super) fn scope_works(c: &Connection) -> Api<()> {
    let view: String = c.query_row(
        "SELECT sql FROM main.sqlite_schema WHERE type='view' AND name='reader_works'",
        [],
        |r| r.get(0),
    )?;
    c.execute(&view.replacen("CREATE VIEW", "CREATE TEMP VIEW", 1), [])?;
    Ok(())
}

pub(super) fn choices(c: &Connection, u: &User, b: &Book) -> Api<Vec<Book>> {
    let paired = companion(c, u, b)?;
    let mut q=c.prepare(&format!("WITH visible AS MATERIALIZED (SELECT item,work FROM reader_works WHERE user=?1)
         {SELECT} AND i.id IN (SELECT item FROM visible WHERE work=(SELECT work FROM visible WHERE item=?2))
         ORDER BY (i.id=?2 OR i.id IS ?3) DESC, i.kind='epub' DESC,i.title,i.id"))?;
    Ok(q.query_map(params![u.id, b.id, paired], Book::from_row)?
        .collect::<rusqlite::Result<_>>()?)
}
