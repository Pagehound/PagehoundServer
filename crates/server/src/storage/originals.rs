//! Opt-in removal of scanned originals. The catalog transaction only records
//! intent. The caller holds the scan lock while retiring and while draining.
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use std::{collections::HashSet, path::PathBuf};

mod media;
#[cfg(test)]
mod tests;

// Keep unavailable tracks in the count. A suspended recording makes the
// entire option unavailable, even if its mount has since come back.
const MOUNTED: &str = "
 FROM items i JOIN shared_libraries l ON l.id=i.library
 LEFT JOIN pinned_media p ON p.item=i.id JOIN json_each(i.tracks) t
 WHERE i.library=?1 AND i.active IN (1,2)
 AND NOT EXISTS(SELECT 1 FROM uploaded_books WHERE item=i.id)
 AND NOT EXISTS(SELECT 1 FROM reading_copies WHERE item=i.id)";

pub(crate) fn folders(c: &Connection, library: &str) -> Result<Vec<(String, usize)>> {
    let mut q = c.prepare(&format!(
        "SELECT coalesce(p.root,l.root),count(*) {MOUNTED} GROUP BY 1 ORDER BY 1"
    ))?;
    Ok(
        q.query_map([library], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))?
            .collect::<rusqlite::Result<_>>()?,
    )
}

#[cfg(test)]
pub(crate) fn file_count(c: &Connection, library: &str) -> Result<usize> {
    let n: i64 = c.query_row(&format!("SELECT count(*) {MOUNTED}"), [library], |r| {
        r.get(0)
    })?;
    Ok(usize::try_from(n)?)
}

#[derive(Deserialize)]
struct Original {
    rel: String,
    bytes: u64,
    stamp: String,
    digest: String,
}

#[derive(Default)]
struct References {
    paths: HashSet<PathBuf>,
    inodes: HashSet<String>,
}

impl References {
    fn inode(stamp: &str) -> Option<String> {
        let mut parts = stamp.strip_prefix("sealed:").unwrap_or(stamp).split(':');
        Some(format!("{}:{}", parts.next()?, parts.next()?))
    }

    // A bind mount can expose a single-link file by more than one path.
    fn insert(&mut self, root: &str, rel: &str, stamp: &str) -> bool {
        let path = PathBuf::from(root).join(rel);
        let unique = Self::inode(stamp).is_none_or(|inode| self.inodes.insert(inode));
        self.paths.insert(path) && unique
    }

    fn live(c: &Connection, except: Option<&str>) -> Result<Self> {
        let mut refs = Self::default();
        let mut q = c.prepare(
            "SELECT coalesce(u.root,r.root,p.root,l.root),
              json_extract(t.value,'$.rel'),json_extract(t.value,'$.stamp')
             FROM items i JOIN libraries l ON l.id=i.library
             LEFT JOIN uploaded_books u ON u.item=i.id
             LEFT JOIN reading_copies r ON r.item=i.id
             LEFT JOIN pinned_media p ON p.item=i.id JOIN json_each(i.tracks) t
             WHERE i.active IN (1,2) AND
             (i.library IS NOT ?1 OR u.item IS NOT NULL OR r.item IS NOT NULL)",
        )?;
        let mut rows = q.query([except])?;
        while let Some(row) = rows.next()? {
            refs.insert(
                &row.get::<_, String>(0)?,
                &row.get::<_, String>(1)?,
                &row.get::<_, String>(2)?,
            );
        }
        Ok(refs)
    }
}

pub(crate) fn can_delete(c: &Connection, library: &str) -> Result<Option<bool>> {
    let mut q = c.prepare(&format!(
        "SELECT coalesce(p.root,l.root),t.value,
          i.active=1 AND i.digest NOT LIKE 'copy:%' AND
          (p.item IS NULL OR (p.root IN (SELECT root FROM retired_roots)
            AND p.root NOT IN (SELECT root FROM mounted_libraries)))
         {MOUNTED}"
    ))?;
    let mut rows = q.query([library])?;
    let Some(mut row) = rows.next()? else {
        return Ok(None);
    };
    let mut refs = References::live(c, Some(library))?;
    loop {
        if !row.get::<_, bool>(2)? {
            return Ok(Some(false));
        }
        let root: String = row.get(0)?;
        let json: String = row.get(1)?;
        let Ok(track) = serde_json::from_str::<Original>(&json) else {
            return Ok(Some(false));
        };
        if !refs.insert(&root, &track.rel, &track.stamp) || track.check(&root).is_err() {
            return Ok(Some(false));
        }
        let Some(next) = rows.next()? else {
            return Ok(Some(true));
        };
        row = next;
    }
}

pub(crate) fn enqueue(c: &Connection, library: &str) -> Result<()> {
    ensure!(
        !c.is_autocommit(),
        "Queue originals in the retirement transaction"
    );
    ensure!(
        can_delete(c, library)? == Some(true),
        "Originals unavailable"
    );
    let mut q = c.prepare(&format!(
        "SELECT i.id,coalesce(p.root,l.root),t.value {MOUNTED}"
    ))?;
    let mut rows = q.query([library])?;
    let batch = uuid::Uuid::new_v4().simple().to_string();
    let mut insert = c.prepare(
        "INSERT INTO original_deletions(id,item,root,track,parent,batch)
           VALUES(lower(hex(randomblob(16))),?1,?2,?3,?4,?5)",
    )?;
    while let Some(row) = rows.next()? {
        let root: String = row.get(1)?;
        let json: String = row.get(2)?;
        let parent = serde_json::from_str::<Original>(&json)?.check(&root)?;
        insert.execute(rusqlite::params![
            row.get::<_, String>(0)?,
            root,
            json,
            parent,
            batch
        ])?;
    }
    Ok(())
}

// Require the retired item, its registered mount and its exact scanned
// track to agree with the intent, including after a restart.
fn pending(c: &Connection, id: &str) -> rusqlite::Result<Option<(String, String, String)>> {
    c.prepare_cached(
        "SELECT d.root,d.track,d.parent FROM original_deletions d
         JOIN items i ON i.id=d.item JOIN libraries l ON l.id=i.library
         LEFT JOIN pinned_media p ON p.item=d.item
         LEFT JOIN retired_roots r ON r.library=l.id
         WHERE d.id=? AND i.active=0 AND l.root LIKE 'retired:%' AND i.digest NOT LIKE 'copy:%'
         AND d.root=coalesce(p.root,r.root) AND d.root IN (SELECT root FROM retired_roots)
         AND d.root NOT IN (SELECT root FROM mounted_libraries)
         AND NOT EXISTS(SELECT 1 FROM uploaded_books WHERE item=d.item)
         AND NOT EXISTS(SELECT 1 FROM reading_copies WHERE item=d.item)
         AND EXISTS(SELECT 1 FROM json_each(i.tracks) WHERE value=d.track)",
    )?
    .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    .optional()
}

fn version(c: &Connection) -> rusqlite::Result<i64> {
    c.pragma_query_value(None, "data_version", |row| row.get(0))
}

#[cfg(test)]
pub(crate) fn drain(c: &mut Connection) -> Result<()> {
    drain_with_lock(c, || Ok(()))
}

pub(crate) fn drain_with_lock<T>(c: &mut Connection, lock: impl Fn() -> Result<T>) -> Result<()> {
    let ids = c
        .prepare("SELECT id FROM original_deletions ORDER BY id")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if ids.is_empty() {
        return Ok(());
    }
    let mut revision = version(c)?;
    let mut refs = References::live(c, None)?;
    for id in ids {
        let _lock = lock()?;
        let Some((root, json, parent)) = pending(c, &id)? else {
            continue;
        };
        let Ok(track) = serde_json::from_str::<Original>(&json) else {
            continue;
        };
        // Stage under the writer lock, then release it for the full digest.
        // Recovery uses the same verification path as an uninterrupted run.
        for _ in 0..2 {
            let Ok(ready) = track.prepare(&root, &id, &parent) else {
                break;
            };
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current = version(&tx)?;
            if !matches!(pending(&tx, &id)?, Some((r,t,p)) if r==root && t==json && p==parent) {
                break;
            }
            if current != revision {
                revision = current;
                refs = References::live(&tx, None)?;
            }
            if refs.paths.contains(&PathBuf::from(&root).join(&track.rel))
                || References::inode(&track.stamp).is_none_or(|inode| refs.inodes.contains(&inode))
            {
                break;
            }
            let Ok(removed) = ready.remove() else { break };
            if removed {
                tx.execute("DELETE FROM original_deletions WHERE id=?", [&id])?;
            }
            tx.commit()?;
            if removed {
                break;
            }
        }
    }
    Ok(())
}

// A batch belongs to exactly one confirmed retirement. No later deletion
// joins it. Never wait for the scan lock while a cancellation is pending.
pub(crate) struct Kept {
    id: String,
    root: String,
    json: String,
    parent: String,
}

pub(crate) fn keep(c: &Connection, batches: &str) -> rusqlite::Result<Vec<Kept>> {
    let mut files = vec![];
    let mut cancel =
        c.prepare("DELETE FROM original_deletions WHERE batch=? RETURNING id,root,track,parent")?;
    for batch in batches.split(',') {
        let mut rows = cancel.query([batch])?;
        while let Some(row) = rows.next()? {
            files.push(Kept {
                id: row.get(0)?,
                root: row.get(1)?,
                json: row.get(2)?,
                parent: row.get(3)?,
            });
        }
    }
    Ok(files)
}

impl Kept {
    // Called after commit. An absent drive can also hide a staging folder.
    pub(crate) fn recovery(&self) -> Option<(String, String)> {
        let track = serde_json::from_str::<Original>(&self.json).ok()?;
        if matches!(track.staged(&self.root, &self.id, &self.parent), Ok(false)) {
            return None;
        }
        let path = format!("{}/{}", self.root, track.rel);
        let (parent, _) = path.rsplit_once('/')?;
        let staged = format!("{parent}/.pagehound-delete-{}/media.pending", self.id);
        Some((path, staged))
    }
}
