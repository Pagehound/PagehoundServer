//! A public job is one reader's demand. The worker owns a separate, private
//! checkpoint and immutable cue sequence. A reader can leave without revoking
//! another reader's claim or exposing the identity of the original supplier.
use super::*;
use crate::catalog::recording;

mod legacy;
#[cfg(test)]
mod tests;

pub(in crate::http::web) fn map_id(
    c: &Connection,
    u: &User,
    e: &Book,
    a: &Book,
) -> Api<Option<String>> {
    // An upgraded shared map can predate per-reader demands. Keep its handle
    // while this reader still has the same generations and pair revision.
    Ok(c.query_row(
        "SELECT m.id FROM reader_maps m JOIN joined_books j ON j.user=m.user AND j.ebook=m.ebook AND j.audio=m.item
        WHERE m.user=?1 AND m.ebook=?2 AND m.item=?3
        AND m.ebook_generation=?4 AND m.audio_generation=?5 AND m.pair=?6
        AND EXISTS(SELECT 1 FROM bound_cues WHERE job=m.id)
        ORDER BY m.updated DESC,m.rowid DESC LIMIT 1",
        params![
            u.id,
            e.id,
            a.id,
            recording(&e.tracks),
            recording(&a.tracks),
            editions::binding_rev(c, &u.id, &e.id)?
        ],
        |r| r.get(0),
    )
    .optional()?)
}

// This fingerprint is also needed on builds that can serve existing maps
// but have no local recognizer. Pin it to the actual model release in tests.
const MODEL_RELEASE: &str = legacy::V4_MODELS;

#[cfg(all(test, feature = "speech"))]
#[test]
fn cache_version_matches_shipped_models() {
    use pagehound_trial::engine::{BASE_SHA, TURBO_SHA, ZIP_FILES};
    assert_eq!(
        MODEL_RELEASE,
        digest(&json!([BASE_SHA, TURBO_SHA, ZIP_FILES]).to_string())
    );
}

// Each Track.digest covers every byte, including its length, in verified
// chunks. recording() hashes those digests in order (including repeats) on
// both mounts and managed uploads. Neither paths nor catalog IDs enter the key.
// A fallback language read from the OPF is covered by the EPUB generation.
fn identity(e: &Book, a: &Book, processor: &str) -> Option<String> {
    if e.tracks.len() != 1
        || a.tracks.is_empty()
        || e.tracks.iter().chain(&a.tracks).any(|t| {
            t.bytes == 0 || t.digest.len() != 64 || !t.digest.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return None;
    }
    let lang = language::language(a, e, None);
    Some(digest(
        &json!([
            "epub-text-v2",
            "words-v2",
            "matcher-v1",
            "reference-tail-v1",
            "map-v1",
            recording(&e.tracks),
            recording(&a.tracks),
            lang,
            processor,
            MODEL_RELEASE
        ])
        .to_string(),
    ))
}

fn completed(
    c: &Connection,
    cache: &str,
    processor: &str,
    e: &Book,
    a: &Book,
) -> rusqlite::Result<Option<String>> {
    let task = c.query_row(
        "SELECT t.task FROM timing_tasks t JOIN work w ON w.id=t.task JOIN native_maps m ON m.job=t.task
        WHERE t.cache=? AND w.kind='timing' AND w.state='ready' AND m.ebook_generation=? AND m.audio_generation=?
        AND EXISTS(SELECT 1 FROM native_cues WHERE job=t.task) ORDER BY w.updated DESC LIMIT 1",
        params![cache,recording(&e.tracks),recording(&a.tracks)],
        |r| r.get(0),
    ).optional()?;
    match task {
        Some(_) => Ok(task),
        None => legacy::completed(c, processor, e, a),
    }
}

fn bind(c: &Connection, key: &str, task: &str, pair: i64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO native_maps(job,ebook_generation,audio_generation,spine,pair)
        SELECT ?,ebook_generation,audio_generation,spine,? FROM native_maps WHERE job=?",
        params![key, pair, task],
    )?;
    c.execute(
        "UPDATE work SET state='ready',progress=100,note='',claim='',updated=? WHERE id=?",
        params![now(), key],
    )?;
    Ok(())
}

fn register(
    c: &Connection,
    key: &str,
    task: &str,
    pair: i64,
    approver: Option<&str>,
) -> rusqlite::Result<()> {
    c.execute("INSERT INTO analysis_demand(job,task,pair,audio_digest,ebook_digest,approver,legacy)
        SELECT w.id,?,?,a.digest,e.digest,?,(SELECT enabled=0 FROM library_policy) FROM work w JOIN items a ON a.id=w.item JOIN items e ON e.id=w.ebook
        WHERE w.id=?",params![task,pair,approver,key])?;
    Ok(())
}

// Attach at submission time, under the same writer as the reader's job.
// An explicit reanalysis of an already completed pair bypasses a completed
// result, but can still coalesce with another live run of the same inputs.
pub(super) fn attach(
    c: &Connection,
    key: &str,
    user: &str,
    e: &Book,
    a: &Book,
    approver: Option<&str>,
) -> Api<()> {
    let processor = setting(c, "processor", "auto")?;
    let Some(cache) = identity(e, a, &processor) else {
        return Err(CONFLICT);
    };
    let pair = editions::binding_rev(c, user, &e.id)?;
    let fresh = c
        .prepare(
            "SELECT 1 FROM reader_maps m WHERE user=? AND ebook=? AND item=? AND pair=?
            AND ebook_generation=? AND audio_generation=?
            AND EXISTS(SELECT 1 FROM bound_cues WHERE job=m.id)",
        )?
        .exists(params![
            user,
            e.id,
            a.id,
            pair,
            recording(&e.tracks),
            recording(&a.tracks)
        ])?;
    if !fresh && let Some(task) = completed(c, &cache, &processor, e, a)? {
        register(c, key, &task, pair, approver)?;
        bind(c, key, &task, pair)?;
        return Ok(());
    }
    let task=c.query_row("SELECT t.task FROM timing_tasks t JOIN work w ON w.id=t.task
        WHERE t.cache=? AND w.state IN ('running','waiting') ORDER BY w.state='running' DESC LIMIT 1",
        [&cache],|r|r.get::<_,String>(0)).optional()?;
    let task = if let Some(task) = task {
        task
    } else {
        let task = id();
        c.execute(
            "INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated)
            VALUES(?,?,?,?,'timing','waiting',0,0,?)",
            params![task, user, a.id, e.id, now()],
        )?;
        c.execute(
            "INSERT INTO timing_tasks VALUES(?,?,?)",
            params![task, cache, processor],
        )?;
        task
    };
    register(c, key, &task, pair, approver)?;
    enroll(c, &task)?;
    Ok(())
}

// A paused demand can outlive its worker, including an entire successful
// computation for another reader. Keep the original job ID on resumption.
pub(super) fn resume(
    c: &Connection,
    key: &str,
    user: &str,
    e: &Book,
    a: &Book,
    approver: &str,
) -> Api<()> {
    let Some((task, pair, cache, processor, state)) = c
        .query_row(
            "SELECT d.task,d.pair,t.cache,t.processor,w.state
          FROM analysis_demand d JOIN timing_tasks t ON t.task=d.task JOIN work w ON w.id=t.task
          WHERE d.job=?",
            [key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?
    else {
        // Legacy interrupted jobs keep their original checkpoint and matcher.
        return Ok(());
    };
    if pair != editions::binding_rev(c, user, &e.id)?
        || identity(e, a, &processor).as_deref() != Some(&cache)
    {
        return Err(CONFLICT);
    }
    c.execute(
        "UPDATE analysis_demand SET approver=? WHERE job=?",
        params![approver, key],
    )?;
    if state == "ready" || state == "failed" {
        if let Some(done) = completed(c, &cache, &processor, e, a)?
            && (state == "ready" || c
                .prepare("SELECT 1 FROM work WHERE id=? AND updated>(SELECT updated FROM work WHERE id=?)")?
                .exists(params![done, task])?)
        {
            c.execute(
                "UPDATE analysis_demand SET task=? WHERE job=?",
                params![done, key],
            )?;
            bind(c, key, &done, pair)?;
            return Ok(());
        }
        if state == "ready" {
            return Err(CONFLICT);
        }
        // A retry may already be running on behalf of another demand.
        if let Some(active) = c
            .query_row(
                "SELECT t.task FROM timing_tasks t JOIN work w ON w.id=t.task
            WHERE t.cache=? AND w.state IN ('running','waiting') LIMIT 1",
                [cache],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            c.execute(
                "UPDATE analysis_demand SET task=? WHERE job=?",
                params![active, key],
            )?;
            enroll(c, &active)?;
            return Ok(());
        }
        c.execute("UPDATE work SET state='waiting' WHERE id=?", [&task])?;
    } else if state == "mismatch" {
        c.execute(
            "UPDATE work SET state='mismatch',updated=? WHERE id=?",
            params![now(), key],
        )?;
    }
    enroll(c, &task)?;
    Ok(())
}

// A new shared companion may be introduced even when automatic analysis is
// off. Reuse requires no model work, and creates only the new reader's handle.
pub(in crate::http::web) fn bind_cached(c: &Connection) -> Api<()> {
    if !c.table_exists(None, "pending_timings")?
        || !c.prepare("SELECT 1 FROM pending_timings")?.exists([])?
    {
        return Ok(());
    }
    // A split and new join can restore the same edition IDs with a new
    // revision. Do not let an abandoned paused job block this pair.
    c.execute(
        "UPDATE work SET state='canceled',claim='',updated=? WHERE kind='align'
        AND state IN ('queued','running','paused','requested','stopping')
        AND EXISTS(SELECT 1 FROM analysis_demand d JOIN pending_timings p
          ON p.user=work.owner AND p.ebook=work.ebook AND p.audio=work.item
          WHERE d.job=work.id AND d.pair<>coalesce((SELECT rev FROM native_versions
            WHERE kind='pair' AND user=p.user AND item=p.ebook),0))",
        [now()],
    )?;
    // Only inspect pairs that changed. A cache hit on a different reader's
    // upload must not generate a new activity on an unchanged private pair.
    let ready = c
        .prepare("SELECT 1 FROM work WHERE kind IN ('align','timing') AND state='ready'")?
        .exists([])?;
    let mut q = c.prepare(
        "SELECT j.user,j.ebook,j.audio FROM pending_timings p JOIN joined_books j USING(user,ebook,audio)
        JOIN users u ON u.id=j.user AND u.active
        LEFT JOIN native_versions v ON v.kind='pair' AND v.user=j.user AND v.item=j.ebook
        WHERE ?1 AND NOT EXISTS(SELECT 1 FROM reader_analysis w LEFT JOIN analysis_demand d ON d.job=w.id
            WHERE w.user=j.user AND w.ebook=j.ebook AND w.item=j.audio AND w.state<>'ready'
            AND (d.job IS NULL OR d.pair=coalesce(v.rev,0)))
        AND NOT EXISTS(SELECT 1 FROM reader_maps m WHERE m.user=j.user AND m.item=j.audio AND m.ebook=j.ebook
            AND m.pair=coalesce(v.rev,0) AND EXISTS(SELECT 1 FROM bound_cues WHERE job=m.id))",
    )?;
    let candidates = q
        .query_map([ready], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    c.execute(
        "DELETE FROM pending_timings AS p WHERE EXISTS(SELECT 1 FROM joined_books j
        WHERE j.user=p.user AND j.ebook=p.ebook AND j.audio=p.audio)",
        [],
    )?;
    let processor = setting(c, "processor", "auto")?;
    for (user, ebook, audio) in candidates {
        let e = book(c, &user, &ebook)?;
        let a = book(c, &user, &audio)?;
        let Some(cache) = identity(&e, &a, &processor) else {
            continue;
        };
        let Some(task) = completed(c, &cache, &processor, &e, &a)? else {
            continue;
        };
        let pair = editions::binding_rev(c, &user, &ebook)?;
        let key = id();
        c.execute("INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated,progress,auto)
          VALUES(?,?,?,?,'align','ready',0,0,?,100,1)",params![key,user,audio,ebook,now()])?;
        register(c, &key, &task, pair, None)?;
        // Already ready, so binding does not increment a second control revision.
        bind(c, &key, &task, pair)?;
    }
    Ok(())
}

pub(super) fn automatic(c: &Connection) -> Api<()> {
    if setting(c, "auto", "no")? != "yes" {
        return Ok(());
    }
    let Some((user,ebook,audio))=c.query_row("SELECT j.user,j.ebook,j.audio FROM joined_books j
        JOIN users u ON u.id=j.user AND u.active
        LEFT JOIN analysis_turns l ON l.user=j.user
        WHERE NOT EXISTS(SELECT 1 FROM reader_analysis w WHERE w.user=j.user AND w.item=j.audio AND w.ebook=j.ebook
            AND w.state<>'ready')
        AND NOT EXISTS(SELECT 1 FROM work w WHERE w.kind='align' AND w.item=j.audio AND w.ebook=j.ebook
            AND w.state IN ('failed','mismatch','requested'))
        AND NOT EXISTS(SELECT 1 FROM reader_maps m WHERE m.user=j.user AND m.item=j.audio AND m.ebook=j.ebook
          AND m.pair=coalesce((SELECT rev FROM native_versions WHERE kind='pair' AND user=j.user AND item=j.ebook),0)
          AND EXISTS(SELECT 1 FROM bound_cues WHERE job=m.id))
        ORDER BY coalesce(l.enqueued,0),j.user,j.audio LIMIT 1",[],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()? else {return Ok(())};
    let key = id();
    let e = book(c, &user, &ebook)?;
    let a = book(c, &user, &audio)?;
    c.execute(
        "INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated,auto)
        VALUES(?,?,?,?,'align','queued',0,0,?,1)",
        params![key, user, audio, ebook, now()],
    )?;
    c.execute("INSERT INTO analysis_turns(user,enqueued) VALUES(?,(SELECT coalesce(max(enqueued),0)+1 FROM analysis_turns))
        ON CONFLICT(user) DO UPDATE SET enqueued=excluded.enqueued",[&user])?;
    attach(c, &key, &user, &e, &a, None)
}

pub(super) fn enroll(c: &Connection, task: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE work SET state='running',claim=t.claim,note='',updated=?
        FROM work t WHERE t.id=? AND t.state='running' AND work.state='queued'
        AND work.id IN(SELECT id FROM authorized_work WHERE task=t.id)",
        params![now(), task],
    )?;
    Ok(())
}

pub(super) fn checkpoint(c: &Connection, task: &str, claim: &str) -> rusqlite::Result<()> {
    c.execute("UPDATE work SET state='canceled',claim='',updated=? WHERE kind='align' AND claim=? AND state='running'
        AND NOT EXISTS(SELECT 1 FROM authorized_work v WHERE v.id=work.id)",params![now(),claim])?;
    c.execute("UPDATE work SET progress=t.progress,cursor=t.cursor,seconds=t.seconds,processor=t.processor,updated=t.updated
        FROM work t WHERE t.id=? AND t.claim=? AND work.claim=t.claim AND work.state='running'
        AND work.id IN(SELECT id FROM authorized_work WHERE task=t.id)",params![task,claim])?;
    Ok(())
}

pub(super) fn claim(c: &Connection, job: &str, claim: &str) -> Result<String> {
    let task = c
        .query_row("SELECT task FROM analysis_demand WHERE job=?", [job], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    c.execute("INSERT INTO analysis_turns(user,scheduled) SELECT owner,? FROM work WHERE id=? AND kind='align'
        ON CONFLICT(user) DO UPDATE SET scheduled=excluded.scheduled",params![now(),job])?;
    let Some(task) = task else {
        return Ok(job.to_owned());
    };
    // Read the media using a currently eligible demand, even on a retry
    // after the original supplier withdrew or lost access.
    c.execute("UPDATE work SET owner=w.owner,item=w.item,ebook=w.ebook,claim=?,state='running',note='',updated=?
        FROM work w WHERE w.id=? AND work.id=? AND work.state IN ('waiting','failed')",
        params![claim,now(),job,task])?;
    enroll(c, &task)?;
    Ok(task)
}

// The supplier may lose access in the short interval after the claim. Never
// start the model against missing or changed inputs. Requeue any other
// eligible claims so that the next dispatch can use their authorized files.
pub(super) fn matches(c: &Connection, task: &str, e: &Book, a: &Book) -> Result<bool> {
    let (cache, processor) = c.query_row(
        "SELECT cache,processor FROM timing_tasks WHERE task=?",
        [task],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )?;
    Ok(identity(e, a, &processor).as_deref() == Some(&cache))
}

pub(super) fn finish(
    c: &Connection,
    task: &str,
    claim: &str,
    state: &str,
    note: &str,
) -> Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    if !tx
        .prepare("SELECT 1 FROM work WHERE id=? AND claim=? AND state='running'")?
        .exists(params![task, claim])?
    {
        return Ok(());
    }
    let (cache, processor) = tx.query_row(
        "SELECT cache,processor FROM timing_tasks WHERE task=?",
        [task],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )?;
    let mut eligible = vec![];
    {
        let mut q = tx.prepare(
            "SELECT v.id,v.owner,v.ebook,v.item,d.pair FROM authorized_work v
            JOIN analysis_demand d ON d.job=v.id JOIN work w ON w.id=v.id
            WHERE v.task=? AND w.state='running' AND w.claim=?",
        )?;
        let mut rows = q.query(params![task, claim])?;
        while let Some(r) = rows.next()? {
            let user = r.get::<_, String>(1)?;
            let e = book(&tx, &user, &r.get::<_, String>(2)?);
            let a = book(&tx, &user, &r.get::<_, String>(3)?);
            if let (Ok(e), Ok(a)) = (e, a)
                && identity(&e, &a, &processor).as_deref() == Some(&cache)
            {
                eligible.push((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(4)?,
                    recording(&e.tracks),
                    recording(&a.tracks),
                ));
            }
        }
    }
    // Only align::run can mark a result ready. It has already checked match
    // distribution, speech coverage and minimum support for native anchors.
    let state = match (state, eligible.first()) {
        (_, None) | ("queued", _) => "waiting",
        ("ready", Some((_, _, ebook, audio))) => {
            let usable = tx
                .prepare(
                    "SELECT 1 FROM native_maps m WHERE m.job=? AND m.ebook_generation=?
                AND m.audio_generation=? AND EXISTS(SELECT 1 FROM native_cues WHERE job=m.job)",
                )?
                .exists(params![task, ebook, audio])?;
            if usable { "ready" } else { "mismatch" }
        }
        _ => state,
    };
    tx.execute(
        "UPDATE work SET state=?,claim='',updated=? WHERE id=?",
        params![state, now(), task],
    )?;
    for (job, pair, _, _) in eligible {
        if state == "ready" {
            bind(&tx, &job, task, pair)?;
        } else {
            let next = if state == "waiting" { "queued" } else { state };
            tx.execute(
                "UPDATE work SET state=?,claim='',note=?,updated=? WHERE id=?",
                params![next, note, now(), job],
            )?;
        }
    }
    // A changed pair or revoked permission only drops its own demand.
    tx.execute("UPDATE work SET state='canceled',claim='',updated=? WHERE kind='align' AND state='running' AND claim=?",
        params![now(),claim])?;
    if state == "waiting" {
        tx.execute("UPDATE work SET state='canceled' WHERE id=? AND NOT EXISTS(
          SELECT 1 FROM analysis_demand d JOIN work w ON w.id=d.job WHERE d.task=work.id AND w.state IN ('queued','paused'))",[task])?;
    }
    if state == "ready" {
        // Include the current shared audience if a promotion happened while
        // the model was busy. Never enumerate other editions by hash.
        tx.execute(
            "INSERT OR IGNORE INTO pending_timings SELECT j.user,j.ebook,j.audio
            FROM joined_books j JOIN work w ON w.item=j.audio AND w.ebook=j.ebook
            JOIN analysis_demand d ON d.job=w.id WHERE d.task=? AND w.state='ready'",
            [task],
        )?;
        bind_cached(&tx).map_err(|_| anyhow::anyhow!("Binding completed analysis"))?;
    }
    tx.commit()?;
    Ok(())
}
