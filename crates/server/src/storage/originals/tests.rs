use super::*;
use crate::catalog;
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
};
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    c: Connection,
    root: PathBuf,
    original: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("books");
        let original = root.join("Album/01.mp3");
        fs::create_dir_all(root.join("Album"))?;
        let mut frame = [0; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
        fs::write(&original, frame.repeat(180))?;
        let track = catalog::inspect(&root, "Album/01.mp3".into(), "mp3", &Default::default())?;
        let c = Connection::open(temp.path().join("catalog.sqlite"))?;
        c.execute_batch("PRAGMA foreign_keys=ON;")?;
        c.execute_batch(include_str!("../../schema.sql"))?;
        c.execute_batch(include_str!("../../http/catalog.sql"))?;
        c.execute(
            "INSERT INTO libraries VALUES('a','Books',?),('b','Other','uploads:other')",
            [root.to_str()],
        )?;
        c.execute(
            "INSERT INTO items VALUES('one','a','scanned',1,1,'Book','Author','audio',?)",
            [serde_json::to_string(&[track])?],
        )?;
        Ok(Self {
            _temp: temp,
            c,
            root,
            original,
        })
    }

    fn retire(&mut self, library: &str) -> Result<()> {
        let tx = self
            .c
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        enqueue(&tx, library)?;
        tx.execute(
            "INSERT INTO retired_roots SELECT id,root FROM mounted_libraries WHERE id=?",
            [library],
        )?;
        tx.execute("UPDATE items SET active=0 WHERE library=?", [library])?;
        tx.execute(
            "UPDATE libraries SET root='retired:'||id WHERE id=?",
            [library],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn pending(&self) -> Result<i64> {
        Ok(self
            .c
            .query_row("SELECT count(*) FROM original_deletions", [], |r| r.get(0))?)
    }

    fn stage(&self) -> Result<PathBuf> {
        let name: String = self.c.query_row(
            "SELECT '.pagehound-delete-'||id FROM original_deletions",
            [],
            |r| r.get(0),
        )?;
        let dir = self.root.join("Album").join(name);
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(dir.join("media.pending"))
    }
}

#[test]
fn no_filesystem_effect_before_commit_or_without_an_exact_retirement() -> Result<()> {
    let mut f = Fixture::new()?;
    assert_eq!(can_delete(&f.c, "a")?, Some(true));
    assert_eq!(can_delete(&f.c, "b")?, None);
    assert_eq!(file_count(&f.c, "a")?, 1);
    assert!(enqueue(&f.c, "a").is_err());
    let tx =
        f.c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    enqueue(&tx, "a")?;
    assert!(f.original.exists());
    tx.rollback()?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 0);
    assert!(f.original.exists());
    let tx =
        f.c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    enqueue(&tx, "a")?;
    tx.commit()?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    assert!(f.original.exists());
    Ok(())
}

#[test]
fn only_scanned_tracks_under_registered_pinned_roots() -> Result<()> {
    let mut f = Fixture::new()?;
    let sibling = f.root.join("Album/02.mp3");
    fs::write(&sibling, b"unscanned")?;
    f.c.execute_batch(
        "UPDATE items SET library='b';
         INSERT INTO pinned_media(item,root) SELECT 'one',root FROM libraries WHERE id='a';",
    )?;
    assert_eq!(can_delete(&f.c, "b")?, Some(false));
    f.c.execute_batch(
        "INSERT INTO retired_roots SELECT id,root FROM libraries WHERE id='a';
         UPDATE libraries SET root='retired:a' WHERE id='a';
         INSERT INTO items SELECT 'upload',library,'copy:upload:x',1,1,title,author,kind,tracks FROM items WHERE id='one';
         INSERT INTO uploaded_books VALUES('upload','uploads:test');
         INSERT INTO items SELECT 'copy',library,'copy:x',1,1,title,author,kind,tracks FROM items WHERE id='one';
         INSERT INTO reading_copies VALUES('copy','managed:test','b','source');"
    )?;
    assert_eq!(file_count(&f.c, "b")?, 1);
    // A managed file alias still protects the same device and inode.
    assert_eq!(can_delete(&f.c, "b")?, Some(false));
    f.c.execute("UPDATE items SET tracks='[]' WHERE id<>'one'", [])?;
    assert_eq!(can_delete(&f.c, "b")?, Some(true));
    f.retire("b")?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 0);
    assert!(!f.original.exists());
    assert_eq!(fs::read(sibling)?, b"unscanned");
    Ok(())
}

#[test]
fn suspended_locked_changed_or_read_only_media_disable_the_option() -> Result<()> {
    let f = Fixture::new()?;
    f.c.execute("UPDATE items SET active=2", [])?;
    assert_eq!(can_delete(&f.c, "a")?, Some(false));
    f.c.execute("UPDATE items SET active=1", [])?;
    let reader = File::open(&f.original)?;
    reader.lock_shared()?;
    assert_eq!(can_delete(&f.c, "a")?, Some(false));
    drop(reader);
    fs::set_permissions(&f.root, fs::Permissions::from_mode(0o555))?;
    assert_eq!(can_delete(&f.c, "a")?, Some(false));
    fs::set_permissions(&f.root, fs::Permissions::from_mode(0o755))?;
    assert_eq!(can_delete(&f.c, "a")?, Some(true));
    fs::set_permissions(&f.original, fs::Permissions::from_mode(0o444))?;
    assert_eq!(can_delete(&f.c, "a")?, Some(false));
    fs::set_permissions(&f.original, fs::Permissions::from_mode(0o644))?;
    fs::write(&f.original, b"different")?;
    assert_eq!(can_delete(&f.c, "a")?, Some(false));
    Ok(())
}

#[test]
fn traversal_symlink_and_live_aliases_are_never_deleted() -> Result<()> {
    let mut f = Fixture::new()?;
    f.c.execute(
        "UPDATE items SET tracks=json_set(tracks,'$[0].rel','../books/Album/01.mp3')",
        [],
    )?;
    assert_eq!(can_delete(&f.c, "a")?, Some(false));
    f.c.execute(
        "UPDATE items SET tracks=json_set(tracks,'$[0].rel','Album/01.mp3')",
        [],
    )?;
    let alias = "INSERT INTO items SELECT 'alias','b','other',1,1,title,author,kind,tracks FROM items WHERE id='one'";
    f.c.execute(alias, [])?;
    assert_eq!(can_delete(&f.c, "a")?, Some(false));
    f.c.execute("DELETE FROM items WHERE id='alias'", [])?;
    f.retire("a")?;
    f.c.execute(alias, [])?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    assert!(f.original.exists());
    f.c.execute("DELETE FROM items WHERE id='alias'", [])?;
    let source = f.root.join("real");
    fs::rename(f.root.join("Album"), &source)?;
    symlink(&source, f.root.join("Album"))?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    assert!(source.join("01.mp3").exists());
    Ok(())
}

#[test]
fn a_locked_file_waits_and_a_replacement_survives() -> Result<()> {
    let mut f = Fixture::new()?;
    f.retire("a")?;
    let reader = File::open(&f.original)?;
    reader.lock_shared()?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    assert!(f.original.exists());
    drop(reader);
    fs::rename(&f.original, f.root.join("old.mp3"))?;
    fs::write(&f.original, b"replacement")?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    assert_eq!(fs::read(&f.original)?, b"replacement");
    assert!(f.root.join("old.mp3").exists());
    Ok(())
}

#[test]
fn restart_after_intent_staging_verification_or_unlink_is_idempotent() -> Result<()> {
    for step in 0..=5 {
        let mut f = Fixture::new()?;
        f.retire("a")?;
        if step >= 1 {
            let stage = f.stage()?;
            if step >= 2 {
                fs::rename(&f.original, &stage)?;
            }
            if step >= 3 {
                let json: String =
                    f.c.query_row("SELECT track FROM original_deletions", [], |r| r.get(0))?;
                serde_json::from_str::<Original>(&json)?.verify(&mut File::open(&stage)?)?;
            }
            if step >= 4 {
                fs::remove_file(&stage)?;
            }
            if step >= 5 {
                fs::remove_dir(stage.parent().unwrap())?;
            }
        }
        let path = f.c.path().unwrap().to_owned();
        drop(f.c);
        let mut c = Connection::open(path)?;
        drain(&mut c)?;
        drain(&mut c)?;
        assert!(!f.original.exists(), "step {step}");
        assert!(fs::read_dir(f.root.join("Album"))?.next().is_none());
        assert!(!c.prepare("SELECT 1 FROM original_deletions")?.exists([])?);
    }
    Ok(())
}

#[test]
fn retry_verifies_staged_bytes_and_preserves_any_replacement() -> Result<()> {
    for tamper in [false, true] {
        let mut f = Fixture::new()?;
        f.retire("a")?;
        let stage = f.stage()?;
        fs::rename(&f.original, &stage)?;
        fs::write(&f.original, b"replacement")?;
        if tamper {
            let m = stage.metadata()?;
            fs::write(&stage, vec![1; m.len() as usize])?;
            File::options()
                .write(true)
                .open(&stage)?
                .set_modified(m.modified()?)?;
        }
        drain(&mut f.c)?;
        assert_eq!(f.pending()?, i64::from(tamper));
        assert_eq!(stage.exists(), tamper);
        assert_eq!(fs::read(&f.original)?, b"replacement");
    }
    Ok(())
}

#[test]
fn never_clobber_an_unknown_staging_entry() -> Result<()> {
    let mut f = Fixture::new()?;
    f.retire("a")?;
    let stage = f.stage()?;
    fs::write(&stage, b"unrelated")?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    assert_eq!(fs::read(&stage)?, b"unrelated");
    assert!(f.original.exists());
    Ok(())
}

#[test]
fn a_multitrack_book_requires_every_file_and_never_deletes_hard_links() -> Result<()> {
    let mut f = Fixture::new()?;
    let second = f.root.join("Album/02.mp3");
    fs::hard_link(&f.original, &second)?;
    let inspect = |name: &str| catalog::inspect(&f.root, name.into(), "mp3", &Default::default());
    let first = inspect("Album/01.mp3")?;
    f.c.execute(
        "UPDATE items SET tracks=?",
        [serde_json::to_string(&[first])?],
    )?;
    assert_eq!(can_delete(&f.c, "a")?, Some(false));
    fs::remove_file(&second)?;
    fs::copy(&f.original, &second)?;
    let tracks = [inspect("Album/01.mp3")?, inspect("Album/02.mp3")?];
    f.c.execute(
        "UPDATE items SET tracks=?",
        [serde_json::to_string(&tracks)?],
    )?;
    assert_eq!(file_count(&f.c, "a")?, 2);
    let lock = File::open(&second)?;
    lock.lock_shared()?;
    assert!(f.retire("a").is_err());
    assert_eq!(f.pending()?, 0);
    assert!(f.original.exists());
    drop(lock);
    f.retire("a")?;
    assert_eq!(f.pending()?, 2);
    let first: String = f.c.query_row(
        "SELECT track->>'rel' FROM original_deletions ORDER BY id LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let lock = File::open(f.root.join(&first))?;
    lock.lock_shared()?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    assert!(f.root.join(first).exists());
    assert_ne!(f.original.exists(), second.exists());
    drop(lock);
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 0);
    assert!(!f.original.exists());
    assert!(!second.exists());
    Ok(())
}

#[test]
fn a_staged_symlink_is_never_followed_or_removed() -> Result<()> {
    let mut f = Fixture::new()?;
    f.retire("a")?;
    let stage = f.stage()?;
    symlink(&f.original, &stage)?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    assert!(stage.is_symlink());
    assert!(f.original.exists());
    Ok(())
}

#[test]
fn a_new_reference_committed_while_waiting_for_the_writer_lock_stops_cleanup() -> Result<()> {
    // Force the other connection to commit after inspection, at the point
    // where the cleanup connection requests SQLite's writer lock.
    thread_local! {
        static WRITER: std::cell::Cell<Option<Connection>> = const { std::cell::Cell::new(None) };
    }
    let mut f = Fixture::new()?;
    f.retire("a")?;
    let other = Connection::open(f.c.path().unwrap())?;
    other.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT INTO items SELECT 'alias','b','other',1,1,title,author,kind,tracks FROM items WHERE id='one';"
    )?;
    WRITER.set(Some(other));
    f.c.busy_handler(Some(|_| {
        let Some(c) = WRITER.take() else {
            return false;
        };
        c.execute_batch("COMMIT").is_ok()
    }))?;
    drain(&mut f.c)?;
    assert!(WRITER.take().is_none());
    assert_eq!(f.pending()?, 1);
    assert!(f.original.exists());
    Ok(())
}

#[test]
fn a_file_changed_after_recovery_verification_is_left_in_place() -> Result<()> {
    let mut f = Fixture::new()?;
    f.retire("a")?;
    let stage = f.stage()?;
    fs::rename(&f.original, &stage)?;
    let id: String =
        f.c.query_row("SELECT id FROM original_deletions", [], |r| r.get(0))?;
    let (root, json, parent) = pending(&f.c, &id)?.unwrap();
    let track: Original = serde_json::from_str(&json)?;
    let ready = track.prepare(&root, &id, &parent)?;
    fs::write(&stage, b"later edit")?;
    assert!(ready.remove().is_err());
    assert_eq!(fs::read(stage)?, b"later edit");
    Ok(())
}

#[test]
fn first_pass_checks_the_digest_before_unlink() -> Result<()> {
    let mut f = Fixture::new()?;
    let original = fs::read(&f.original)?;
    f.c.execute(
        "UPDATE items SET tracks=json_set(tracks,'$[0].digest','incorrect')",
        [],
    )?;
    f.retire("a")?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    let id: String =
        f.c.query_row("SELECT id FROM original_deletions", [], |r| r.get(0))?;
    assert_eq!(
        fs::read(
            f.root
                .join(format!("Album/.pagehound-delete-{id}/media.pending"))
        )?,
        original
    );
    Ok(())
}

#[test]
fn replacement_mount_does_not_clear_pending_deletion() -> Result<()> {
    let mut f = Fixture::new()?;
    f.retire("a")?;
    let mount = f.root.with_extension("offline");
    fs::rename(&f.root, &mount)?;
    fs::create_dir_all(f.root.join("Album"))?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 1);
    fs::remove_dir(f.root.join("Album"))?;
    fs::remove_dir(&f.root)?;
    fs::rename(&mount, &f.root)?;
    drain(&mut f.c)?;
    assert_eq!(f.pending()?, 0);
    assert!(!f.original.exists());
    Ok(())
}

#[test]
fn cancellation_with_a_replaced_parent_returns_both_paths() -> Result<()> {
    let mut f = Fixture::new()?;
    f.retire("a")?;
    let stage = f.stage()?;
    fs::rename(&f.original, &stage)?;
    fs::rename(f.root.join("Album"), f.root.join("offline"))?;
    fs::create_dir(f.root.join("Album"))?;
    let batch: String =
        f.c.query_row("SELECT batch FROM original_deletions", [], |r| r.get(0))?;
    let kept = keep(&f.c, &batch)?;
    let (path, hidden) = kept[0].recovery().unwrap();
    assert_eq!(PathBuf::from(path), f.original);
    assert_eq!(PathBuf::from(hidden), stage);
    assert_eq!(f.pending()?, 0);
    Ok(())
}
