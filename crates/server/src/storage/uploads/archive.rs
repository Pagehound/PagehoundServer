//! Encrypted SQLite backups contain one block stream per managed object.
//! Keep the item-keyed reader for older backups. No restore path is taken
//! from the archived volume.
use super::*;
use std::collections::HashMap;

fn check_refs(c: &Connection) -> Result<()> {
    ensure!(!c.prepare("PRAGMA foreign_key_check")?.exists([])? &&
        !c.prepare("SELECT 1 FROM uploaded_books LEFT JOIN managed_manifests USING(item) WHERE version IS NULL")?.exists([])? &&
        !c.prepare("SELECT 1 FROM managed_objects o WHERE NOT EXISTS (SELECT 1 FROM managed_tracks t WHERE t.sha256=o.sha256)")?.exists([])?,
        "Incomplete managed backup");
    Ok(())
}

pub(in crate::storage) fn pack(store: &Store, c: &Connection) -> Result<()> {
    if !c.table_exists(None, "uploaded_books")? {
        return Ok(());
    }
    let tx = writer(c)?;
    schema(&tx)?;
    // The private snapshot has no unfinished drafts or recovery window.
    tx.execute_batch(
        "DELETE FROM managed_recovery;
        DELETE FROM managed_trash;
        DELETE FROM managed_objects WHERE NOT EXISTS (
            SELECT 1 FROM managed_tracks t WHERE t.sha256=managed_objects.sha256);
        CREATE TABLE archived_objects(sha256 TEXT,seq INTEGER,content BLOB NOT NULL,
            PRIMARY KEY(sha256,seq)) STRICT;",
    )?;
    {
        let mut st = tx.prepare(
            "SELECT item,root,tracks,digest FROM uploaded_books JOIN items ON id=item ORDER BY item"
        )?;
        let mut rows = st.query([])?;
        let mut buf = vec![0u8; BLOCK];
        let mut exists = tx.prepare("SELECT 1 FROM archived_objects WHERE sha256=?")?;
        let mut insert = tx.prepare("INSERT INTO archived_objects VALUES(?,?,?)")?;
        while let Some(r) = rows.next()? {
            let item: String = r.get(0)?;
            let root = store
                .0
                .join("uploads")
                .join(leaf(Path::new(&r.get::<_, String>(1)?))?);
            let tracks: Vec<Track> = serde_json::from_str(&r.get::<_, String>(2)?)?;
            recording(&tracks, &r.get::<_, String>(3)?)?;
            let objects = match refs(&tx, &item, &tracks)? {
                Some(objects) => objects,
                None => {
                    // A CLI backup may precede the first server startup, or
                    // interrupt a legacy backfill. Only modify the snapshot.
                    let objects = verify(&root, &tracks)?;
                    for o in &objects {
                        tx.execute(
                            "INSERT OR IGNORE INTO managed_objects VALUES(?,?,'')",
                            params![o.hash, o.bytes as i64],
                        )?;
                    }
                    save_refs(&tx, &item, &objects)?;
                    objects
                }
            };
            for (t, o) in tracks.iter().zip(objects) {
                if exists.exists([&o.hash])? {
                    continue;
                }
                ensure!(o.bytes <= space(&store.0)?, "Insufficient backup space");
                let mut file = catalog::open(&root, &t.rel)?;
                ensure!(file.metadata()?.len() == o.bytes, "Changed upload length");
                let mut hash = Sha256::new();
                for seq in 0..o.bytes.div_ceil(BLOCK as u64) {
                    let n = (o.bytes - seq * BLOCK as u64).min(BLOCK as u64) as usize;
                    file.read_exact(&mut buf[..n])?;
                    hash.update(&buf[..n]);
                    insert.execute(params![o.hash, seq as i64, &buf[..n]])?;
                }
                ensure!(
                    format!("{:x}", hash.finalize()) == o.hash,
                    "Changed upload in backup"
                );
            }
        }
    }
    check_refs(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(in crate::storage) fn restore(store: &Store, c: &Connection) -> Result<Vec<TempDir>> {
    let mut pending = vec![];
    let legacy = c.table_exists(None, "archived_uploads")?;
    let current = c.table_exists(None, "archived_objects")?;
    ensure!(!(legacy && current), "Ambiguous upload archive");
    if !legacy && !current {
        ensure!(
            !c.table_exists(None, "uploaded_books")?
                || !c.prepare("SELECT 1 FROM uploaded_books")?.exists([])?,
            "Missing uploaded files"
        );
        return Ok(pending);
    }
    let _pin = pin(store)?;
    let tx = writer(c)?;
    schema(&tx)?;
    if current {
        check_refs(&tx)?;
        // Never trust an inode stamp from another volume.
        tx.execute("UPDATE managed_objects SET stamp=''", [])?;
    }
    let mut consumed = 0i64;
    let mut restored = HashMap::<String, PathBuf>::new();
    {
        let mut st = tx.prepare(
            "SELECT item,tracks,digest FROM uploaded_books JOIN items ON item=id ORDER BY item",
        )?;
        let mut rows = st.query([])?;
        let mut block=tx.prepare(if legacy {
            "SELECT content FROM archived_uploads WHERE item=?1 AND track=?2 AND seq=?3 AND length(content)=?4"
        }else{
            "SELECT content FROM archived_objects WHERE sha256=?1 AND seq=?3 AND length(content)=?4"
        })?;
        while let Some(r) = rows.next()? {
            let item: String = r.get(0)?;
            let original: Vec<Track> = serde_json::from_str(&r.get::<_, String>(1)?)?;
            recording(&original, &r.get::<_, String>(2)?)?;
            let expected = refs(&tx, &item, &original)?;
            ensure!(expected.is_some() == current, "Missing upload manifest");
            let dir = stage(store)?;
            File::create_new(dir.path().join(".pending"))?;
            let mut tracks = vec![];
            for (i, t) in original.iter().enumerate() {
                let path = dir.path().join(&t.rel);
                let key = expected.as_ref().map_or(&item, |refs| &refs[i].hash);
                if current && let Some(first) = restored.get(key) {
                    fs::hard_link(first, &path)?;
                } else {
                    ensure!(t.bytes <= space(&store.0)?, "Insufficient restore space");
                    let mut file = File::create_new(&path)?;
                    for seq in 0..t.bytes.div_ceil(BLOCK as u64) {
                        let n = (t.bytes - seq * BLOCK as u64).min(BLOCK as u64);
                        let bytes: Vec<u8> = block
                            .query_row(params![key, i as i64, seq as i64, n as i64], |r| {
                                r.get(0)
                            })?;
                        file.write_all(&bytes)?;
                        consumed += 1;
                    }
                    file.set_permissions(fs::Permissions::from_mode(0o400))?;
                    file.sync_all()?;
                    if current {
                        restored.insert(key.clone(), path);
                    }
                }
                let fresh =
                    catalog::inspect_upload(dir.path(), t.rel.clone(), &extension(&t.rel)?)?;
                ensure!(
                    fresh.bytes == t.bytes && fresh.digest == t.digest,
                    "Changed upload"
                );
                tracks.push(fresh)
            }
            // V1 commits to the resolved order. Sanitized edition filenames
            // can be indexed by upload sequence instead of playback sequence.
            if legacy {
                ensure!(
                    catalog::ordered(&mut tracks)
                        && tracks.iter().zip(&original).all(|(a, b)| a.rel == b.rel),
                    "Invalid track order"
                );
            }
            let verified = verify(dir.path(), &tracks)?;
            if let Some(expected) = &expected {
                ensure!(*expected == verified, "Archived bytes differ from manifest");
            }
            // Preserve the edition's own reviewed track metadata.
            objects::install(
                store,
                &tx,
                &item,
                dir.path(),
                dir.path(),
                &original,
                &verified,
            )?;
            if legacy {
                save_refs(&tx, &item, &verified)?;
            }
            objects::verified(&tx, &item)?;
            pending.push(dir);
        }
    }
    let table = if legacy {
        "archived_uploads"
    } else {
        "archived_objects"
    };
    ensure!(
        consumed
            == tx.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
        "Unexpected upload data"
    );
    check_refs(&tx)?;
    tx.execute_batch(&format!("DROP TABLE {table}"))?;
    tx.commit()?;
    if !pending.is_empty() {
        c.execute_batch("VACUUM;")?;
    }
    Ok(pending)
}
