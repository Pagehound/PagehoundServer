pub(crate) mod originals;
pub(crate) mod uploads;
use age::secrecy::SecretString;
use anyhow::{Context, Result, ensure};
use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
use rand_core::OsRng;
use rusqlite::{Connection, OpenFlags, backup::Backup, params};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
pub fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Clone)]
pub struct Store(pub PathBuf);
const SCHEMA_VERSION: i32 = 6;
const CORE: &str = include_str!("schema.sql");

// Each block also runs on its own during initial creation. On upgrade the
// writer transaction covers the version recheck and all outstanding blocks.
fn migration(block: &str) -> &str {
    block
        .split_once("BEGIN IMMEDIATE;")
        .expect("migration transaction")
        .1
        .trim_end()
        .strip_suffix("COMMIT;")
        .expect("migration commit")
}

fn upgrade(c: &Connection) -> Result<()> {
    let version = |db: &Connection| db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0));
    if !matches!(version(c)?, 4 | 5) {
        return Ok(());
    }
    let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
    let current = version(&tx)?;
    if matches!(current, 4 | 5) {
        ensure!(
            !tx.prepare(
                "SELECT 1 FROM libraries WHERE root LIKE 'uploads:%' OR root LIKE 'retired:%'"
            )?
            .exists([])?,
            "reserved shared library namespace in use"
        );
        let (previous, v6) = CORE.split_once("-- Version 6.").expect("v6 migration");
        if current == 4 {
            ensure!(
                !tx.prepare(
                    "SELECT 1 FROM libraries WHERE name LIKE '@pagehound/%' OR root LIKE 'private:%'"
                )?
                .exists([])?,
                "reserved private library namespace in use"
            );
            let (_, v5) = previous.split_once("-- Version 5.").expect("v5 migration");
            tx.execute_batch(migration(v5))?;
        }
        tx.execute_batch(migration(v6))?;
        ensure!(
            !tx.prepare("PRAGMA foreign_key_check")?.exists([])?,
            "invalid migrated references"
        );
    }
    tx.commit()?;
    Ok(())
}

fn discard_cleanup(c: &Connection) -> Result<()> {
    c.execute_batch("DELETE FROM original_deletions; DELETE FROM edition_trash;")?;
    Ok(())
}

impl Store {
    pub fn new(path: &Path, create: bool) -> Result<Self> {
        if create && !path.exists() {
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(path)?
        }
        let path = path.canonicalize().context("state directory is missing")?;
        ensure!(
            path.is_dir() && path.metadata()?.permissions().mode() & 0o077 == 0,
            "use a private state directory with mode 700"
        );
        Ok(Self(path))
    }
    fn path(&self) -> PathBuf {
        self.0.join("library.sqlite")
    }
    pub fn connect(&self) -> Result<Connection> {
        let c = Connection::open_with_flags(
            self.path(),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        c.busy_timeout(Duration::from_secs(4))?;
        c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")?;
        upgrade(&c)?;
        ensure!(
            c.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))? == SCHEMA_VERSION,
            "unsupported database version"
        );
        Ok(c)
    }

    // Create in a private temporary file first. Failed imports never replace a live database.
    fn install(&self, stage: NamedTempFile) -> Result<()> {
        let c = Connection::open(stage.path())?;
        c.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        upgrade(&c)?;
        ensure!(
            c.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))? == SCHEMA_VERSION,
            "unsupported backup"
        );
        // Even an archive made by another installer cannot schedule deletes.
        discard_cleanup(&c)?;
        ensure!(
            c.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? == "ok",
            "database integrity check failed"
        );
        ensure!(
            !c.prepare("PRAGMA foreign_key_check")?.exists([])?,
            "database reference check failed"
        );
        // A valid cursor or offline edit from the discarded timeline must
        // never become current just because a restored counter catches up.
        if c.prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='native_identity'")?
            .exists([])?
        {
            c.execute(
                "UPDATE native_identity SET generation=1+(random() & 4611686018427387903)",
                [],
            )?;
        }
        let uploads = uploads::restore(self, &c)?;
        let editions = self.unpack_editions(&c)?;
        c.execute_batch(
            "DELETE FROM playback; DELETE FROM logins; PRAGMA wal_checkpoint(TRUNCATE);",
        )?;
        c.close().map_err(|(_, e)| e)?;
        stage.as_file().sync_all()?;
        for file in editions {
            file.keep()?;
        }
        stage.persist_noclobber(self.path())?;
        for dir in uploads {
            let _ = fs::remove_file(dir.keep().join(".pending"));
        }
        File::open(&self.0)?.sync_all()?;
        Ok(())
    }

    pub fn init(&self) -> Result<()> {
        let stage = NamedTempFile::new_in(&self.0)?;
        Connection::open(stage.path())?.execute_batch(CORE)?;
        self.install(stage)
    }

    pub fn library(&self, name: &str, path: &Path) -> Result<()> {
        let root = path.canonicalize()?;
        ensure!(
            root.is_dir()
                && !name.trim().is_empty()
                && !name.to_ascii_lowercase().starts_with("@pagehound/"),
            "invalid media folder or library name"
        );
        ensure!(
            !root.starts_with(&self.0) && !self.0.starts_with(&root),
            "keep state outside media folders"
        );
        let mut c = self.connect()?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut q = tx.prepare(
                "SELECT root,'library folders must not overlap' FROM mounted_libraries
                 UNION SELECT root,'folder reserved by moved books' FROM pinned_media JOIN items ON id=item WHERE active<>0
                 UNION SELECT root,'folder reserved for pending file deletion' FROM original_deletions",
            )?;
            for existing in
                q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            {
                let (path, reason) = existing?;
                let other = PathBuf::from(path);
                ensure!(
                    !root.starts_with(&other) && !other.starts_with(&root),
                    "{reason}"
                );
            }
        }
        tx.execute(
            "INSERT INTO libraries VALUES(?,?,?)",
            params![id(), name, root.to_str().context("expected UTF-8 root")?],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn user(
        &self,
        name: &str,
        password: &str,
        libraries: &[String],
        download: bool,
    ) -> Result<()> {
        ensure!(
            !name.trim().is_empty() && name.len() <= 120,
            "specify a username"
        );
        ensure!(
            (12..=1024).contains(&password.len()),
            "expected 12 to 1024 password bytes"
        );
        let hash = hash_password(password)?;
        let mut c = self.connect()?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = id();
        tx.execute(
            "INSERT INTO users(id,username,hash,download) VALUES(?,?,?,?)",
            params![user, name, hash, download],
        )?;
        for library in libraries {
            ensure!(
                tx.execute(
                    "INSERT INTO grants SELECT ?,id FROM libraries WHERE name=? AND id IN (SELECT id FROM shared_libraries)",
                    params![user, library]
                )? == 1,
                "unknown library"
            );
        }
        tx.commit()?;
        Ok(())
    }
    pub fn promote(&self, name: &str) -> Result<()> {
        let mut c = self.connect()?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute(
                "UPDATE users SET role='admin' WHERE username=? AND role='user' AND active",
                [name]
            )? == 1,
            "Expected one enabled reader account"
        );
        for table in ["logins", "managers", "user_permissions"] {
            if tx.table_exists(None, table)? {
                tx.execute(
                    &format!(
                        "DELETE FROM {table} WHERE user IN (SELECT id FROM users WHERE username=?)"
                    ),
                    [name],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn disable(&self, name: &str) -> Result<()> {
        let mut c = self.connect()?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute("UPDATE users SET active=0 WHERE username=? AND role!='root' AND
                (NOT active OR role NOT IN ('admin','root') OR EXISTS(SELECT 1 FROM users other WHERE other.id!=users.id AND other.active AND other.role IN ('admin','root')))", [name])? == 1,
            "unknown user, protected owner or last administrator"
        );
        tx.execute(
            "DELETE FROM logins WHERE user IN (SELECT id FROM users WHERE username=?)",
            [name],
        )?;
        tx.commit()?;
        Ok(())
    }

    // Store accepted editions inside the private snapshot. Original media stays external.
    // One bounded blob at a time. Never follow paths collected from the source library.
    fn pack_editions(&self, c: &Connection) -> Result<()> {
        if c.table_exists(None, "ebook_preview")? {
            c.execute("DELETE FROM ebook_preview", [])?;
        }
        if c.table_exists(None, "theme_preview")? {
            c.execute("DELETE FROM theme_preview", [])?;
        }
        if c.table_exists(None, "work")? {
            c.execute(
                "UPDATE work SET state='removed' WHERE state='ready' AND kind!='align'",
                [],
            )?;
        }
        if !c.table_exists(None, "reading_copies")? {
            return Ok(());
        }
        c.execute_batch(
            "CREATE TABLE archived_copies(item TEXT PRIMARY KEY, content BLOB NOT NULL) STRICT;",
        )?;
        let mut st =
            c.prepare("SELECT item,tracks FROM reading_copies JOIN items ON items.id=item")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let tracks: Vec<crate::catalog::Track> = serde_json::from_str(&r.get::<_, String>(1)?)?;
            let [t] = tracks.as_slice() else {
                anyhow::bail!("Invalid managed edition")
            };
            let mut data = Vec::new();
            t.file(&self.0.join("editions").to_string_lossy())?
                .take(134217729)
                .read_to_end(&mut data)?;
            ensure!(
                data.len() <= 134217728 && data.len() as u64 == t.bytes,
                "Managed edition size changed"
            );
            c.execute(
                "INSERT INTO archived_copies VALUES(?,?)",
                params![r.get::<_, String>(0)?, data],
            )?;
        }
        Ok(())
    }
    fn unpack_editions(&self, c: &Connection) -> Result<Vec<tempfile::TempPath>> {
        let mut pending = vec![];
        if !c.table_exists(None, "archived_copies")? {
            ensure!(
                !c.table_exists(None, "reading_copies")?
                    || !c.prepare("SELECT 1 FROM reading_copies")?.exists([])?,
                "Backup lacks managed EPUB data"
            );
            return Ok(pending);
        }
        let root = self.0.join("editions");
        {
            let mut st=c.prepare("SELECT item,content,digest FROM reading_copies LEFT JOIN archived_copies USING(item) JOIN items ON items.id=item")?;
            let mut rows = st.query([])?;
            while let Some(row) = rows.next()? {
                let key = row.get::<_, String>(0)?;
                let data = row.get_ref(1)?.as_blob()?;
                ensure!(data.len() <= 134217728, "Managed edition too large");
                fs::create_dir_all(&root)?;
                let mut f = tempfile::Builder::new()
                    .prefix("copy-")
                    .suffix(".epub")
                    .tempfile_in(&root)?;
                f.write_all(data)?;
                f.as_file().sync_all()?;
                let name = f
                    .path()
                    .file_name()
                    .context("Missing filename")?
                    .to_string_lossy()
                    .into_owned();
                let t = crate::catalog::inspect(&root, name, "epub", &Default::default())?;
                ensure!(
                    format!("copy:{}", t.digest) == row.get::<_, String>(2)?,
                    "Managed edition does not match"
                );
                pending.push(f.into_temp_path());
                c.execute(
                    "UPDATE items SET tracks=? WHERE id=?",
                    params![serde_json::to_string(&[t])?, key],
                )?;
            }
        }
        if !pending.is_empty() {
            File::open(&root)?.sync_all()?;
            c.execute("UPDATE reading_copies SET root=?", [root.to_string_lossy()])?;
        }
        c.execute_batch("DROP TABLE archived_copies;")?;
        if !pending.is_empty() {
            c.execute_batch("VACUUM;")?;
        }
        Ok(pending)
    }
    fn snapshot(&self) -> Result<NamedTempFile> {
        let src = self.connect()?;
        let temp = NamedTempFile::new_in(&self.0)?;
        let mut out = Connection::open(temp.path())?;
        let _pin = uploads::pin(self)?;
        Backup::new(&src, &mut out)?.run_to_completion(128, Duration::from_millis(10), None)?;
        discard_cleanup(&out)?;
        self.pack_editions(&out)?;
        uploads::pack(self, &out)?;
        Ok(temp)
    }

    pub fn backup(&self, dest: &Path, pass: String) -> Result<()> {
        ensure!(pass.len() >= 12, "use a passphrase of at least 12 bytes");
        let temp = self.snapshot()?;
        let dir = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut result = NamedTempFile::new_in(dir)?;
        let encryptor = age::Encryptor::with_user_passphrase(SecretString::from(pass));
        let mut w = encryptor.wrap_output(result.as_file_mut())?;
        io::copy(&mut File::open(temp.path())?, &mut w)?;
        w.finish()?;
        result.as_file().sync_all()?;
        result.persist_noclobber(dest)?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }
    pub fn restore(&self, src: &Path, pass: String) -> Result<()> {
        ensure!(
            !self.path().exists(),
            "restore into a fresh state directory"
        );
        let mut stage = NamedTempFile::new_in(&self.0)?;
        let decryptor = age::Decryptor::new(File::open(src)?)?;
        let identity = age::scrypt::Identity::new(SecretString::from(pass));
        let mut r = decryptor.decrypt(std::iter::once(&identity as _))?;
        io::copy(&mut r, stage.as_file_mut())?;
        stage.rewind()?;
        self.install(stage)
    }
}
pub fn hash_password(pass: &str) -> Result<String> {
    Argon2::default()
        .hash_password(pass.as_bytes(), &SaltString::generate(&mut OsRng))
        .map(|h| h.to_string())
        .map_err(|_| anyhow::anyhow!("password hashing failed"))
}

#[cfg(test)]
mod migrations {
    use super::*;

    const RECORDS: &str = "
        INSERT INTO libraries VALUES('s','Household','/unmounted');
        INSERT INTO users(id,username,hash,download) VALUES('u','reader','synthetic',0);
        INSERT INTO grants VALUES('u','s');
        INSERT INTO items VALUES('i','s','d',1,0,'Tree','Writer','epub','[]');
        INSERT INTO places(user,item,seconds,revision,started,updated) VALUES('u','i',3,4,0,0);";

    #[test]
    fn both_legacy_versions_upgrade_atomically_live_and_on_restore() -> Result<()> {
        for marker in ["-- Version 5.", "-- Version 6."] {
            let dir = tempfile::tempdir()?;
            let store = Store::new(&dir.path().join("state"), true)?;
            let stage = NamedTempFile::new_in(&store.0)?;
            let c = Connection::open(stage.path())?;
            c.execute_batch(CORE.split_once(marker).unwrap().0)?;
            c.execute_batch(RECORDS)?;
            let old = c.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))?;
            if old == 5 {
                c.execute("UPDATE library_policy SET enabled=1", [])?;
            }
            // A failure late in v6 also rolls back the preceding v5 migration.
            c.execute("CREATE TABLE edition_trash(x)", [])?;
            assert!(upgrade(&c).is_err());
            assert_eq!(
                c.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))?,
                old
            );
            assert_eq!(c.table_exists(None, "private_libraries")?, old == 5);
            assert!(!c.table_exists(None, "pinned_media")?);
            c.execute("DROP TABLE edition_trash", [])?;
            drop(c);
            store.install(stage)?;
            let db = store.connect()?;
            assert!(
                db.prepare("SELECT 1 FROM mounted_libraries WHERE id='s'")?
                    .exists([])?
            );
            assert_eq!(
                db.prepare("SELECT 1 FROM private_libraries WHERE owner='u'")?
                    .exists([])?,
                old == 5
            );
            assert!(
                db.prepare(
                    "SELECT 1 FROM places p JOIN library_access g ON g.user=p.user
                WHERE p.item='i' AND p.revision=4 AND g.library='s'"
                )?
                .exists([])?
            );
        }
        Ok(())
    }

    #[test]
    fn neither_backup_nor_install_inherits_cleanup_work() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(&dir.path().join("state"), true)?;
        store.init()?;
        let c = store.connect()?;
        c.execute_batch(RECORDS)?;
        const PENDING: &str = "
            INSERT INTO original_deletions VALUES('intent','i','/unmounted','{}','1:2','batch');
            INSERT INTO edition_trash VALUES('old.epub');";
        let pending = |db: &Connection| {
            db.query_row(
                "SELECT (SELECT count(*) FROM original_deletions)+(SELECT count(*) FROM edition_trash)",
                [],
                |r| r.get::<_, i64>(0),
            )
        };
        c.execute_batch(PENDING)?;
        let archive = store.snapshot()?;
        assert_eq!(pending(&c)?, 2);
        let copy = Connection::open(archive.path())?;
        assert_eq!(pending(&copy)?, 0);
        copy.execute_batch(PENDING)?;
        drop(copy);
        let other = Store::new(&dir.path().join("other"), true)?;
        other.install(archive)?;
        assert_eq!(pending(&other.connect()?)?, 0);
        Ok(())
    }
}
