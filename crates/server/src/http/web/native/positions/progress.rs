//! Manual status changes never accept coordinates or invoke automatic following.
//! The native and browser callers both own an immediate transaction.
use super::*;

pub(in crate::http::web) fn apply(
    c: &Connection,
    u: &User,
    b: &Book,
    f: &Value,
    base: i64,
) -> Api<Value> {
    let both = f["both"].as_bool().ok_or(BAD)?;
    let finished = match f["action"].as_str() {
        Some("finish") => Some(true),
        Some("unfinished") => Some(false),
        Some("reset") => None,
        _ => return Err(BAD),
    };
    if f["generation"] != recording(&b.tracks)
        || f["pairRevision"] != editions::pair_rev(c, &u.id, &b.id)?
    {
        return Err(CONFLICT);
    }
    let p = place(c, u, b)?;
    check(base, p.revision)?;
    if let Some(m) = other(c, u, b)? {
        let (e, a) = pair(b, &m);
        let mp = place(c, u, &m)?;
        let prior = mp.revision;
        if (!f["other"].is_null() && f["other"] != m.id)
            || f["otherGeneration"] != recording(&m.tracks)
            || f["otherBase"] != prior
            || blocked(c, u, e, a)?
        {
            return Err(CONFLICT);
        }
        // Rebind only an existing, verified tie. Never infer one from nearby
        // coordinates or the reader's current follow preference.
        let tie = if finished.is_some() {
            let mode = catalog::follow(c, u, e, a)?.0;
            let (map, tied) = catalog::map_and_tie(c, u, e, a, &mode)?;
            map.filter(|_| tied)
        } else {
            None
        };
        change(c, u, b, p, finished)?;
        if both {
            change(c, u, &m, mp, finished)?;
        }
        if let Some(map) = tie {
            previous::tie(c, u, e, a, &map)?;
        }
        receipt(c, u, b, &m, prior)
    } else {
        if both
            || !f["other"].is_null()
            || !f["otherGeneration"].is_null()
            || !f["otherBase"].is_null()
            || blocked(c, u, b, b)?
        {
            return Err(CONFLICT);
        }
        change(c, u, b, p, finished)?;
        let saved = current(c, u, b)?;
        Ok(
            json!({"revision":saved["revision"],"place":saved,"tied":false,
            "previous":null,"otherPrevious":null}),
        )
    }
}

fn change(c: &Connection, u: &User, b: &Book, mut p: Place, finished: Option<bool>) -> Api<()> {
    let prior = p.revision;
    let anchor = if let Some(finished) = finished {
        // A paired mark may include an already-completed edition. In
        // particular, leave a natural finish and its replay behavior alone.
        if p.finished == finished {
            return Ok(());
        }
        p.finished = finished;
        p.manual = finished;
        c.execute(
            "UPDATE native_way_back SET revision=? WHERE user=? AND item=? AND revision=?",
            params![prior + 1, u.id, b.id, prior],
        )?;
        // The first linear chapter may follow non-linear front matter. Its
        // raw index alone is not a reading position on an untouched book.
        (prior == 0 && b.kind == "epub")
            .then(|| json!({"reset":true,"generation":recording(&b.tracks)}))
    } else {
        // Neither a legacy undo nor restoring a companion's previous place
        // may bring a reset location back. Bookmarks are independent.
        c.execute(
            "DELETE FROM native_tie WHERE user=?1 AND ?2 IN (ebook,audio)",
            params![u.id, b.id],
        )?;
        c.execute(
            "DELETE FROM native_way_back WHERE user=?1 AND ?2 IN (item,other)",
            params![u.id, b.id],
        )?;
        c.execute(
            "DELETE FROM native_previous WHERE user=?1 AND ?2 IN (item,other)",
            params![u.id, b.id],
        )?;
        p = Place::default();
        Some(json!({"reset":true,"generation":recording(&b.tracks)}))
    };
    // A stored web spine can be non-linear. Never round-trip it through
    // the native reading order, or normalize an imported listening time.
    if b.kind == "epub" && (prior == 0 || finished.is_none()) {
        p.spine = profiles::raw(c, b, 0)? as usize;
    }
    p.revision = prior + 1;
    p.updated = now();
    write(c, u, b, &p, anchor.as_ref(), false)
}
