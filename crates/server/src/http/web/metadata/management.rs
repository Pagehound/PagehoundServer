//! Native editing shares the web editor's field definitions, validation and writes.
use super::*;

// Keep provider markup and links out of native labels and editable suggestions.
pub(in crate::http::web) fn native_text(input: &str, limit: usize) -> String {
    let mut text = crate::abs_catalog::plain(input)
        .split_whitespace()
        .filter(|word| !word.contains("://") && !word.starts_with("www."))
        .collect::<Vec<_>>()
        .join(" ");
    text.retain(|c| !c.is_control());
    text.truncate(text.floor_char_boundary(limit));
    text
}

// Imported fields can be numeric or single strings. Only the editor projection
// is normalized. A save skips fields that still match it, preserving original
// markup, links, array boundaries and values too long for the form.
fn editable(data: &Value, key: &str) -> String {
    let scalar = if key == "sequence" {
        &data["series"][0]["sequence"]
    } else {
        &data[key]
    };
    let mut value = match (key, scalar) {
        (_, Value::Number(num)) => num.to_string(),
        ("genres" | "tags" | "narrators", Value::String(text)) => text.trim().to_owned(),
        _ => show(data, key),
    };
    let limit = if key == "description" { 64000 } else { 4096 };
    if value.contains('<') || value.contains("://") || value.contains("www.") {
        return native_text(&value, limit);
    }
    value.truncate(value.floor_char_boundary(limit));
    value
}

fn matches_page(rev: i64, response: &Value) -> Reply {
    let docs = response["docs"]
        .as_array()
        .ok_or(Error(Code::BAD_GATEWAY))?;
    let mut sections = vec![];
    for doc in docs.iter().take(8) {
        let Some(edition) = doc["cover_edition_key"]
            .as_str()
            .or_else(|| doc["edition_key"][0].as_str())
            .filter(|id| edition_id(id))
        else {
            continue;
        };
        let authors = native_text(&joined(&doc["author_name"], "; "), 2047);
        let title = native_text(doc["title"].as_str().unwrap_or_default(), 1024);
        sections.push(json!({
            "title": if title.is_empty() {edition} else {&title},
            "detail":authors,
            "actions":[{
                "id":"match","label":format!("Review {edition}"),
                "values":{"edition":edition,"authors":authors}
            }]
        }));
    }
    if sections.is_empty() {
        sections.push(json!({"title":"No matching editions. Try a shorter title or search by ISBN.","actions":[]}));
    }
    Ok(Json(
        json!({"title":"Open Library matches","changed":false,"revision":rev.to_string(),"sections":sections}),
    ))
}

fn editor(
    rev: i64,
    data: &Value,
    source: &str,
    proposal: Option<&Value>,
    cover: Option<String>,
) -> Json<Value> {
    let mut sections = Vec::new();
    if proposal.is_none() {
        let isbn = show(data, "isbn");
        let query = if isbn.is_empty() {
            format!("{} {}", show(data, "title"), show(data, "author"))
        } else {
            isbn
        };
        sections.push(json!({
            "title":"Open Library","detail":"Only the search text is sent to Open Library.",
            "actions":[{"id":"search","label":"Find matches","fields":[{
                "key":"query","label":"Title, author or ISBN","kind":"text",
                "value":native_text(&query, 512),"required":true
            }]}]
        }));
    }
    let mut fields = Vec::new();
    let mut current = Vec::new();
    for (key, label) in FIELDS.into_iter().chain([("description", "Description")]) {
        let old = editable(data, key);
        let multiline = key == "description";
        let new = proposal
            .map(|doc| native_text(&show(doc, key), if multiline { 64000 } else { 4096 }))
            .filter(|v| !v.is_empty() && *v != old);
        if new.is_some() {
            let value = if old.is_empty() { "Empty" } else { &old };
            current.push(format!("{label} · {value}"));
        }
        fields.push(json!({
            "key":key,"label":label,"kind":if multiline {"multiline"} else {"text"},
            "value":new.unwrap_or(old),"required":key=="title"
        }));
    }
    let mut save = json!({
        "id":"save","label":"Save changes",
        "confirmation":"Save these details for everyone in the library? Original files stay unchanged."
    });
    if let Some(doc) = proposal {
        save["values"] = json!({"edition":doc["edition"]});
        if let Some(nonce) = cover {
            save["image"] = json!(nonce);
            save["values"]["nonce"] = json!(nonce);
            fields.push(json!({
                "key":"cover","label":"Use this Open Library cover","kind":"toggle","value":"0"
            }));
        } else if doc["cover"].as_u64().is_some_and(|id| id > 0) {
            current
                .push("The cover preview is unavailable. Saving keeps the existing cover.".into());
        }
    }
    save["fields"] = json!(fields);
    let mut detail = format!("Source · {}", native_text(source, 256));
    if data["description"]
        .as_str()
        .is_some_and(|v| editable(data, "description") != v)
    {
        detail.push_str("\n\nEditing the description replaces its formatting and links with plain text. Leave it unchanged to keep the original.");
    }
    if !current.is_empty() {
        detail.push_str("\n\nCurrent values\n");
        detail.push_str(&current.join("\n"));
    }
    let mut actions = vec![save];
    if rev > 0 {
        actions.push(json!({
            "id":"restore","label":"Restore original metadata","destructive":true,
            "confirmation":"Replace all edits and the cover with the original details for everyone?"
        }));
    }
    sections.push(json!({"title":"Book details","detail":detail,"actions":actions}));
    Json(json!({
        "title":if proposal.is_some() {"Review match"} else {"Edit metadata"},
        "changed":false,"revision":rev.to_string(),"sections":sections
    }))
}

fn selected_cover(
    s: &App,
    u: &User,
    b: &Book,
    rev: i64,
    f: &manage::Command,
) -> Api<Option<Vec<u8>>> {
    let mut allowed = FIELDS.map(|(key, _)| key).to_vec();
    allowed.push("description");
    if !f.values.contains_key("description") {
        return Err(BAD);
    }
    if let Some(edition) = f.values.get("edition") {
        if !edition_id(edition) {
            return Err(BAD);
        }
        allowed.push("edition");
        if !f.get("nonce").is_empty() {
            allowed.extend(["nonce", "cover"]);
        }
    }
    f.only(&allowed)?;
    match (f.values.get("nonce"), f.get("cover")) {
        (None, "") | (Some(_), "0") => Ok(None),
        (Some(nonce), "1") => Ok(Some(s.previews.selected_cover(u, b, rev, nonce)?)),
        _ => Err(BAD),
    }
}

async fn commit(s: App, h: HeaderMap, f: manage::Command, projection: Option<Value>) -> Reply {
    let state = s.clone();
    manage::request(&s, &h, true, move |c, u| {
        operator(c, u)?;
        let b = book(c, &u.id, &f.id)?;
        let (rev, _) = revision(c, &b)?;
        f.check(&rev.to_string())?;
        let restore = f.action == "restore";
        if restore {
            f.only(&[])?;
            restore_original(c, &b, rev)?;
        } else {
            let cover = selected_cover(&state, u, &b, rev, &f)?;
            // Compare against exactly what the editor displayed, including
            // descriptions read from the package. Leave fallbacks unmaterialized.
            let data = projection.unwrap_or_else(|| stored(&b));
            save_metadata(c, u, &b, &f.values, rev, cover, |key| {
                f.get(key) == editable(&data, key)
            })?;
        }
        Ok(manage::changed(if restore {
            "Original metadata restored."
        } else {
            "Metadata saved."
        }))
    })
    .await
}

pub(in crate::http::web) async fn native(s: App, h: HeaderMap, f: manage::Command) -> Reply {
    match f.action.as_str() {
        "restore" => return commit(s, h, f, None).await,
        "save" => (),
        "search" => f.only(&["query"])?,
        "match" if !f.get("edition").is_empty() => f.only(&["edition", "authors"])?,
        "" => f.only(&[])?,
        _ => return Err(BAD),
    }
    let (b, rev, f) = manage::request(&s, &h, false, move |c, u| {
        operator(c, u)?;
        let b = book(c, &u.id, &f.id)?;
        let (rev, _) = revision(c, &b)?;
        if !f.action.is_empty() {
            f.check(&rev.to_string())?;
        }
        Ok((b, rev, f))
    })
    .await?;
    let mut proposal = None;
    let mut jpeg = None;
    let mut matches = None;
    if matches!(f.action.as_str(), "search" | "match") {
        let edition = f.get("edition");
        let authors = f.get("authors");
        let path = lookup_path(edition, f.get("query"), authors)?;
        let response = search_provider(&s, path).await?;
        if f.action == "search" {
            matches = Some(response);
        } else {
            if !response.is_object() {
                return Err(Error(Code::BAD_GATEWAY));
            }
            let doc = match_data(edition, authors, &response);
            if let Some(id) = doc["cover"].as_u64().filter(|id| *id > 0) {
                jpeg = edition_cover(&s, id).await.ok();
            }
            proposal = Some(doc);
        }
    }
    // Reading an unedited EPUB's package may involve filesystem I/O.
    let data = if matches.is_none() && b.kind == "epub" && b.info["description"].is_null() {
        let permit = s
            .inspections
            .clone()
            .try_acquire_owned()
            .map_err(|_| BUSY)?;
        Some(
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                details(&b)
            })
            .await
            .map_err(|_| BUSY)?,
        )
    } else {
        None
    };
    if f.action == "save" {
        return commit(s, h, f, data).await;
    }
    let state = s.clone();
    manage::request(&s, &h, false, move |c, u| {
        operator(c, u)?;
        let b = book(c, &u.id, &f.id)?;
        let (latest, source) = revision(c, &b)?;
        if latest != rev {
            return Err(CONFLICT);
        }
        if let Some(response) = matches {
            return matches_page(rev, &response);
        }
        let nonce = jpeg
            .map(|bytes| state.previews.preview_cover(u, &b, rev, bytes))
            .transpose()?;
        Ok(editor(
            rev,
            &data.unwrap_or_else(|| details(&b)),
            &source,
            proposal.as_ref(),
            nonce,
        ))
    })
    .await
}
