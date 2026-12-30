//! A v4 result predates timing_tasks. It is evidence for the exact pair
//! that was analyzed, never a general cache entry for a different upload.
//! The old worker recorded the final model and language, not the processor
//! policy or the complete history of CPU/GPU fallback across checkpoints.
use super::*;

// The release that shipped these profile labels verified all model files,
// including the GPU override. Keep this digest fixed on a model upgrade.
pub(super) const V4_MODELS: &str =
    "30b0327851db74a37dd4920f9e3b6afac085c962610c66aa677158a423afc0c1";

fn compatible(label: &str, processor: &str, language: &str) -> bool {
    let Some((model, recorded)) = label.rsplit_once(" · ") else {
        return false;
    };
    if recorded != language {
        return false;
    }
    match model {
        "NVIDIA · Whisper large-v3-turbo" => matches!(processor, "auto" | "nvidia"),
        "CPU · Zipformer INT8" | "CPU · Zipformer INT8 + Whisper base" => {
            language == "en" && matches!(processor, "auto" | "cpu")
        }
        "CPU · Whisper base" => language != "en" && matches!(processor, "auto" | "cpu"),
        _ => false,
    }
}

pub(super) fn completed(
    c: &Connection,
    processor: &str,
    e: &Book,
    a: &Book,
) -> rusqlite::Result<Option<String>> {
    if MODEL_RELEASE != V4_MODELS {
        return Ok(None);
    }
    // v4 only published native maps after checking alignment quality and
    // anchor support. Require both matcher pins and usable native offsets.
    let mut q = c.prepare(
        "SELECT w.id,w.processor FROM work w
        JOIN native_maps m ON m.job=w.id
        JOIN word_indexes i ON i.job=w.id AND i.version=2
        JOIN alignment_rules r ON r.job=w.id AND r.version=1
        WHERE w.kind='align' AND w.state='ready' AND w.ebook=? AND w.item=?
        AND NOT EXISTS(SELECT 1 FROM analysis_demand WHERE job=w.id)
        AND m.ebook_generation=? AND m.audio_generation=?
        AND CASE WHEN json_valid(m.spine) THEN json_array_length(m.spine)>0 ELSE 0 END
        AND EXISTS(SELECT 1 FROM native_cues WHERE job=m.job)
        ORDER BY w.updated DESC,w.rowid DESC",
    )?;
    let mut rows = q.query(params![
        e.id,
        a.id,
        recording(&e.tracks),
        recording(&a.tracks)
    ])?;
    let mut lang = None;
    while let Some(row) = rows.next()? {
        let current = *lang.get_or_insert_with(|| {
            let metadata = language::language(a, e, None);
            if metadata != "auto" {
                return Some(metadata);
            }
            // OPF language was the original fallback. With no readable OPF
            // there is no basis for asserting this model is still applicable.
            let epub = media::Package::open(e).ok()?;
            Some(language::language(a, e, epub.language.as_deref()))
        });
        let label = row.get::<_, String>(1)?;
        if current.is_some_and(|l| compatible(&label, processor, l)) {
            let job = row.get::<_, String>(0)?;
            // A private namespace keeps this reference out of the ordinary
            // identity cache. Only the original map owns the cue sequence.
            c.execute(
                "INSERT OR IGNORE INTO timing_tasks(task,cache,processor)
                VALUES(?1,'v4-map:'||?1,?2)",
                params![job, label],
            )?;
            return Ok(Some(job));
        }
    }
    Ok(None)
}
