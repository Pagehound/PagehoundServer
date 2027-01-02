//! Durable work shared by authorized readers. A new claim invalidates a paused worker.
use super::*;
use anyhow::{Result, ensure};
use std::{
    fs,
    os::fd::AsRawFd,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
};
mod align;
mod convert;
mod language;
mod management;
mod timing;
pub(super) mod waveform;
pub(super) use management::{native, native_artifact};
pub(super) use timing::{bind_cached, map_id};
#[cfg(feature = "speech")]
pub(crate) mod models;
#[cfg(feature = "speech")]
pub(crate) mod speech;

#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct CommandForm {
    csrf: String,
    op: String,
    item: String,
    key: String,
    kind: String,
    bitrate: String,
    channels: i64,
    audience: String,
    analysis_job: String,
    analysis_revision: Option<i64>,
}

pub(super) struct AnalysisControl {
    pub job: String,
    pub revision: i64,
    pub audience: String,
}

// Use the same visible job and per-reader state clock as the item API.
// Progress ticks don't invalidate controls. A pause and resume do, even
// when the final state and job ID look identical to the original form.
pub(super) fn analysis_control(
    c: &Connection,
    u: &User,
    audio: &Book,
    ebook: &Book,
) -> Api<AnalysisControl> {
    let (job, revision) = c.query_row(
        "SELECT coalesce((SELECT id FROM reader_analysis WHERE user=?1 AND item=?2 AND ebook=?3
            ORDER BY updated DESC,rowid DESC LIMIT 1),''),
            coalesce((SELECT rev FROM native_versions WHERE kind='analysis' AND user=?1 AND item=?2),0)",
        params![u.id, audio.id, ebook.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(AnalysisControl {
        job,
        revision,
        audience: editions::choice(c, u, audio, ebook)?,
    })
}

pub(super) async fn submit(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<CommandForm>,
) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    let target = request(&s, raw, true, move |c, u, _| {
        // Check inside the same writer as apply(). A job control names the
        // job in key, while a start names the ebook and may replace a job.
        let align = if f.op == "start" {
            f.kind == "align"
        } else {
            f.analysis_revision.is_some()
                || c.prepare("SELECT 1 FROM reader_analysis WHERE id=? AND item=? AND user=?")?
                    .exists(params![f.key, f.item, u.id])?
        };
        if align {
            let audio = book(c, &u.id, &f.item)?;
            let ebook = other(c, u, &audio)?.ok_or(CONFLICT)?;
            let current = analysis_control(c, u, &audio, &ebook)?;
            if current.audience != f.audience
                || current.job != f.analysis_job
                || Some(current.revision) != f.analysis_revision
                || (f.op != "start" && current.job != f.key)
            {
                return Err(CONFLICT);
            }
        }
        let job = apply(c, u, f)?;
        // An approval removes the shared request from the approver's list.
        // Only the requesting reader can follow the resulting job.
        if c.prepare("SELECT 1 FROM work WHERE id=? AND kind='align' AND owner<>?")?
            .exists(params![job, u.id])?
            && libraries::activated(c)?
        {
            Ok("/activity".to_owned())
        } else {
            Ok(format!("/activity?job={job}"))
        }
    })
    .await?;
    Ok(Redirect::to(&target).into_response())
}

pub(super) fn alignment(c: &Connection, u: &User, item: &str, key: &str, op: &str) -> Api<String> {
    apply(
        c,
        u,
        CommandForm {
            item: item.into(),
            key: key.into(),
            op: op.into(),
            kind: "align".into(),
            ..Default::default()
        },
    )
}

// Conversion tags, filenames and artwork are only reviewed for the current audience.
pub(super) fn audience(c: &Connection, b: &Book) -> Api<String> {
    let revision = c.query_row(
        "SELECT coalesce((SELECT revision FROM managed_editions WHERE item=?),0)",
        [&b.id],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(digest(
        &json!([
            b.id,
            b.library,
            revision,
            crate::catalog::recording(&b.tracks)
        ])
        .to_string(),
    ))
}

pub(super) fn cancelable(state: &str) -> bool {
    matches!(state, "requested" | "running" | "queued" | "paused")
}

fn apply(c: &Connection, u: &User, f: CommandForm) -> Api<String> {
    let b = book(c, &u.id, &f.item)?;
    let access = rights(c, u)?;
    if f.op == "start" {
        let mut state = "queued";
        let mut ebook = None;
        let mut bitrate = 0;
        if b.kind != "audio" {
            return Err(BAD);
        }
        match f.kind.as_str() {
            "align" => {
                let e = other(c, u, &b)?.ok_or(CONFLICT)?;
                if e.id != f.key {
                    return Err(CONFLICT);
                }
                if c.prepare("SELECT 1 FROM reader_analysis WHERE user=? AND item=? AND ebook=? AND state IN ('queued','running','paused','requested','stopping')")?
                    .exists(params![u.id,b.id,e.id])? {return Err(CONFLICT)}
                if !access.analyze {
                    if libraries::private(c, &b.library)? || libraries::private(c, &e.library)? {
                        return Err(FORBIDDEN);
                    }
                    state = "requested"
                }
                ebook = Some(e);
            }
            "mp3" | "opus" | "m4b" if access.convert => {
                if (libraries::activated(c)? || !f.audience.is_empty())
                    && f.audience != audience(c, &b)?
                {
                    return Err(CONFLICT);
                }
                if !BITRATES.iter().any(|(v, _)| *v == f.bitrate) || ![1, 2].contains(&f.channels) {
                    return Err(BAD);
                }
                // Only the explicit "source" choice queues a conversion with
                // an unresolved rate. Missing values and numeric zero are invalid.
                if f.bitrate != "source" {
                    bitrate = f.bitrate.parse::<i64>().map_err(|_| BAD)?;
                }
                if f.kind != "m4b" && media::chapters(&b).len() < 2 {
                    return Err(BAD);
                }
            }
            _ => return Err(FORBIDDEN),
        }
        let key = id();
        if c.execute("INSERT OR IGNORE INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated) VALUES(?,?,?,?,?,?,?,?,?)",params![key,u.id,b.id,ebook.as_ref().map(|e|&e.id),f.kind,state,bitrate,f.channels,now()])?==0{return Err(CONFLICT)}
        if let Some(e) = ebook
            && state == "queued"
        {
            timing::attach(c, &key, &u.id, &e, &b, None)?;
        }
        return Ok(key);
    }
    let (state, kind, ebook,owner) = c
        .query_row(
            "SELECT state,kind,ebook,owner FROM current_work WHERE id=? AND item=?
                AND (kind<>'align' OR EXISTS(SELECT 1 FROM reader_analysis x WHERE x.id=current_work.id AND x.user=?))",
            params![f.key, b.id,u.id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?
        .ok_or(MISSING)?;
    if kind == "align" && other(c, u, &b)?.map(|e| e.id) != ebook {
        return Err(CONFLICT);
    }
    if !(if kind == "align" {
        access.analyze || (f.op == "cancel" && owner == u.id)
    } else {
        access.convert
    }) {
        return Err(FORBIDDEN);
    }
    let next = match (f.op.as_str(), state.as_str()) {
        ("pause", "running" | "queued") => "paused",
        ("resume", "paused" | "requested" | "failed") => "queued",
        ("cancel", s) if cancelable(s) => "canceled",
        ("discard", "ready") if kind != "align" => "expired",
        _ => return Err(CONFLICT),
    };
    if c.execute(
        "UPDATE OR IGNORE work SET state=?,owner=CASE WHEN kind='align' THEN owner ELSE ? END,updated=?,auto=0,claim='',note='' WHERE id=?",
        params![next, u.id, now(), f.key],
    )? != 1
    {
        return Err(CONFLICT);
    }
    if kind == "align" && next == "queued" {
        let e = book(c, &u.id, ebook.as_deref().ok_or(CONFLICT)?)?;
        if state == "requested" {
            if !c
                .prepare("SELECT 1 FROM joined_books WHERE user=? AND ebook=? AND audio=?")?
                .exists(params![owner, e.id, b.id])?
            {
                return Err(CONFLICT);
            }
            timing::attach(c, &f.key, &owner, &e, &b, Some(&u.id))?;
        } else {
            timing::resume(c, &f.key, &owner, &e, &b, &u.id)?;
        }
    }
    if next == "canceled" {
        c.execute("DELETE FROM cues WHERE job=?", [&f.key])?;
    }
    Ok(f.key)
}

pub(super) const BITRATES: &[(&str, &str)] = &[
    ("source", "Match source"),
    ("48", "48 kbps"),
    ("64", "64 kbps"),
    ("96", "96 kbps"),
    ("128", "128 kbps"),
    ("192", "192 kbps"),
];

pub(super) fn rate_label(rate: i64) -> String {
    if rate == 0 {
        "Match source".into()
    } else {
        format!("{rate} kbps")
    }
}

pub(super) use convert::estimate_rate;

pub(crate) fn start(store: Store) -> Result<()> {
    let c = store.connect()?;
    crate::storage::uploads::cleanup(&store, &c)?;
    reconcile(&c).map_err(|_| anyhow::anyhow!("catalog pairing failed"))?;
    c.execute(
        "UPDATE work SET state=CASE WHEN kind='timing' THEN 'waiting' ELSE 'queued' END,claim='' WHERE state='running'",
        [],
    )?;
    let path = store.0.join("outputs");
    fs::create_dir_all(&path)?;
    for item in fs::read_dir(&path)? {
        let item = item?;
        if item.file_name().to_string_lossy().starts_with(".stage-") {
            let _ = fs::remove_dir_all(item.path());
        }
    }
    // Fingerprints are computed sequentially, outside the writer lock.
    // A missing or invalid EPUB does not stall jobs or server startup.
    let profiles = store.clone();
    thread::spawn(move || {
        loop {
            let worked = profiles
                .connect()
                .and_then(|c| {
                    let worked = native::profiles::index_next(&c)?;
                    while native::profiles::compare_next(&c)? {}
                    Ok(worked)
                })
                .unwrap_or(false);
            thread::sleep(if worked {
                Duration::from_secs(3)
            } else {
                Duration::from_secs(30)
            });
        }
    });
    // A restart can interrupt a recording. The next pass picks it again.
    c.execute("UPDATE waveform_pass SET item=NULL", [])?;
    // Every recording gets a waveform, with or without an ebook to match.
    let waves = store.clone();
    thread::spawn(move || {
        loop {
            let worked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                waves
                    .connect()
                    .and_then(|c| waveform::index_next(&c))
                    .unwrap_or(false)
            }))
            .unwrap_or(false);
            // Notice a new upload or a requested retry within seconds.
            thread::sleep(Duration::from_secs(if worked { 1 } else { 5 }));
        }
    });
    // Queue matching demands even when the only worker is busy. Maintenance
    // never starts a model or encoder and consumes no processing slots.
    let upkeep = store.clone();
    thread::spawn(move || {
        let mut last_cleanup: Option<std::time::Instant> = None;
        loop {
            if let Ok(mut c) = upkeep.connect() {
                if last_cleanup.is_none_or(|t| t.elapsed() >= Duration::from_secs(300)) {
                    settings::shared::cleanup(&upkeep, &mut c);
                    last_cleanup = Some(std::time::Instant::now());
                }
                let _ = maintain(&c, &upkeep);
            }
            thread::sleep(Duration::from_secs(3));
        }
    });
    for index in 0..3 {
        let db = store.clone();
        thread::spawn(move || {
            loop {
                if let Ok(mut c) = db.connect() {
                    let _ = dispatch(&mut c, &db, index);
                }
                thread::sleep(Duration::from_secs(3));
            }
        });
    }
    Ok(())
}

fn config(c: &Connection, k: &str, d: &str) -> String {
    setting(c, k, d).unwrap_or_else(|_| d.into())
}
fn maintain(c: &Connection, store: &Store) -> Result<()> {
    crate::storage::uploads::maintain(store, c)?;
    c.execute(
        "DELETE FROM marks WHERE id IN (SELECT id FROM removed_marks WHERE until<?)",
        [now()],
    )?;
    c.execute(
        "DELETE FROM cues WHERE job IN (SELECT id FROM work WHERE state='canceled')",
        [],
    )?;
    c.execute(
        "DELETE FROM native_maps WHERE job IN (SELECT id FROM work WHERE state='canceled')",
        [],
    )?;
    c.execute(
        "DELETE FROM windows WHERE job IN (SELECT id FROM work WHERE state='canceled')",
        [],
    )?;
    c.execute(
        "UPDATE work SET state='expired' WHERE state='ready' AND expires<=?",
        [now()],
    )?;
    let mut stmt =
        c.prepare("DELETE FROM ebook_preview WHERE expires<=? RETURNING tracks->0->>'rel'")?;
    for name in stmt.query_map([now()], |r| r.get::<_, String>(0))? {
        let name = name?;
        if !name.contains('/') && name.ends_with(".epub") {
            let _ = fs::remove_file(store.0.join("editions").join(name));
        }
    }
    let mut st = c.prepare("SELECT id FROM work WHERE state='expired' LIMIT 100")?;
    for row in st.query_map([], |r| r.get::<_, String>(0))? {
        let key = row?;
        let path = output(store, &key);
        if fs::remove_file(&path).is_ok() || !path.exists() {
            c.execute("UPDATE work SET state='removed' WHERE id=?", [key])?;
        }
    }
    let auto = cfg!(feature = "speech") && config(c, "auto", "no") == "yes";
    if auto || c.prepare("SELECT 1 FROM pending_timings")?.exists([])? {
        let tx = rusqlite::Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        bind_cached(&tx).map_err(|_| anyhow::anyhow!("Binding completed analysis"))?;
        if auto {
            timing::automatic(&tx).map_err(|_| anyhow::anyhow!("Scheduling analysis"))?;
        }
        tx.commit()?;
    }
    Ok(())
}

struct Job<'a> {
    c: &'a Connection,
    store: &'a Store,
    key: String,
    claim: String,
    kind: String,
    bitrate: i64,
    channels: i64,
    cursor: i64,
    book: Book,
    ebook: Option<Book>,
    started: Instant,
    previous: f64,
}
impl Job<'_> {
    fn check(&self) -> Result<()> {
        ensure!(
            self.c
                .prepare_cached(
                    "SELECT 1 FROM work w WHERE w.id=?1 AND w.claim=?2 AND w.state='running'
            AND (EXISTS(SELECT 1 FROM authorized_work v WHERE v.id=w.id)
            OR (w.kind='timing' AND EXISTS(SELECT 1 FROM authorized_work v JOIN work r ON r.id=v.id
              WHERE v.task=w.id AND r.state='running' AND r.claim=w.claim)))"
                )?
                .exists(params![self.key, self.claim])?,
            "Stopped or access changed"
        );
        Ok(())
    }
    fn checkpoint(&self, progress: i64, cursor: i64) -> Result<()> {
        self.check()?;
        ensure!(
            self.c.execute(
                "UPDATE work SET progress=?,cursor=?,updated=?,seconds=? WHERE id=? AND claim=? AND state='running'" ,
                params![
                    progress.min(99),
                    cursor,
                    now(),
                    self.previous+self.started.elapsed().as_secs_f64(),
                    self.key,
                    self.claim
                ]
            )? == 1,
            "Interrupted"
        );
        if self.kind == "timing" {
            timing::checkpoint(self.c, &self.key, &self.claim)?;
        }
        Ok(())
    }
    fn command(&self, cmd: &mut Command, limit: u64) -> Result<()> {
        let mut process = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let since = Instant::now();
        loop {
            if let Some(status) = process.try_wait()? {
                ensure!(status.success(), "Cannot process this media");
                return Ok(());
            }
            if since.elapsed().as_secs() > limit || self.check().is_err() {
                let _ = process.kill();
                let _ = process.wait();
                anyhow::bail!("Interrupted or timed out")
            }
            thread::sleep(Duration::from_millis(180));
        }
    }
}
fn output(s: &Store, key: &str) -> PathBuf {
    s.0.join("outputs").join(key)
}
fn ffmpeg() -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-threads",
        "2",
        "-filter_threads",
        "1",
    ]);
    cmd
}
fn input(cmd: &mut Command, b: &Book, i: usize) -> Result<fs::File> {
    let track = &b.tracks[i];
    let file = track.file(&b.root)?;
    let format = if track.mime == "audio/mpeg" {
        "mp3"
    } else {
        "mov"
    };
    cmd.args([
        "-protocol_whitelist",
        "file",
        "-f",
        format,
        "-i",
        &format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd()),
    ]);
    Ok(file)
}

const WAIT_GPU: &str =
    "Waiting for NVIDIA memory. Analysis will start automatically when 3 GiB is free.";
const STORAGE_FULL: &str = "Not enough storage. Free some space and retry.";
const INFERENCE_FAILED: &str =
    "Speech recognition stopped. Retry to continue from the last saved passage.";
const MODEL_START: &str = "Speech model unavailable. Check the analysis settings and model file.";
const GPU_START: &str =
    "NVIDIA could not start. Check GPU access and available memory, then retry.";
const PROCESSING_FAILED: &str =
    "Couldn’t process this edition. Check file access, formats and available storage.";

// Work rows, including older jobs, store a fixed worker message. Only return
// known messages to readers. Never pass through diagnostics or model paths.
pub(super) fn analysis_issue(state: &str, note: &str) -> (Option<&'static str>, &'static str) {
    match (state, note) {
        ("queued", WAIT_GPU) => (Some("gpu_memory"), WAIT_GPU),
        ("failed", MODEL_START) => (Some("model_start"), MODEL_START),
        ("failed", GPU_START) => (Some("gpu_start"), GPU_START),
        ("failed", INFERENCE_FAILED) => (Some("inference"), INFERENCE_FAILED),
        ("failed", STORAGE_FULL) => (Some("storage"), STORAGE_FULL),
        ("failed", _) => (Some("processing"), PROCESSING_FAILED),
        ("mismatch", _) => (Some("mismatch"), ""),
        _ => (None, ""),
    }
}

// Most of a book can match and still fall short. Say so, rather than
// sending the reader to look for another edition.
pub(super) fn shortfall(c: &Connection, job: &str) -> Api<String> {
    let (voice, matched) = c.query_row(
        "SELECT count(*),count(first_word) FROM windows WHERE voice
         AND job=coalesce((SELECT task FROM analysis_demand WHERE job=?1),?1)",
        [job],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    )?;
    Ok(if matched * 2 >= voice && voice > 0 {
        format!(
            "{}% of the narration matched this ebook. Read Along needs at least 90%, spread across the book.",
            matched * 100 / voice
        )
    } else {
        "Too little of the narration matched this ebook. Check that both are the same book in the same language.".into()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuBusy {
    Starting,
    Memory,
}
impl GpuBusy {
    fn note(self) -> &'static str {
        match self {
            Self::Starting => "",
            Self::Memory => WAIT_GPU,
        }
    }
}
impl std::fmt::Display for GpuBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.note())
    }
}
impl std::error::Error for GpuBusy {}
fn next_job(c: &Connection, window: bool, wait: Option<GpuBusy>) -> Result<Option<String>> {
    let note = wait.map_or("", GpuBusy::note);
    c.execute("UPDATE work SET note=CASE WHEN auto=0 OR ?2 THEN ?1 ELSE '' END WHERE kind='align' AND state='queued' AND note<>CASE WHEN auto=0 OR ?2 THEN ?1 ELSE '' END",params![note,window])?;
    Ok(c.query_row(
        "SELECT w.id FROM work w LEFT JOIN analysis_turns t ON t.user=w.owner AND w.kind='align'
      WHERE w.state='queued' AND (w.auto=0 OR ?1) AND (w.kind!='align' OR NOT ?2)
      ORDER BY w.auto,max(coalesce(t.scheduled,0),w.updated),coalesce(t.scheduled,0),w.updated,w.rowid LIMIT 1",
        params![window, wait.is_some()],
        |r| r.get(0),
    )
    .optional()?)
}
fn requeue(c: &Connection, key: &str, claim: &str, reason: GpuBusy) -> Result<()> {
    c.execute("UPDATE work SET state='queued',claim='',processor='',note=? WHERE id=? AND claim=? AND state='running'",params![reason.note(),key,claim])?;
    Ok(())
}
#[derive(Debug)]
struct InferenceFailed;
impl std::fmt::Display for InferenceFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Speech recognition failed")
    }
}

// The administrator's hours for work that nobody is waiting on.
pub(super) fn automatic_hours(c: &Connection) -> bool {
    let hour = (now() / 3600000) % 24;
    match config(c, "hours", "any").as_str() {
        "night" => !(6..22).contains(&hour),
        "late" => hour < 5,
        _ => true,
    }
}

fn dispatch(c: &mut Connection, s: &Store, index: usize) -> Result<()> {
    if !c
        .prepare("SELECT 1 FROM work WHERE state='queued'")?
        .exists([])?
    {
        return Ok(());
    }
    if index >= config(c, "jobs", "1").parse().unwrap_or(1) {
        return Ok(());
    }
    let window = automatic_hours(c);
    #[cfg(feature = "speech")]
    let wait = if config(c, "processor", "auto") == "nvidia"
        && models::gpu_available()
        && c.prepare("SELECT 1 FROM work WHERE kind='align' AND state='queued' AND (auto=0 OR ?)")?
            .exists([window])?
    {
        models::preflight()
    } else {
        None
    };
    #[cfg(not(feature = "speech"))]
    let wait = None;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE work SET state='canceled',claim='',updated=? WHERE state='queued'
        AND NOT EXISTS(SELECT 1 FROM authorized_work v WHERE v.id=work.id)",
        [now()],
    )?;
    let Some(key) = next_job(
        &tx,
        window,
        wait.filter(|_| config(&tx, "processor", "auto") == "nvidia"),
    )?
    else {
        tx.commit()?;
        return Ok(());
    };
    let claim = id();
    let worker = timing::claim(&tx, &key, &claim)?;
    let shared = worker != key;
    let key = worker;
    if !shared {
        tx.execute(
            "UPDATE work SET state='running',note='',claim=?,updated=?,seconds=CASE WHEN kind='align' THEN seconds ELSE 0 END WHERE id=?",
            params![claim, now(), key],
        )?;
    }
    tx.commit()?;
    let run = || -> Result<&'static str> {
        let (user, item, ebook, kind, bitrate, channels, cursor) = c.query_row(
            "SELECT owner,item,ebook,kind,bitrate,channels,cursor FROM work WHERE id=?",
            [&key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )?;
        let get =
            |item: &str| book(c, &user, item).map_err(|_| anyhow::anyhow!("Edition unavailable"));
        let audio = get(&item);
        let text = ebook.as_deref().map(get).transpose();
        if shared {
            let (Ok(a), Ok(Some(e))) = (&audio, &text) else {
                return Ok("queued");
            };
            if !timing::matches(c, &key, e, a)? {
                return Ok("queued");
            }
        }
        let job = Job {
            c,
            store: s,
            key: key.clone(),
            claim: claim.clone(),
            book: audio?,
            ebook: text?,
            kind,
            bitrate,
            channels,
            cursor,
            started: Instant::now(),
            previous: c.query_row("SELECT seconds FROM work WHERE id=?", [&key], |r| r.get(0))?,
        };
        job.check()?;
        if matches!(job.kind.as_str(), "align" | "timing") {
            align::run(&job)
        } else {
            convert::run(&job)
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("Worker stopped")));
    if let Err(e) = &result
        && let Some(reason) = e.downcast_ref::<GpuBusy>()
    {
        if shared {
            return timing::finish(c, &key, &claim, "queued", reason.note());
        }
        return requeue(c, &key, &claim, *reason);
    }
    let (state, note) = match result {
        Ok(state) => (state, ""),
        Err(e) => (
            "failed",
            match e.downcast_ref::<std::io::Error>().map(|e| e.kind()) {
                Some(std::io::ErrorKind::StorageFull) => STORAGE_FULL,
                _ if e.is::<InferenceFailed>() => INFERENCE_FAILED,
                _ if e.to_string().starts_with("Model") => MODEL_START,
                _ if e.to_string().starts_with("GPU") => GPU_START,
                _ => PROCESSING_FAILED,
            },
        ),
    };
    if shared {
        return timing::finish(c, &key, &claim, state, note);
    }
    let ttl = config(c, "zip", "7").parse::<i64>().unwrap_or(7) * 86400000;
    c.execute("UPDATE work SET state=?,note=?,updated=?,claim='',progress=CASE WHEN ?='failed' THEN progress ELSE 100 END,expires=CASE WHEN kind IN ('mp3','opus') THEN ? END WHERE id=? AND claim=? AND state='running' AND EXISTS(SELECT 1 FROM authorized_work v WHERE v.id=work.id)" ,params![state,note,now(),state,now()+ttl,key,claim])?;
    c.execute("UPDATE work SET state='canceled',claim='',updated=? WHERE id=? AND claim=? AND state='running'",params![now(),key,claim])?;
    Ok(())
}

fn open_artifact(
    c: &Connection,
    u: &User,
    path: &std::path::Path,
    key: String,
    play: bool,
) -> Api<(Book, bool)> {
    let (item, kind) = c
        .query_row(
            "SELECT item,kind FROM current_work WHERE id=? AND state='ready' AND ebook IS NULL
         AND kind IN ('m4b','mp3','opus') AND (expires IS NULL OR expires>?)",
            params![key, now()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
        .ok_or(MISSING)?;
    let mut b = book(c, &u.id, &item)?;
    let download = kind != "m4b" || !play;
    if (download && !u.download) || (kind != "m4b" && !rights(c, u)?.convert) {
        return Err(FORBIDDEN);
    }
    let mime = if kind == "m4b" {
        "audio/mp4"
    } else {
        "application/zip"
    };
    b.tracks = vec![crate::catalog::Track::output(path, key, mime).map_err(|_| MISSING)?];
    b.root = path.to_string_lossy().into_owned();
    Ok((b, download))
}

pub(super) async fn artifact(
    State(s): State<App>,
    h: HeaderMap,
    method: Method,
    Path(key): Path<String>,
    Query(q): Query<Options>,
) -> Api<Response> {
    let path = s.store.0.join("outputs");
    let (b, login, download, job) =
        request(&s, cookie(&h).ok_or(DENIED)?, false, move |c, u, _| {
            let (b, download) = open_artifact(c, u, &path, key.clone(), q.view == "play")?;
            Ok((b, u.login.clone(), download, key))
        })
        .await?;
    stream::browser_output(s, h, method, b, login, download, job).await
}

#[test]
fn waiting_does_not_block_conversions_or_undo_user_actions() {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE work(id,kind,state,auto,updated,claim,processor,note,progress,cursor,seconds,owner);
 CREATE TABLE analysis_turns(user,scheduled);
 INSERT INTO work VALUES('a','align','queued',0,1,'','','',42,100,32,'u'),('b','m4b','queued',0,2,'','','',0,0,0,'u');").unwrap();
    assert_eq!(
        next_job(&c, true, Some(GpuBusy::Starting))
            .unwrap()
            .as_deref(),
        Some("b")
    );
    assert!(
        c.prepare("SELECT 1 FROM work WHERE id='a' AND note=''")
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert_eq!(
        next_job(&c, true, Some(GpuBusy::Memory))
            .unwrap()
            .as_deref(),
        Some("b")
    );
    assert!(
        c.prepare("SELECT 1 FROM work WHERE id='a' AND note=?")
            .unwrap()
            .exists([WAIT_GPU])
            .unwrap()
    );
    assert_eq!(next_job(&c, true, None).unwrap().as_deref(), Some("a"));
    c.execute(
        "UPDATE work SET state='running',claim='mine' WHERE id='a'",
        [],
    )
    .unwrap();
    requeue(&c, "a", "mine", GpuBusy::Memory).unwrap();
    assert!(c.prepare("SELECT 1 FROM work WHERE id='a' AND state='queued' AND note=? AND progress=42 AND cursor=100 AND seconds=32").unwrap().exists([WAIT_GPU]).unwrap());
    for state in ["paused", "canceled"] {
        c.execute(
            "UPDATE work SET state=?,claim='',note='' WHERE id='a'",
            [state],
        )
        .unwrap();
        requeue(&c, "a", "mine", GpuBusy::Memory).unwrap();
        assert!(
            c.prepare("SELECT 1 FROM work WHERE id='a' AND state=? AND note=''")
                .unwrap()
                .exists([state])
                .unwrap()
        );
    }
}
#[cfg(test)]
fn worker_fixture<'a>(c: &'a Connection, store: &'a Store) -> Job<'a> {
    c.execute_batch(include_str!("../../schema.sql")).unwrap();
    c.execute_batch(include_str!("../catalog.sql")).unwrap();
    c.execute_batch(include_str!("schema.sql")).unwrap();
    c.execute_batch(include_str!("native/schema.sql")).unwrap();
    c.execute_batch("INSERT INTO users VALUES('u','dev','unused',1,1,'user');
 INSERT INTO libraries VALUES('l','A','/a'),('e','B','/b');
 INSERT INTO grants VALUES('u','l'),('u','e');
 INSERT INTO items VALUES('a','l','audio',1,0,'Title','Author','audio','[]'),('b','e','book',1,0,'Title','Author','epub','[]');
 INSERT INTO pairs VALUES('b','a',1);
 INSERT INTO user_permissions(user,analyze,convert) VALUES('u',1,0);
 INSERT INTO work(id,owner,item,ebook,kind,state,claim,bitrate,channels,updated) VALUES('j','u','a','b','align','running','claim',0,0,1);").unwrap();
    Job {
        c,
        store,
        key: "j".into(),
        claim: "claim".into(),
        kind: "align".into(),
        bitrate: 0,
        channels: 0,
        cursor: 0,
        ebook: None,
        book: Book {
            id: "a".into(),
            kind: "audio".into(),
            library: "l".into(),
            title: String::new(),
            author: String::new(),
            tracks: vec![],
            added: 0,
            root: String::new(),
            info: json!({}),
        },
        started: Instant::now(),
        previous: 0.,
    }
}
#[test]
fn a_near_miss_says_how_much_matched() {
    let c = Connection::open_in_memory().unwrap();
    worker_fixture(&c, &Store(PathBuf::new()));
    assert!(shortfall(&c, "j").unwrap().starts_with("Too little"));
    for n in 0..10 {
        c.execute(
            "INSERT INTO windows VALUES('j',?1,?1*26000,1,iif(?1<8,?1,NULL),iif(?1<8,?1,NULL))",
            [n],
        )
        .unwrap();
    }
    assert!(shortfall(&c, "j").unwrap().starts_with("80% "));
    c.execute("UPDATE windows SET first_word=NULL WHERE seq>1", [])
        .unwrap();
    assert!(shortfall(&c, "j").unwrap().starts_with("Too little"));
}
#[test]
fn worker_rechecks_both_rights_and_grants() {
    let c = Connection::open_in_memory().unwrap();
    let store = Store(PathBuf::new());
    let j = worker_fixture(&c, &store);
    j.check().unwrap();
    c.execute("DELETE FROM grants WHERE library='e'", [])
        .unwrap();
    assert!(j.check().is_err());
    c.execute("INSERT INTO grants VALUES('u','e')", []).unwrap();
    assert!(j.check().is_err());
    // A regrant cannot revive the old claim. Simulate a new worker for the
    // remaining checks of the individual analysis and conversion permissions.
    c.execute("UPDATE work SET state='running',claim='claim'", [])
        .unwrap();
    j.check().unwrap();
    c.execute_batch("INSERT INTO managers VALUES('u');UPDATE user_permissions SET analyze=0;")
        .unwrap();
    assert!(j.check().is_err());
    c.execute("UPDATE work SET kind='m4b',ebook=NULL", [])
        .unwrap();
    assert!(j.check().is_err());
    c.execute("UPDATE user_permissions SET convert=1", [])
        .unwrap();
    j.check().unwrap();
    c.execute("UPDATE users SET download=0", []).unwrap();
    assert!(j.check().is_err());
}
