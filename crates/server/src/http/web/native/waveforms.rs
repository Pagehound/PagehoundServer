//! One waveform per recording. The levels depend only on the audio, so any
//! reader who can play an edition can also see its shape.
use super::*;
use crate::http::web::jobs::waveform::{LONGEST, RETRY};
use base64::{Engine, engine::general_purpose::STANDARD};
use pagehound_trial::waveform::{BUCKET_MS, FLOOR_DB, VERSION};
use std::collections::HashMap;

pub(in crate::http::web) fn levels(c: &Connection, b: &Book) -> Api<Option<Vec<u8>>> {
    Ok(c.query_row(
        "SELECT levels FROM native_waveforms WHERE item=? AND generation=? AND levels IS NOT NULL",
        params![b.id, recording(&b.tracks)],
        |r| r.get(0),
    )
    .optional()?)
}

// Clients request the levels only when they need to draw them.
pub(super) fn path(c: &Connection, b: &Book) -> Api<Option<String>> {
    Ok((b.kind == "audio"
        && c.prepare_cached(
            "SELECT 1 FROM native_waveforms WHERE item=? AND generation=? AND levels IS NOT NULL",
        )?
        .exists(params![b.id, recording(&b.tracks)])?)
    .then(|| format!("/v1/waveforms/{}", b.id)))
}

pub(super) async fn get(State(s): State<App>, h: HeaderMap, Path(item): Path<String>) -> Reply {
    s.request(&h, false, move |c, u| {
        let b = book(c, &u.id, &item)?;
        let levels = levels(c, &b)?.ok_or(MISSING)?;
        Ok(Json(json!({
            "version":VERSION,"item":b.id,"generation":recording(&b.tracks),"seconds":b.duration(),
            "bucketMs":BUCKET_MS,"floorDb":FLOOR_DB,"count":levels.len(),"levels":STANDARD.encode(levels)
        })))
    })
    .await
}

pub(in crate::http::web) enum Wave {
    Ready,
    Drawing,
    /// Couldn't be read. Eligible again at this time.
    Failed(i64),
    Waiting,
    TooLong,
}
impl Wave {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Drawing => "Drawing now",
            Self::Failed(_) => "Needs attention",
            Self::Waiting => "Waiting to start",
            Self::TooLong => "Not available",
        }
    }
}
// `tried` is the last attempt, when it did not produce any levels.
fn state(ready: bool, tried: Option<i64>, seconds: f64, started: Option<i64>) -> Wave {
    if ready {
        Wave::Ready
    } else if seconds >= LONGEST {
        Wave::TooLong
    } else if started.is_some_and(|at| tried.is_none_or(|t| t < at)) {
        Wave::Drawing
    } else if let Some(at) = tried.map(|t| t + RETRY).filter(|at| *at > now()) {
        Wave::Failed(at)
    } else {
        Wave::Waiting
    }
}
/// One recording, without reading the rest of the library.
pub(in crate::http::web) fn book_state(c: &Connection, b: &Book) -> Api<Wave> {
    let row = c
        .query_row(
            "SELECT levels IS NOT NULL,tried FROM native_waveforms WHERE item=? AND generation=?",
            params![b.id, recording(&b.tracks)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let started = c
        .query_row(
            "SELECT started FROM waveform_pass WHERE item=?",
            [&b.id],
            |r| r.get(0),
        )
        .optional()?;
    let (ready, tried) = row.map_or((false, None), |(ready, tried)| (ready, Some(tried)));
    Ok(state(ready, tried, b.duration(), started))
}

/// The background pass as one reader sees it. It counts and names only the
/// recordings that this reader can open. Recordings that are too long for a
/// waveform are not part of the total.
pub(in crate::http::web) struct Status {
    pub states: HashMap<String, Wave>,
    pub ready: usize,
    pub total: usize,
    pub waiting: usize,
    pub current: Option<(String, String)>,
    pub failed: Vec<(String, String)>,
    /// Retries that someone asked for and that have not started yet.
    pub retrying: Vec<(String, String)>,
    /// Seconds until the waiting ones are done, once the server knows its speed.
    pub left: Option<f64>,
    /// Outside the hours that the administrator chose for automatic work.
    pub resting: bool,
}
impl Status {
    pub fn live(&self) -> bool {
        self.waiting > 0 && (!self.resting || self.current.is_some())
    }
}
pub(in crate::http::web) fn status(c: &Connection, u: &User) -> Api<Status> {
    let (current, started, speed): (Option<String>, i64, f64) =
        c.query_row("SELECT item,started,speed FROM waveform_pass", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let mut s = Status {
        states: HashMap::new(),
        ready: 0,
        total: 0,
        waiting: 0,
        current: None,
        failed: vec![],
        retrying: vec![],
        left: None,
        resting: false,
    };
    let mut audio = 0.;
    let mut st = c.prepare(
        "SELECT i.id,substr(i.title,1,240),w.levels IS NOT NULL,w.tried,
           CASE WHEN w.levels IS NULL THEN (SELECT sum(t.value->>'secs') FROM json_each(i.tracks) t) END
         FROM editions i JOIN library_access g ON g.library=i.library AND g.user=?
         LEFT JOIN native_waveforms w ON w.item=i.id
         WHERE i.active=1 AND i.kind='audio' ORDER BY i.title COLLATE NOCASE,i.id",
    )?;
    let mut rows = st.query([&u.id])?;
    while let Some(r) = rows.next()? {
        let item: String = r.get(0)?;
        let book = (item.clone(), r.get::<_, String>(1)?);
        let tried = r.get::<_, Option<i64>>(3)?;
        let seconds = r.get::<_, Option<f64>>(4)?.unwrap_or_default();
        let started = (current.as_ref() == Some(&item)).then_some(started);
        let state = state(r.get(2)?, tried, seconds, started);
        match state {
            Wave::Ready => s.ready += 1,
            Wave::TooLong => {}
            Wave::Failed(_) => s.failed.push(book),
            Wave::Drawing => {
                let done = (now() - started.unwrap_or_default()).max(0) as f64 / 1000. * speed;
                audio += (seconds - done).max(0.);
                s.waiting += 1;
                s.current = Some(book);
            }
            Wave::Waiting => {
                audio += seconds;
                s.waiting += 1;
                if tried == Some(0) {
                    s.retrying.push(book);
                }
            }
        }
        s.states.insert(item, state);
    }
    s.total = s.ready + s.waiting + s.failed.len();
    s.resting = s.waiting > 0 && !jobs::automatic_hours(c);
    // The pass rests a second between recordings.
    if speed > 0. && s.waiting > 0 && !s.resting {
        s.left = Some(audio / speed + s.waiting as f64);
    }
    Ok(s)
}
// Try failed recordings again without waiting a day. An empty item means all
// of the ones that this reader can open.
pub(in crate::http::web) fn retry(c: &Connection, u: &User, item: &str) -> Api<()> {
    if !rights(c, u)?.analyze {
        return Err(FORBIDDEN);
    }
    c.execute(
        "UPDATE native_waveforms SET tried=0 WHERE levels IS NULL AND item IN
         (SELECT i.id FROM items i JOIN library_access g ON g.library=i.library WHERE g.user=?1 AND (?2='' OR i.id=?2))",
        [u.id.as_str(), item],
    )?;
    Ok(())
}
pub(super) fn summary(c: &Connection, u: &User) -> Api<Value> {
    let s = status(c, u)?;
    let failed: Vec<_> = s
        .failed
        .iter()
        .filter_map(|(item, _)| match s.states.get(item) {
            Some(Wave::Failed(at)) => Some(json!({"item":item,"retryAt":at})),
            _ => None,
        })
        .collect();
    let unavailable: Vec<_> = s
        .states
        .iter()
        .filter(|(_, state)| matches!(state, Wave::TooLong))
        .map(|(item, _)| item)
        .collect();
    Ok(json!({
        "ready":s.ready,"total":s.total,"waiting":s.waiting,
        "current":s.current.as_ref().map(|(item, _)| item),
        "secondsLeft":s.left.map(|v| v.ceil() as i64),"resting":s.resting,"failed":failed,
        "retrying":s.retrying.iter().map(|(item, _)| item).collect::<Vec<_>>(),
        "unavailable":unavailable
    }))
}
