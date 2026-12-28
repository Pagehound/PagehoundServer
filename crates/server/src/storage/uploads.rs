//! Uploaded editions live alongside state, separate from the read-only mounts.
//! Archive one small block at a time even for multi-gigabyte books.
use super::*;
use crate::catalog::{self, Track};
use tempfile::TempDir;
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
    Ok(tempfile::Builder::new().prefix(".book-").tempdir_in(root)?)
}
// The leaf directory is the stable identifier. The absolute path is only
// the catalog's cached location, which may change when a volume is moved.
pub(crate) fn rebind(s: &Store, c: &Connection) -> Result<()> {
    let base = s.0.join("uploads");
    let tx = c.unchecked_transaction()?;
    {
        let mut st =
            tx.prepare("SELECT item,root,tracks FROM uploaded_books JOIN items ON item=id")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let saved = PathBuf::from(r.get::<_, String>(1)?);
            let name = saved.file_name().context("Missing upload folder")?;
            ensure!(
                name.to_string_lossy().starts_with(".book-"),
                "Invalid upload folder"
            );
            let path = base.join(name);
            if path == saved {
                continue;
            }
            let mut tracks: Vec<Track> = serde_json::from_str(&r.get::<_, String>(2)?)?;
            checked(&tracks)?;
            for t in &mut tracks {
                let current = catalog::inspect(
                    &path,
                    t.rel.clone(),
                    &extension(&t.rel)?,
                    &Default::default(),
                )?;
                ensure!(current.digest == t.digest, "Moved upload does not match");
                *t = current;
            }
            let item: String = r.get(0)?;
            tx.execute(
                "UPDATE items SET tracks=? WHERE id=?",
                params![serde_json::to_string(&tracks)?, item],
            )?;
            tx.execute(
                "UPDATE uploaded_books SET root=? WHERE item=?",
                params![path.to_string_lossy(), item],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}
pub(crate) fn cleanup(s: &Store, c: &Connection) -> Result<()> {
    let base = s.0.join("uploads");
    if !base.exists() {
        return Ok(());
    }
    // Never infer abandonment from an unrecognized path. Only this server's
    // unfinished drafts carry a marker. A crash can leave it after commit.
    for e in fs::read_dir(base)? {
        let e = e?;
        if e.file_type()?.is_dir()
            && e.file_name().to_string_lossy().starts_with(".book-")
            && e.path().join(".pending").is_file()
        {
            discard_draft(c, &e.path())?;
        }
    }
    Ok(())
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
    if !published {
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
    for t in tracks {
        let ext = extension(&t.rel)?;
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
pub(super) fn pack(store: &Store, c: &Connection) -> Result<()> {
    if !c.table_exists(None, "uploaded_books")? {
        return Ok(());
    }
    rebind(store, c)?;
    let tx = c.unchecked_transaction()?;
    tx.execute_batch("CREATE TABLE archived_uploads(item TEXT,track INTEGER,seq INTEGER,content BLOB NOT NULL,PRIMARY KEY(item,track,seq)) STRICT;")?;
    {
        let mut st =
            tx.prepare("SELECT item,root,tracks FROM uploaded_books JOIN items ON items.id=item")?;
        let mut rows = st.query([])?;
        let mut buf = vec![0u8; BLOCK];
        let mut insert = tx.prepare("INSERT INTO archived_uploads VALUES(?,?,?,?)")?;
        while let Some(r) = rows.next()? {
            let item: String = r.get(0)?;
            let root: String = r.get(1)?;
            ensure!(
                Path::new(&root).parent() == Some(store.0.join("uploads").as_path()),
                "Invalid upload directory"
            );
            let tracks: Vec<Track> = serde_json::from_str(&r.get::<_, String>(2)?)?;
            ensure!(
                checked(&tracks)? <= space(&store.0)?,
                "Insufficient backup space"
            );
            for (i, t) in tracks.iter().enumerate() {
                let mut f = t.file(&root)?;
                for seq in 0..t.bytes.div_ceil(BLOCK as u64) {
                    let n = (t.bytes - seq * BLOCK as u64).min(BLOCK as u64) as usize;
                    f.read_exact(&mut buf[..n])?;
                    insert.execute(params![item, i as i64, seq as i64, &buf[..n]])?;
                }
            }
        }
    }
    tx.commit()?;
    Ok(())
}
pub(super) fn restore(store: &Store, c: &Connection) -> Result<Vec<TempDir>> {
    let mut pending = vec![];
    if !c.table_exists(None, "archived_uploads")? {
        ensure!(
            !c.table_exists(None, "uploaded_books")?
                || !c.prepare("SELECT 1 FROM uploaded_books")?.exists([])?,
            "Missing uploaded files"
        );
        return Ok(pending);
    }
    let mut consumed = 0i64;
    {
        let mut st = c.prepare(
            "SELECT item,tracks,digest FROM uploaded_books JOIN items ON item=id ORDER BY item",
        )?;
        let mut rows = st.query([])?;
        let mut chunk=c.prepare("SELECT content FROM archived_uploads WHERE item=? AND track=? AND seq=? AND length(content)=?")?;
        while let Some(r) = rows.next()? {
            let item: String = r.get(0)?;
            let original: Vec<Track> = serde_json::from_str(&r.get::<_, String>(1)?)?;
            ensure!(
                checked(&original)? <= space(&store.0)?,
                "Insufficient restore space"
            );
            let dir = stage(store)?;
            let mut tracks = vec![];
            for (i, t) in original.iter().enumerate() {
                let mut f = File::create_new(dir.path().join(&t.rel))?;
                for seq in 0..t.bytes.div_ceil(BLOCK as u64) {
                    let n = (t.bytes - seq * BLOCK as u64).min(BLOCK as u64);
                    let bytes: Vec<u8> = chunk
                        .query_row(params![item, i as i64, seq as i64, n as i64], |r| r.get(0))?;
                    f.write_all(&bytes)?;
                    consumed += 1;
                }
                f.sync_all()?;
                drop(f);
                let fresh = catalog::inspect(
                    dir.path(),
                    t.rel.clone(),
                    &extension(&t.rel)?,
                    &Default::default(),
                )?;
                ensure!(fresh.digest == t.digest, "Changed upload");
                tracks.push(fresh)
            }
            ensure!(
                catalog::ordered(&mut tracks)
                    && tracks.iter().zip(&original).all(|(a, b)| a.rel == b.rel)
                    && format!("copy:upload:{}", catalog::recording(&tracks))
                        == r.get::<_, String>(2)?,
                "Invalid recording"
            );
            File::open(dir.path())?.sync_all()?;
            c.execute(
                "UPDATE items SET tracks=? WHERE id=?",
                params![serde_json::to_string(&tracks)?, item],
            )?;
            c.execute(
                "UPDATE uploaded_books SET root=? WHERE item=?",
                params![dir.path().to_string_lossy(), item],
            )?;
            pending.push(dir);
        }
    }
    ensure!(
        consumed
            == c.query_row("SELECT count(*) FROM archived_uploads", [], |r| r
                .get::<_, i64>(0))?,
        "Unexpected upload data"
    );
    c.execute_batch("DROP TABLE archived_uploads;")?;
    if !pending.is_empty() {
        File::open(store.0.join("uploads"))?.sync_all()?;
        c.execute_batch("VACUUM;")?
    }
    Ok(pending)
}
