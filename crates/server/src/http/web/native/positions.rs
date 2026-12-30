//! All callers already own the SQLite writer. Never turn a derived position
//! into a direct observation, or a comparison/import into playback history.
use super::*;
use catalog::{current, pair};
use change::{check, coordinates};
pub(super) mod previous;
mod progress;
pub(in crate::http::web) use progress::apply as progress;

fn same_place(a: &Value, b: &Value) -> bool {
    (a["manual"] == true) == (b["manual"] == true)
        && ["seconds", "spine", "paragraph", "finished", "anchor"]
            .iter()
            .all(|field| a[*field] == b[*field])
}

fn set(c: &Connection, u: &User, b: &Book, target: &Value, history: bool) -> Api<i64> {
    let before = current(c, u, b)?;
    let base = before["revision"].as_i64().ok_or(CONFLICT)?;
    if same_place(&before, target) {
        return Ok(base);
    }
    let mut p = Place {
        revision: base + 1,
        updated: now(),
        finished: target["finished"].as_bool().ok_or(BAD)?,
        manual: target["manual"] == true,
        ..Default::default()
    };
    if b.kind == "audio" {
        p.seconds = normalized(target["seconds"].as_f64().ok_or(BAD)?, b.duration())?;
    } else {
        p.spine = profiles::raw(c, b, target["spine"].as_i64().ok_or(BAD)?)? as usize;
        p.paragraph = target["paragraph"].as_u64().ok_or(BAD)? as usize;
    }
    write(c, u, b, &p, Some(&target["anchor"]), history)?;
    Ok(p.revision)
}

fn write(
    c: &Connection,
    u: &User,
    b: &Book,
    p: &Place,
    anchor: Option<&Value>,
    history: bool,
) -> Api<()> {
    if b.kind == "audio" {
        c.execute("INSERT INTO places(user,item,seconds,revision,started,updated,finished,finished_at) VALUES(?1,?2,?3,?4,?5,?5,?6,?7)
            ON CONFLICT(user,item) DO UPDATE SET seconds=excluded.seconds,revision=excluded.revision,updated=excluded.updated,
            finished=excluded.finished,finished_at=excluded.finished_at,hidden=?8",
            params![u.id,b.id,p.seconds,p.revision,p.updated,p.finished,p.finished.then_some(p.updated),p.hidden])?;
        if history {
            c.execute(
                "INSERT INTO events(user,item,revision,seconds,updated) VALUES(?,?,?,?,?)",
                params![u.id, b.id, p.revision, p.seconds, p.updated],
            )?;
        }
    } else {
        c.execute("INSERT INTO reading VALUES(?,?,?,?,?,?,?) ON CONFLICT(user,item) DO UPDATE SET spine=excluded.spine,paragraph=excluded.paragraph,
            revision=excluded.revision,updated=excluded.updated,finished=excluded.finished",params![u.id,b.id,p.spine as i64,p.paragraph as i64,p.revision,p.updated,p.finished])?;
    }
    if let Some(anchor) = anchor {
        c.execute("INSERT INTO native_anchor VALUES(?,?,?,?) ON CONFLICT(user,item) DO UPDATE SET revision=excluded.revision,anchor=excluded.anchor",params![u.id,b.id,p.revision,anchor.to_string()])?;
    } else {
        // A status-only change carries the exact stored anchor, if current.
        // A prior web or listening session may have superseded an older one.
        c.execute(
            "UPDATE native_anchor SET revision=? WHERE user=? AND item=? AND revision=?",
            params![p.revision, u.id, b.id, p.revision - 1],
        )?;
    }
    if p.manual && p.finished {
        c.execute(
            "INSERT OR REPLACE INTO native_manual VALUES(?,?,?)",
            params![u.id, b.id, p.revision],
        )?;
    }
    Ok(())
}

fn migration(c: &Connection, u: &User, b: &Book, m: &Book, f: &Value, revision: i64) -> Api<()> {
    let (e, a) = pair(b, m);
    check(
        f["pairRevision"].as_i64().ok_or(CONFLICT)?,
        editions::pair_rev(c, &u.id, &b.id)?,
    )?;
    let pair = editions::binding_rev(c, &u.id, &e.id)?;
    if f["hold"] == true {
        if c.execute(
            "INSERT OR IGNORE INTO native_migration VALUES(?,?,?,?,?,?,?)",
            params![u.id, e.id, a.id, b.id, revision, pair,f["id"].as_str()],
        )? != 1
        {
            return Err(CONFLICT);
        }
    } else if let Some((first, version, joined, hold)) = c
        .query_row(
            "SELECT first,revision,pair,hold_id FROM native_migration WHERE user=? AND ebook=? AND audio=?",
            params![u.id, e.id, a.id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?
    {
        if first != m.id || f["holdId"] != hold
            || (f["action"] != "replace" && version != place(c, u, m)?.revision)
            || joined != pair
        {
            return Err(CONFLICT);
        }
        c.execute(
            "DELETE FROM native_migration WHERE user=? AND ebook=? AND audio=?",
            params![u.id, e.id, a.id],
        )?;
    } else if !f["holdId"].is_null() {
        // A deferred second write cannot complete a hold that was abandoned.
        return Err(CONFLICT);
    }
    c.execute(
        "DELETE FROM native_tie WHERE user=? AND ebook=? AND audio=?",
        params![u.id, e.id, a.id],
    )?;
    Ok(())
}

pub(super) fn apply(
    c: &Connection,
    u: &User,
    b: &Book,
    f: &Value,
    kind: &str,
    base: i64,
) -> Api<Value> {
    let old = current(c, u, b)?;
    check(base, old["revision"].as_i64().ok_or(CONFLICT)?)?;
    if kind == "resolve" {
        resolve(
            c,
            u,
            b,
            base,
            f["held"].as_str().ok_or(BAD)?,
            f["heldRevision"].as_i64().ok_or(CONFLICT)?,
            f["choice"].as_str().ok_or(BAD)?,
        )?;
        return Ok(json!({"revision":place(c,u,b)?.revision,"place":current(c,u,b)?}));
    }
    let action = f["action"].as_str().unwrap_or_default();
    let import = kind == "import";
    if !import && action == "restore" {
        return previous::restore(c, u, b, &old, f);
    }
    if import && action == "release" {
        let m = other(c, u, b)?.ok_or(CONFLICT)?;
        let (e, a) = pair(b, &m);
        check(
            f["pairRevision"].as_i64().ok_or(CONFLICT)?,
            editions::pair_rev(c, &u.id, &b.id)?,
        )?;
        check(
            f["otherBase"].as_i64().ok_or(CONFLICT)?,
            place(c, u, &m)?.revision,
        )?;
        if f["otherGeneration"] != recording(&m.tracks) {
            return Err(CONFLICT);
        }
        if c.execute(
            "DELETE FROM native_migration WHERE user=? AND ebook=? AND audio=? AND hold_id=?",
            params![u.id, e.id, a.id, f["holdId"].as_str().ok_or(CONFLICT)?],
        )? != 1
        {
            return Err(CONFLICT);
        }
        return Ok(json!({"revision":base,"place":old,"migrationHold":null}));
    }
    if (import || kind == "place") && f.get("pairRevision").is_some() {
        check(
            f["pairRevision"].as_i64().ok_or(CONFLICT)?,
            editions::pair_rev(c, &u.id, &b.id)?,
        )?;
    }
    if import && action == "replace" {
        if f["confirmed"] != true {
            return Err(CONFLICT);
        }
        if let Some(m) = other(c, u, b)? {
            check(
                f["otherBase"].as_i64().ok_or(CONFLICT)?,
                place(c, u, &m)?.revision,
            )?;
            if f["otherGeneration"] != recording(&m.tracks) {
                return Err(CONFLICT);
            }
        }
    } else if import && base != 0 {
        return Err(CONFLICT);
    }
    let (sec, spine, para, anchor) = coordinates(b, f)?;
    let finished = f["finished"].as_bool().unwrap_or(false);
    let mut target = json!({"seconds":sec,"spine":spine,"paragraph":para,"finished":finished,"anchor":serde_json::from_str::<Value>(&anchor).map_err(|_|BAD)?});
    let explicit = matches!(action, "finish" | "reset") && !import;
    if explicit {
        mark(&mut target, b, action == "finish");
    }
    let revision = set(c, u, b, &target, !import)?;
    let mut result = json!({"revision":revision});
    if let Some(m) = other(c, u, b)? {
        let before = current(c, u, &m)?;
        let prior = before["revision"].as_i64().ok_or(CONFLICT)?;
        let (e, a) = pair(b, &m);
        if import || explicit {
            c.execute(
                "DELETE FROM native_way_back WHERE user=? AND item IN (?,?)",
                params![u.id, b.id, m.id],
            )?;
        }
        if import {
            migration(c, u, b, &m, f, revision)?;
            result["migrationHold"] = if f["hold"] == true {
                json!({"id":f["id"],"first":b.id})
            } else {
                Value::Null
            };
        } else {
            check(
                f["pairRevision"].as_i64().ok_or(CONFLICT)?,
                editions::pair_rev(c, &u.id, &b.id)?,
            )?;
            check(f["otherBase"].as_i64().ok_or(CONFLICT)?, prior)?;
            if explicit {
                if blocked(c, u, e, a)? {
                    return Err(CONFLICT);
                }
                let mut next = before.clone();
                mark(&mut next, &m, action == "finish");
                let after = set(c, u, &m, &next, false)?;
                if after != prior {
                    c.execute(
                        "INSERT OR REPLACE INTO native_previous VALUES(?,?,?,?,?,?)",
                        params![u.id, b.id, revision, m.id, after, before.to_string()],
                    )?;
                }
                c.execute(
                    "DELETE FROM native_tie WHERE user=? AND ebook=? AND audio=?",
                    params![u.id, e.id, a.id],
                )?;
            } else if action == "undo" {
                if blocked(c, u, e, a)? {
                    return Err(CONFLICT);
                }
                if let Some(data)=c.query_row("SELECT before FROM native_previous WHERE user=? AND item=? AND revision=? AND other=? AND other_revision=?",
                    params![u.id,b.id,base,m.id,prior],|r|r.get::<_,String>(0)).optional()?{
                    set(c,u,&m,&serde_json::from_str(&data).map_err(|_|CONFLICT)?,false)?;
                }
                c.execute(
                    "DELETE FROM native_previous WHERE user=? AND item=?",
                    params![u.id, b.id],
                )?;
            } else if revision != base || f["consent"] == true {
                if f["consent"] == true && b.kind == "epub" {
                    c.execute(
                        "DELETE FROM native_way_back WHERE user=? AND item=?",
                        params![u.id, b.id],
                    )?;
                }
                propagate(c, u, b, &m, base, Some(f))?;
            }
            return receipt(c, u, b, &m, prior);
        }
    } else if f["hold"] == true || !f["holdId"].is_null() || f["consent"] == true {
        return Err(CONFLICT);
    } else if !import {
        result["tied"] = json!(false);
        result["previous"] = Value::Null;
        result["otherPrevious"] = Value::Null;
    }
    result["place"] = current(c, u, b)?;
    Ok(result)
}

fn receipt(c: &Connection, u: &User, b: &Book, mate: &Book, prior: i64) -> Api<Value> {
    // Consent can establish a tie without changing either position.
    let (e, a) = pair(b, mate);
    let (mode, _) = catalog::follow(c, u, e, a)?;
    let (map, tied) = catalog::map_and_tie(c, u, e, a, &mode)?;
    let active = map.as_deref().filter(|_| mode != "apart");
    let source = current(c, u, b)?;
    let other = current(c, u, mate)?;
    let mut result = json!({"revision":source["revision"],"place":source,"tied":tied,
        "previous":previous::read(c,u,b,mate,&source,active)?,
        "otherPrevious":previous::read(c,u,mate,b,&other,active)?});
    if other["revision"] != prior {
        result["otherRevision"] = other["revision"].clone();
        result["otherPlace"] = other;
    }
    Ok(result)
}

fn mark(target: &mut Value, b: &Book, finished: bool) {
    target["manual"] = json!(false);
    target["finished"] = json!(finished);
    if !finished {
        target["spine"] = json!(0);
        target["paragraph"] = json!(0);
        target["seconds"] = json!(0.);
        target["anchor"] = json!({"reset":true,"generation":recording(&b.tracks)});
    } else if b.kind == "audio" {
        target["seconds"] = json!(b.duration());
        target["anchor"] = Value::Null;
    }
}

pub(in crate::http::web) fn blocked(c: &Connection, u: &User, e: &Book, a: &Book) -> Api<bool> {
    Ok(c.prepare("SELECT 1 FROM native_migration WHERE user=?1 AND ebook=?2 AND audio=?3 UNION ALL SELECT 1 FROM native_held WHERE user=?1 AND item=?3")?.exists(params![u.id,e.id,a.id])?)
}

// A preview of a shared place requires the exact pair, map and both
// revisions. A previous tie through an unmatched passage is insufficient.
pub(in crate::http::web) fn tied(
    c: &Connection,
    u: &User,
    e: &Book,
    a: &Book,
    map: &str,
) -> Api<bool> {
    Ok(c.prepare("SELECT 1 FROM native_tie WHERE user=? AND ebook=? AND audio=? AND map=? AND pair=? AND reading=? AND listening=?")?
        .exists(params![u.id,e.id,a.id,map,editions::binding_rev(c,&u.id,&e.id)?,place(c,u,e)?.revision,place(c,u,a)?.revision])?)
}

// The web chooser and accepted moves share the same verified offsets. Never
// infer a position in a gap, a silent preface or closing credits.
fn voice_point(c: &Connection, id: &str, seconds: f64) -> Api<Option<(i64, i64, i64)>> {
    if !seconds.is_finite() || seconds < 0. {
        return Err(BAD);
    }
    let ms = (seconds * 1000.).round() as i64;
    let Some((at,word,part,para))=c.query_row("SELECT ms,word,spine,para FROM bound_cues WHERE job=? AND ms<=? ORDER BY ms DESC LIMIT 1",params![id,ms],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?))).optional()? else{return Ok(None)};
    if at != ms
        && !c
            .prepare("SELECT 1 FROM bound_cues WHERE job=? AND ms>? AND ms<=? AND word<=?")?
            .exists(params![id, at, at + 5000, word + 12])?
    {
        return Ok(None);
    }
    Ok(Some((word, part, para)))
}
pub(in crate::http::web) fn web_cue(
    c: &Connection,
    e: &Book,
    id: &str,
    seconds: f64,
) -> Api<Option<(usize, usize)>> {
    let Some((_, part, para)) = voice_point(c, id, seconds)? else {
        return Ok(None);
    };
    Ok(Some((profiles::raw(c, e, part)? as usize, para as usize)))
}
fn page_time(c: &Connection, source: &Value, id: &str, a: &Book, web: bool) -> Api<Option<f64>> {
    let Some(part) = source["spine"].as_i64() else {
        return Ok(None);
    };
    let at = if let Some(word) = source["anchor"]["word"].as_i64() {
        if source["anchor"].get("version").is_some() && source["anchor"]["version"] != 1 {
            return Ok(None);
        }
        c.query_row(
            "SELECT ms FROM bound_cues WHERE job=? AND spine=? AND word=?",
            params![id, part, word],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    } else if web && source["anchor"].is_null() {
        c.query_row(
            "SELECT ms FROM bound_cues WHERE job=? AND spine=? AND para=? ORDER BY word LIMIT 1",
            params![id, part, source["paragraph"].as_i64()],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    } else {
        None
    };
    Ok(at
        .map(|ms| ms as f64 / 1000.)
        .filter(|&sec| sec >= 0. && a.duration() > 15. && a.duration() - sec >= 15.))
}
pub(in crate::http::web) fn web_page(
    c: &Connection,
    u: &User,
    e: &Book,
    a: &Book,
    id: &str,
) -> Api<Option<f64>> {
    let source = current(c, u, e)?;
    if source["finished"] == true || source["revision"] == 0 {
        return Ok(None);
    }
    page_time(c, &source, id, a, true)
}

fn propagate(
    c: &Connection,
    u: &User,
    b: &Book,
    m: &Book,
    base: i64,
    request: Option<&Value>,
) -> Api<()> {
    let (e, a) = pair(b, m);
    let (mode, follow_revision) = catalog::follow(c, u, e, a)?;
    let consent = request.is_some_and(|f| f["consent"] == true);
    if blocked(c, u, e, a)? || !u.download {
        return if consent { Err(CONFLICT) } else { Ok(()) };
    }
    let source = current(c, u, b)?;
    let mut target = current(c, u, m)?;
    let other_rev = target["revision"].as_i64().ok_or(CONFLICT)?;
    let id = catalog::map_id(c, u, e, a)?;
    if consent && (mode == "apart" || id.is_none()) {
        return Err(CONFLICT);
    }
    if let Some(f) = request {
        let expected = f["mapId"].as_str().filter(|s| !s.is_empty());
        if Some(follow_revision) != f["followRevision"].as_i64() {
            return Err(CONFLICT);
        }
        // The device may still be verifying a replacement. Save the direct
        // observation without letting a map it hasn't accepted move the mate.
        if expected.is_none() && id.is_some() && !consent {
            return Ok(());
        }
        if expected != id.as_deref() {
            return Err(CONFLICT);
        }
    }
    let (reading, listening) = if b.kind == "audio" {
        (other_rev, base)
    } else {
        (base, other_rev)
    };
    let pair_rev = editions::binding_rev(c, &u.id, &e.id)?;
    // Repeated moves of the same source through an unmatched passage are
    // safe only while the destination is still exactly where the tie left it.
    let tied=c.prepare("SELECT 1 FROM native_tie WHERE user=?1 AND ebook=?2 AND audio=?3 AND map=?4 AND pair=?5
         AND ((?6 AND reading=?7 AND listening<=?8) OR (NOT ?6 AND listening=?8 AND reading<=?7))")?
         .exists(params![u.id,e.id,a.id,id,pair_rev,b.kind=="audio",reading,listening])?;
    // A web-only non-linear page cannot be represented in a native return note.
    if m.kind == "epub" && target["spine"].is_null() {
        return if consent { Err(CONFLICT) } else { Ok(()) };
    }
    if target["finished"] == true || (!tied && other_rev != 0 && !consent) {
        return Ok(());
    }
    if source["finished"] == true {
        let mark_read = c
            .prepare("SELECT 1 FROM native_finish WHERE user=? AND mark")?
            .exists([&u.id])?;
        if (b.kind == "audio" && mark_read && (tied || other_rev == 0))
            || (b.kind == "epub" && mode == "together" && id.is_some())
        {
            mark(&mut target, m, true);
            previous::displace(c, u, m, b, &target)?;
        }
        return Ok(());
    }
    if mode == "apart" || mode == "ask" && !consent {
        return Ok(());
    }
    let Some(id) = id else { return Ok(()) };
    if a.duration() <= 15. {
        return Ok(());
    }
    if b.kind == "audio" {
        let Some((word, part, para)) = voice_point(c, &id, source["seconds"].as_f64().ok_or(BAD)?)?
        else {
            return Ok(());
        };
        target["spine"] = json!(part);
        target["paragraph"] = json!(para);
        target["anchor"] = json!({"word":word,"version":1,"generation":recording(&e.tracks)});
    } else {
        let Some(sec) = page_time(c, &source, &id, a, request.is_none())? else {
            return Ok(());
        };
        target["seconds"] = json!(sec);
        target["anchor"] = Value::Null;
    }
    previous::displace(c, u, m, b, &target)?;
    previous::tie(c, u, e, a, &id)
}

// Called only after acceptance under the original web/player base revision.
pub(in crate::http) fn external(
    c: &Connection,
    u: &User,
    b: &Book,
    base: i64,
    next: i64,
) -> Api<()> {
    if next == base {
        return Ok(());
    }
    if b.kind == "audio" {
        let p = place(c, u, b)?;
        if at_end(p.seconds, b.duration()) {
            c.execute("UPDATE places SET finished=1,finished_at=coalesce(finished_at,?) WHERE user=? AND item=?",params![now(),u.id,b.id])?;
        }
    }
    if let Some(m) = other(c, u, b)? {
        propagate(c, u, b, &m, base, None)?;
    }
    Ok(())
}
pub(in crate::http) fn hold(
    c: &Connection,
    u: &User,
    b: &Book,
    seconds: f64,
    source: &str,
    stamp: i64,
) -> Api<()> {
    let different = (place(c, u, b)?.seconds - seconds).abs() >= 0.001;
    // Live requests without a clock arrive here only on their first observation.
    // Clocked sessions advance by session order, never by furthest playback time.
    c.execute("INSERT INTO native_held(id,user,item,seconds,updated,revision,source,client_time)
        SELECT ?1,?2,?3,?4,?5,1,?6,?7
        WHERE (?8 OR EXISTS(SELECT 1 FROM native_held WHERE user=?2 AND item=?3 AND source=?6))
        AND NOT EXISTS(SELECT 1 FROM native_resolved WHERE user=?2 AND item=?3 AND source=?6)
        ON CONFLICT(user,item,source) DO UPDATE SET seconds=excluded.seconds,updated=excluded.updated,
          revision=native_held.revision+1,client_time=excluded.client_time
        WHERE excluded.client_time > native_held.client_time
        OR (excluded.client_time=0 AND native_held.client_time=0)",
        params![id(),u.id,b.id,seconds,now(),source,stamp,different])?;
    Ok(())
}
pub(in crate::http::web) fn resolve(
    c: &Connection,
    u: &User,
    b: &Book,
    base: i64,
    key: &str,
    candidate: i64,
    choice: &str,
) -> Api<()> {
    check(base, place(c, u, b)?.revision)?;
    let (seconds, source) = c
        .query_row(
            "SELECT seconds,source FROM native_held WHERE id=? AND user=? AND item=? AND revision=?",
            params![key, u.id, b.id,candidate],
            |r| Ok((r.get::<_, f64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
        .ok_or(CONFLICT)?;
    match choice {
        "keep" => (),
        "accept" => {
            // Resolving a split chooses only this recording. Do not let a
            // subsequent packet reactivate the previous cross-format tie.
            c.execute(
                "DELETE FROM native_tie WHERE user=? AND audio=?",
                params![u.id, b.id],
            )?;
            let end = at_end(seconds, b.duration());
            set(
                c,
                u,
                b,
                &json!({"seconds":seconds,"spine":0,"paragraph":0,"finished":end,"anchor":null}),
                true,
            )?;
        }
        _ => return Err(BAD),
    }
    c.execute(
        "INSERT INTO native_resolved VALUES(?,?,?)",
        params![u.id, b.id, source],
    )?;
    c.execute("DELETE FROM native_held WHERE id=?", [key])?;
    Ok(())
}
