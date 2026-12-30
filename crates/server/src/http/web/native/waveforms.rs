//! One waveform per recording. The levels depend only on the audio, so any
//! reader who can play an edition can also see its shape.
use super::*;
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
