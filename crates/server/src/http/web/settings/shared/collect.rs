use super::*;
use std::fs;

pub(super) fn pending(c: &Connection) -> rusqlite::Result<usize> {
    c.query_row(
        "SELECT (SELECT count(*) FROM original_deletions)+(SELECT count(*) FROM edition_trash)",
        [],
        |r| r.get::<_, i64>(0).map(|n| n as usize),
    )
}

// Bind cancellation to reviewed IDs. Other files may finish in the meantime.
pub(super) fn originals_left(c: &Connection) -> rusqlite::Result<Vec<(String, String, usize)>> {
    c.prepare("SELECT batch,root,count(*) FROM original_deletions GROUP BY root,batch ORDER BY root,batch")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?,r.get::<_,i64>(2)? as usize)))?
        .collect()
}

pub(super) fn revision(ids: &str, u: &User) -> String {
    digest(&json!(["keep", u.login, ids]).to_string())
}

// One owner across scans, backups, the post-commit wakeup and maintenance.
// Unresolved files stay visible in Administration until a retry succeeds.
pub(in crate::http::web) fn cleanup(store: &Store, c: &mut Connection) {
    if !matches!(pending(c), Ok(1..)) {
        return;
    }
    let Ok(lock) = File::open(&store.0) else {
        return;
    };
    if lock.try_lock().is_err() {
        return;
    }
    let _ = editions(store, c);
    drop(lock);
    let _ = originals::drain_with_lock(c, || {
        let lock = File::open(&store.0)?;
        lock.try_lock()?;
        Ok(lock)
    });
}

fn editions(store: &Store, c: &mut Connection) -> anyhow::Result<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let dir = store.0.join("editions");
    if dir.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
        return Ok(());
    }
    let queue = tx
        .prepare("SELECT name FROM edition_trash")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for name in queue {
        let Some(stem) = name.strip_suffix(".epub") else {
            continue;
        };
        // Conversion uses UUIDs, restore uses tempfile's copy-XXXXXX.
        let restored = stem.strip_prefix("copy-").is_some_and(|token| {
            token.len() == 6 && token.bytes().all(|b| b.is_ascii_alphanumeric())
        });
        if !restored && !uuid::Uuid::try_parse(stem).is_ok_and(|uuid| uuid.to_string() == stem) {
            continue;
        }
        if tx.prepare(
            "SELECT 1 FROM reading_copies r JOIN items i ON i.id=r.item WHERE i.tracks->>'$[0].rel'=?1
             UNION ALL SELECT 1 FROM ebook_preview WHERE tracks->>'$[0].rel'=?1")?.exists([&name])? {continue;}
        let path = dir.join(&name);
        match path.symlink_metadata() {
            Ok(m) if m.is_file() && fs::remove_file(&path).is_ok() => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => continue,
        }
        tx.execute("DELETE FROM edition_trash WHERE name=?", [name])?;
    }
    tx.commit()?;
    Ok(())
}
