//! SQLite serializes publication and garbage collection. An edition folder
//! contains read-only links, so existing readers can keep opening their own
//! filenames without ever learning an object key or another edition's path.
use super::*;

pub(crate) fn install_files(
    store: &Store,
    c: &Connection,
    item: &str,
    root: &Path,
    tracks: &[Track],
) -> Result<()> {
    ensure!(!c.is_autocommit(), "Publish within the catalog transaction");
    schema(c)?;
    let (saved, digest): (String, String) = c.query_row(
        "SELECT root,digest FROM uploaded_books JOIN items ON id=item WHERE item=? AND active=1",
        [item],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(
        Path::new(&saved) == root && root.parent() == Some(&store.0.join("uploads")),
        "Invalid upload path"
    );
    leaf(root)?;
    recording(tracks, &digest)?;
    let objects = verify(root, tracks)?;
    install(store, c, item, root, root, tracks, &objects)?;
    save_refs(c, item, &objects)?;
    verified(c, item)
}

fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

fn check_object(file: &mut File, o: &Object) -> Result<()> {
    let mut hash = Sha256::new();
    ensure!(
        file.metadata()?.len() == o.bytes
            && io::copy(file, &mut hash)? == o.bytes
            && format!("{:x}", hash.finalize()) == o.hash,
        "Managed object does not match its hash"
    );
    Ok(())
}

// The file is already complete and durable by the time its hash becomes
// addressable. Interrupted attempts can leave an object without a database
// row. Always rehash that file before reusing it.
fn object(
    store: &Store,
    c: &Connection,
    o: &Object,
    source: &Path,
    t: &Track,
    copy: bool,
) -> Result<fs::Metadata> {
    let dir = object_dir(store);
    let path = object_path(store, &o.hash)?;
    let stamp = c
        .query_row(
            "SELECT stamp FROM managed_objects WHERE sha256=? AND bytes=?",
            params![o.hash, o.bytes as i64],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let meta = if path.try_exists()? {
        let mut file = catalog::open(&dir, &o.hash)?;
        let meta = file.metadata()?;
        let current = Track::sealed_stamp(&meta)?;
        ensure!(meta.len() == o.bytes, "Changed managed object size");
        if stamp.as_ref() != Some(&current) {
            check_object(&mut file, o)?;
        }
        meta
    } else {
        let mut file = catalog::open(source, &t.rel)?;
        ensure!(file.metadata()?.len() == o.bytes, "Changed upload");
        if copy {
            // Do not change a legacy root, including its ctime, before cutover.
            ensure!(
                o.bytes <= space(&dir)?,
                "Insufficient upload migration space"
            );
            let mut tmp = tempfile::Builder::new()
                .prefix(".copy-")
                .tempfile_in(&dir)?;
            ensure!(
                io::copy(&mut file, &mut tmp)? == o.bytes,
                "Incomplete managed copy"
            );
            tmp.rewind()?;
            check_object(tmp.as_file_mut(), o)?;
            tmp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o400))?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(&path)?.metadata()?
        } else {
            // Only new private staging files can become canonical by link.
            let meta = file.metadata()?;
            ensure!(
                meta.nlink() == 1 || Track::sealed_stamp(&meta).is_ok(),
                "Unexpected external link"
            );
            if meta.nlink() == 1 {
                file.set_permissions(fs::Permissions::from_mode(0o400))?;
            }
            file.sync_all()?;
            fs::hard_link(source.join(&t.rel), &path)?;
            file.metadata()?
        }
    };
    let current = Track::sealed_stamp(&meta)?;
    if stamp.as_ref() != Some(&current) {
        c.execute("INSERT INTO managed_objects VALUES(?,?,?) ON CONFLICT(sha256) DO UPDATE SET stamp=excluded.stamp WHERE bytes=excluded.bytes",
            params![o.hash,o.bytes as i64,current])?;
    }
    Ok(meta)
}

pub(super) fn install(
    store: &Store,
    c: &Connection,
    item: &str,
    source: &Path,
    root: &Path,
    tracks: &[Track],
    objects: &[Object],
) -> Result<()> {
    let dir = object_dir(store);
    fs::create_dir_all(&dir)?;
    ensure!(
        dir.symlink_metadata()?.is_dir() && dir.canonicalize()? == dir,
        "Invalid managed directory"
    );
    ensure!(tracks.len() == objects.len(), "Invalid managed track count");
    let mut sealed = tracks.to_vec();
    for (t, o) in sealed.iter_mut().zip(objects) {
        let meta = object(store, c, o, source, t, root != source)?;
        let dst = root.join(&t.rel);
        let path = object_path(store, &o.hash)?;
        if source != root {
            fs::hard_link(path, &dst)?;
        } else if !same_file(&catalog::open(root, &t.rel)?.metadata()?, &meta) {
            // Rename over the staged bytes atomically. A rollback or failure
            // must leave a complete draft for cancellation or a new attempt.
            let replacement = root.join(format!(".link-{}", id()));
            fs::hard_link(path, &replacement)?;
            if let Err(e) = fs::rename(&replacement, &dst) {
                let _ = fs::remove_file(replacement);
                return Err(e.into());
            }
        }
        t.seal(&meta)?;
    }
    File::open(dir)?.sync_all()?;
    File::open(root)?.sync_all()?;
    File::open(store.0.join("uploads"))?.sync_all()?;
    File::open(&store.0)?.sync_all()?;
    c.execute(
        "UPDATE items SET tracks=? WHERE id=?",
        params![serde_json::to_string(&sealed)?, item],
    )?;
    c.execute(
        "UPDATE uploaded_books SET root=? WHERE item=?",
        params![root.to_str().context("Invalid upload path")?, item],
    )?;
    Ok(())
}

fn current(store: &Store, root: &Path, tracks: &[Track], objects: &[Object]) -> bool {
    tracks.iter().zip(objects).all(|(t, o)| {
        let Ok(file) = t.file(&root.to_string_lossy()) else {
            return false;
        };
        let Ok(object) = catalog::open(&object_dir(store), &o.hash) else {
            return false;
        };
        let (Ok(a), Ok(b)) = (file.metadata(), object.metadata()) else {
            return false;
        };
        same_file(&a, &b) && Track::sealed_stamp(&a).is_ok()
    })
}

// Keep an unavailable book charged and retain its places, audience and
// existing references. A pre-existing missing edition stays missing.
fn unavailable(store: &Store, c: &Connection, item: &str) -> Result<()> {
    c.execute("INSERT OR IGNORE INTO managed_pending VALUES(?)", [item])?;
    c.execute(
        "INSERT OR IGNORE INTO managed_resume SELECT id FROM items WHERE id=? AND active=1",
        [item],
    )?;
    c.execute("UPDATE items SET active=2 WHERE id=? AND active=1", [item])?;
    // The leaf is the durable identity. Keep even an unavailable edition's
    // cached absolute path on the current volume, without touching either file.
    let saved: String = c.query_row(
        "SELECT root FROM uploaded_books WHERE item=?",
        [item],
        |r| r.get(0),
    )?;
    if let Ok(name) = leaf(Path::new(&saved)) {
        let local = store.0.join("uploads").join(name);
        if local != Path::new(&saved) {
            c.execute(
                "UPDATE uploaded_books SET root=? WHERE item=?",
                params![local.to_string_lossy(), item],
            )?;
        }
    }
    Ok(())
}

pub(super) fn verified(c: &Connection, item: &str) -> Result<()> {
    c.execute(
        "UPDATE items SET active=1 WHERE id=? AND active=2 AND id IN (SELECT item FROM managed_resume)",
        [item],
    )?;
    c.execute("DELETE FROM managed_pending WHERE item=?", [item])?;
    Ok(())
}

// Work under one savepoint. Even a failure after installing several tracks
// must leave the old folder and all original references intact. A new folder
// and its lock live until the outer transaction successfully commits.
fn migrate(store: &Store, c: &Connection, item: &str) -> Result<Option<(TempDir, File)>> {
    let (saved, serialized, digest, pending) = c.query_row(
        "SELECT root,tracks,digest,EXISTS(SELECT 1 FROM managed_pending WHERE item=?1)
         FROM uploaded_books JOIN items ON item=id WHERE item=?1",
        [item],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
            ))
        },
    )?;
    let tracks: Vec<Track> = serde_json::from_str(&serialized)?;
    recording(&tracks, &digest)?;
    // Never try a cached absolute path from an older volume.
    let path = store.0.join("uploads").join(leaf(Path::new(&saved))?);
    let expected = refs(c, item, &tracks)?;
    if let Some(objects) = &expected
        && current(store, &path, &tracks, objects)
    {
        if pending {
            ensure!(
                &verify(&path, &tracks)? == objects,
                "Changed managed upload"
            );
        }
        if path != Path::new(&saved) {
            c.execute(
                "UPDATE uploaded_books SET root=? WHERE item=?",
                params![path.to_string_lossy(), item],
            )?;
        }
        if pending {
            verified(c, item)?;
        }
        return Ok(None);
    }
    let objects = verify(&path, &tracks)?;
    if let Some(ref previous) = expected {
        ensure!(&objects == previous, "Changed managed upload");
    }
    let dir = stage(store)?;
    let lock = File::open(dir.path())?;
    lock.try_lock()?;
    File::create_new(dir.path().join(".pending"))?;
    install(store, c, item, &path, dir.path(), &tracks, &objects)?;
    if expected.is_none() {
        save_refs(c, item, &objects)?;
    }
    collect::queue(c, item, &path, &tracks, expected.is_none())?;
    verified(c, item)?;
    Ok(Some((dir, lock)))
}

pub(crate) fn rebind(store: &Store, c: &Connection) -> Result<()> {
    if !c.table_exists(None, "uploaded_books")? {
        return Ok(());
    }
    schema(c)?;
    let items = c
        .prepare("SELECT item FROM uploaded_books ORDER BY item")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for item in items {
        let mut tx = writer(c)?;
        if !tx
            .prepare("SELECT 1 FROM uploaded_books WHERE item=?")?
            .exists([&item])?
        {
            continue;
        }
        let mut attempt = tx.savepoint()?;
        match migrate(store, &attempt, &item) {
            Ok(folder) => {
                attempt.commit()?;
                tx.commit()?;
                if let Some((dir, _lock)) = folder {
                    let _ = fs::remove_file(dir.keep().join(".pending"));
                }
            }
            Err(_) => {
                attempt.rollback()?;
                attempt.commit()?;
                unavailable(store, &tx, &item)?;
                tx.commit()?;
                // Paths and diagnostics can include a private source filename.
                eprintln!("Upload verification pending for edition {item}");
            }
        }
    }
    Ok(())
}
