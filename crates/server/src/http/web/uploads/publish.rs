use super::*;

enum Publication {
    Open(String),
    Install {
        library: String,
        restore: Option<String>,
    },
}

fn resolve(c: &Connection, u: &User, d: &Draft, f: &Info) -> Api<Publication> {
    d.kind()?;
    let library = &d.manifest.library;
    let target = destination(c, u, library)?;
    let private = target["visibility"] == "private";
    let existing = review::existing(c, u, d, library)?;
    let restoring = existing.as_ref().is_some_and(|e| e.missing);
    if restoring != f.restoring || existing.is_some() && !restoring {
        return Err(CONFLICT);
    }
    let direct = Publication::Install {
        library: library.clone(),
        restore: existing.as_ref().map(|e| e.item.clone()),
    };
    if !libraries::activated(c)?
        && !private
        && !d.manifest.review
        && f.decision_id.is_empty()
        && f.action.is_empty()
        && f.operation_id.is_empty()
        && f.library.is_empty()
    {
        // Legacy clients can still use their original shared-only flow until
        // activation. A stale tab cannot use this branch after activation.
        return Ok(direct);
    }
    let decision = d.decision.as_ref().ok_or(CONFLICT)?;
    if decision.id != f.decision_id
        || decision.target != target
        || f.library != *library
        || decision.title != f.title
        || decision.author != f.author
        || decision.recording != catalog::recording(&d.tracks)
        || decision.existing != existing
    {
        return Err(CONFLICT);
    }
    match (private, f.action.as_str()) {
        // Keep private never depends on a companion or any shared grant.
        (true, "keep_private") | (false, "publish") => Ok(direct),
        (true, "share" | "open_shared") if !restoring => {
            let candidate = decision.candidate.as_ref().ok_or(CONFLICT)?;
            if f.action == "share" {
                destination(c, u, &candidate.library)?;
            }
            let actual = review::candidate(c, u, d, &f.title, &f.author)?.ok_or(CONFLICT)?;
            if *candidate != actual {
                return Err(CONFLICT);
            }
            match (f.action.as_str(), candidate.data["duplicate"] == true) {
                ("open_shared", true) => Ok(Publication::Open(candidate.item.clone())),
                ("share", false) => Ok(Publication::Install {
                    library: candidate.library.clone(),
                    restore: None,
                }),
                _ => Err(CONFLICT),
            }
        }
        _ => Err(CONFLICT),
    }
}

fn install(
    store: &Store,
    c: &Connection,
    u: &User,
    d: &Draft,
    f: &Info,
    lib: &str,
    restore: Option<String>,
) -> Api<String> {
    let kind = d.kind()?;
    let recording = catalog::recording(&d.tracks);
    let managed = format!("copy:upload:{recording}");
    let tracks = json!(&d.tracks).to_string();
    let bytes = d.bytes();
    let mut already_managed = false;
    let item = if let Some(old) = restore {
        // Reuse only the reviewed missing identity, in its original library.
        // An inactive/retired edition never qualifies as a restore.
        if c.prepare("SELECT 1 FROM uploaded_books WHERE item=?")?
            .exists([&old])?
        {
            already_managed = true;
            files::retire(c, &old).map_err(|_| CONFLICT)?;
        }
        if c.execute("UPDATE items SET digest=?,tracks=?,active=1 WHERE id=? AND library=? AND active=2 AND kind=?",
            params![managed,tracks,old,lib,kind])? != 1 {return Err(CONFLICT)}
        old
    } else {
        if libraries::private(c, lib)? {
            libraries::quota(c, &u.id, bytes)?;
        }
        let item = id();
        c.execute(
            "INSERT INTO items VALUES(?,?,?,1,?,?,?,?,?)",
            params![
                item,
                lib,
                managed,
                now(),
                f.title.trim(),
                f.author.trim(),
                kind,
                tracks
            ],
        )?;
        if d.evidence != json!({}) {
            let mut data = d.evidence.clone();
            if let Some(name) = data["series"][0]["name"].as_str() {
                let series = directories::lists(c, u, lib, true)?
                    .into_iter()
                    .find(|v| v["name"] == name)
                    .and_then(|v| v["id"].as_str().map(str::to_owned))
                    .unwrap_or_else(id);
                data["series"][0]["id"] = json!(series);
            }
            let data = data.to_string();
            c.execute("INSERT INTO metadata(item,data,original,revision,updated,source) VALUES(?1,?2,?2,1,?3,'File')",
                params![item,data,now()])?;
        }
        item
    };
    let root = d.dir.as_ref().ok_or(MISSING)?.path();
    c.execute(
        "INSERT INTO uploaded_books VALUES(?,?)",
        params![item, root.to_string_lossy()],
    )?;
    files::install_files(store, c, &item, root, &d.tracks).map_err(|_| FULL)?;
    if c.execute(
        "UPDATE managed_editions SET contributor=CASE WHEN ? THEN contributor ELSE ? END,bytes=? WHERE item=?",
        params![already_managed,u.id, bytes, item],
    )? != 1
    {
        return Err(CONFLICT);
    }
    reconcile(c)?;
    Ok(item)
}

// The receipt outlives this login and this process. Never project its item
// through a different audience, even if the reader can still see it there.
fn receipt(
    c: &Connection,
    u: &User,
    key: &str,
    operation: &str,
    request: Option<&str>,
) -> Api<Option<String>> {
    if operation.is_empty() || operation.len() > 128 || operation.chars().any(char::is_control) {
        return Err(BAD);
    }
    if c.prepare("SELECT 1 FROM sharing_receipts WHERE generation=(SELECT generation FROM native_identity) AND user=? AND operation=?")?
        .exists(params![u.id,operation])? {
        return Err(CONFLICT);
    }
    let row = c
        .query_row(
            "SELECT draft,request,item,library,revision FROM upload_receipts
        WHERE generation=(SELECT generation FROM native_identity) AND user=? AND operation=?",
            params![u.id, operation],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((draft, bound, item, library, revision)) = row else {
        return Ok(None);
    };
    if key != draft || request.is_some_and(|v| v != bound) {
        return Err(CONFLICT);
    }
    if !c
        .prepare(
            "SELECT 1 FROM items i JOIN library_access g ON g.library=i.library
        LEFT JOIN managed_editions m ON m.item=i.id WHERE g.user=? AND i.id=? AND i.active=1
        AND i.library=? AND coalesce(m.revision,0)=?",
        )?
        .exists(params![u.id, item, library, revision])?
    {
        return Err(FORBIDDEN);
    }
    Ok(Some(item))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::http::web) struct Lookup {
    operation_id: String,
}

// On reload a browser has only the opaque draft and operation ids. This
// lookup is read-only and can never issue or repeat a sharing choice.
pub(in crate::http::web) async fn result(
    State(s): State<App>,
    session: Session,
    Path(key): Path<String>,
    Json(f): Json<Lookup>,
) -> Reply {
    session
        .transaction(&s, move |c, u| {
            compatible(c, u)?;
            let item = receipt(c, u, &key, &f.operation_id, None)?.ok_or(MISSING)?;
            Ok(Json(json!({"item":item})))
        })
        .await
}

pub(in crate::http::web) async fn publish(
    State(s): State<App>,
    session: Session,
    Path(key): Path<String>,
    Json(f): Json<Info>,
) -> Reply {
    let a = s.clone();
    s.run(move |c| {
        let token = match &session {
            Session::Browser(raw) => {
                tools::renew(c, raw)?;
                access(raw)
            }
            Session::Device(h) => bearer(h)?,
        };
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let u = authenticate(&tx, &token)?;
        if matches!(session, Session::Device(_)) && !tools::eligible(&tx, &u)? {
            return Err(FORBIDDEN);
        }
        compatible(&tx, &u)?;
        let request = digest(&json!([key, f]).to_string());
        let reviewed = !f.decision_id.is_empty() || !f.operation_id.is_empty();
        if reviewed && let Some(item) = receipt(&tx, &u, &key, &f.operation_id, Some(&request))? {
            return Ok(Json(json!({"item":item})));
        }
        let Some(slot) = a.uploads.get(&key, &u, &tx)? else {
            tx.commit()?;
            return Err(FORBIDDEN);
        };
        let mut d = slot.try_lock().map_err(|_| BUSY)?;
        let action = resolve(&tx, &u, &d, &f)?;
        tx.execute("DELETE FROM upload_reservations WHERE draft=?", [&key])?;
        let installing = matches!(action, Publication::Install { .. });
        let item = match action {
            Publication::Open(item) => item,
            Publication::Install { library, restore } => {
                f.validate(false)?;
                install(&a.store, &tx, &u, &d, &f, &library, restore)?
            }
        };
        if reviewed
            && tx.execute(
                "INSERT INTO upload_receipts
            SELECT generation,?1,?2,?3,?4,i.id,i.library,coalesce(m.revision,0)
            FROM native_identity CROSS JOIN items i LEFT JOIN managed_editions m ON m.item=i.id
            WHERE i.id=?5 AND i.active=1",
                params![u.id, f.operation_id, key, request, item],
            )? != 1
        {
            return Err(CONFLICT);
        }
        if matches!(session, Session::Device(_)) {
            sessions::record(&tx, &u.login)?;
        }
        // Cancellation, publication, and concurrent retries agree on a single
        // result. A disconnected browser cannot roll back a committed choice.
        let mut map = a.uploads.0.lock().map_err(|_| BUSY)?;
        if !map.contains_key(&key) {
            return Err(MISSING);
        }
        tx.commit()?;
        if installing {
            let path = d.dir.take().unwrap().keep();
            let _ = std::fs::remove_file(path.join(".pending"));
        }
        map.remove(&key);
        Ok(Json(json!({"item":item})))
    })
    .await
}
