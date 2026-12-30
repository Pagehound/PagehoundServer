//! One waveform per recording. The levels depend only on the audio, so any
//! reader who can play an edition can also see its shape.
use super::*;
use crate::http::web::jobs::waveform::{LONGEST, RETRY};
use base64::{Engine, engine::general_purpose::STANDARD};
use pagehound_trial::waveform::{BUCKET_MS, FLOOR_DB, VERSION};

pub(in crate::http::web) fn levels(c: &Connection, b: &Book) -> Api<Option<Vec<u8>>> {
    Ok(c.query_row(
        "SELECT levels FROM native_waveforms WHERE item=? AND generation=? AND levels IS NOT NULL",
        params![b.id, recording(&b.tracks)],
        |r| r.get(0),
    )
    .optional()?)
}

// Clients request the levels only when they need to draw them.
pub(in crate::http::web) fn path(c: &Connection, b: &Book) -> Api<Option<String>> {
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

pub(in crate::http::web) struct Failure {
    pub item: String,
    pub title: String,
    /// None means the recording is too long and will not be tried.
    pub retry: Option<i64>,
}
/// The background pass as one reader sees it. It counts and names only the
/// recordings that this reader can open.
pub(in crate::http::web) struct Status {
    pub ready: i64,
    pub total: i64,
    pub current: Option<(String, String)>,
    pub failed: Vec<Failure>,
    /// Seconds until the rest is done, once the server knows its own speed.
    pub left: Option<f64>,
    /// Outside the hours that the administrator chose for automatic work.
    pub resting: bool,
}
impl Status {
    pub fn waiting(&self) -> i64 {
        self.total - self.ready - self.failed.len() as i64
    }
}
pub(in crate::http::web) fn status(c: &Connection, u: &User) -> Api<Status> {
    let (current, started, speed): (Option<String>, i64, f64) =
        c.query_row("SELECT item,started,speed FROM waveform_pass", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let mut status = Status {
        ready: 0,
        total: 0,
        current: None,
        failed: vec![],
        left: None,
        resting: !jobs::automatic_hours(c),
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
        status.total += 1;
        if r.get(2)? {
            status.ready += 1;
            continue;
        }
        let (item, title): (String, String) = (r.get(0)?, r.get(1)?);
        let seconds = r.get::<_, Option<f64>>(4)?.unwrap_or_default();
        let retry = r.get::<_, Option<i64>>(3)?.map(|tried| tried + RETRY);
        if current.as_ref() == Some(&item) {
            audio += (seconds - (now() - started) as f64 / 1000. * speed).max(0.);
            status.current = Some((item, title));
        } else if seconds >= LONGEST {
            status.failed.push(Failure {
                item,
                title,
                retry: None,
            });
        } else if let Some(at) = retry.filter(|at| *at > now()) {
            status.failed.push(Failure {
                item,
                title,
                retry: Some(at),
            });
        } else {
            audio += seconds;
        }
    }
    // The pass rests three seconds between recordings.
    if speed > 0. && status.waiting() > 0 && !status.resting {
        status.left = Some(audio / speed + 3. * status.waiting() as f64);
    }
    Ok(status)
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
    Ok(json!({
        "ready":s.ready,"total":s.total,"waiting":s.waiting(),"current":s.current.map(|(item, _)| item),
        "secondsLeft":s.left.map(f64::ceil),"resting":s.resting && s.ready < s.total,
        "failed":s.failed.iter().map(|f| json!({"item":f.item,"retryAt":f.retry})).collect::<Vec<_>>()
    }))
}
