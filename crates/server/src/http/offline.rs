//! A download pins one device to the revision it saw. Arrival time is never
//! enough evidence to prefer a local copy over another device's move.
use super::*;

pub(super) const CLOCK_SKEW_MS: i64 = 60_000;

// A file request does not tell a listener its position. Only remember a
// revision actually returned by an item/position response or its own write.
pub(super) fn observe(c: &Connection, u: &User, key: &str, revision: i64) -> Api<()> {
    if u.download {
        c.execute(
            "INSERT INTO snapshots VALUES(?,?,?)
            ON CONFLICT(login,item) DO UPDATE SET revision=excluded.revision
            WHERE revision<>excluded.revision",
            params![u.login, key, revision],
        )?;
    }
    Ok(())
}

pub(super) fn begin(
    c: &mut Connection,
    login: &str,
    key: &str,
    revision: i64,
    restart: bool,
) -> Api<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Logout between authentication and opening the file must fail cleanly.
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM logins WHERE id=?1 AND access_until>?2 AND expires>?2)",
        params![login, now()],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(DENIED);
    }
    // The ABS client has no download nonce. A never-uploaded old session
    // can appear up to one clock-skew window newer than the replacement,
    // even across logout. Remember that a copy once existed independently
    // of any session receipts. Only a new generation uses this cutoff.
    let initial = tx.execute(
        "INSERT OR IGNORE INTO download_history
        SELECT user,?2 FROM logins WHERE id=?1",
        params![login, key],
    )? == 1;
    let at = now();
    let first = if !initial {
        at + CLOCK_SKEW_MS + 1
    } else if revision == 0 {
        at - CLOCK_SKEW_MS
    } else {
        at
    };
    tx.execute(
        "INSERT INTO downloads VALUES(?1,?2,?3,?4,0,'',?5)
         ON CONFLICT(login,item) DO UPDATE SET
            base=excluded.base,first_request=excluded.first_request,last_client_update=0,
            last_session='',generation=excluded.generation
         WHERE ?6 AND excluded.base>downloads.base",
        params![login, key, revision, first, id(), restart],
    )?;
    tx.commit()?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Local {
    id: String,
    user_id: Option<String>,
    library_item_id: String,
    started_at: i64,
    updated_at: i64,
    current_time: f64,
}
#[derive(Deserialize)]
pub(super) struct Batch {
    sessions: Vec<Value>,
}

fn apply(c: &Connection, u: &User, v: &Local) -> Api<bool> {
    if !u.download || v.user_id.as_ref().is_some_and(|id| id != &u.id) {
        return Err(DENIED);
    }
    let b = book(c, &u.id, &v.library_item_id)?;
    if b.kind != "audio"
        || v.id.is_empty()
        || v.id.len() > 128
        || v.started_at <= 0
        || v.updated_at < v.started_at
    {
        return Err(BAD);
    }
    let seconds = normalized(v.current_time, b.duration())?;
    let session = digest(&v.id);
    let receipt=c.query_row("SELECT started,seconds,outcome FROM offline_updates WHERE user=? AND item=? AND session=? AND updated=?",
        params![u.id,b.id,session,v.updated_at],|r| Ok((r.get::<_,i64>(0)?,r.get::<_,f64>(1)?,r.get::<_,String>(2)?))).optional()?;
    if let Some((at, seconds, outcome)) = receipt {
        if at != v.started_at || seconds != v.current_time {
            return Err(Error(Code::CONFLICT));
        }
        return Ok(outcome == "applied");
    }
    let base = c
        .query_row(
            "SELECT base,first_request,last_client_update,last_session,generation
        FROM downloads WHERE login=? AND item=?",
            params![u.login, b.id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    // Bind every observation from this local session to the original download,
    // even if the first observation was held or the original login disappears.
    let generation = base.as_ref().map(|b| b.4.as_str()).unwrap_or("");
    c.execute(
        "INSERT OR IGNORE INTO offline_sessions VALUES(?,?,?,?,?,0)",
        params![u.id, b.id, session, generation, v.started_at],
    )?;
    let eligible: bool = c.query_row(
        "SELECT generation=? AND started=? AND held=0
        FROM offline_sessions WHERE user=? AND item=? AND session=?",
        params![generation, v.started_at, u.id, b.id, session],
        |r| r.get(0),
    )?;
    let mut applied = false;
    let mut moved = false;
    let mut conflict = !eligible || base.is_none();
    if let Some((revision, first, prev, prior, _)) = base {
        conflict |= v.started_at < first || (v.started_at <= prev && prior != session);
        // A late observation within the same session is harmless. Retain
        // its receipt but allow the next correctly ordered observation.
        if !conflict && v.updated_at <= now() + CLOCK_SKEW_MS && v.updated_at > prev {
            match save(c, u, &b, seconds, revision) {
                Ok(next) => {
                    web::native::external(c, u, &b, revision, next)?;
                    moved = next != revision;
                    c.execute("UPDATE downloads SET base=?,last_client_update=?,last_session=? WHERE login=? AND item=?",params![next,v.updated_at,session,u.login,b.id])?;
                    applied = true;
                }
                Err(Error(Code::CONFLICT)) => conflict = true,
                Err(e) => return Err(e),
            }
        }
    }
    if conflict {
        if v.updated_at<=now()+CLOCK_SKEW_MS && !c.prepare("SELECT 1 FROM offline_updates WHERE session=? AND user=? AND item=? AND updated>=?")?.exists(params![session,u.id,b.id,v.updated_at])?{
            web::native::hold(c,u,&b,seconds,&format!("offline:{session}"),v.updated_at)?;
            let previous = c.query_row(
                "SELECT seconds FROM offline_updates WHERE user=? AND item=? AND session=? ORDER BY updated DESC LIMIT 1",
                params![u.id, b.id, session], |r| r.get::<_,f64>(0),
            ).optional()?;
            moved = !same_position(previous.unwrap_or(0.), seconds, b.duration());
        }
        c.execute(
            "UPDATE offline_sessions SET held=1 WHERE user=? AND item=? AND session=?",
            params![u.id, b.id, session],
        )?;
    }
    c.execute(
        "INSERT INTO offline_updates VALUES(?,?,?,?,?,?,?)",
        params![
            u.id,
            b.id,
            session,
            v.started_at,
            v.updated_at,
            v.current_time,
            if applied { "applied" } else { "held" }
        ],
    )?;
    if moved {
        sessions::record(c, &u.login)?;
    }
    Ok(applied)
}

pub(super) async fn single(State(s): State<App>, h: HeaderMap, Json(v): Json<Local>) -> Reply {
    let applied = s.listener(&h, true, move |c, u| apply(c, u, &v)).await?;
    if !applied {
        return Err(Error(Code::CONFLICT));
    }
    Ok(Json(json!({"success":true,"progressSynced":true})))
}
pub(super) async fn batch(State(s): State<App>, h: HeaderMap, Json(data): Json<Batch>) -> Reply {
    if data.sessions.len() > 100 {
        return Err(BAD);
    }
    let mut results = vec![Value::Null; data.sessions.len()];
    let mut queue = Vec::new();
    for (i, raw) in data.sessions.into_iter().enumerate() {
        match serde_json::from_value::<Local>(raw.clone()) {
            Ok(v) => queue.push((i, v)),
            Err(_) => {
                results[i] = json!({"id":raw["id"].as_str(),"progressSynced":false,
                "success":false,"error":"Invalid session"})
            }
        }
    }
    queue.sort_by_key(|(_, v)| v.updated_at);
    s.listener(&h, true, move |c, u| {
        if !u.download {
            return Err(Error(Code::FORBIDDEN));
        }
        for (i, v) in queue {
            // Item validation happens before mutation. One retired or inaccessible
            // item must not discard the rest of the queue. DB failures still abort.
            let error = match apply(c, u, &v) {
                Ok(true) => None,
                Ok(false) => Some("Conflicting progress retained"),
                Err(Error(
                    Code::NOT_FOUND | Code::UNAUTHORIZED | Code::BAD_REQUEST | Code::CONFLICT,
                )) => Some("Session unavailable or invalid"),
                Err(e) => return Err(e),
            };
            results[i] = json!({"id":v.id,"progressSynced":error.is_none(),
                "success":error.is_none(),"error":error});
        }
        Ok(Json(json!({"results":results})))
    })
    .await
}
