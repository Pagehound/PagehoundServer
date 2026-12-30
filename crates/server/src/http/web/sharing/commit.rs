use super::*;
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
struct Receipt {
    result: Outcome,
    revisions: BTreeMap<String, i64>,
}

// A receipt outlives the originating login. Only a newly authenticated,
// opted-in session for the same user and server generation may recover it.
// Recheck even skipped references. A retired edition is intentionally absent
// from book(), so require the original audience and matching retirement.
fn replay(c: &Connection, u: &User, receipt: Receipt) -> Api<Outcome> {
    let Receipt { result, revisions } = receipt;
    let mut check = c.prepare(
        "SELECT 1 FROM items i JOIN library_access a ON a.library=i.library
         JOIN managed_editions m ON m.item=i.id
         WHERE a.user=?1 AND i.id=?2 AND i.library=?3 AND i.active=?4 AND m.retired IS ?5 AND m.revision=?6",
    )?;
    for item in &result.items {
        let retired = result.action.retires();
        let reason = retired.then(|| result.action.code());
        if !check.exists(params![
            u.id,
            item,
            result.library,
            !retired,
            reason,
            revisions.get(item)
        ])? {
            return Err(MISSING);
        }
    }
    if !result.skipped.is_empty() {
        let private = libraries::own(c, &u.id)?;
        for item in &result.skipped {
            if !check.exists(params![
                u.id,
                item,
                private,
                1,
                Option::<String>::None,
                revisions.get(item)
            ])? {
                return Err(MISSING);
            }
        }
    }
    Ok(result)
}

fn publish_metadata(c: &Connection, u: &User, ed: &Edition, library: &str) -> Api<()> {
    // The base title and author are the two fields shown on the review.
    // No reset, source attribution, alias or edit history may reveal an
    // earlier private value. Preserve private changes for a move back.
    c.execute(
        "INSERT INTO private_edition_edits(item,owner,data,original,source,cover,original_cover)
         SELECT item,?,data,original,source,cover,original_cover FROM metadata WHERE item=?",
        params![u.id, ed.item],
    )?;
    let mut data = ed.metadata.clone();
    data["title"] = json!(ed.title);
    data["author"] = json!(ed.author);
    if let Some(name) = data["series"][0]["name"].as_str() {
        let series = directories::lists(c, u, library, true)?
            .into_iter()
            .find(|s| s["name"] == name)
            .and_then(|s| s["id"].as_str().map(str::to_owned))
            .unwrap_or_else(id);
        data["series"][0]["id"] = json!(series);
    }
    let data = data.to_string();
    c.execute(
        "INSERT INTO metadata(item,data,original,revision,updated,source)
         VALUES(?1,?2,?2,1,?3,'File')
         ON CONFLICT(item) DO UPDATE SET data=excluded.data,original=excluded.original,
         source=excluded.source,cover=NULL,original_cover=NULL,revision=revision+1,updated=excluded.updated",
        params![ed.item, data, now()],
    )?;
    Ok(())
}

fn restore_edits(c: &Connection, u: &User, item: &str) -> Api<()> {
    c.execute(
        "UPDATE metadata SET data=p.data,original=p.original,source=p.source,
         cover=p.cover,original_cover=p.original_cover,revision=revision+1,updated=?
         FROM private_edition_edits p WHERE p.owner=? AND p.item=? AND metadata.item=p.item",
        params![now(), u.id, item],
    )?;
    c.execute(
        "DELETE FROM private_edition_edits WHERE owner=? AND item=?",
        params![u.id, item],
    )?;
    Ok(())
}

fn change(c: &Connection, u: &User, review: &Review, ed: &Edition) -> Api<()> {
    let item = &ed.item;
    // Personal membership, places, marks and progress queues follow the ID.
    // A shelf or a playback ticket can never follow an audience change.
    c.execute("DELETE FROM shelf_books WHERE item=?", [item])?;
    c.execute("DELETE FROM edition_aliases WHERE item=?", [item])?;
    if review.action.retires() {
        if c.execute("UPDATE items SET active=0 WHERE id=? AND active=1", [item])? != 1 {
            return Err(CONFLICT);
        }
        c.execute(
            "UPDATE managed_editions SET retired=? WHERE item=?",
            params![review.action.code(), item],
        )?;
        crate::storage::uploads::retire(c, item).map_err(|_| CONFLICT)?;
        c.execute("DELETE FROM metadata WHERE item=?", [item])?;
        c.execute("DELETE FROM private_edition_edits WHERE item=?", [item])?;
    } else {
        if review.action == Action::Share {
            publish_metadata(c, u, ed, &review.library)?;
        }
        if c.execute(
            "UPDATE items SET library=? WHERE id=? AND active=1",
            params![review.library, item],
        )? != 1
        {
            return Err(CONFLICT);
        }
        // The same files can have different catalog titles for the two
        // audiences. Carry the owner's existing match across that change.
        // On withdrawal the trigger has just copied any shared baseline.
        c.execute(
            "UPDATE user_pairs SET manual=1 WHERE user=?1 AND ?2 IN (ebook,audio)
             AND manual=0 AND EXISTS (SELECT 1 FROM joined_books j
                WHERE j.user=?1 AND j.ebook=user_pairs.ebook AND j.audio=user_pairs.audio)",
            params![u.id, item],
        )?;
        if review.action == Action::MoveBack {
            restore_edits(c, u, item)?;
        }
    }
    Ok(())
}

/// Called inside the request's IMMEDIATE transaction. Any stale member,
/// quota failure, file-detach error or failed receipt rolls back the lot.
pub(super) fn confirm(c: &Connection, u: &User, f: &Confirmation) -> Api<Outcome> {
    require_scope(c, u)?;
    if c.is_autocommit() {
        return Err(Error(Code::INTERNAL_SERVER_ERROR));
    }
    uuid::Uuid::parse_str(&f.operation_id).map_err(|_| BAD)?;
    uuid::Uuid::parse_str(&f.decision_id).map_err(|_| BAD)?;
    let generation = generation(c)?;
    let fingerprint = digest(&json!(f).to_string());
    if let Some((bound, response)) = c.query_row(
        "SELECT fingerprint,response FROM sharing_receipts WHERE generation=? AND user=? AND operation=?",
        params![generation, u.id, f.operation_id],
        |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?)),
    ).optional()? {
        if bound != fingerprint {
            return Err(CONFLICT);
        }
        return replay(c, u, serde_json::from_str(&response).map_err(|_| CONFLICT)?);
    }
    if c.prepare("SELECT 1 FROM upload_receipts WHERE generation=? AND user=? AND operation=?")?
        .exists(params![generation, u.id, f.operation_id])?
    {
        return Err(CONFLICT);
    }
    let (request, hash) = c
        .query_row(
            "SELECT request,snapshot FROM sharing_decisions
         WHERE id=? AND generation=? AND user=? AND login=? AND expires>?",
            params![f.decision_id, generation, u.id, u.login, now()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
        .ok_or(Error(Code::GONE))?;
    let selection: Selection = serde_json::from_str(&request).map_err(|_| CONFLICT)?;
    let (review, current) = review::snapshot(c, u, &selection).map_err(|error| {
        if error.0 == Code::NOT_FOUND {
            CONFLICT
        } else {
            error
        }
    })?;
    if hash != current
        || !review.can_confirm
        || review.action != f.action
        || review.library != f.library
    {
        return Err(CONFLICT);
    }
    let mut result = Outcome {
        action: f.action,
        library: f.library.clone(),
        items: Vec::new(),
        skipped: Vec::new(),
    };
    let mut revisions = BTreeMap::new();
    for ed in &review.editions {
        revisions.insert(
            ed.item.clone(),
            ed.audience_revision + i64::from(ed.status == "ready"),
        );
        if ed.status == "ready" {
            change(c, u, &review, ed)?;
            result.items.push(ed.item.clone());
        } else {
            result.skipped.push(ed.item.clone());
        }
    }
    reconcile(c)?;
    c.execute("DELETE FROM sharing_decisions WHERE id=?", [&f.decision_id])?;
    let receipt = Receipt { result, revisions };
    c.execute(
        "INSERT INTO sharing_receipts(generation,user,operation,fingerprint,response) VALUES(?,?,?,?,?)",
        params![generation, u.id, f.operation_id, fingerprint, json!(receipt).to_string()],
    )?;
    Ok(receipt.result)
}
