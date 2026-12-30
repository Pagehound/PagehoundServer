//! Uploaded editions live alongside state, separate from the read-only mounts.
//! Archive one small block at a time even for multi-gigabyte books.
use super::*;
use crate::catalog::{self, Track};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, os::unix::fs::MetadataExt};
use tempfile::TempDir;

mod archive;
mod collect;
mod objects;
#[cfg(test)]
mod tests;
pub(super) use archive::{pack, restore};
pub(crate) use collect::{maintain, retire};
pub(crate) use objects::{install_files, rebind};

// Pin the volume before the SQLite snapshot starts. Only garbage collection
// needs an exclusive lock. Uploads and downloads can continue during backup.
pub(super) fn pin(store: &Store) -> Result<File> {
    let dir = File::open(&store.0)?;
    dir.lock_shared()?;
    Ok(dir)
}
fn schema(c: &Connection) -> Result<()> {
    c.execute_batch(include_str!("uploads/schema.sql"))?;
    Ok(())
}

fn writer(c: &Connection) -> Result<Transaction<'_>> {
    Ok(Transaction::new_unchecked(
        c,
        TransactionBehavior::Immediate,
    )?)
}

pub(crate) const LIMIT: u64 = 8 << 30;
pub(crate) const EPUB: u64 = 128 << 20;
pub(crate) const FILES: usize = 512;
const BLOCK: usize = 4 << 20;

pub(crate) fn extension(name: &str) -> Result<String> {
    ensure!(
        name.len() <= 240
            && !name.starts_with('.')
            && name == name.trim()
            && !name.contains(['/', '\\', ':'])
            && !name.chars().any(char::is_control),
        "Invalid filename"
    );
    let (stem, ext) = name.rsplit_once('.').context("Expected a file extension")?;
    let ext = ext.to_ascii_lowercase();
    ensure!(
        !stem.trim().is_empty() && matches!(ext.as_str(), "mp3" | "m4b" | "m4a" | "epub"),
        "Unsupported book"
    );
    Ok(ext)
}
pub(crate) fn space(dir: &Path) -> Result<u64> {
    let v = rustix::fs::statvfs(dir)?;
    Ok(v.f_bavail
        .saturating_mul(v.f_frsize)
        .saturating_sub(1 << 30))
}
pub(crate) fn stage(s: &Store) -> Result<TempDir> {
    let root = s.0.join("uploads");
    fs::create_dir_all(&root)?;
    ensure!(root.canonicalize()? == root, "Invalid upload directory");
    Ok(tempfile::Builder::new().prefix(".book-").tempdir_in(root)?)
}
pub(crate) fn cleanup(s: &Store, c: &Connection) -> Result<()> {
    let base = s.0.join("uploads");
    if !base.exists() {
        return Ok(());
    }
    ensure!(base.canonicalize()? == base, "Invalid upload directory");
    // Never infer abandonment from an unrecognized path. Only this server's
    // unfinished drafts carry a marker. A crash can leave it after commit.
    for e in fs::read_dir(&base)? {
        let e = e?;
        if e.file_type()?.is_dir()
            && e.file_name().to_string_lossy().starts_with(".book-")
            && e.path().join(".pending").is_file()
        {
            discard_draft(c, &e.path())?;
        }
    }
    collect::sweep(s, c, now())
}

fn discard_draft(c: &Connection, path: &Path) -> Result<()> {
    let lock = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    // The publisher may have committed between directory enumeration and
    // acquiring the lock, even if a crash left its marker behind.
    if lock.try_lock().is_err() || !path.join(".pending").is_file() {
        return Ok(());
    }
    ensure!(c.is_autocommit(), "Upload cleanup needs a current catalog");
    let leaf = path
        .file_name()
        .and_then(|v| v.to_str())
        .context("Invalid book folder")?;
    let published: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM uploaded_books WHERE substr(root,-length(?1))=?1)",
        [format!("/{leaf}")],
        |r| r.get(0),
    )?;
    // A crash after commit can leave the marker in place. A later
    // retirement must still respect its recovery window and backup pins.
    let recovering = c.table_exists(None, "managed_trash")?
        && c.prepare("SELECT 1 FROM managed_trash WHERE leaf=?")?
            .exists([leaf])?;
    if !published && !recovering {
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

#[test]
fn cleanup_checks_for_publication_after_discovery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(".book-draft");
    fs::create_dir(&path)?;
    let publisher = File::open(&path)?;
    publisher.try_lock()?;
    let marker = path.join(".pending");
    File::create(&marker)?;
    let c = Connection::open_in_memory()?;
    c.execute("CREATE TABLE uploaded_books(root TEXT)", [])?;
    discard_draft(&c, &path)?;
    assert!(marker.exists());
    // Already discovered as a draft, then published just before lock acquisition.
    c.execute(
        "INSERT INTO uploaded_books VALUES('/old/mount/uploads/.book-draft')",
        [],
    )?;
    drop(publisher);
    discard_draft(&c, &path)?;
    assert!(marker.exists());
    c.execute("DELETE FROM uploaded_books", [])?;
    fs::remove_file(&marker)?;
    discard_draft(&c, &path)?;
    assert!(path.exists());
    File::create(&marker)?;
    discard_draft(&c, &path)?;
    assert!(!path.exists());
    Ok(())
}

fn checked(tracks: &[Track]) -> Result<u64> {
    ensure!((1..=FILES).contains(&tracks.len()), "Invalid upload");
    let mut size = 0u64;
    let mut names = HashSet::new();
    for t in tracks {
        let ext = extension(&t.rel)?;
        ensure!(names.insert(t.rel.to_lowercase()), "Duplicate filename");
        ensure!(tracks.len() == 1 || ext == "mp3", "Mixed books");
        ensure!(
            t.bytes > 0 && (ext != "epub" || t.bytes <= EPUB),
            "Invalid upload size"
        );
        size = size
            .checked_add(t.bytes)
            .filter(|&n| n <= LIMIT)
            .context("Oversize upload")?;
    }
    Ok(size)
}

fn leaf(path: &Path) -> Result<&str> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("Missing upload folder")?;
    ensure!(
        name.starts_with(".book-") && !name.contains(['/', '\\']),
        "Invalid upload folder"
    );
    Ok(name)
}
fn object_dir(s: &Store) -> PathBuf {
    s.0.join("uploads/.objects")
}
fn object_path(s: &Store, hash: &str) -> Result<PathBuf> {
    ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        "Bad managed hash"
    );
    Ok(object_dir(s).join(hash))
}

// The manifest commits to length, order and multiplicity independently of
// catalog metadata or any reader's filename. V1 uses big endian u64 lengths
// followed by the lowercase ASCII SHA-256 of the exact track bytes.
#[derive(Debug, PartialEq, Eq)]
struct Object {
    hash: String,
    bytes: u64,
}
fn fingerprint(objects: &[Object]) -> String {
    let mut h = Sha256::new();
    h.update(b"pagehound-upload-v1\0");
    for o in objects {
        h.update(o.bytes.to_be_bytes());
        h.update(o.hash.as_bytes());
    }
    format!("{:x}", h.finalize())
}

fn verify(root: &Path, tracks: &[Track]) -> Result<Vec<Object>> {
    checked(tracks)?;
    tracks
        .iter()
        .map(|t| {
            Ok(Object {
                hash: t.verified_hash(root)?,
                bytes: t.bytes,
            })
        })
        .collect()
}
fn refs(c: &Connection, item: &str, tracks: &[Track]) -> Result<Option<Vec<Object>>> {
    let Some(manifest) = c
        .query_row(
            "SELECT sha256 FROM managed_manifests WHERE item=? AND version=1",
            [item],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let mut st = c.prepare(
        "SELECT seq,sha256,bytes FROM managed_tracks
         JOIN managed_objects USING(sha256,bytes) WHERE item=? ORDER BY seq",
    )?;
    let mut rows = st.query([item])?;
    let mut objects = vec![];
    while let Some(row) = rows.next()? {
        let i = objects.len();
        let bytes = u64::try_from(row.get::<_, i64>(2)?)?;
        ensure!(
            row.get::<_, i64>(0)? == i as i64 && tracks.get(i).is_some_and(|t| t.bytes == bytes),
            "Invalid track reference"
        );
        objects.push(Object {
            hash: row.get(1)?,
            bytes,
        });
    }
    ensure!(
        objects.len() == tracks.len() && fingerprint(&objects) == manifest,
        "Invalid recording manifest"
    );
    Ok(Some(objects))
}
fn save_refs(c: &Connection, item: &str, objects: &[Object]) -> Result<()> {
    c.execute(
        "INSERT INTO managed_manifests VALUES(?,1,?)",
        params![item, fingerprint(objects)],
    )?;
    let mut st = c.prepare("INSERT INTO managed_tracks VALUES(?,?,?,?)")?;
    for (i, o) in objects.iter().enumerate() {
        st.execute(params![item, i as i64, o.hash, o.bytes as i64])?;
    }
    Ok(())
}
fn recording(tracks: &[Track], digest: &str) -> Result<()> {
    checked(tracks)?;
    ensure!(
        digest == format!("copy:upload:{}", catalog::recording(tracks)),
        "Invalid upload identity"
    );
    Ok(())
}
