use super::*;

fn setup() -> Result<(TempDir, Store, Connection)> {
    let temp = tempfile::tempdir()?;
    let store = Store::new(&temp.path().join("state"), true)?;
    store.init()?;
    let c = store.connect()?;
    c.execute_batch(include_str!("../../http/catalog.sql"))?;
    c.execute_batch(
        "UPDATE library_policy SET enabled=1;
        INSERT INTO users(id,username,hash,download) VALUES
        ('a','Alice','test',1),('b','Bob','test',1),('c','Carol','test',1);",
    )?;
    rebind(&store, &c)?;
    Ok((temp, store, c))
}

fn audio(tag: u8) -> Vec<u8> {
    let mut frame = [0; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
    let mut bytes = frame.repeat(180);
    *bytes.last_mut().unwrap() = tag;
    bytes
}
fn draft(s: &Store, tags: &[u8]) -> Result<(TempDir, Vec<Track>)> {
    let dir = stage(s)?;
    File::create_new(dir.path().join(".pending"))?;
    let mut tracks = vec![];
    for (i, &tag) in tags.iter().enumerate() {
        let name = format!("{:03}.mp3", i + 1);
        fs::write(dir.path().join(&name), audio(tag))?;
        tracks.push(catalog::inspect_upload(dir.path(), name, "mp3")?);
    }
    Ok((dir, tracks))
}
fn insert(c: &Connection, user: &str, item: &str, root: &Path, tracks: &[Track]) -> Result<()> {
    c.execute("INSERT INTO items SELECT ?,library,?,1,1,'Book','Author','audio',? FROM private_libraries WHERE owner=?",
      params![item,format!("copy:upload:{}",catalog::recording(tracks)),serde_json::to_string(tracks)?,user])?;
    c.execute(
        "INSERT INTO uploaded_books VALUES(?,?)",
        params![item, root.to_string_lossy()],
    )?;
    Ok(())
}
fn publish(s: &Store, c: &Connection, user: &str, item: &str, tags: &[u8]) -> Result<()> {
    let (dir, tracks) = draft(s, tags)?;
    let tx = writer(c)?;
    insert(&tx, user, item, dir.path(), &tracks)?;
    install_files(s, &tx, item, dir.path(), &tracks)?;
    tx.commit()?;
    fs::remove_file(dir.keep().join(".pending"))?;
    Ok(())
}
fn read(c: &Connection, item: &str) -> Result<(String, Vec<Track>)> {
    let (root, tracks): (String, String) = c.query_row(
        "SELECT root,tracks FROM uploaded_books JOIN items ON id=item WHERE id=?",
        [item],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((root, serde_json::from_str(&tracks)?))
}
fn count(c: &Connection, table: &str) -> Result<i64> {
    Ok(c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
}
fn delete(c: &Connection, item: &str) -> Result<()> {
    let tx = writer(c)?;
    tx.execute("UPDATE items SET active=0 WHERE id=?", [item])?;
    retire(&tx, item)?;
    tx.commit()?;
    Ok(())
}

#[test]
fn independent_editions_keep_readers_and_backups_pinned() -> Result<()> {
    let (_tmp, s, c) = setup()?;
    publish(&s, &c, "a", "first", &[1])?;
    let (root, first) = read(&c, "first")?;
    let reader = first[0].file(&root)?;
    publish(&s, &c, "b", "second", &[1])?;
    publish(&s, &c, "c", "third", &[1])?;
    let hash = format!("{:x}", Sha256::digest(audio(1)));
    assert_eq!(count(&c, "managed_objects")?, 1);
    assert_eq!(count(&c, "managed_manifests")?, 3);
    assert_eq!(count(&c, "managed_tracks")?, 3);
    let meta = object_path(&s, &hash)?.metadata()?;
    assert_eq!(meta.nlink(), 4);
    assert_eq!(meta.mode() & 0o777, 0o400);
    assert!(first[0].matches(&reader.metadata()?));
    let sizes = c
        .prepare("SELECT used FROM library_usage")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(sizes, vec![audio(1).len() as i64; 3]);
    drop(reader);
    let future = now() + 86_401_000;
    for item in ["first", "second"] {
        delete(&c, item)?;
        collect::sweep(&s, &c, future)?;
        assert_eq!(count(&c, "managed_objects")?, 1);
        let (root, other) = read(&c, "third")?;
        assert_eq!(other[0].file(&root)?.metadata()?.ino(), meta.ino());
    }
    let (root, other) = read(&c, "third")?;
    let reader = other[0].file(&root)?;
    delete(&c, "third")?;
    assert_eq!(count(&c, "managed_tracks")?, 0);
    assert_eq!(count(&c, "items")?, 3);
    assert_eq!(
        c.query_row("SELECT sum(used) FROM library_usage", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    collect::sweep(&s, &c, future)?;
    assert!(Path::new(&root).exists());
    drop(reader);
    let backup = pin(&s)?;
    collect::sweep(&s, &c, future)?;
    assert!(Path::new(&root).exists());
    drop(backup);
    collect::sweep(&s, &c, now())?;
    assert!(Path::new(&root).exists());
    c.execute_batch(
        "CREATE TABLE work(item TEXT,ebook TEXT,state TEXT);
      INSERT INTO work VALUES('third',NULL,'running');",
    )?;
    collect::sweep(&s, &c, future)?;
    assert!(Path::new(&root).exists());
    c.execute("DELETE FROM work", [])?;
    collect::sweep(&s, &c, future)?;
    assert!(!Path::new(&root).exists());
    assert_eq!(count(&c, "managed_objects")?, 0);
    assert!(!object_path(&s, &hash)?.exists());
    publish(&s, &c, "c", "fresh", &[1])?;
    assert_eq!(count(&c, "items")?, 4);
    Ok(())
}

#[test]
fn ordered_manifest_deduplicates_tracks_and_verifies_archived_bytes() -> Result<()> {
    let (tmp, s, c) = setup()?;
    publish(&s, &c, "a", "first", &[1, 2, 1])?;
    publish(&s, &c, "b", "second", &[2, 1, 1])?;
    let (dir, mut tracks) = draft(&s, &[1, 2, 1])?;
    tracks.reverse();
    let tx = writer(&c)?;
    insert(&tx, "c", "sanitized", dir.path(), &tracks)?;
    install_files(&s, &tx, "sanitized", dir.path(), &tracks)?;
    tx.commit()?;
    let _ = dir.keep();
    assert_eq!(count(&c, "managed_objects")?, 2);
    assert_eq!(count(&c, "managed_tracks")?, 9);
    assert_eq!(
        c.query_row(
            "SELECT count(DISTINCT sha256) FROM managed_manifests",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    let mut snapshot = Connection::open_in_memory()?;
    Backup::new(&c, &mut snapshot)?.run_to_completion(256, Duration::ZERO, None)?;
    pack(&s, &snapshot)?;
    assert_eq!(count(&snapshot, "archived_objects")?, 2);
    let target = Store::new(&tmp.path().join("restored"), true)?;
    snapshot.execute(
        "UPDATE archived_objects SET content=zeroblob(length(content)) WHERE sha256=?",
        [format!("{:x}", Sha256::digest(audio(1)))],
    )?;
    assert!(restore(&target, &snapshot).is_err());
    snapshot.execute(
        "UPDATE archived_objects SET content=? WHERE sha256=?",
        params![audio(1), format!("{:x}", Sha256::digest(audio(1)))],
    )?;
    let pending = restore(&target, &snapshot)?;
    assert_eq!(pending.len(), 3);
    assert_eq!(fs::read_dir(object_dir(&target))?.count(), 2);
    let (root, tracks) = read(&snapshot, "sanitized")?;
    assert_eq!(tracks[0].rel, "003.mp3");
    assert_eq!(tracks[2].rel, "001.mp3");
    for (t, tag) in tracks.iter().zip([1, 2, 1]) {
        let mut bytes = vec![];
        t.file(&root)?.read_to_end(&mut bytes)?;
        assert_eq!(bytes, audio(tag));
    }
    Ok(())
}

#[tokio::test]
async fn migration_isolates_damaged_legacy_upload_and_retries_after_restart() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let s = Store::new(&tmp.path().join("state"), true)?;
    s.init()?;
    let c = s.connect()?;
    c.execute_batch(include_str!("../../http/catalog.sql"))?;
    c.execute_batch(
        "INSERT INTO libraries VALUES('house','Household','/unmounted');
        INSERT INTO users(id,username,hash,download) VALUES('a','Alice','test',1);
        INSERT INTO grants VALUES('a','house');",
    )?;
    let restart = || -> Result<()> {
        drop(crate::http::router(s.clone())?);
        cleanup(&s, &s.connect()?)
    };
    let (bad, bad_tracks) = draft(&s, &[3])?;
    let (good, good_tracks) = draft(&s, &[4])?;
    for (item, root, tracks) in [
        ("a", bad.path(), &bad_tracks),
        ("b", good.path(), &good_tracks),
    ] {
        c.execute(
            "INSERT INTO items VALUES(?,'house',?,1,1,'Book','Author','audio',?)",
            params![
                item,
                format!("copy:upload:{}", catalog::recording(tracks)),
                serde_json::to_string(tracks)?
            ],
        )?;
        c.execute(
            "INSERT INTO uploaded_books VALUES(?,?)",
            params![item, root.to_string_lossy()],
        )?;
        fs::remove_file(root.join(".pending"))?;
    }
    c.execute(
        "INSERT INTO places(user,item,seconds,revision,started,updated) VALUES('a','a',1,3,1,1)",
        [],
    )?;
    let damaged = bad.path().join(&bad_tracks[0].rel);
    fs::write(&damaged, audio(9))?;
    restart()?;
    assert_eq!(count(&c, "managed_manifests")?, 1);
    assert_eq!(count(&c, "managed_objects")?, 1);
    assert_eq!(count(&c, "managed_trash")?, 1);
    assert!(
        c.prepare("SELECT 1 FROM items WHERE id='a' AND active=2")?
            .exists([])?
    );
    assert!(
        c.prepare("SELECT 1 FROM managed_pending WHERE item='a'")?
            .exists([])?
    );
    assert!(
        c.prepare("SELECT 1 FROM managed_resume WHERE item='a'")?
            .exists([])?
    );
    assert!(
        c.execute("UPDATE library_policy SET enabled=1", [])
            .is_err()
    );
    assert!(
        c.prepare("SELECT 1 FROM items WHERE id='b' AND active=1")?
            .exists([])?
    );
    assert_eq!(Path::new(&read(&c, "a")?.0), bad.path());
    assert_eq!(fs::read(&damaged)?, audio(9));
    let (rebound, tracks) = read(&c, "b")?;
    assert_ne!(Path::new(&rebound), good.path());
    assert!(tracks[0].file(&rebound).is_ok());
    assert!(good_tracks[0].file(&good.path().to_string_lossy()).is_ok());
    drop(c);

    // A second failed restart (now missing altogether) cannot clear the hold.
    fs::remove_file(&damaged)?;
    let c = s.connect()?;
    restart()?;
    assert_eq!(count(&c, "managed_pending")?, 1);
    assert_eq!(count(&c, "managed_resume")?, 1);
    assert_eq!(read(&c, "b")?.0, rebound);
    drop(c);

    fs::write(&damaged, audio(3))?;
    let c = s.connect()?;
    restart()?;
    assert_eq!(count(&c, "managed_pending")?, 0);
    assert_eq!(count(&c, "managed_resume")?, 0);
    assert_eq!(count(&c, "managed_manifests")?, 2);
    assert_eq!(read(&c, "b")?.0, rebound);
    let (restored, tracks) = read(&c, "a")?;
    assert_ne!(Path::new(&restored), bad.path());
    assert!(tracks[0].file(&restored).is_ok());
    assert!(
        c.prepare(
            "SELECT 1 FROM items JOIN places ON item=id WHERE id='a' AND active=1 AND revision=3"
        )?
        .exists([])?
    );
    assert_eq!(count(&c, "managed_trash")?, 2);
    assert_eq!(c.execute("UPDATE library_policy SET enabled=1", [])?, 1);
    Ok(())
}

#[test]
fn failed_cutover_rolls_back_all_references_even_after_links_were_installed() -> Result<()> {
    let (_tmp, s, c) = setup()?;
    let (dir, tracks) = draft(&s, &[1, 2])?;
    insert(&c, "a", "book", dir.path(), &tracks)?;
    c.execute_batch(
        "CREATE TEMP TRIGGER interrupt_cutover BEFORE INSERT ON managed_trash
        BEGIN SELECT RAISE(ABORT,'synthetic interrupted cutover'); END;",
    )?;
    rebind(&s, &c)?;
    cleanup(&s, &c)?;
    assert_eq!(Path::new(&read(&c, "book")?.0), dir.path());
    for track in &tracks {
        assert!(track.file(&dir.path().to_string_lossy()).is_ok());
    }
    for table in [
        "managed_objects",
        "managed_manifests",
        "managed_tracks",
        "managed_trash",
    ] {
        assert_eq!(count(&c, table)?, 0);
    }
    assert_eq!(count(&c, "managed_pending")?, 1);
    assert!(
        c.prepare("SELECT 1 FROM library_usage WHERE user='a' AND used=?")?
            .exists([2 * audio(1).len() as i64])?
    );
    drop(c);
    let c = s.connect()?;
    rebind(&s, &c)?;
    assert_eq!(count(&c, "managed_pending")?, 0);
    assert_eq!(count(&c, "managed_tracks")?, 2);
    assert_eq!(count(&c, "managed_objects")?, 2);
    Ok(())
}

#[test]
fn moving_database_never_uses_old_absolute_path_and_retirement_clears_hold() -> Result<()> {
    let (tmp, s, c) = setup()?;
    publish(&s, &c, "a", "book", &[7])?;
    let (old, tracks) = read(&c, "book")?;
    let target = Store::new(&tmp.path().join("other"), true)?;
    let mut snapshot = Connection::open(target.path())?;
    Backup::new(&c, &mut snapshot)?.run_to_completion(256, Duration::ZERO, None)?;
    drop(snapshot);
    let db = target.connect()?;
    rebind(&target, &db)?;
    let (new, _) = read(&db, "book")?;
    assert!(Path::new(&new).starts_with(&target.0));
    assert!(tracks[0].file(&old).is_ok());
    assert_eq!(count(&db, "managed_pending")?, 1);
    assert_eq!(count(&db, "managed_tracks")?, 1);
    assert!(
        db.prepare("SELECT 1 FROM items WHERE id='book' AND active=2")?
            .exists([])?
    );
    delete(&db, "book")?;
    assert_eq!(count(&db, "managed_pending")?, 0);
    assert_eq!(count(&db, "managed_resume")?, 0);
    assert!(tracks[0].file(&old).is_ok());
    Ok(())
}

#[test]
fn verified_retry_cannot_revive_an_already_missing_edition() -> Result<()> {
    let (_tmp, s, c) = setup()?;
    publish(&s, &c, "a", "book", &[1])?;
    let (root, tracks) = read(&c, "book")?;
    c.execute("UPDATE items SET active=2 WHERE id='book'", [])?;
    let media = Path::new(&root).join(&tracks[0].rel);
    fs::remove_file(&media)?;
    rebind(&s, &c)?;
    assert_eq!(count(&c, "managed_pending")?, 1);
    assert_eq!(count(&c, "managed_resume")?, 0);
    assert_eq!(count(&c, "managed_tracks")?, 1);
    fs::write(&media, audio(1))?;
    rebind(&s, &c)?;
    assert_eq!(count(&c, "managed_pending")?, 0);
    assert!(
        c.prepare("SELECT 1 FROM items WHERE id='book' AND active=2")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn incomplete_publish_rolls_back_and_retry_verifies_orphan() -> Result<()> {
    let (_tmp, s, c) = setup()?;
    let (dir, tracks) = draft(&s, &[1])?;
    let hash = format!("{:x}", Sha256::digest(audio(1)));
    {
        let tx = writer(&c)?;
        insert(&tx, "a", "book", dir.path(), &tracks)?;
        install_files(&s, &tx, "book", dir.path(), &tracks)?;
        // A receipt/write failure rolls back all catalog and quota changes.
    }
    assert_eq!(count(&c, "items")?, 0);
    assert_eq!(count(&c, "managed_objects")?, 0);
    let object = object_path(&s, &hash)?;
    assert!(object.exists());
    collect::sweep(&s, &c, now() + 86_401_000)?;
    assert!(object.exists());
    let tx = writer(&c)?;
    insert(&tx, "a", "book", dir.path(), &tracks)?;
    install_files(&s, &tx, "book", dir.path(), &tracks)?;
    tx.commit()?;
    let _ = dir.keep();
    assert_eq!(count(&c, "managed_objects")?, 1);
    let (orphan, tracks) = draft(&s, &[2])?;
    {
        let tx = writer(&c)?;
        insert(&tx, "a", "orphan", orphan.path(), &tracks)?;
        install_files(&s, &tx, "orphan", orphan.path(), &tracks)?;
    }
    let orphan = orphan.keep();
    cleanup(&s, &c)?;
    assert!(!orphan.exists());
    assert_eq!(fs::read_dir(object_dir(&s))?.count(), 2);
    collect::sweep(&s, &c, now() + 86_401_000)?;
    assert_eq!(fs::read_dir(object_dir(&s))?.count(), 1);
    Ok(())
}

#[test]
fn concurrent_publications_share_one_object_and_serialize_duplicate_destination() -> Result<()> {
    use std::{sync::Barrier, thread};
    let (_tmp, s, c) = setup()?;
    let barrier = Barrier::new(4);
    let results = thread::scope(|scope| {
        [
            ("a", "one"),
            ("a", "duplicate"),
            ("b", "two"),
            ("c", "three"),
        ]
        .map(|(user, item)| {
            let s = &s;
            let barrier = &barrier;
            scope.spawn(move || -> Result<()> {
                let c = s.connect()?;
                let (dir, tracks) = draft(s, &[4])?;
                let lock = File::open(dir.path())?;
                lock.try_lock()?;
                barrier.wait();
                let tx = writer(&c)?;
                insert(&tx, user, item, dir.path(), &tracks)?;
                install_files(s, &tx, item, dir.path(), &tracks)?;
                tx.commit()?;
                fs::remove_file(dir.keep().join(".pending"))?;
                Ok(())
            })
        })
        .map(|handle| handle.join().unwrap())
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 3);
    assert_ne!(results[0].is_ok(), results[1].is_ok());
    assert_eq!(count(&c, "managed_manifests")?, 3);
    assert_eq!(count(&c, "managed_objects")?, 1);
    assert_eq!(fs::read_dir(object_dir(&s))?.count(), 1);
    Ok(())
}

#[test]
fn v4_archive_rebuilds_managed_refs_without_mount_or_changing_places() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let s = Store::new(&temp.path().join("state"), true)?;
    let backup = NamedTempFile::new_in(&s.0)?;
    let c = Connection::open(backup.path())?;
    let old = include_str!("../../schema.sql")
        .split_once("PRAGMA user_version=4;")
        .unwrap()
        .0;
    c.execute_batch(old)?;
    c.execute_batch("PRAGMA user_version=4; COMMIT;
      INSERT INTO users(id,username,hash,download) VALUES('old','old','test',1);
      INSERT INTO libraries VALUES('shared','Household','/unmounted');
      INSERT INTO grants VALUES('old','shared');
      CREATE TABLE uploaded_books(item TEXT PRIMARY KEY REFERENCES items,root TEXT UNIQUE NOT NULL) STRICT;
      CREATE TABLE archived_uploads(item TEXT,track INTEGER,seq INTEGER,content BLOB NOT NULL,PRIMARY KEY(item,track,seq)) STRICT;")?;
    let (source, tracks) = draft(&s, &[5])?;
    c.execute(
        "INSERT INTO items VALUES('old-id','shared',?,1,1,'Title','Author','audio',?)",
        params![
            format!("copy:upload:{}", catalog::recording(&tracks)),
            serde_json::to_string(&tracks)?
        ],
    )?;
    c.execute("INSERT INTO places(user,item,seconds,revision,started,updated) VALUES('old','old-id',5,3,1,1)",[])?;
    c.execute(
        "INSERT INTO uploaded_books VALUES('old-id','/old/uploads/.book-pre-upgrade')",
        [],
    )?;
    c.execute(
        "INSERT INTO archived_uploads VALUES('old-id',0,0,?)",
        [audio(5)],
    )?;
    drop(c);
    drop(source);
    s.install(backup)?;
    let c = s.connect()?;
    c.execute_batch(include_str!("../../http/catalog.sql"))?;
    rebind(&s, &c)?;
    assert_eq!(count(&c, "managed_objects")?, 1);
    assert_eq!(count(&c, "managed_tracks")?, 1);
    assert_eq!(count(&c, "grants")?, 1);
    assert!(
        c.prepare(
            "SELECT 1 FROM places WHERE item='old-id' AND user='old' AND seconds=5 AND revision=3"
        )?
        .exists([])?
    );
    assert!(
        c.prepare("SELECT 1 FROM managed_editions WHERE item='old-id' AND contributor IS NULL")?
            .exists([])?
    );
    let (path, tracks) = read(&c, "old-id")?;
    let mut bytes = vec![];
    tracks[0].file(&path)?.read_to_end(&mut bytes)?;
    assert_eq!(bytes, audio(5));
    Ok(())
}

#[test]
fn encrypted_restore_preserves_ownership_limits_and_rebinds_moved_state() -> Result<()> {
    let (tmp, s, c) = setup()?;
    publish(&s, &c, "a", "first", &[7, 8])?;
    publish(&s, &c, "b", "second", &[7, 8])?;
    c.execute_batch("UPDATE library_policy SET quota=999999;
        INSERT INTO library_limits VALUES('b',1234567);
        UPDATE managed_editions SET contributor='a' WHERE item='first';
        CREATE TABLE native_identity(generation INTEGER NOT NULL);
        INSERT INTO native_identity VALUES(123);
        INSERT INTO places(user,item,seconds,revision,started,updated) VALUES('b','second',3,1,1,1);")?;
    let backup = tmp.path().join("archive.age");
    s.backup(&backup, "synthetic-backup".into())?;
    let target = Store::new(&tmp.path().join("restore"), true)?;
    target.restore(&backup, "synthetic-backup".into())?;
    let moved = tmp.path().join("moved");
    fs::rename(&target.0, &moved)?;
    let other = Store::new(&moved, false)?;
    let db = other.connect()?;
    rebind(&other, &db)?;
    assert_eq!(count(&db, "users")?, 3);
    assert_eq!(count(&db, "places")?, 1);
    assert_eq!(count(&db, "private_libraries")?, 3);
    assert_eq!(count(&db, "managed_objects")?, 2);
    assert!(
        db.prepare("SELECT 1 FROM managed_editions WHERE contributor='a' AND item='first'")?
            .exists([])?
    );
    assert!(
        db.prepare("SELECT 1 FROM library_usage WHERE user='b' AND used=? AND quota=1234567")?
            .exists([audio(7).len() as i64 * 2])?
    );
    assert!(
        db.prepare("SELECT 1 FROM native_identity WHERE generation<>123")?
            .exists([])?
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    for item in ["first", "second"] {
        let (path, tracks) = read(&db, item)?;
        assert!(Path::new(&path).starts_with(&other.0));
        assert_eq!(tracks[0].file(&path)?.metadata()?.nlink(), 3);
    }
    Ok(())
}

#[test]
fn missing_edition_keeps_identity_and_charge_until_explicit_replacement() -> Result<()> {
    let (_tmp, s, c) = setup()?;
    publish(&s, &c, "a", "original", &[1])?;
    let (path, tracks) = read(&c, "original")?;
    let charge = || {
        c.query_row("SELECT used FROM library_usage WHERE user='a'", [], |r| {
            r.get::<_, i64>(0)
        })
    };
    c.execute("UPDATE items SET active=2 WHERE id='original'", [])?;
    fs::remove_file(Path::new(&path).join(&tracks[0].rel))?;
    rebind(&s, &c)?;
    assert_eq!(charge()?, audio(1).len() as i64);
    assert!(
        !c.prepare("SELECT 1 FROM items WHERE active=1")?
            .exists([])?
    );
    let (dir, new) = draft(&s, &[1])?;
    let tx = writer(&c)?;
    retire(&tx, "original")?;
    tx.execute(
        "UPDATE items SET active=1,tracks=? WHERE id='original'",
        [serde_json::to_string(&new)?],
    )?;
    tx.execute(
        "INSERT INTO uploaded_books VALUES('original',?)",
        [dir.path().to_string_lossy()],
    )?;
    install_files(&s, &tx, "original", dir.path(), &new)?;
    tx.commit()?;
    let _ = dir.keep();
    collect::sweep(&s, &c, now() + 86_401_000)?;
    assert_eq!(charge()?, audio(1).len() as i64);
    assert_eq!(count(&c, "items")?, 1);
    let (root, restored) = read(&c, "original")?;
    assert_ne!(root, path);
    assert!(restored[0].file(&root).is_ok());
    assert_eq!(count(&c, "managed_recovery")?, 0);
    Ok(())
}

#[test]
fn recovery_pins_survive_a_lost_link_and_pending_marker() -> Result<()> {
    let (_tmp, s, c) = setup()?;
    publish(&s, &c, "a", "book", &[9])?;
    let (path, tracks) = read(&c, "book")?;
    let root = Path::new(&path);
    File::create_new(root.join(".pending"))?;
    delete(&c, "book")?;
    fs::remove_file(root.join(&tracks[0].rel))?;
    cleanup(&s, &c)?;
    assert!(root.exists());
    assert_eq!(count(&c, "managed_objects")?, 1);
    assert_eq!(count(&c, "managed_recovery")?, 1);
    collect::sweep(&s, &c, now() + 86_401_000)?;
    assert!(!root.exists());
    assert_eq!(count(&c, "managed_objects")?, 0);
    Ok(())
}
