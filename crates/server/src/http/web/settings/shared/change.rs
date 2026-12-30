//! Retire one shared library in the confirmation's catalog transaction.
use super::*;
use std::collections::HashMap;

#[cfg(test)]
mod tests;

// Scans and uploads fingerprint the ordered recording. A converted EPUB
// uses its single track digest instead, and reserves its source path too.
// Missing items still own both identities until restored or retired.
pub(super) fn conflicts(c: &Connection, source: &str, target: &str) -> Api<Vec<String>> {
    let mut q = c.prepare(
        "WITH keys(library,item,fingerprint) AS MATERIALIZED (
            SELECT library,id,CASE WHEN digest GLOB 'copy:upload:*'
                THEN substr(digest,length('copy:upload:')+1) ELSE digest END
            FROM items WHERE library IN (?1,?2) AND active IN (1,2)
            UNION ALL
            SELECT library,id,'copy:'||(tracks->>'$[0].digest') FROM items
            WHERE library IN (?1,?2) AND active IN (1,2) AND json_array_length(tracks)=1
            UNION ALL
            SELECT library,item,'source:'||source FROM reading_copies WHERE library IN (?1,?2)
        )
        SELECT title FROM editions WHERE library=?1 AND active IN (1,2)
        AND id IN (SELECT item FROM keys WHERE library=?1 AND fingerprint IN
            (SELECT fingerprint FROM keys WHERE library=?2))
        ORDER BY title COLLATE NOCASE,id LIMIT 4",
    )?;
    Ok(q.query_map(params![source, target], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

// Series IDs are local to a library. Remap the original as well so that
// restoring an earlier edit cannot reintroduce a source-library ID.
fn series(c: &Connection, source: &str, target: &str) -> Api<()> {
    let mut ids = HashMap::<String, String>::new();
    let mut lists = c.prepare(
        "SELECT s.value->>'name',s.value->>'id' FROM editions e,json_each(e.data,'$.series') s
         WHERE e.library=? AND e.active IN (1,2) AND s.type='object'
         AND s.value->>'name' IS NOT NULL AND s.value->>'id' IS NOT NULL
         ORDER BY e.active,2",
    )?;
    for row in lists.query_map([target], |r| Ok((r.get(0)?, r.get(1)?)))? {
        let (name, key) = row?;
        ids.entry(name).or_insert(key);
    }
    let mut books = c.prepare(
        "SELECT item,data,original FROM items i JOIN metadata m ON i.id=m.item
         WHERE library=? AND active IN (1,2)
         AND (json_array_length(data,'$.series')>0 OR json_array_length(original,'$.series')>0)",
    )?;
    let mut update = c.prepare(
        "UPDATE metadata SET data=?,original=?,revision=revision+1,updated=? WHERE item=?",
    )?;
    let mut rows = books.query([source])?;
    while let Some(row) = rows.next()? {
        let mut remap = |column| -> Api<String> {
            let mut data: Value =
                serde_json::from_str(&row.get::<_, String>(column)?).map_err(|_| CONFLICT)?;
            if let Some(series) = data.get_mut("series").and_then(Value::as_array_mut) {
                for s in series {
                    if let Some(name) = s["name"].as_str() {
                        s["id"] = json!(ids.entry(name.into()).or_insert_with(id));
                    }
                }
            }
            Ok(data.to_string())
        };
        update.execute(params![
            remap(1)?,
            remap(2)?,
            now(),
            row.get::<_, String>(0)?
        ])?;
    }
    Ok(())
}

// Build covers into a disk-backed scratch database under a read snapshot.
// Confirmation checks the entire revision again before consuming this set.
pub(super) fn prepare(c: &Connection, source: &str) -> Api<Connection> {
    let mut q=c.prepare(
        "SELECT i.id,l.root,i.tracks->0->>'rel' FROM items i JOIN mounted_libraries l ON l.id=i.library
         WHERE i.library=? AND i.active IN (1,2)
         AND NOT EXISTS(SELECT 1 FROM pinned_media WHERE item=i.id)
         AND NOT EXISTS(SELECT 1 FROM uploaded_books WHERE item=i.id)
         AND NOT EXISTS(SELECT 1 FROM reading_copies WHERE item=i.id)")?;
    let mut pins = q.query([source])?;
    let cache = Connection::open("")?;
    cache.execute_batch(
        "CREATE TABLE prepared(item TEXT PRIMARY KEY,root TEXT,cover BLOB); BEGIN",
    )?;
    let mut pin = cache.prepare("INSERT INTO prepared(item,root,cover) VALUES(?,?,?)")?;
    while let Some(row) = pins.next()? {
        let root: String = row.get(1)?;
        let cover = row
            .get::<_, Option<String>>(2)?
            .and_then(|rel| media::sidecar(&root, &rel).and_then(media::thumbnail).ok());
        pin.execute(params![row.get::<_, String>(0)?, root, cover])?;
    }
    drop(pin);
    cache.execute_batch("COMMIT")?;
    Ok(cache)
}

fn transfer(c: &Connection, source: &str, target: &str, prepared: &Connection) -> Api<()> {
    series(c, source, target)?;
    let mut q = prepared.prepare("SELECT item,root,cover FROM prepared")?;
    let mut rows = q.query([])?;
    let mut pin = c.prepare("INSERT INTO pinned_media(item,root,cover) VALUES(?,?,?)")?;
    while let Some(row) = rows.next()? {
        pin.execute(params![row.get_ref(0)?, row.get_ref(1)?, row.get_ref(2)?])?;
    }
    c.execute(
        "UPDATE reading_copies SET library=?2 WHERE library=?1
         AND item IN (SELECT id FROM items WHERE library=?1 AND active IN (1,2))",
        params![source, target],
    )?;
    // Give mounts and reading copies an audience clock as well. They have
    // no upload, contributor or private quota charge. The audience_change
    // trigger advances this clock and invalidates old playback and downloads.
    c.execute(
        "INSERT OR IGNORE INTO managed_editions(item,bytes)
         SELECT id,0 FROM items WHERE library=? AND active IN (1,2)",
        [source],
    )?;
    c.execute(
        "UPDATE items SET library=? WHERE library=? AND active IN (1,2)",
        params![target, source],
    )?;
    Ok(())
}

fn retire(c: &Connection, source: &str) -> Api<()> {
    c.execute(
        "UPDATE pinned_media SET cover=NULL WHERE item IN (SELECT id FROM items WHERE library=?)",
        [source],
    )?;
    c.execute(
        "UPDATE items SET active=0 WHERE library=? AND active IN (1,2)",
        [source],
    )?;
    c.execute(
        "UPDATE managed_editions SET retired='remove_library' WHERE retired IS NULL
         AND item IN (SELECT id FROM items WHERE library=?)",
        [source],
    )?;
    let uploads = c
        .prepare("SELECT item FROM uploaded_books JOIN items ON item=id WHERE library=?")?
        .query_map([source], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for item in uploads {
        crate::storage::uploads::retire(c, &item).map_err(|_| CONFLICT)?;
    }
    c.execute(
        "DELETE FROM metadata WHERE item IN (SELECT id FROM items WHERE library=?)",
        [source],
    )?;
    c.execute(
        "DELETE FROM private_edition_edits WHERE item IN (SELECT id FROM items WHERE library=?)",
        [source],
    )?;
    Ok(())
}

// A preview is scoped to its original library. Only accepted reading copies
// move. Stage the remaining files for collection after commit.
fn discard_copies(c: &Connection, source: &str) -> Api<()> {
    c.execute(
        "INSERT INTO edition_trash(name)
         SELECT tracks->>'$[0].rel' FROM ebook_preview WHERE library=?1
         UNION SELECT i.tracks->>'$[0].rel' FROM reading_copies r JOIN items i ON i.id=r.item
         WHERE r.library=?1 ON CONFLICT(name) DO NOTHING",
        [source],
    )?;
    c.execute("DELETE FROM ebook_preview WHERE library=?", [source])?;
    c.execute("DELETE FROM reading_copies WHERE library=?", [source])?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove(
    c: &Connection,
    u: &User,
    source: &str,
    target: Option<&str>,
    erase: bool,
) -> Api<()> {
    let prepared = target.map(|_| prepare(c, source)).transpose()?;
    apply(c, u, source, target, erase, prepared.as_ref())
}

pub(super) fn apply(
    c: &Connection,
    u: &User,
    source: &str,
    target: Option<&str>,
    delete_originals: bool,
    prepared: Option<&Connection>,
) -> Api<()> {
    if c.is_autocommit() {
        return Err(Error(Code::INTERNAL_SERVER_ERROR));
    }
    if !admin(u)
        || !c
            .prepare(
                "SELECT 1 FROM shared_libraries l JOIN users u ON u.id=?1
             WHERE l.id=?2 AND u.active AND u.role IN ('root','admin')
             AND (EXISTS(SELECT 1 FROM grants WHERE library=l.id AND user=u.id)
                  OR NOT EXISTS(SELECT 1 FROM items WHERE library=l.id AND active IN (1,2)))
             AND NOT EXISTS(SELECT 1 FROM grants g JOIN users other ON other.id=g.user
                 WHERE g.library=l.id AND other.role='root' AND other.id<>u.id)",
            )?
            .exists(params![u.id, source])?
    {
        return Err(FORBIDDEN);
    }
    if let Some(target) = target {
        if delete_originals || target == source {
            return Err(BAD);
        }
        if !c
            .prepare(
                "SELECT 1 FROM shared_libraries l JOIN grants g ON g.library=l.id
                        WHERE g.user=? AND l.id=?",
            )?
            .exists(params![u.id, target])?
        {
            return Err(FORBIDDEN);
        }
        if !conflicts(c, source, target)?.is_empty() {
            return Err(CONFLICT);
        }
    } else if delete_originals {
        crate::storage::originals::enqueue(c, source).map_err(|_| CONFLICT)?;
    }

    // Shared curation belongs to its old audience. Keep personal collection
    // memberships, marks and positions on the same item IDs.
    c.execute(
        "DELETE FROM shelf_books WHERE shelf IN (SELECT id FROM shelves WHERE library=?1)
         OR item IN (SELECT id FROM items WHERE library=?1)",
        [source],
    )?;
    c.execute("DELETE FROM shelves WHERE library=?", [source])?;
    c.execute("DELETE FROM profiles WHERE library=?", [source])?;
    c.execute("DELETE FROM portrait_edits WHERE library=?", [source])?;
    c.execute(
        "DELETE FROM edition_aliases WHERE item IN (SELECT id FROM items WHERE library=?)",
        [source],
    )?;
    c.execute(
        "INSERT INTO retired_roots(library,root) SELECT id,root FROM mounted_libraries WHERE id=?",
        [source],
    )?;
    match target {
        Some(target) => transfer(c, source, target, prepared.ok_or(CONFLICT)?)?,
        None => retire(c, source)?,
    }
    discard_copies(c, source)?;
    // Revoke last so readers in both audiences retain uninterrupted pairs.
    c.execute("DELETE FROM grants WHERE library=?", [source])?;
    c.execute(
        "UPDATE libraries SET name='@pagehound/retired/'||id,root='retired:'||id WHERE id=?",
        [source],
    )?;
    reconcile(c)
}
