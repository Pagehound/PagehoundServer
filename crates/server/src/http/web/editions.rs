use super::*;

pub(super) fn admin(u: &User) -> bool {
    matches!(u.role.as_str(), "admin" | "root")
}
pub(super) fn manager(c: &Connection, u: &User) -> Api<bool> {
    Ok(admin(u)
        || c.prepare("SELECT 1 FROM managers WHERE user=?")?
            .exists([&u.id])?)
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
pub(super) fn reconcile(c: &Connection) -> Api<()> {
    // Scans and service startup call us directly. Manual changes already own the writer.
    let tx = c
        .is_autocommit()
        .then(|| rusqlite::Transaction::new_unchecked(c, TransactionBehavior::Immediate))
        .transpose()?;
    c.execute("DELETE FROM pairs WHERE NOT EXISTS(SELECT 1 FROM items WHERE id=audio AND active<>0) OR NOT EXISTS(SELECT 1 FROM items WHERE id=ebook AND active<>0)",[])?;
    c.execute("UPDATE work SET state='canceled',claim='',updated=? WHERE kind='align' AND state IN ('queued','running','paused','requested','stopping') AND NOT EXISTS(SELECT 1 FROM pairs p WHERE p.ebook=work.ebook AND p.audio=work.item)",[now()])?;
    if setting(c, "pair", "yes")? == "yes" {
        c.execute("WITH matches AS (SELECT min(CASE WHEN kind='epub' THEN id END) e,min(CASE WHEN kind='audio' THEN id END) a
        FROM editions WHERE active=1 AND trim(title)<>'' AND lower(trim(author)) NOT IN ('','unknown','unknown author','various','various authors')
        GROUP BY lower(trim(title)), lower(trim(author)) HAVING count(*)=2 AND count(DISTINCT kind)=2
        AND count(DISTINCT nullif(lower(trim(data->>'language')),''))<=1
        AND count(DISTINCT nullif(lower(trim(data->>'$.series[0].name')),''))<=1
        AND max(coalesce(data->>'abridged',0))=0
        AND max(replace(lower(coalesce(data->>'subtitle','')),'unabridged','') LIKE '%abridged%')=0),
        evidence AS (
          SELECT e,a,d.data FROM matches JOIN editions d ON d.id IN(e,a)
        ), volumes AS (
          SELECT e,a,'primary' slot,data->>'volume' n FROM evidence
          UNION ALL SELECT e,a,'primary',data->>'seriesSequence' FROM evidence
          UNION ALL SELECT e,a,'primary',data->>'$.series[0].sequence' FROM evidence
          UNION ALL SELECT e,a,'series:'||lower(trim(j.value->>'name')),j.value->>'sequence'
            FROM evidence,json_each(data,'$.series') j WHERE j.type='object'
        ), conflicts AS (
          SELECT e,a FROM volumes GROUP BY e,a,slot HAVING count(DISTINCT nullif(lower(trim(n)),''))>1
        )
        INSERT OR IGNORE INTO pairs(ebook,audio,joined) SELECT e,a,? FROM matches WHERE e IS NOT NULL AND a IS NOT NULL
          AND NOT EXISTS(SELECT 1 FROM conflicts c WHERE c.e=matches.e AND c.a=matches.a)
          AND NOT EXISTS(SELECT 1 FROM separated WHERE ebook=e AND audio=a)",[now()])?;
    }
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(())
}

pub(super) fn join(c: &Connection, u: &User, b: &Book, key: &str, split: bool) -> Api<()> {
    if !manager(c, u)? {
        return Err(FORBIDDEN);
    }
    let mate = book(c, &u.id, key)?;
    let (e, a) = if b.kind == "epub" {
        (b, &mate)
    } else {
        (&mate, b)
    };
    if e.kind != "epub" || a.kind != "audio" {
        return Err(BAD);
    }
    if split {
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
        c.execute("UPDATE work SET state='canceled',claim='',updated=? WHERE ebook=? AND item=? AND state IN ('requested','queued','running','paused')",params![now(),e.id,a.id])?;
    } else {
        if c.execute(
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
    }
    Ok(())
}

pub(super) fn chooser(c: &Connection, u: &User, b: &Book, key: &str, q: &Options) -> Api<Markup> {
    if !manager(c, u)? {
        return Err(FORBIDDEN);
    }
    let target = if b.kind == "epub" { "audio" } else { "epub" };
    let term = if q.q.is_empty() { &b.title } else { &q.q };
    let mut st=c.prepare(&format!("{SELECT} AND i.kind=?2 AND (instr(lower(i.title),lower(?3)) OR instr(lower(i.author),lower(?3))) AND NOT EXISTS(SELECT 1 FROM pairs WHERE i.id IN (ebook,audio)) ORDER BY i.title LIMIT 30"))?;
    let list = st
        .query_map(params![u.id, target, term], Book::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(html! {section.panel{
        a.back href=(format!("/book/{}",b.id)){(b.title)}
        h1{"Join editions"}
        p{"Choose the "(if target=="epub"{"ebook"}else{"audiobook"})" that matches “"(b.title)"” by "(b.author)"."}
        form.row{label.grow{"Title or author" input type="search" name="q" value=(term) required;}button{"Search"}}
        @if list.is_empty(){p{"No available editions found. Try part of the title or the author’s name."}}
        @for candidate in list{
            details{summary{(candidate.title)" · "(candidate.author)}
                p{(candidate.tracks[0].filename())}
                @if candidate.title!=b.title || candidate.author!=b.author{p.error{"The title or author differs. Check the edition before joining."}}
                p{"Everyone with access to both files will see one book. Both saved places and all bookmarks stay intact."}
                form method="post" action="/web/change"{(field("csrf",key))(field("item",&b.id))(field("key",&candidate.id))button.primary name="op" value="join"{"Join these editions"}}
            }
        }
    }})
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn match_rejects_conflicting_volumes_and_respects_separation() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items(id TEXT,active INTEGER,kind TEXT,title TEXT,author TEXT,data TEXT);
        CREATE TABLE work(ebook TEXT, item TEXT, kind TEXT, state TEXT, claim TEXT, updated INTEGER);
        CREATE UNIQUE INDEX active_work ON work(item,kind) WHERE state IN ('queued','running','paused','requested','stopping');
        CREATE VIEW editions AS SELECT * FROM items;
        CREATE TABLE server_options(name TEXT,value TEXT);
        CREATE TABLE pairs(ebook TEXT PRIMARY KEY,audio TEXT UNIQUE,joined INTEGER);
        CREATE TABLE separated(ebook TEXT,audio TEXT);",
        )
        .unwrap();
        for (kind, volume) in [("epub", "1"), ("audio", "3")] {
            let data =
                json!({"series":[{"name":"Meadow","sequence":volume}],"subtitle":"Unabridged"})
                    .to_string();
            c.execute(
                "INSERT INTO items VALUES(?1,1,?1,'Meadow','Ann',?2)",
                params![kind, data],
            )
            .unwrap();
        }
        let paired = || {
            c.prepare("SELECT 1 FROM pairs")
                .unwrap()
                .exists([])
                .unwrap()
        };
        reconcile(&c).unwrap();
        assert!(!paired());
        c.execute(
            "UPDATE items SET data=json_set(data,'$.series[0].sequence','1')",
            [],
        )
        .unwrap();
        c.execute("UPDATE items SET data=json_set(data,'$.series[1]',json_object('name',' Coast ','sequence',CASE kind WHEN 'audio' THEN '1' ELSE '2' END))",[]).unwrap();
        reconcile(&c).unwrap();
        assert!(!paired());
        c.execute("UPDATE items SET data=json_set(json_remove(data,'$.series'),'$.volume','2') WHERE kind='audio'",[]).unwrap();
        reconcile(&c).unwrap();
        assert!(!paired());
        c.execute(
            "UPDATE items SET data=json_set(data,'$.volume','1') WHERE kind='audio'",
            [],
        )
        .unwrap();
        reconcile(&c).unwrap();
        assert!(paired());
        c.execute_batch(
            "INSERT INTO work VALUES('epub','audio','align','running','worker',0);
            UPDATE items SET active=0 WHERE id='epub';
            INSERT INTO items SELECT 'new',1,kind,title,author,data FROM items WHERE id='epub';",
        )
        .unwrap();
        reconcile(&c).unwrap();
        assert!(
            c.prepare("SELECT 1 FROM work WHERE state='canceled' AND claim=''")
                .unwrap()
                .exists([])
                .unwrap()
        );
        c.execute_batch("INSERT INTO work SELECT ebook,audio,'align','queued','',0 FROM pairs WHERE ebook='new';").unwrap();
        assert_eq!(c.changes(), 1);
        c.execute_batch("DELETE FROM pairs; INSERT INTO separated VALUES('new','audio');")
            .unwrap();
        reconcile(&c).unwrap();
        assert!(!paired());
    }
}
