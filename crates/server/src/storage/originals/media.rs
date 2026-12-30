use super::Original;
use crate::catalog;
use anyhow::{Context, Result, bail, ensure};
use rustix::{
    fs::{
        Access, AtFlags, CWD, Mode, OFlags, RenameFlags, ResolveFlags, StatVfsMountFlags, accessat,
        fstatvfs, mkdirat, openat2, renameat_with, unlinkat,
    },
    io::Errno,
};
use std::{
    fs::{self, File, Metadata},
    os::unix::fs::MetadataExt,
    path::Path,
};

const STAGED: &str = "media.pending";

fn open(dir: &File, name: &str, flags: OFlags) -> Result<Option<File>> {
    let flags = if flags.contains(OFlags::PATH) {
        flags | OFlags::NOFOLLOW
    } else {
        flags | OFlags::RDONLY | OFlags::NONBLOCK
    };
    match openat2(
        dir,
        name,
        OFlags::CLOEXEC | flags,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
    ) {
        Ok(fd) => Ok(Some(fd.into())),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn writable(dir: &File) -> Result<()> {
    ensure!(
        dir.metadata()?.mode() & 0o222 != 0
            && !fstatvfs(dir)?.f_flag.contains(StatVfsMountFlags::RDONLY),
        "Read-only folder"
    );
    accessat(
        dir,
        ".",
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::EACCESS,
    )?;
    Ok(())
}

fn staging(stage: File) -> Result<File> {
    let meta = stage.metadata()?;
    ensure!(
        meta.mode() & 0o777 == 0o700 && meta.uid() == fs::metadata("/proc/self")?.uid(),
        "Invalid staging folder"
    );
    stage.try_lock()?;
    Ok(stage)
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn identity(dir: &File) -> Result<String> {
    let meta = dir.metadata()?;
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

fn file_meta(file: &File) -> Result<Metadata> {
    let m = file.metadata()?;
    ensure!(
        m.is_file() && m.nlink() == 1 && m.mode() & 0o222 != 0,
        "Expected a writable unshared original"
    );
    Ok(m)
}

// Check the entry type before opening for I/O. A stale track could now
// name a device, pipe or symlink instead of a regular file.
fn locked(dir: &File, name: &str) -> Result<Option<File>> {
    let Some(path) = open(dir, name, OFlags::PATH)? else {
        return Ok(None);
    };
    let expected = file_meta(&path)?;
    let file = open(dir, name, OFlags::empty())?.context("Missing original")?;
    file.try_lock()?;
    ensure!(same(&expected, &file_meta(&file)?), "Changed original");
    Ok(Some(file))
}

impl Original {
    fn parent<'a>(&'a self, root: &str) -> Result<(File, &'a str)> {
        let clean = |s: &str| {
            !s.split('/')
                .any(|p| matches!(p, "" | "." | "..") || p.starts_with(".pagehound-delete-"))
        };
        let ext = Path::new(&self.rel)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        ensure!(
            root.strip_prefix('/').is_some_and(clean)
                && clean(&self.rel)
                && matches!(ext.as_str(), "mp3" | "m4a" | "m4b" | "epub")
                && self.bytes > 0
                && !self.stamp.starts_with("sealed:"),
            "Invalid original"
        );
        let dir = File::from(openat2(
            CWD,
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?);
        writable(&dir)?;
        let Some((path, leaf)) = self.rel.rsplit_once('/') else {
            return Ok((dir, &self.rel));
        };
        let parent = open(&dir, path, OFlags::DIRECTORY)?.context("Missing original folder")?;
        writable(&parent)?;
        Ok((parent, leaf))
    }

    fn source(&self, dir: &File, name: &str) -> Result<Option<File>> {
        let Some(file) = locked(dir, name)? else {
            return Ok(None);
        };
        let m = file_meta(&file)?;
        ensure!(
            m.len() == self.bytes && self.stamp == catalog::stamp(&m),
            "Changed original"
        );
        accessat(
            dir,
            name,
            Access::WRITE_OK,
            AtFlags::EACCESS | AtFlags::SYMLINK_NOFOLLOW,
        )?;
        Ok(Some(file))
    }

    pub(super) fn check(&self, root: &str) -> Result<String> {
        let (dir, leaf) = self.parent(root)?;
        self.source(&dir, leaf)?.context("Missing original")?;
        identity(&dir)
    }

    fn unchanged(&self, m: &Metadata) -> bool {
        // A rename changes ctime. Preserve the device, inode, size and
        // nanosecond mtime checks. Every staged file also undergoes a full digest check.
        fn identity(stamp: &str) -> Option<&str> {
            stamp.rsplitn(3, ':').nth(2)
        }
        self.bytes == m.len() && identity(&self.stamp) == identity(&catalog::stamp(m))
    }

    pub(super) fn verify(&self, file: &mut File) -> Result<String> {
        let m = file_meta(file)?;
        ensure!(
            self.unchanged(&m)
                && catalog::track_digest(file, self.bytes)? == self.digest
                && catalog::stamp(&m) == catalog::stamp(&file_meta(file)?),
            "Changed staged original"
        );
        Ok(catalog::stamp(&m))
    }

    fn move_original(&self, file: &File, dir: &File, leaf: &str, stage: &File) -> Result<()> {
        let source = open(dir, leaf, OFlags::PATH)?.context("Missing original")?;
        ensure!(
            self.stamp == catalog::stamp(&file_meta(file)?)
                && self.stamp == catalog::stamp(&file_meta(&source)?),
            "Changed original"
        );
        renameat_with(dir, leaf, stage, STAGED, RenameFlags::NOREPLACE)?;
        stage.sync_all()?;
        dir.sync_all()?;
        // Another writer could have replaced the name just before rename.
        // Restore a raced entry only if the original name is still free.
        let moved = open(stage, STAGED, OFlags::PATH)?.context("Missing staged original")?;
        let m = moved.metadata()?;
        if !same(&m, &file.metadata()?) || !self.unchanged(&m) {
            renameat_with(stage, STAGED, dir, leaf, RenameFlags::NOREPLACE)?;
            stage.sync_all()?;
            dir.sync_all()?;
            bail!("Original was replaced");
        }
        Ok(())
    }

    pub(super) fn staged(&self, root: &str, id: &str, parent: &str) -> Result<bool> {
        let (dir, _) = self.parent(root)?;
        ensure!(identity(&dir)? == parent, "Original folder changed");
        Ok(open(
            &dir,
            &format!(".pagehound-delete-{id}/{STAGED}"),
            OFlags::PATH,
        )?
        .is_some())
    }

    pub(super) fn prepare<'a>(
        &'a self,
        root: &'a str,
        id: &str,
        parent: &str,
    ) -> Result<Ready<'a>> {
        ensure!(
            id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid intent"
        );
        let (dir, leaf) = self.parent(root)?;
        ensure!(identity(&dir)? == parent, "Original folder changed");
        let name = format!(".pagehound-delete-{id}");
        let stage = open(&dir, &name, OFlags::DIRECTORY)?
            .map(staging)
            .transpose()?;
        let prior = if let Some(stage) = &stage {
            locked(stage, STAGED)?
        } else {
            None
        };
        let state = if let Some(mut file) = prior {
            let stamp = self.verify(&mut file)?;
            State::Staged(file, stamp)
        } else if let Some(file) = self.source(&dir, leaf)? {
            State::Original(file)
        } else {
            // An interruption after unlink may leave only an empty staging
            // directory or the intent itself. Never wait for a replacement.
            State::Gone
        };
        Ok(Ready {
            track: self,
            root,
            dir,
            name,
            stage,
            state,
        })
    }
}

enum State {
    Original(File),
    Staged(File, String),
    Gone,
}

pub(super) struct Ready<'a> {
    track: &'a Original,
    root: &'a str,
    dir: File,
    name: String,
    stage: Option<File>,
    state: State,
}

impl Ready<'_> {
    // False means the file was just staged. Reopen and verify it before unlinking.
    pub(super) fn remove(self) -> Result<bool> {
        let Self {
            track,
            root,
            dir,
            name,
            stage,
            state,
        } = self;
        let (parent, leaf) = track.parent(root)?;
        ensure!(
            same(&parent.metadata()?, &dir.metadata()?),
            "Original folder replaced"
        );
        let stage = match stage {
            Some(stage) => {
                let current =
                    open(&dir, &name, OFlags::DIRECTORY)?.context("Missing staging folder")?;
                ensure!(
                    same(&current.metadata()?, &stage.metadata()?),
                    "Staging folder replaced"
                );
                stage
            }
            None if matches!(state, State::Gone) => {
                dir.sync_all()?;
                return Ok(true);
            }
            None => {
                mkdirat(&dir, &name, Mode::from_bits_retain(0o700))?;
                dir.sync_all()?;
                staging(open(&dir, &name, OFlags::DIRECTORY)?.context("Missing staging folder")?)?
            }
        };
        let held = match state {
            State::Staged(file, stamp) => {
                ensure!(
                    stamp == catalog::stamp(&file_meta(&file)?),
                    "Changed staged original"
                );
                Some(file)
            }
            State::Original(file) => {
                track.move_original(&file, &dir, leaf, &stage)?;
                return Ok(false);
            }
            State::Gone => None,
        };
        if let Some(file) = held {
            let staged = open(&stage, STAGED, OFlags::PATH)?.context("Missing staged original")?;
            let m = file_meta(&file)?;
            ensure!(
                track.unchanged(&m) && catalog::stamp(&m) == catalog::stamp(&file_meta(&staged)?),
                "Staged file replaced"
            );
            unlinkat(&stage, STAGED, AtFlags::empty())?;
            stage.sync_all()?;
        }
        let current = open(&dir, &name, OFlags::DIRECTORY)?.context("Missing staging folder")?;
        ensure!(
            same(&current.metadata()?, &stage.metadata()?),
            "Staging folder replaced"
        );
        unlinkat(&dir, &name, AtFlags::REMOVEDIR)?;
        dir.sync_all()?;
        Ok(true)
    }
}
