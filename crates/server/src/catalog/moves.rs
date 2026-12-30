use super::*;
use std::fs;

fn recording_bytes(tag: u8) -> Vec<u8> {
    let mut frame = [0; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
    let mut bytes = frame.repeat(180);
    *bytes.last_mut().unwrap() = tag;
    bytes
}

fn moved(tmp: &Path, target: &str) -> Result<(Store, PathBuf, Connection)> {
    let store = Store::new(&tmp.join("state"), true)?;
    store.init()?;
    let source = tmp.join("books");
    fs::create_dir(&source)?;
    fs::write(source.join("Tree.mp3"), recording_bytes(1))?;
    let c = store.connect()?;
    c.execute(
        "INSERT INTO libraries VALUES('old','Old',?),('new','New',?)",
        params![source.to_str(), target],
    )?;
    assert_eq!(store.scan(false)?.found, 1);
    c.execute_batch(
        "INSERT INTO users(id,username,hash,download) VALUES('a','a','synthetic',1);
         INSERT INTO grants VALUES('a','new');
         INSERT INTO places(user,item,seconds,revision,started,updated) SELECT 'a',id,2,1,0,0 FROM items;
         INSERT INTO retired_roots SELECT id,root FROM libraries WHERE id='old';
         INSERT INTO pinned_media(item,root) SELECT id,root FROM items JOIN retired_roots USING(library);
         UPDATE items SET library='new';
         UPDATE libraries SET root='retired:old' WHERE id='old';",
    )?;
    Ok((store, source, c))
}

#[test]
fn upload_only_move_preserves_identity_and_only_revives_exact_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (store, source, mut c) = moved(dir.path(), "uploads:new")?;
    let original = c.query_row(SELECT, ["a"], Book::from_row)?;
    assert_eq!(original.root, source.to_str().unwrap());
    let path = source.join("Tree.mp3");
    fs::write(source.join("New.mp3"), recording_bytes(2))?;
    // A scan that captured the old registration must not publish discoveries.
    scan_root(&mut c, "old", &source, false, &mut Report::default())?;
    assert_eq!(store.scan(false)?.libraries, 0);
    assert!(
        !c.prepare("SELECT 1 FROM items WHERE id<>?")?
            .exists([&original.id])?
    );
    assert!(
        !c.prepare("SELECT 1 FROM shared_libraries WHERE id='old'")?
            .exists([])?
    );
    assert!(
        c.execute("INSERT INTO grants VALUES('a','old')", [])
            .is_err()
    );
    assert!(c.execute("UPDATE grants SET library='old'", []).is_err());
    assert!(c.execute("UPDATE items SET library='old'", []).is_err());
    assert!(store.library("Again", &source).is_err());
    fs::write(source.join("Swap.mp3"), recording_bytes(3))?;
    fs::rename(source.join("Swap.mp3"), &path)?;
    store.scan(true)?;
    assert!(
        c.prepare("SELECT 1 FROM items WHERE active=1")?
            .exists([])?
    );
    store.scan(false)?;
    assert!(
        c.prepare("SELECT 1 FROM items WHERE active=2")?
            .exists([])?
    );
    assert!(store.library("Again", &source).is_err());
    fs::write(&path, recording_bytes(1))?;
    store.scan(false)?;
    let back = c.query_row(SELECT, ["a"], Book::from_row)?;
    assert_eq!(back.id, original.id);
    back.tracks[0].file(&back.root)?;
    assert!(
        c.prepare("SELECT 1 FROM places WHERE item=? AND seconds=2")?
            .exists([&back.id])?
    );
    Ok(())
}

#[test]
fn destination_scan_never_substitutes_files_for_a_pin_or_upload_restore() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let target = dir.path().join("target");
    fs::create_dir(&target)?;
    let (store, source, c) = moved(dir.path(), target.to_str().unwrap())?;
    let book = c.query_row(SELECT, ["a"], Book::from_row)?;
    fs::write(target.join("Copy.mp3"), recording_bytes(1))?;
    fs::write(target.join("Tree.mp3"), recording_bytes(2))?;
    fs::create_dir(target.join(".pagehound-delete-test"))?;
    fs::write(
        target.join(".pagehound-delete-test/Hidden.mp3"),
        recording_bytes(3),
    )?;
    fs::remove_file(source.join("Tree.mp3"))?;
    store.scan(false)?;
    store.scan(false)?;
    assert_eq!(
        c.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))?,
        2
    );
    assert!(
        c.prepare("SELECT 1 FROM items WHERE id=? AND active=2")?
            .exists([&book.id])?
    );
    c.execute_batch(
        "INSERT INTO original_deletions SELECT 'pending',item,root,'{}','1:2','batch' FROM pinned_media;
         UPDATE items SET digest='copy:upload:'||digest,active=1 WHERE active=2;",
    )?;
    assert!(!c.prepare("SELECT 1 FROM pinned_media")?.exists([])?);
    assert!(store.library("Again", &source).is_err());
    c.execute("DELETE FROM original_deletions", [])?;
    fs::write(source.join("Tree.mp3"), recording_bytes(1))?;
    store.scan(false)?;
    assert!(
        c.prepare("SELECT 1 FROM items WHERE id=? AND digest LIKE 'copy:upload:%' AND active=1")?
            .exists([&book.id])?
    );
    store.library("Again", &source)?;
    Ok(())
}
