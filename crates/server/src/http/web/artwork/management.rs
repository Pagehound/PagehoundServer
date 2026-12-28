//! Native previews use the same bounded cache and normalized images as the web editor.
use super::*;

impl Target {
    fn cover(b: &Book, revision: i64) -> Self {
        Self {
            kind: "covers".into(),
            item: b.id.clone(),
            revision,
        }
    }

    fn label(&self) -> &'static str {
        if self.portrait() { "portrait" } else { "cover" }
    }

    fn verify(&self, c: &Connection, u: &User) -> Api<()> {
        if subject(c, u, &self.kind, &self.item)?.target != *self {
            return Err(CONFLICT);
        }
        Ok(())
    }
}

impl Previews {
    fn selected(&self, u: &User, t: &Target, nonce: &str) -> Api<Vec<u8>> {
        let (target, bytes) = self.get(u, nonce)?;
        if target != *t {
            return Err(CONFLICT);
        }
        Ok(bytes)
    }

    // An edition match can optionally supply a cover alongside the metadata.
    pub(in crate::http::web) fn preview_cover(
        &self,
        u: &User,
        b: &Book,
        revision: i64,
        jpeg: Vec<u8>,
    ) -> Api<String> {
        self.insert(u, &Target::cover(b, revision), jpeg)
    }

    pub(in crate::http::web) fn selected_cover(
        &self,
        u: &User,
        b: &Book,
        revision: i64,
        nonce: &str,
    ) -> Api<Vec<u8>> {
        self.selected(u, &Target::cover(b, revision), nonce)
    }
}

pub(in crate::http::web) async fn native_image(
    State(s): State<App>,
    h: HeaderMap,
    Path(nonce): Path<String>,
) -> Api<Response> {
    let _slot = s.image_slot().await?;
    let state = s.clone();
    manage::request(&s, &h, false, move |c, u| {
        let (target, jpeg) = state.previews.get(u, &nonce)?;
        target.verify(c, u)?;
        // Every entry was re-encoded by media::thumbnail at 450 × 600 or smaller.
        Ok((
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "private, no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            jpeg,
        )
            .into_response())
    })
    .await
}

fn editor(b: Subject) -> Json<Value> {
    let t = &b.target;
    let label = t.label();
    let query = format!("{} {}", b.title, b.author);
    let mut fields = vec![json!({
        "key":"query", "kind":"text", "required":true,
        "label":if t.portrait() {"Author name"} else {"Title, author or ISBN"},
        "value":metadata::native_text(query.trim(), 512)
    })];
    let mut search = json!({"id":"search","label":"Find images"});
    if t.portrait() {
        search["values"] = json!({"source":"author"});
    } else {
        fields.push(json!({
            "key":"source","label":"Catalog","kind":"choice","required":true,
            "value":if b.audio {"audible"} else {"open"},
            "choices":[{"value":"open","label":"Open Library"},{"value":"audible","label":"Audible"}]
        }));
    }
    search["fields"] = json!(fields);
    let mut actions = vec![search];
    if b.edited {
        actions.push(json!({
            "id":"restore","label":format!("Restore original {label}"),"destructive":true,
            "confirmation":format!("Restore the original {label} for everyone in the library?")
        }));
    }
    Json(json!({
        "title":format!("Change {label}"),"changed":false,"revision":t.revision.to_string(),
        "sections":[{
            "title":metadata::native_text(&b.title, 1024),"actions":actions,
            "detail":"Only your search text is sent to the catalog. You can also upload a JPEG, PNG or WebP up to 8 MB."
        }]
    }))
}

async fn previews(s: &App, h: &HeaderMap, target: Target, photos: Api<Vec<Choice>>) -> Reply {
    let state = s.clone();
    manage::request(s, h, false, move |c, u| {
        target.verify(c, u)?;
        let label = target.label();
        let mut actions = Vec::new();
        for photo in photos? {
            let nonce = state.previews.insert(u, &target, photo.jpeg)?;
            let detail = [photo.name, photo.detail].into_iter()
                .map(|v| metadata::native_text(&v, 1024))
                .filter(|v| !v.is_empty()).collect::<Vec<_>>().join(" · ");
            actions.push(json!({
                "id":"save","label":format!("Use {label}"),"detail":detail,
                "image":nonce,"values":{"nonce":nonce},
                "confirmation":format!("Use this {label} for everyone in the library?")
            }));
        }
        let title = if actions.is_empty() {"No images found. Try another search or upload an image."} else {"Choose an image"};
        Ok(Json(json!({
            "title":format!("Preview {label}"),"changed":false,"revision":target.revision.to_string(),
            "sections":[{"title":title,"actions":actions}]
        })))
    }).await
}

pub(in crate::http::web) async fn native_upload(
    s: App,
    h: HeaderMap,
    area: String,
    id: String,
    file: manage::Upload,
) -> Reply {
    let target = manage::request(&s, &h, false, move |c, u| {
        Ok(subject(c, u, &area, &id)?.target)
    })
    .await?;
    let permit = s.artwork.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let photos = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let jpeg =
            media::thumbnail(file.data.to_vec()).map_err(|_| Error(Code::UNPROCESSABLE_ENTITY))?;
        Ok(vec![Choice {
            name: "Uploaded image".into(),
            detail: String::new(),
            jpeg,
        }])
    })
    .await
    .map_err(|_| BUSY)?;
    previews(&s, &h, target, photos).await
}

pub(in crate::http::web) async fn native(s: App, h: HeaderMap, f: manage::Command) -> Reply {
    if f.action == "search" {
        f.only(&["source", "query"])?;
        let (target, query, source) = manage::request(&s, &h, false, move |c, u| {
            let t = subject(c, u, &f.area, &f.id)?.target;
            f.check(&t.revision.to_string())?;
            let source = f.get("source");
            let query = validate_search(&t, source, f.get("query"))?;
            Ok((t, query, source.to_owned()))
        })
        .await?;
        let photos = choices(&s, source, query).await;
        return previews(&s, &h, target, photos).await;
    }
    let state = s.clone();
    manage::request(&s, &h, !f.action.is_empty(), move |c, u| {
        let b = subject(c, u, &f.area, &f.id)?;
        let t = &b.target;
        if f.action.is_empty() {
            return Ok(editor(b));
        }
        f.check(&t.revision.to_string())?;
        let photo = match f.action.as_str() {
            "save" => {
                f.only(&["nonce"])?;
                let nonce = f.get("nonce");
                if nonce.is_empty() {
                    return Err(BAD);
                }
                Some(state.previews.selected(u, t, nonce)?)
            }
            "restore" => {
                f.only(&[])?;
                None
            }
            _ => return Err(BAD),
        };
        replace(c, &b, photo)?;
        Ok(manage::changed(if t.portrait() {
            "Portrait updated."
        } else {
            "Cover updated."
        }))
    })
    .await
}
