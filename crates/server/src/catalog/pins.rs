//! A moved recording still belongs to its original files. Check just those
//! paths, including for a destination with no folder of its own.
use super::*;
use rusqlite::OptionalExtension;

fn verify(root: &Path, tracks: &mut [Track]) -> Result<bool> {
    ensure!(!tracks.is_empty(), "empty recording");
    let mut changed = false;
    for t in tracks {
        let mut file = open(root, &t.rel)?;
        let meta = file.metadata()?;
        if t.matches(&meta) {
            continue;
        }
        // Remounts and byte-for-byte restores can change inode and timestamps.
        // Never adopt a replacement file, even one with the same length.
        ensure!(
            meta.len() == t.bytes
                && track_digest(&mut file, t.bytes)? == t.digest
                && stamp(&meta) == stamp(&file.metadata()?),
            "original changed"
        );
        t.stamp = stamp(&meta);
        changed = true;
    }
    Ok(changed)
}

pub(super) fn refresh(c: &mut Connection) -> Result<()> {
    // Don't hold a read snapshot or writer lock while hashing media.
    let ids = c
        .prepare("SELECT item FROM pinned_media")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        let Some((library, root, digest, active, json)) = c
            .prepare_cached(
                "SELECT library,root,digest,active,tracks FROM items JOIN pinned_media ON id=item
             WHERE id=? AND active IN (1,2) AND digest NOT LIKE 'copy:%'",
            )?
            .query_row([&id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i32>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .optional()?
        else {
            continue;
        };
        let mut tracks: Vec<Track> = serde_json::from_str(&json).unwrap_or_default();
        let (next, updated) = match verify(Path::new(&root), &mut tracks) {
            Ok(false) if active == 1 => continue,
            Ok(_) => (1, serde_json::to_string(&tracks)?),
            Err(_) if active == 2 => continue,
            Err(_) => (2, json.clone()),
        };
        // The item may have moved again, retired or been restored by upload
        // while its bytes were read. Only modify the same pinned recording.
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE items SET active=?1,tracks=?2 WHERE id=?3 AND library=?4 AND digest=?5
             AND active=?6 AND tracks=?7 AND EXISTS(SELECT 1 FROM pinned_media WHERE item=?3 AND root=?8)
             AND (?1=2 OR NOT EXISTS(SELECT 1 FROM items WHERE library=?4 AND id<>?3 AND active IN (1,2)
               AND (digest IN (?5,'copy:upload:'||?5)
                 OR (json_array_length(?2)=1 AND digest='copy:'||json_extract(?2,'$[0].digest')))))",
            params![next, updated, id, library, digest, active, json, root],
        )?;
        if changed != 0 && next == 2 {
            tx.execute("DELETE FROM playback WHERE item=?", [&id])?;
        }
        tx.commit()?;
    }
    Ok(())
}
