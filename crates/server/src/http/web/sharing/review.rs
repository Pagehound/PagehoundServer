use super::*;

pub(super) fn in_series(c: &Connection, u: &User, series: &str) -> Api<Vec<String>> {
    let mut q = c.prepare(
        "SELECT e.id FROM editions e
         JOIN private_libraries p ON p.library=e.library AND p.owner=?1
         JOIN library_access g ON g.library=p.library AND g.user=p.owner
         JOIN managed_editions m ON m.item=e.id AND m.contributor=?1 AND m.retired IS NULL
         WHERE e.active=1 AND EXISTS(
           SELECT 1 FROM json_each(e.data,'$.series') s WHERE s.type='object' AND s.value->>'id'=?2)
         ORDER BY (SELECT cast(s.value->>'sequence' AS REAL) FROM json_each(e.data,'$.series') s
                   WHERE s.type='object' AND s.value->>'id'=?2), e.title,e.id",
    )?;
    Ok(q.query_map(params![u.id, series], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn selected(c: &Connection, u: &User, f: &Selection) -> Api<Vec<String>> {
    if (f.action == Action::Share) == f.library.is_empty() {
        return Err(BAD);
    }
    let ids = match (f.item.is_empty(), f.items.is_empty(), f.series.is_empty()) {
        (false, true, true) => vec![f.item.clone()],
        (true, false, true) => f.items.clone(),
        (true, true, false) if f.action == Action::Share => in_series(c, u, &f.series)?,
        _ => return Err(BAD),
    };
    if ids.is_empty() {
        return Err(MISSING);
    }
    let mut seen = std::collections::HashSet::new();
    if ids.iter().any(|id| id.is_empty() || !seen.insert(id)) {
        return Err(BAD);
    }
    Ok(ids)
}

pub(super) fn shared_name(c: &Connection, u: &User, library: &str) -> Api<String> {
    c.query_row(
        "SELECT l.name FROM shared_libraries l JOIN grants g ON g.library=l.id
         WHERE g.user=? AND l.id=?",
        params![u.id, library],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(FORBIDDEN)
}

fn message(action: Action, name: &str) -> String {
    match action {
        Action::Share => {
            format!("You lose access if you leave {name}.")
        }
        Action::MoveBack => format!("Everyone else in {name} loses access."),
        Action::Withdraw => {
            format!("Everyone in {name} loses access, including you.")
        }
        Action::DeletePrivate => "Your saved place will remain.".into(),
    }
}

// The catalog's recording fingerprint includes every track digest in order.
// Managed, mounted and converted copies use different catalog prefixes.
// A missing row still reserves its identity and must be restored separately.
fn conflict(
    c: &Connection,
    library: &str,
    digest: &str,
    single: Option<&str>,
) -> Api<Option<(String, i64, i64, i64)>> {
    let recording = digest.strip_prefix("copy:upload:").unwrap_or(digest);
    Ok(c.query_row(
        "SELECT i.id,i.active,coalesce(m.revision,0),coalesce(d.revision,0)
         FROM items i LEFT JOIN managed_editions m ON m.item=i.id
         LEFT JOIN metadata d ON d.item=i.id
         WHERE i.library=?1 AND i.active IN (1,2)
           AND i.digest IN (?2,'copy:upload:'||?2,'copy:'||?3)
         ORDER BY i.active,i.id LIMIT 1",
        params![library, recording, single],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()?)
}

// Export only fields read from the original media by the upload inspector.
// A series ID belongs to a library and never follows the edition.
fn file_details(data: Option<String>) -> Api<Value> {
    let source: Value =
        serde_json::from_str(data.as_deref().unwrap_or("{}")).map_err(|_| CONFLICT)?;
    let mut details = json!({});
    for field in ["language", "translator", "subtitle"] {
        if let Some(text) = source[field].as_str() {
            details[field] = json!(text);
        }
    }
    if source["abridged"] == true {
        details["abridged"] = json!(true);
    }
    let series = &source["series"][0];
    if let Some(name) = series["name"].as_str().filter(|s| !s.is_empty()) {
        details["series"] = json!([{"name":name,"sequence":series["sequence"].as_str()}]);
    }
    Ok(details)
}

/// Rebuild the exact selection, including the set of series volumes and skipped
/// editions. No client-supplied metadata becomes public through this endpoint.
pub(super) fn snapshot(c: &Connection, u: &User, f: &Selection) -> Api<(Review, String)> {
    require_scope(c, u)?;
    let ids = selected(c, u, f)?;
    let action = f.action;
    let mut source = None;
    let mut editions = Vec::with_capacity(ids.len());
    let mut proofs = Vec::with_capacity(ids.len());
    let mut bytes = 0i64;
    let mut library = match action {
        Action::Share => f.library.clone(),
        Action::MoveBack => libraries::own(c, &u.id)?,
        _ => String::new(),
    };
    if action == Action::Share {
        shared_name(c, u, &library)?;
    }
    let mut row = c.prepare(
        "SELECT i.library, i.kind, CASE WHEN ?2 THEN i.title ELSE e.title END,
                CASE WHEN ?2 THEN i.author ELSE e.author END,
                m.bytes,m.revision,i.digest,i.tracks,e.revision,m.contributor,
                CASE WHEN json_array_length(i.tracks)=1 THEN i.tracks->>'$[0].digest' END,
                d.data
         FROM items i JOIN editions e ON e.id=i.id
         JOIN managed_editions m ON m.item=i.id AND m.retired IS NULL
         LEFT JOIN sharing_file_details d ON d.item=i.id
         WHERE i.id=?1 AND i.active=1",
    )?;
    for item in ids {
        if !actions(c, u, &item)?.contains(&action.code()) {
            return Err(FORBIDDEN);
        }
        let mut rows = row.query(params![item, action == Action::Share])?;
        let r = rows.next()?.ok_or(MISSING)?;
        let from: String = r.get(0)?;
        if source.get_or_insert_with(|| from.clone()) != &from {
            return Err(BAD);
        }
        let size: i64 = r.get(4)?;
        bytes = bytes.checked_add(size).ok_or(CONFLICT)?;
        let fingerprint: String = r.get(6)?;
        let single: Option<String> = r.get(10)?;
        let hit = if action.retires() {
            library.clone_from(&from);
            None
        } else {
            conflict(c, &library, &fingerprint, single.as_deref())?
        };
        if action == Action::MoveBack && hit.is_some() {
            return Err(CONFLICT);
        }
        proofs.push(json!([
            from,
            fingerprint,
            digest(&r.get::<_, String>(7)?),
            r.get::<_, i64>(8)?,
            r.get::<_, Option<String>>(9)?,
            hit
        ]));
        let status = match &hit {
            None => "ready",
            Some((_, 1, _, _)) => "duplicate",
            Some(_) => "missing",
        };
        let cover = if action == Action::Share {
            format!("/v1/sharing/cover/{}", enc(&item))
        } else {
            format!("/v1/covers/{}", enc(&item))
        };
        editions.push(Edition {
            item,
            kind: r.get(1)?,
            title: r.get(2)?,
            author: r.get(3)?,
            bytes: size,
            audience_revision: r.get(5)?,
            status,
            existing: hit.map(|h| h.0),
            cover,
            metadata: if action == Action::Share {
                file_details(r.get(11)?)?
            } else {
                json!({})
            },
        });
    }
    let source = source.ok_or(MISSING)?;
    let (name, audience) = match action {
        Action::Share | Action::Withdraw => {
            let name = shared_name(c, u, &library)?;
            (name.clone(), name)
        }
        Action::MoveBack => {
            libraries::quota(c, &u.id, bytes)?;
            ("Private".into(), shared_name(c, u, &source)?)
        }
        Action::DeletePrivate => ("Private".into(), "Private".into()),
    };
    let review = Review {
        decision_id: String::new(),
        action,
        library,
        name,
        message: message(action, &audience),
        can_confirm: editions.iter().any(|e| e.status == "ready"),
        editions,
    };
    let hash = digest(&json!([review, proofs]).to_string());
    Ok((review, hash))
}

pub(super) fn preview(c: &Connection, u: &User, f: &Selection) -> Api<Review> {
    let (mut review, hash) = snapshot(c, u, f)?;
    let time = now();
    c.execute("DELETE FROM sharing_decisions WHERE expires<=?", [time])?;
    review.decision_id = c.query_row(
        "INSERT INTO sharing_decisions(id,generation,user,login,request,snapshot,expires)
         VALUES(?,?,?,?,?,?,?)
         ON CONFLICT(generation,login,request,snapshot) DO UPDATE SET expires=excluded.expires
         RETURNING id",
        params![
            id(),
            generation(c)?,
            u.id,
            u.login,
            json!(f).to_string(),
            hash,
            time + HOUR / 4
        ],
        |r| r.get(0),
    )?;
    Ok(review)
}
