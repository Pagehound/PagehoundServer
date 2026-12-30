//! A derived place can move repeatedly while the last direct one stays put.
//! These operations run under the same writer as both accepted places.
use super::*;

pub(super) fn tie(c: &Connection, u: &User, e: &Book, a: &Book, map: &str) -> Api<()> {
    // The source can already have moved several times through a gap when
    // the companion finally gives way. Keep the actual spots of the tie.
    let reading = current(c, u, e)?;
    let listening = current(c, u, a)?;
    c.execute(
        "INSERT OR REPLACE INTO native_tie(user,ebook,audio,reading,listening,map,pair,positions)
         VALUES(?,?,?,?,?,?,?,?)",
        params![
            u.id,
            e.id,
            a.id,
            reading["revision"].as_i64(),
            listening["revision"].as_i64(),
            map,
            editions::binding_rev(c, &u.id, &e.id)?,
            json!({"epub":reading,"audio":listening}).to_string()
        ],
    )?;
    Ok(())
}

// Capture the first position, including an untouched baseline. Only a
// completion will make that baseline a useful return destination.
pub(super) fn displace(c: &Connection, u: &User, b: &Book, mate: &Book, target: &Value) -> Api<()> {
    let before = current(c, u, b)?;
    if b.kind == "epub" && before["spine"].is_null() {
        return Err(CONFLICT);
    }
    let base = before["revision"].as_i64().ok_or(CONFLICT)?;
    let next = set(c, u, b, target, false)?;
    if next == base {
        return Ok(());
    }
    let (e, a) = pair(b, mate);
    let pair_rev = editions::binding_rev(c, &u.id, &e.id)?;
    let generation = recording(&b.tracks);
    let other_generation = recording(&mate.tracks);
    // Only keep the note if the previous follow still owns this side.
    if c.execute(
        "UPDATE native_way_back SET revision=? WHERE user=? AND item=? AND other=?
         AND generation=? AND other_generation=? AND pair=? AND revision=?",
        params![
            next,
            u.id,
            b.id,
            mate.id,
            generation,
            other_generation,
            pair_rev,
            base
        ],
    )? == 1
    {
        return Ok(());
    }
    let tied = c
        .query_row(
            "SELECT t.positions,t.map FROM native_tie t JOIN native_maps m ON m.job=t.map AND m.pair=t.pair
             WHERE t.user=? AND t.ebook=? AND t.audio=? AND t.pair=? AND m.ebook_generation=?
             AND m.audio_generation=? AND (CASE WHEN ? THEN t.reading ELSE t.listening END)=?
             AND t.positions IS NOT NULL",
            params![u.id, e.id, a.id, pair_rev, recording(&e.tracks), recording(&a.tracks), b.kind == "epub", base],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let (companion, map) = if let Some((data, map)) = tied {
        let places: Value = serde_json::from_str(&data).map_err(|_| CONFLICT)?;
        (Some(places[&mate.kind].to_string()), Some(map))
    } else {
        (None, None)
    };
    c.execute(
        "INSERT OR REPLACE INTO native_way_back VALUES(?,?,?,?,?,?,?,?,?,?)",
        params![
            u.id,
            b.id,
            mate.id,
            generation,
            other_generation,
            pair_rev,
            next,
            before.to_string(),
            companion,
            map
        ],
    )?;
    Ok(())
}

pub(in crate::http::web::native) fn read(
    c: &Connection,
    u: &User,
    b: &Book,
    mate: &Book,
    now: &Value,
    map: Option<&str>,
) -> Api<Value> {
    let (e, a) = pair(b, mate);
    let row = c
        .query_row(
            "SELECT before,companion,map FROM native_way_back WHERE user=? AND item=? AND other=?
             AND generation=? AND other_generation=? AND pair=?
             AND (revision=? OR (? AND before->>'revision'>0))",
            params![
                u.id,
                b.id,
                mate.id,
                recording(&b.tracks),
                recording(&mate.tracks),
                editions::binding_rev(c, &u.id, &e.id)?,
                now["revision"].as_i64(),
                b.kind == "audio"
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((before, companion, tied_map)) = row else {
        return Ok(Value::Null);
    };
    let original: Value = serde_json::from_str(&before).map_err(|_| CONFLICT)?;
    if (original["revision"] == 0 && now["finished"] != true)
        || same_place(&original, now)
        || (b.kind == "epub" && original["spine"].is_null())
        || blocked(c, u, e, a)?
    {
        return Ok(Value::Null);
    }
    let other: Option<Value> = companion
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| CONFLICT)?;
    Ok(json!({"place":original,"otherPlace":other,
        "tied":map.is_some() && map == tied_map.as_deref()}))
}

pub(super) fn restore(c: &Connection, u: &User, b: &Book, old: &Value, f: &Value) -> Api<Value> {
    let mate = other(c, u, b)?.ok_or(CONFLICT)?;
    let (e, a) = pair(b, &mate);
    let prior = place(c, u, &mate)?.revision;
    let (mode, follow_revision) = catalog::follow(c, u, e, a)?;
    if blocked(c, u, e, a)?
        || f["otherGeneration"] != recording(&mate.tracks)
        || f["otherBase"] != prior
        || f["pairRevision"] != editions::pair_rev(c, &u.id, &b.id)?
        || f["followRevision"] != follow_revision
    {
        return Err(CONFLICT);
    }
    let map = catalog::map_id(c, u, e, a)?.filter(|_| u.download);
    if let Some(expected) = f["mapId"].as_str().filter(|id| !id.is_empty())
        && map.as_deref() != Some(expected)
    {
        return Err(CONFLICT);
    }
    let map = map.filter(|_| mode != "apart");
    let note = read(c, u, b, &mate, old, map.as_deref())?;
    if note.is_null() || f["previousRevision"] != note["place"]["revision"] {
        return Err(CONFLICT);
    }
    // The client can preview coordinates offline. Only the saved copy is
    // authoritative, and restoring it must never create playback history.
    set(c, u, b, &note["place"], false)?;
    if let Some(target) = note.get("otherPlace").filter(|v| !v.is_null()) {
        displace(c, u, &mate, b, target)?;
    }
    c.execute(
        "DELETE FROM native_way_back WHERE user=? AND item=?",
        params![u.id, b.id],
    )?;
    c.execute(
        "DELETE FROM native_tie WHERE user=? AND ebook=? AND audio=?",
        params![u.id, e.id, a.id],
    )?;
    if note["tied"] == true
        && let Some(id) = map
        && f["mapId"] == id
    {
        tie(c, u, e, a, &id)?;
    }
    receipt(c, u, b, &mate, prior)
}
