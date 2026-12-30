use super::*;

pub(super) async fn apply(State(s): State<App>, h: HeaderMap, Json(f): Json<Value>) -> Reply {
    s.request(&h, true, move |c, u| record(c, u, f)).await
}
// Bind responses containing companion state to both the negotiated scope
// and the effective pair *after* the edit. A replay cannot reveal a former
// companion, nor perform the same edit again against its replacement.
fn receipt_hash(c: &Connection, u: &User, f: &Value, kind: &str, key: &str) -> Api<String> {
    let legacy = editions::legacy(c)?;
    let paired = matches!(
        kind,
        "join" | "separate" | "place" | "progress" | "import" | "follow" | "rating" | "analysis"
    );
    let pair = paired
        .then(|| editions::pair_rev(c, &u.id, key))
        .transpose()?;
    let target = match kind {
        "join" | "separate" => f["other"].as_str(),
        "collection" if matches!(f["action"].as_str(), Some("add" | "remove")) => {
            f["member"].as_str()
        }
        _ => None,
    };
    if let Some(id) = target {
        book(c, &u.id, id)?;
    }
    let scope = if paired && editions::suspended(c, &u.id, key)? {
        "change-v2-suspended"
    } else {
        "change-v2"
    };
    Ok(digest(&json!([scope, legacy, pair, f]).to_string()))
}

fn record(c: &Connection, u: &User, f: Value) -> Reply {
    let op = f["id"].as_str().ok_or(BAD)?;
    uuid::Uuid::parse_str(op).map_err(|_| BAD)?;
    let key = f["item"]
        .as_str()
        .filter(|k| !k.is_empty() && k.len() <= 128)
        .ok_or(BAD)?;
    let kind = f["kind"].as_str().ok_or(BAD)?;
    let base = f["base"].as_i64().filter(|n| *n >= 0).ok_or(BAD)?;
    let account = matches!(kind, "collection" | "finishPreference");
    let b = if account {
        None
    } else {
        let b = book(c, &u.id, key)?;
        if f["generation"] != recording(&b.tracks) {
            return Err(CONFLICT);
        }
        if kind == "metadata" {
            metadata::check_edit(c, u, &b, &f)?;
        }
        let paired_progress = kind == "progress" && (f["otherBase"].is_i64() || f["both"] == true);
        if (paired_progress
            || matches!(kind, "import" | "join" | "separate" | "analysis" | "follow"))
            && editions::hidden_pair(c, &u.id, key)?
        {
            return Err(CONFLICT);
        }
        // A direct observation can still be saved on the available
        // edition. Never turn an old two-sided operation into a partial edit.
        if (matches!(kind, "import" | "follow" | "analysis")
            || paired_progress
            || matches!(kind, "place" | "rating")
                && (f["otherBase"].is_i64() || f["consent"] == true))
            && editions::suspended(c, &u.id, key)?
        {
            return Err(CONFLICT);
        }
        // Sharing can change either audience without changing the pair or
        // job revision. Recheck both before applying or replaying a command.
        if matches!(kind, "join" | "separate" | "analysis") {
            let other = if kind == "analysis" {
                let mate = other(c, u, &b)?.ok_or(CONFLICT)?;
                if f["other"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty() && id != mate.id)
                {
                    return Err(CONFLICT);
                }
                mate
            } else {
                book(c, &u.id, f["other"].as_str().ok_or(BAD)?)?
            };
            for (edition, field) in [(&b, "audienceRevision"), (&other, "otherAudienceRevision")] {
                let current = c.query_row(
                    "SELECT coalesce((SELECT revision FROM managed_editions WHERE item=?),0)",
                    [&edition.id],
                    |r| r.get::<_, i64>(0),
                )?;
                if editions::legacy(c)? {
                    if current > 1 {
                        return Err(CONFLICT);
                    }
                } else if libraries::activated(c)? || f.get(field).is_some() {
                    check(f[field].as_i64().ok_or(CONFLICT)?, current)?;
                }
            }
        }
        Some(b)
    };
    if let Some((hash, data)) = c
        .query_row(
            "SELECT digest,response FROM native_receipts WHERE user=? AND operation=?",
            params![u.id, op],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        let fingerprint = receipt_hash(c, u, &f, kind, key)?;
        // Unscoped receipts predate private editions. Honor a pending
        // shared retry only while its original companion is still valid.
        let previous = kind != "progress"
            && hash == digest(&f.to_string())
            && editions::legacy(c)?
            && (!matches!(kind, "place" | "import" | "analysis" | "follow" | "rating")
                || (!editions::suspended(c, &u.id, key)?
                    && f["pairRevision"].as_i64().unwrap_or(0)
                        == editions::pair_rev(c, &u.id, key)?));
        if hash != fingerprint && !previous {
            return Err(CONFLICT);
        }
        return Ok(Json(serde_json::from_str(&data).map_err(|_| CONFLICT)?));
    }
    let reply = match (kind, b) {
        ("finishPreference", _) => {
            if key != u.id {
                return Err(FORBIDDEN);
            }
            check(base, rev(c, "finish", &u.id, "")?)?;
            c.execute("INSERT INTO native_finish VALUES(?,?) ON CONFLICT(user) DO UPDATE SET mark=excluded.mark",params![u.id,f["markRead"].as_bool().ok_or(BAD)?])?;
            json!({"revision":rev(c,"finish",&u.id,"")?})
        }
        ("collection", _) => collection(c, u, key, &f, base)?,
        (_, Some(b)) => edit(c, u, &b, &f, kind, base)?,
        _ => return Err(BAD),
    };
    c.execute(
        "INSERT INTO native_receipts VALUES(?,?,?,?)",
        params![
            u.id,
            op,
            receipt_hash(c, u, &f, kind, key)?,
            reply.to_string()
        ],
    )?;
    if kind != "place" || reply["revision"] != base || f["consent"] == true {
        sessions::record(c, &u.login)?;
    }
    Ok(Json(reply))
}

pub(super) fn check(base: i64, current: i64) -> Api<()> {
    if base != current {
        Err(CONFLICT)
    } else {
        Ok(())
    }
}
fn edit(c: &Connection, u: &User, b: &Book, f: &Value, kind: &str, base: i64) -> Api<Value> {
    if kind == "progress" {
        return positions::progress(c, u, b, f, base);
    }
    let pair_rev = editions::pair_rev(c, &u.id, &b.id)?;
    if matches!(kind, "analysis" | "follow" | "rating") {
        check(f["pairRevision"].as_i64().ok_or(CONFLICT)?, pair_rev)?;
    }
    if let Some(expected) = f["otherGeneration"].as_str().filter(|s| !s.is_empty()) {
        let mate = if kind == "join" {
            book(c, &u.id, f["other"].as_str().ok_or(BAD)?)?
        } else {
            other(c, u, b)?.ok_or(CONFLICT)?
        };
        if recording(&mate.tracks) != expected {
            return Err(CONFLICT);
        }
    }
    match kind {
        "join" | "separate" => {
            let mate = f["other"].as_str().ok_or(BAD)?;
            check(base, pair_rev)?;
            check(
                f["otherBase"].as_i64().ok_or(CONFLICT)?,
                editions::pair_rev(c, &u.id, mate)?,
            )?;
            join(c, u, b, mate, kind == "separate")?;
            Ok(
                json!({"revision":editions::pair_rev(c,&u.id,&b.id)?,"otherRevision":editions::pair_rev(c,&u.id,mate)?}),
            )
        }
        "rating" => {
            let mate = companion(c, u, b)?;
            let stars = f["stars"].as_i64().ok_or(BAD)?;
            check(base, rev(c, "rating", &u.id, &b.id)?)?;
            if let Some(key) = &mate {
                check(
                    f["otherBase"].as_i64().ok_or(CONFLICT)?,
                    rev(c, "rating", &u.id, key)?,
                )?;
            }
            ratings::save(c, u, b, (stars != 0).then_some(stars))?;
            let other = mate.map(|key| rev(c, "rating", &u.id, &key)).transpose()?;
            Ok(json!({"revision":rev(c,"rating",&u.id,&b.id)?,"otherRevision":other}))
        }
        "bookmark" | "unbookmark" | "bookmarkNote" | "removeBookmark" | "restoreBookmark" => {
            check(base, rev(c, "marks", &u.id, &b.id)?)?;
            let mut undo_until = None;
            let key = if kind == "bookmark" {
                let key = f["id"].as_str().ok_or(BAD)?;
                let label = f["label"].as_str().unwrap_or_default().trim();
                let (sec, spine, para, anchor) = coordinates(b, f)?;
                let spine = profiles::raw(c, b, spine)?;
                if label.len() > 300 {
                    return Err(BAD);
                }
                if c.execute(
                    "INSERT OR IGNORE INTO marks VALUES(?,?,?,?,?,?,?,?)",
                    params![key, u.id, b.id, label, sec, spine, para, now()],
                )? != 1
                {
                    return Err(CONFLICT);
                }
                c.execute("INSERT INTO native_mark VALUES(?,?)", params![key, anchor])?;
                key
            } else {
                let key = f["bookmark"].as_str().ok_or(BAD)?;
                let at = now();
                let changed = match kind {
                    "bookmarkNote" => {
                        let label = f["label"].as_str().filter(|s| s.len() <= 300).ok_or(BAD)?;
                        c.execute(
                            "UPDATE marks SET label=? WHERE id=? AND user=? AND item=?
                            AND id NOT IN (SELECT id FROM removed_marks)",
                            params![label.trim(), key, u.id, b.id],
                        )?
                    }
                    "removeBookmark" => {
                        undo_until = Some(at + 60_000);
                        c.execute(
                            "INSERT OR IGNORE INTO removed_marks SELECT id,? FROM marks
                            WHERE id=? AND user=? AND item=?",
                            params![undo_until, key, u.id, b.id],
                        )?
                    }
                    "restoreBookmark" => c.execute(
                        "DELETE FROM removed_marks WHERE id=? AND until>=?
                        AND id IN (SELECT id FROM marks WHERE user=? AND item=?)",
                        params![key, at, u.id, b.id],
                    )?,
                    "unbookmark" => c.execute(
                        "DELETE FROM marks WHERE id=? AND user=? AND item=?
                        AND id NOT IN (SELECT id FROM removed_marks)",
                        params![key, u.id, b.id],
                    )?,
                    _ => return Err(BAD),
                };
                if changed != 1 {
                    return Err(CONFLICT);
                }
                key
            };
            let mut result = json!({"revision":rev(c,"marks",&u.id,&b.id)?,"bookmark":key});
            if let Some(deadline) = undo_until {
                result["undoUntil"] = json!(deadline);
            }
            Ok(result)
        }
        "place" | "import" | "resolve" => positions::apply(c, u, b, f, kind, base),
        "analysis" => analysis(c, u, b, f, base),
        "follow" => {
            let m = other(c, u, b)?;
            let mode = f["mode"].as_str().ok_or(BAD)?;
            if !matches!(mode, "apart" | "ask" | "together") || m.is_none() && mode == "together" {
                return Err(BAD);
            }
            let (e, a) = catalog::pair(b, m.as_ref().unwrap_or(b));
            check(base, catalog::follow(c, u, e, a)?.1)?;
            if m.is_some() {
                c.execute(
                    "DELETE FROM native_follow WHERE user=? AND ebook=audio AND ebook IN (?,?)",
                    params![u.id, e.id, a.id],
                )?;
            }
            c.execute("INSERT INTO native_follow VALUES(?,?,?,?) ON CONFLICT(user,ebook,audio) DO UPDATE SET mode=excluded.mode",params![u.id,e.id,a.id,mode])?;
            c.execute(
                "DELETE FROM native_tie WHERE user=? AND ebook=? AND audio=?",
                params![u.id, e.id, a.id],
            )?;
            let revision = catalog::follow(c, u, e, a)?.1;
            Ok(json!({"revision":revision,"otherRevision":revision}))
        }
        "metadata" => Ok(json!({"revision":metadata::native_edit(c,u,b,f,base)?})),
        _ => Err(BAD),
    }
}

pub(super) fn coordinates(b: &Book, f: &Value) -> Api<(f64, i64, i64, String)> {
    let sec = f["seconds"].as_f64().unwrap_or_default();
    let spine = f["spine"].as_i64().unwrap_or_default();
    let para = f["paragraph"].as_i64().unwrap_or_default();
    let anchor = f["anchor"].to_string();
    if !(0.0..=b.duration() + 1.).contains(&sec)
        || !(0..50000).contains(&spine)
        || !(0..=100000).contains(&para)
        || (!f["anchor"].is_null() && !f["anchor"].is_object())
        || anchor.len() > 16384
        || b.kind == "audio" && !f["seconds"].is_number()
        || b.kind == "epub" && (!f["spine"].is_i64() || !f["paragraph"].is_i64())
    {
        return Err(BAD);
    }
    if f["anchor"].get("generation").is_some() && f["anchor"]["generation"] != f["generation"] {
        return Err(CONFLICT);
    }
    if b.kind == "audio"
        && let Some(index) = f["anchor"].get("track")
    {
        let i = index.as_u64().ok_or(BAD)? as usize;
        let track = b.tracks.get(i).ok_or(CONFLICT)?;
        let offset = f["anchor"]["offset"].as_f64().ok_or(BAD)?;
        let start: f64 = b.tracks[..i].iter().map(|t| t.secs).sum();
        if track.digest != f["anchor"]["sha256"]
            || offset < 0.
            || offset > track.secs + 0.001
            || (sec - start - offset).abs() > 0.001
        {
            return Err(CONFLICT);
        }
    }
    Ok((sec.min(b.duration()), spine, para, anchor))
}

fn analysis(c: &Connection, u: &User, b: &Book, f: &Value, base: i64) -> Api<Value> {
    let m = other(c, u, b)?.ok_or(CONFLICT)?;
    let (e, a) = catalog::pair(b, &m);
    let previous = catalog::job(c, u, e, a)?.unwrap_or_default();
    check(base, previous["revision"].as_i64().unwrap_or_default())?;
    let job = previous["id"].as_str();
    if f["job"].as_str().filter(|s| !s.is_empty()) != job {
        return Err(CONFLICT);
    }
    let state = previous["state"].as_str();
    let (op, key) = match (f["action"].as_str().ok_or(BAD)?, state) {
        ("start", None | Some("canceled"))
        | ("again", Some("complete" | "failed" | "canceled")) => ("start", e.id.as_str()),
        ("pause", Some("queued" | "running")) => ("pause", job.ok_or(CONFLICT)?),
        ("cancel", Some("paused" | "requested" | "queued" | "running")) => {
            ("cancel", job.ok_or(CONFLICT)?)
        }
        ("retry", Some("failed"))
            if c.prepare("SELECT 1 FROM work WHERE id=? AND state='mismatch'")?
                .exists([job])? =>
        {
            ("start", e.id.as_str())
        }
        ("approve", Some("requested")) | ("retry", Some("failed")) | ("resume", Some("paused")) => {
            ("resume", job.ok_or(CONFLICT)?)
        }
        _ => return Err(CONFLICT),
    };
    let id = jobs::alignment(c, u, &a.id, key, op)?;
    let revision = rev(c, "analysis", &u.id, &a.id)?;
    Ok(json!({"job":id,"revision":revision,"otherRevision":revision}))
}
fn collection(c: &Connection, u: &User, key: &str, f: &Value, base: i64) -> Api<Value> {
    if let Some(generation) = f["generation"].as_str().filter(|s| !s.is_empty())
        && generation.parse::<i64>().ok() != identity(c)?["generation"].as_i64()
    {
        return Err(CONFLICT);
    }
    check(base, rev(c, "collection", &u.id, key)?)?;
    let action = f["action"].as_str().ok_or(BAD)?;
    let name = f["name"].as_str().unwrap_or_default().trim();
    if matches!(action, "create" | "rename") && (name.is_empty() || name.len() > 300) {
        return Err(BAD);
    }
    if action != "create"
        && !c
            .prepare("SELECT 1 FROM collections WHERE id=? AND user=?")?
            .exists(params![key, u.id])?
    {
        return Err(MISSING);
    }
    let n = match action {
        "create" if base == 0 => {
            uuid::Uuid::parse_str(key).map_err(|_| BAD)?;
            c.execute("INSERT OR IGNORE INTO collections SELECT ?,?,? WHERE NOT EXISTS (SELECT 1 FROM shelves WHERE id=?)",params![key,u.id,name,key])?
        }
        "rename" => c.execute(
            "UPDATE OR IGNORE collections SET name=? WHERE id=? AND user=?",
            params![name, key, u.id],
        )?,
        "delete" => c.execute(
            "DELETE FROM collections WHERE id=? AND user=?",
            params![key, u.id],
        )?,
        "add" | "remove" => {
            let member = book(c, &u.id, f["member"].as_str().ok_or(BAD)?)?;
            if action == "add" {
                c.execute(
                    "INSERT OR IGNORE INTO membership VALUES(?,?,?)",
                    params![key, member.id, now()],
                )?
            } else {
                c.execute(
                    "DELETE FROM membership WHERE collection=? AND item=?",
                    params![key, member.id],
                )?
            }
        }
        _ => return Err(BAD),
    };
    if n != 1 {
        return Err(CONFLICT);
    }
    Ok(json!({"revision":rev(c,"collection",&u.id,key)?}))
}
