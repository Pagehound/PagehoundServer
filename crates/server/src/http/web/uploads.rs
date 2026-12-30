//! Uploads are private drafts until the owner confirms the inspected edition.
//! No filesystem path is accepted from the client.
use super::*;
mod page;
mod publish;
mod review;
#[cfg(test)]
mod tests;
use crate::{
    catalog::{self, Track},
    storage::uploads as files,
};
use axum::{Extension, extract::FromRequestParts, http::request::Parts};
pub(super) use page::page;
pub(super) use publish::{publish, result};
pub(super) use review::review;
use review::{Decision, Info};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Write,
};
use tempfile::TempDir;
pub(super) const CHUNK: usize = 8 << 20;
const FULL: Error = Error(Code::INSUFFICIENT_STORAGE);
const INVALID: Error = Error(Code::UNPROCESSABLE_ENTITY);
const IDLE: Duration = Duration::from_secs(1800);

#[derive(Deserialize)]
struct Part {
    name: String,
    size: u64,
}
impl Part {
    fn filename(&self, index: usize) -> Api<String> {
        let ext = files::extension(&self.name).map_err(|_| BAD)?;
        Ok(format!("{:03}.{ext}", index + 1))
    }
}
#[derive(Deserialize)]
pub(super) struct Manifest {
    library: String,
    files: Vec<Part>,
    #[serde(default)]
    review: bool,
}
impl Manifest {
    fn size(&self) -> Api<u64> {
        if !(1..=files::FILES).contains(&self.files.len()) {
            return Err(BAD);
        }
        let mut names = HashSet::new();
        let mut size = 0u64;
        for f in &self.files {
            let ext = files::extension(&f.name).map_err(|_| BAD)?;
            if f.size == 0
                || ext == "epub" && f.size > files::EPUB
                || self.files.len() > 1 && ext != "mp3"
                || !names.insert(f.name.to_lowercase())
            {
                return Err(BAD);
            }
            size = size
                .checked_add(f.size)
                .filter(|&s| s <= files::LIMIT)
                .ok_or(BAD)?;
        }
        Ok(size)
    }
}
struct Draft {
    manifest: Manifest,
    _lock: File,
    dir: Option<TempDir>,
    written: u64,
    index: usize,
    offset: u64,
    tracks: Vec<Track>,
    names: Vec<String>,
    decision: Option<Decision>,
    evidence: Value,
}
struct Slot {
    user: String,
    login: String,
    touched: Instant,
    reserved: u64,
    draft: Arc<Mutex<Draft>>,
}
#[derive(Default)]
pub(in crate::http) struct Uploads(Mutex<HashMap<String, Slot>>);
impl Uploads {
    pub(super) fn discard(&self, login: &str) {
        if let Ok(mut drafts) = self.0.lock() {
            drafts.retain(|_, s| s.login != login);
        }
    }
    // None means the last upload entitlement was lost. Commit disposal of
    // the reservation before returning the permission error to the caller.
    fn get(&self, key: &str, u: &User, c: &Connection) -> Api<Option<Arc<Mutex<Draft>>>> {
        compatible(c, u)?;
        let mut map = self.0.lock().map_err(|_| BUSY)?;
        let slot = map
            .get_mut(key)
            .filter(|s| s.login == u.login && s.user == u.id && s.touched.elapsed() < IDLE)
            .ok_or(MISSING)?;
        let choices = destinations(c, u)?;
        if !choices.iter().any(|l| l["visibility"] == "private") {
            c.execute("DELETE FROM upload_reservations WHERE draft=?", [key])?;
        }
        if choices.is_empty() {
            // Legacy pre-activation clients retain their old permission checks.
            if libraries::activated(c)? {
                map.remove(key);
            }
            return Ok(None);
        }
        slot.touched = Instant::now();
        c.execute(
            "UPDATE upload_reservations SET expires=? WHERE draft=?",
            params![deadline(), key],
        )?;
        Ok(Some(slot.draft.clone()))
    }
}

pub(in crate::http) fn init(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch("CREATE TABLE IF NOT EXISTS upload_receipts(
        generation INTEGER NOT NULL,user TEXT NOT NULL REFERENCES users,operation TEXT NOT NULL,
        draft TEXT NOT NULL,request TEXT NOT NULL,item TEXT NOT NULL,library TEXT NOT NULL,revision INTEGER NOT NULL,
        PRIMARY KEY(generation,user,operation)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS upload_reservations(
        user TEXT PRIMARY KEY REFERENCES users,login TEXT NOT NULL REFERENCES logins ON DELETE CASCADE,
        draft TEXT NOT NULL UNIQUE,bytes INTEGER NOT NULL,expires INTEGER NOT NULL
    ) STRICT;
    -- A restart loses all temporary drafts, but never a committed receipt.
    DELETE FROM upload_reservations;")
}
fn deadline() -> i64 {
    now() + IDLE.as_millis() as i64
}
fn compatible(c: &Connection, u: &User) -> Api<()> {
    if libraries::activated(c)? && !libraries::capable(c, u)? {
        return Err(Error(Code::UPGRADE_REQUIRED));
    }
    Ok(())
}
fn destinations(c: &Connection, u: &User) -> Api<Vec<Value>> {
    compatible(c, u)?;
    libraries::destinations(c, u)?
        .as_array()
        .cloned()
        .ok_or(FORBIDDEN)
}
fn destination(c: &Connection, u: &User, lib: &str) -> Api<Value> {
    destinations(c, u)?
        .into_iter()
        .find(|l| l["id"] == lib)
        .ok_or(FORBIDDEN)
}
// The caller holds the immediate transaction. Release this draft's previous
// reservation before testing the new one, so a failed change rolls back both.
fn reserve(c: &Connection, u: &User, key: &str, dest: &Value, bytes: u64) -> Api<()> {
    c.execute("DELETE FROM upload_reservations WHERE draft=?", [key])?;
    if dest["visibility"] == "private" {
        libraries::quota(c, &u.id, bytes as i64)?;
        c.execute(
            "INSERT INTO upload_reservations VALUES(?,?,?,?,?)",
            params![u.id, u.login, key, bytes as i64, deadline()],
        )?;
    }
    Ok(())
}
pub(in crate::http) fn sweep(s: &App) {
    let weak = Arc::downgrade(s);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let Some(s) = weak.upgrade() else { break };
            prune(&s).await;
        }
    });
}

// Access tokens rotate hourly. Drafts belong to the device login, so a refresh
// must not lose an upload. Each operation still requires unexpired access.
fn retain_live(c: &Connection, drafts: &mut HashMap<String, Slot>) -> Api<()> {
    let mut st=c.prepare(
        "SELECT 1 FROM logins l JOIN effective_permissions p ON p.id=l.user
        JOIN users u ON u.id=l.user CROSS JOIN library_policy a
        WHERE l.id=?1 AND l.expires>?2 AND u.active AND
        (l.access_until>?2 OR EXISTS(SELECT 1 FROM native_devices WHERE login=l.id))
        AND (a.enabled=0 OR EXISTS(SELECT 1 FROM private_sessions WHERE login=l.id))
        AND ((p.upload AND EXISTS(SELECT 1 FROM grants WHERE user=l.user)) OR
             (p.private_upload AND a.enabled=1 AND EXISTS(SELECT 1 FROM private_libraries WHERE owner=l.user)))")?;
    let mut expired = Vec::new();
    for (key, slot) in drafts.iter() {
        if slot.touched.elapsed() >= IDLE || !st.exists(params![slot.login, now()])? {
            expired.push(key.clone());
        }
    }
    for key in expired {
        c.execute("DELETE FROM upload_reservations WHERE draft=?", [&key])?;
        drafts.remove(&key);
    }
    // A capable reader may keep a draft after losing private upload access.
    // The private reservation must not block an unrelated operation.
    c.execute(
        "DELETE FROM upload_reservations WHERE expires<=? OR
        NOT EXISTS(SELECT 1 FROM effective_permissions p,library_policy a WHERE
        p.id=upload_reservations.user AND p.private_upload AND a.enabled=1)",
        [now()],
    )?;
    Ok(())
}
pub(super) async fn prune(s: &App) {
    let app = s.clone();
    let _ = s
        .run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut drafts = app.uploads.0.lock().map_err(|_| BUSY)?;
            retain_live(&tx, &mut drafts)?;
            tx.commit()?;
            Ok(())
        })
        .await;
}

// This extension is installed on the native router only. The choice of
// authentication method never comes from request headers or form fields.
#[derive(Clone)]
struct DeviceRoute;
pub(super) fn native_routes(limit: usize) -> Router<App> {
    Router::new()
        .route("/v1/uploads", post(begin))
        .route("/v1/uploads/{id}/check", post(check))
        .route("/v1/uploads/{id}/review", post(review))
        .route("/v1/uploads/{id}/publish", post(publish))
        .route("/v1/uploads/{id}/cancel", post(cancel))
        .layer(DefaultBodyLimit::max(limit))
        .route(
            "/v1/uploads/{id}/chunk/{offset}",
            post(chunk).layer(DefaultBodyLimit::max(CHUNK)),
        )
        .layer(Extension(DeviceRoute))
}

pub(super) enum Session {
    Browser(String),
    Device(HeaderMap),
}
impl FromRequestParts<App> for Session {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, s: &App) -> Api<Self> {
        let h = &parts.headers;
        if parts.extensions.get::<DeviceRoute>().is_some() {
            bearer(h)?;
            return Ok(Self::Device(h.clone()));
        }
        let key = h
            .get("x-pagehound-csrf")
            .and_then(|v| v.to_str().ok())
            .ok_or(FORBIDDEN)?;
        Ok(Self::Browser(validate(s, h, key)?))
    }
}
impl Session {
    async fn with_draft<T: Send + 'static>(
        &self,
        s: &App,
        key: String,
        work: impl FnOnce(&Connection, &User, &str, Arc<Mutex<Draft>>) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        let app = s.clone();
        self.transaction(s, move |c, u| {
            app.uploads
                .get(&key, u, c)?
                .map(|d| work(c, u, &key, d))
                .transpose()
        })
        .await?
        .ok_or(FORBIDDEN)
    }
    async fn transaction<T: Send + 'static>(
        &self,
        s: &App,
        work: impl FnOnce(&Connection, &User) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        match self {
            Self::Browser(raw) => request(s, raw.clone(), true, move |c, u, _| work(c, u)).await,
            Self::Device(h) => manage::request(s, h, true, work).await,
        }
    }
}
pub(super) async fn begin(
    State(s): State<App>,
    session: Session,
    Json(m): Json<Manifest>,
) -> Reply {
    let a = s.clone();
    let (result, login) = session
        .transaction(&s, move |c, u| {
            let dest = destination(c, u, &m.library)?;
            let size = m.size()?;
            let mut map = a.uploads.0.lock().map_err(|_| BUSY)?;
            retain_live(c, &mut map)?;
            if map.len() >= 4 || map.values().any(|s| s.user == u.id) {
                return Err(BUSY);
            }
            let pending: u64 = map.values().map(|s| s.reserved).sum();
            if pending + size > files::space(&a.store.0).map_err(|_| FULL)? {
                return Err(FULL);
            }
            let key = id();
            reserve(c, u, &key, &dest, size)?;
            let dir = files::stage(&a.store).map_err(|_| FULL)?;
            let lock = File::open(dir.path()).map_err(|_| FULL)?;
            lock.try_lock().map_err(|_| BUSY)?;
            File::create_new(dir.path().join(".pending")).map_err(|_| FULL)?;
            map.insert(
                key.clone(),
                Slot {
                    user: u.id.clone(),
                    login: u.login.clone(),
                    touched: Instant::now(),
                    reserved: size,
                    draft: Arc::new(Mutex::new(Draft {
                        manifest: m,
                        _lock: lock,
                        dir: Some(dir),
                        written: 0,
                        index: 0,
                        offset: 0,
                        tracks: vec![],
                        names: vec![],
                        decision: None,
                        evidence: json!({}),
                    })),
                },
            );
            Ok((Json(json!({"id":key})), u.login.clone()))
        })
        .await?;
    if matches!(session, Session::Device(_)) {
        sessions::after(&s, login).await;
    }
    Ok(result)
}
pub(super) async fn chunk(
    State(s): State<App>,
    session: Session,
    Path((key, offset)): Path<(String, u64)>,
    bytes: axum::body::Bytes,
) -> Api<Code> {
    let slot = session
        .with_draft(&s, key.clone(), |_, _, _, slot| Ok(slot))
        .await?;
    tokio::task::spawn_blocking(move || {
        let mut d = slot.try_lock().map_err(|_| BUSY)?;
        let part = d.manifest.files.get(d.index).ok_or(CONFLICT)?;
        let n = bytes.len() as u64;
        if offset != d.written || n != (part.size - d.offset).min(CHUNK as u64) {
            return Err(CONFLICT);
        }
        let done = d.offset + n == part.size;
        let path = d
            .dir
            .as_ref()
            .ok_or(MISSING)?
            .path()
            .join(part.filename(d.index)?);
        if files::space(&s.store.0).map_err(|_| FULL)? < n {
            return Err(FULL);
        }
        let mut f = File::options()
            .append(true)
            .create_new(d.offset == 0)
            .open(path)
            .map_err(|_| FULL)?;
        if f.metadata().map_err(|_| FULL)?.len() != d.offset {
            return Err(CONFLICT);
        }
        f.write_all(&bytes).map_err(|_| FULL)?;
        if done {
            f.sync_all().map_err(|_| FULL)?;
            d.offset = 0;
            d.index += 1
        } else {
            d.offset += n
        }
        d.written += n;
        s.uploads
            .0
            .lock()
            .map_err(|_| BUSY)?
            .get_mut(&key)
            .ok_or(MISSING)?
            .reserved -= n;
        Ok(Code::NO_CONTENT)
    })
    .await
    .map_err(|_| BUSY)?
}
pub(super) async fn check(
    State(s): State<App>,
    session: Session,
    Path(key): Path<String>,
) -> Reply {
    let slot = session
        .with_draft(&s, key.clone(), |_, _, _, slot| Ok(slot))
        .await?;
    let permit = s
        .inspections
        .clone()
        .try_acquire_owned()
        .map_err(|_| BUSY)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        inspect(&slot)
    })
    .await
    .map_err(|_| INVALID)??;
    session
        .with_draft(&s, key, move |c, u, _, slot| {
            let mut d = slot.try_lock().map_err(|_| BUSY)?;
            d.decision = None;
            review::checked(c, u, &d)
        })
        .await
}
fn inspect(slot: &Arc<Mutex<Draft>>) -> Api<()> {
    let mut d = slot.try_lock().map_err(|_| BUSY)?;
    if d.index != d.manifest.files.len() {
        return Err(CONFLICT);
    }
    if !d.tracks.is_empty() {
        return Ok(());
    }
    let path = d.dir.as_ref().ok_or(MISSING)?.path();
    let mut tracks = vec![];
    for (index, f) in d.manifest.files.iter().enumerate() {
        if Arc::strong_count(slot) == 1 {
            return Err(MISSING);
        }
        let ext = files::extension(&f.name).map_err(|_| BAD)?;
        let mut t = catalog::inspect_upload(path, f.filename(index)?, &ext).map_err(|_| INVALID)?;
        if t.bytes != f.size {
            return Err(INVALID);
        }
        if ext == "epub" {
            import::validate_copy(path, &t).map_err(|_| INVALID)?;
        }
        // Filename prefixes may determine track order, but the source
        // names never become paths in storage or shared catalog metadata.
        t.rel.clone_from(&f.name);
        tracks.push(t)
    }
    if !catalog::consistent_album(&tracks) {
        return Err(Error(Code::NOT_ACCEPTABLE));
    }
    if !catalog::ordered(&mut tracks) {
        return Err(Error(Code::FAILED_DEPENDENCY));
    }
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|_| FULL)?;
    File::open(path.parent().ok_or(FULL)?)
        .and_then(|f| f.sync_all())
        .map_err(|_| FULL)?;
    let mut names = Vec::with_capacity(tracks.len());
    for t in &mut tracks {
        let index = d
            .manifest
            .files
            .iter()
            .position(|p| p.name == t.rel)
            .ok_or(INVALID)?;
        names.push(std::mem::replace(
            &mut t.rel,
            d.manifest.files[index].filename(index)?,
        ));
    }
    d.evidence = review::evidence(path, &tracks)?;
    d.names = names;
    d.tracks = tracks;
    Ok(())
}
pub(super) async fn cancel(
    State(s): State<App>,
    session: Session,
    Path(key): Path<String>,
) -> Api<Code> {
    let a = s.clone();
    session
        .transaction(&s, move |c, u| {
            compatible(c, u)?;
            let mut map = a.uploads.0.lock().map_err(|_| BUSY)?;
            if map.get(&key).is_none_or(|s| s.login != u.login) {
                return Err(MISSING);
            }
            c.execute("DELETE FROM upload_reservations WHERE draft=?", [&key])?;
            map.remove(&key);
            Ok(Code::NO_CONTENT)
        })
        .await
}
