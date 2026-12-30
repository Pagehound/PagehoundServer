//! Retirement only changes SQLite. A recovery window, final reference check
//! under the writer lock and filesystem locks separate unlink from retirement.
use super::*;

const GRACE: i64 = 24 * 60 * 60 * 1000;

pub(super) fn queue(
    c: &Connection,
    item: &str,
    path: &Path,
    tracks: &[Track],
    legacy: bool,
) -> Result<()> {
    let names = tracks.iter().map(|t| &t.rel).collect::<Vec<_>>();
    c.execute(
        "INSERT INTO managed_trash VALUES(?,?,?,?,?)",
        params![
            leaf(path)?,
            item,
            serde_json::to_string(&names)?,
            now() + GRACE,
            legacy
        ],
    )?;
    c.execute(
        "INSERT INTO managed_recovery SELECT DISTINCT sha256,? FROM managed_tracks WHERE item=?",
        params![leaf(path)?, item],
    )?;
    Ok(())
}

pub(crate) fn retire(c: &Connection, item: &str) -> Result<()> {
    ensure!(!c.is_autocommit(), "Retire in the catalog transaction");
    let (path, serialized): (String, String) = c.query_row(
        "SELECT root,tracks FROM uploaded_books JOIN items ON item=id WHERE item=? AND active IN (0,2)",
        [item],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let tracks: Vec<Track> = serde_json::from_str(&serialized)?;
    checked(&tracks)?;
    queue(c, item, Path::new(&path), &tracks, false)?;
    c.execute("DELETE FROM managed_tracks WHERE item=?", [item])?;
    c.execute("DELETE FROM managed_manifests WHERE item=?", [item])?;
    c.execute("DELETE FROM managed_pending WHERE item=?", [item])?;
    c.execute("DELETE FROM uploaded_books WHERE item=?", [item])?;
    Ok(())
}

pub(crate) fn maintain(store: &Store, c: &Connection) -> Result<()> {
    if !c.table_exists(None, "managed_sweep")? {
        return Ok(());
    }
    let at = now();
    if !c
        .prepare("SELECT 1 FROM managed_sweep WHERE last_ms>?")?
        .exists([at - 60 * 60 * 1000])?
    {
        sweep(store, c, at)?;
    }
    Ok(())
}

// Check open readers, including holes in the playback table (downloads,
// single-file reads, worker subprocesses). Lock one fd per distinct inode.
fn remove_folder(path: &Path, names: &[String]) -> Result<bool> {
    if !path.try_exists()? {
        return Ok(true);
    }
    ensure!(
        path.symlink_metadata()?.is_dir() && path.canonicalize()? == path,
        "Invalid recovery directory"
    );
    let dir = File::open(path)?;
    if dir.try_lock().is_err() {
        return Ok(false);
    }
    let mut locks = vec![];
    let mut locked = HashSet::new();
    for name in names {
        extension(name)?;
        if !path.join(name).try_exists()? {
            continue;
        }
        let f = catalog::open(path, name)?;
        let m = f.metadata()?;
        if locked.insert((m.dev(), m.ino())) {
            if f.try_lock().is_err() {
                return Ok(false);
            }
            locks.push(f);
        }
    }
    for name in names {
        let file = path.join(name);
        if file.try_exists()? {
            fs::remove_file(file)?
        }
    }
    let marker = path.join(".pending");
    if marker.try_exists()? {
        fs::remove_file(marker)?
    }
    // Never recursively remove an unknown file alongside these links.
    if fs::read_dir(path)?.next().is_none() {
        fs::remove_dir(path)?;
    }
    Ok(true)
}

fn drain(store: &Store, c: &Connection, at: i64) -> Result<()> {
    let activated = c.table_exists(None, "library_policy")?
        && c.prepare("SELECT 1 FROM library_policy WHERE enabled IN (1,2)")?
            .exists([])?;
    let mut st = c.prepare(
        "SELECT leaf,item,files FROM managed_trash
         WHERE after_ms<=? AND (legacy=0 OR ?) AND NOT EXISTS (
            SELECT 1 FROM uploaded_books WHERE substr(root,-length(leaf)-1)='/'||leaf)
         AND NOT EXISTS(SELECT 1 FROM playback p WHERE p.item=managed_trash.item AND p.expires>?)
         ORDER BY after_ms LIMIT 128",
    )?;
    let rows = st
        .query_map(params![at, activated, at], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (name, item, files) in rows {
        ensure!(leaf(Path::new(&name))? == name, "Invalid recovery path");
        if c.table_exists(None, "work")?
            && c.prepare_cached(
                "SELECT 1 FROM work WHERE (item=?1 OR ebook=?1)
             AND state IN ('requested','queued','running','paused','stopping')",
            )?
            .exists([item])?
        {
            continue;
        }
        if remove_folder(
            &store.0.join("uploads").join(&name),
            &serde_json::from_str::<Vec<String>>(&files)?,
        )? {
            c.execute("DELETE FROM managed_trash WHERE leaf=?", [name])?;
        }
    }
    Ok(())
}

pub(super) fn sweep(store: &Store, c: &Connection, at: i64) -> Result<()> {
    if !c.table_exists(None, "managed_sweep")? {
        return Ok(());
    }
    let lock = File::open(&store.0)?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let tx = writer(c)?;
    drain(store, &tx, at)?;
    let dir = object_dir(store);
    if dir.try_exists()? {
        ensure!(
            dir.symlink_metadata()?.is_dir() && dir.canonicalize()? == dir,
            "Invalid managed directory"
        );
        let mut live = tx.prepare(
            "SELECT 1 FROM managed_tracks WHERE sha256=?1
             UNION ALL SELECT 1 FROM managed_recovery WHERE sha256=?1",
        )?;
        for e in fs::read_dir(&dir)? {
            let e = e?;
            let Ok(name) = e.file_name().into_string() else {
                continue;
            };
            if !e.file_type()?.is_file()
                || (!name.starts_with(".copy-") && object_path(store, &name).is_err())
                || live.exists([&name])?
            {
                continue;
            }
            let file = catalog::open(&dir, &name)?;
            let m = file.metadata()?;
            // Even an unpublished orphan must survive a grace period. Every
            // recovery folder or unfinished draft still has a separate link.
            let known = tx
                .prepare_cached("SELECT 1 FROM managed_objects WHERE sha256=?")?
                .exists([&name])?;
            if m.nlink() != 1
                || (!known && m.ctime() * 1000 + GRACE > at)
                || file.try_lock().is_err()
            {
                continue;
            }
            fs::remove_file(e.path())?;
            tx.execute("DELETE FROM managed_objects WHERE sha256=?", [name])?;
        }
        File::open(dir)?.sync_all()?;
    }
    tx.execute("INSERT OR REPLACE INTO managed_sweep VALUES(1,?)", [at])?;
    tx.commit()?;
    Ok(())
}
