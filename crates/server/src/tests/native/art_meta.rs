use super::*;

fn action<'a>(page: &'a Value, id: &str) -> Option<&'a Value> {
    page["sections"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|section| section["actions"].as_array().unwrap())
        .find(|a| a["id"] == id)
}

async fn command(p: &Pair, token: &str, body: Value, status: u16) -> Value {
    call(&p.app, "POST", "/v1/manage", token, body, status).await
}

fn fields(page: &Value) -> Value {
    let mut values = json!({});
    for field in action(page, "save").unwrap()["fields"].as_array().unwrap() {
        assert!(field["value"].is_string());
        values[field["key"].as_str().unwrap()] = field["value"].clone();
    }
    values
}

#[tokio::test]
async fn edit_all_fields_restore_and_reject_stale_or_malformed_commands() {
    let p = Pair::new().await;
    let query = json!({"area":"edit","id":p.e["id"]});
    command(&p, &p.reader, query.clone(), 403).await;
    let original = command(&p, &p.token, query.clone(), 200).await;
    assert_eq!(original["changed"], false);
    assert!(action(&original, "search").is_some());
    assert!(action(&original, "restore").is_none());
    let before = fields(&original);
    assert_eq!(before.as_object().unwrap().len(), 14);
    assert_eq!(before["title"], p.e["title"]);
    let values = json!({
        "title":"River", "subtitle":"A journey","author":"North; South", "seriesName":"Rivers",
        "sequence":"2.5","publisher":"Press","publishedYear":"1995","language":"en",
        "isbn":"00123","asin":"ASIN1","genres":"Essays, Travel","tags":"One, Two",
        "narrators":"East, West","description":"Two paragraphs\n\n".to_owned()+&"x".repeat(63_900)
    });
    let save = json!({"area":"edit","id":p.e["id"],"revision":original["revision"],"action":"save","values":values});
    for (key, bad) in [
        ("title", " "),
        ("edition", "../invalid"),
        ("cover", "1"),
        ("source", "wrong"),
    ] {
        let mut request = save.clone();
        request["values"][key] = json!(bad);
        command(&p, &p.token, request, 400).await;
    }
    let mut missing = save.clone();
    missing["values"].as_object_mut().unwrap().remove("isbn");
    command(&p, &p.token, missing, 400).await;
    for (op, values) in [
        ("search", json!({"query":" "})),
        ("match", json!({"edition":"OL0M/invalid"})),
        ("match", json!({"edition":"OL42M","url":"unknown"})),
    ] {
        command(
            &p,
            &p.token,
            json!({"area":"edit","id":p.e["id"],"action":op,
            "revision":original["revision"],"values":values}),
            400,
        )
        .await;
    }
    command(&p, &p.reader, save.clone(), 403).await;
    assert_eq!(
        command(&p, &p.token, save.clone(), 200).await["changed"],
        true
    );
    command(&p, &p.token, save, 409).await;
    let after = command(&p, &p.token, query.clone(), 200).await;
    assert_eq!(fields(&after), values);
    let item = p.item(&p.e).await;
    assert_eq!(item["author"], "North, South");
    assert_eq!(item["tags"], json!(["One", "Two"]));
    assert_eq!(item["series"], "Rivers");
    assert_eq!(item["number"], "2.5");
    let restore =
        json!({"area":"edit","id":p.e["id"],"action":"restore","revision":after["revision"]});
    assert_eq!(action(&after, "restore").unwrap()["destructive"], true);
    command(&p, &p.token, restore.clone(), 200).await;
    command(&p, &p.token, restore, 409).await;
    assert_eq!(fields(&command(&p, &p.token, query, 200).await), before);
}

fn png() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(900, 32)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

async fn upload(p: &Pair, token: &str, area: &str, id: &str, data: &[u8], status: u16) -> Value {
    upload_at(p, token, area, id, data, None, status).await
}

async fn upload_at(
    p: &Pair,
    token: &str,
    area: &str,
    id: &str,
    data: &[u8],
    revision: Option<&str>,
    status: u16,
) -> Value {
    let mut body = b"--art\r\nContent-Disposition: form-data; name=\"file\"; filename=\"preview.png\"\r\nContent-Type: image/png\r\n\r\n".to_vec();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n--art--\r\n");
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/v1/preview/{area}/{id}"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "multipart/form-data; boundary=art");
    if let Some(revision) = revision {
        request = request.header("x-pagehound-revision", revision);
    }
    let request = request.body(Body::from(body)).unwrap();
    let response = p.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), status);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn jpeg(p: &Pair, path: &str) -> Vec<u8> {
    let request = Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {}", p.token))
        .body(Body::empty())
        .unwrap();
    let response = p.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "image/jpeg");
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert!(bytes.starts_with(&[0xff, 0xd8]));
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert!(decoded.width() <= 450 && decoded.height() <= 600);
    bytes.to_vec()
}

#[tokio::test]
async fn cover_and_portrait_save_only_previewed_bytes_and_restore_original() {
    let p = Pair::new().await;
    let data = png();
    for (area, id) in [
        ("covers", p.e["id"].as_str().unwrap()),
        ("portraits", p.e["contributors"][0]["id"].as_str().unwrap()),
    ] {
        let query = json!({"area":area,"id":id});
        let editor = command(&p, &p.token, query.clone(), 200).await;
        assert!(action(&editor, "search").is_some());
        assert!(action(&editor, "restore").is_none());
        command(
            &p,
            &p.token,
            json!({"area":area,"id":id,"action":"search","revision":editor["revision"],
            "values":{"source":"unsupported","query":"Book"}}),
            400,
        )
        .await;
        let page = upload(&p, &p.token, area, id, &data, 200).await;
        assert_eq!(page["changed"], false);
        assert_eq!(page["revision"], editor["revision"]);
        let pick = action(&page, "save").unwrap();
        assert_eq!(pick["image"], pick["values"]["nonce"]);
        let path = format!("/v1/art/image/{}", pick["image"].as_str().unwrap());
        let bytes = jpeg(&p, &path).await;
        let save = json!({"area":area,"id":id,"action":"save","revision":page["revision"],"values":pick["values"]});
        let mut wrong = save.clone();
        wrong["area"] = json!("covers");
        wrong["id"] = p.a["id"].clone();
        command(&p, &p.token, wrong, 409).await;
        assert_eq!(
            command(&p, &p.token, save.clone(), 200).await["changed"],
            true
        );
        command(&p, &p.token, save, 409).await;
        get(&p.app, &path, &p.token, 409).await;
        assert_eq!(jpeg(&p, &format!("/v1/{area}/{id}")).await, bytes);
        let edited = command(&p, &p.token, query.clone(), 200).await;
        assert_eq!(action(&edited, "restore").unwrap()["destructive"], true);
        let restore = json!({"area":area,"id":id,"action":"restore","revision":edited["revision"]});
        command(&p, &p.token, restore, 200).await;
        assert!(action(&command(&p, &p.token, query, 200).await, "restore").is_none());
    }
}

#[tokio::test]
async fn image_scope_includes_live_grant_operator_owner_and_cache_lifetime() {
    let p = Pair::new().await;
    let data = png();
    let id = p.a["id"].as_str().unwrap();
    upload(&p, &p.reader, "covers", id, &data, 403).await;
    upload(&p, &p.token, "covers", id, b"bad image", 422).await;
    upload(
        &p,
        &p.token,
        "covers",
        id,
        &vec![0; 8 * 1024 * 1024 + 1],
        413,
    )
    .await;
    let page = upload(&p, &p.token, "covers", id, &data, 200).await;
    let pick = action(&page, "save").unwrap();
    let save = json!({"area":"covers","id":id,"action":"save","revision":page["revision"],"values":pick["values"]});
    let path = format!("/v1/art/image/{}", pick["image"].as_str().unwrap());
    get(&p.app, &path, "", 401).await;
    let restarted = http::router(p.store.clone()).unwrap();
    get(&restarted, &path, &p.token, 410).await;
    call(
        &restarted,
        "POST",
        "/v1/manage",
        &p.token,
        save.clone(),
        410,
    )
    .await;
    let c = p.store.connect().unwrap();
    c.execute("UPDATE users SET role='admin' WHERE username='reader'", [])
        .unwrap();
    get(&p.app, &path, &p.reader, 410).await;
    command(&p, &p.reader, save.clone(), 410).await;
    c.execute("UPDATE users SET role='user' WHERE username='manager'", [])
        .unwrap();
    get(&p.app, &path, &p.token, 403).await;
    command(&p, &p.token, save.clone(), 403).await;
    c.execute_batch(
        "UPDATE users SET role='admin' WHERE username='manager';
        DELETE FROM grants WHERE user=(SELECT id FROM users WHERE username='manager');",
    )
    .unwrap();
    get(&p.app, &path, &p.token, 404).await;
    command(&p, &p.token, save, 404).await;
}

#[tokio::test]
async fn imported_markup_is_hidden_and_unedited_values_survive_a_title_change() {
    let p = Pair::new().await;
    let id = p.a["id"].as_str().unwrap();
    let c = p.store.connect().unwrap();
    let data = json!({
        "genres":"Essays","tags":["Series, part 1","Food"],"publishedYear":1994,
        "series":[{"id":"series","name":"A <b>series</b>","sequence":1.5}],
        "description":"<p>See <a href='https://example.invalid'>this</a> https://example.invalid</p>"
    });
    c.execute(
        "INSERT INTO metadata VALUES(?,?,'{}',1,1,'test',NULL,NULL)",
        [id, &data.to_string()],
    )
    .unwrap();
    let page = command(&p, &p.token, json!({"area":"edit","id":id}), 200).await;
    assert!(!page.to_string().contains("://"));
    assert!(!page.to_string().contains('<'));
    let mut values = fields(&page);
    assert_eq!(values["genres"], "Essays");
    assert_eq!(values["sequence"], "1.5");
    assert_eq!(values["publishedYear"], "1994");
    assert_eq!(values["description"], "See this");
    values["title"] = json!("A new title");
    command(
        &p,
        &p.token,
        json!({"area":"edit","action":"save","id":id,
        "revision":page["revision"],"values":values}),
        200,
    )
    .await;
    let raw: String = c
        .query_row("SELECT data FROM metadata WHERE item=?", [id], |r| r.get(0))
        .unwrap();
    let saved: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(saved["title"], "A new title");
    for key in data.as_object().unwrap().keys() {
        assert_eq!(saved[key], data[key]);
    }
}

#[tokio::test]
async fn title_change_keeps_epub_package_description_as_a_fallback() {
    let p = Pair::new().await;
    let id = p.e["id"].as_str().unwrap();
    let page = command(&p, &p.token, json!({"area":"edit","id":id}), 200).await;
    let mut values = fields(&page);
    values["title"] = json!("Revised title");
    command(
        &p,
        &p.token,
        json!({"area":"edit","action":"save","id":id,
        "revision":page["revision"],"values":values}),
        200,
    )
    .await;
    let c = p.store.connect().unwrap();
    let raw: String = c
        .query_row("SELECT data FROM metadata WHERE item=?", [id], |r| r.get(0))
        .unwrap();
    let edited: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(edited["title"], "Revised title");
    assert!(edited["description"].is_null());
    let after = command(&p, &p.token, json!({"area":"edit","id":id}), 200).await;
    assert_eq!(fields(&after)["description"], values["description"]);
}

// Change only the audience. In particular keep metadata.revision and the
// recording identical so neither can accidentally mask a missing gate.
async fn managed(p: &Pair) -> (rusqlite::Connection, String) {
    let c = p.store.connect().unwrap();
    c.execute_batch(
        "UPDATE library_policy SET enabled=1;
        INSERT INTO managed_editions(item,contributor,bytes)
        SELECT id,(SELECT id FROM users WHERE username='manager'),1 FROM items WHERE kind='epub';
        UPDATE users SET role='admin' WHERE username='reader';",
    )
    .unwrap();
    for token in [&p.token, &p.reader] {
        call(
            &p.app,
            "POST",
            "/v1/session/capabilities",
            token,
            json!({"capabilities":["privateLibrariesV1"]}),
            200,
        )
        .await;
    }
    let private = c.query_row("SELECT library FROM private_libraries WHERE owner=(SELECT id FROM users WHERE username='manager')",[],|r|r.get(0)).unwrap();
    (c, private)
}

fn move_edition(c: &rusqlite::Connection, id: &str, library: &str) {
    assert_eq!(
        c.execute("UPDATE items SET library=? WHERE id=?", [library, id])
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn metadata_and_cover_work_cannot_cross_an_audience_revision() {
    let p = Pair::new().await;
    let (c, private) = managed(&p).await;
    let id = p.e["id"].as_str().unwrap();
    let shared = p.e["library"].as_str().unwrap();
    move_edition(&c, id, &private);
    let edit = json!({"area":"edit","id":id});
    let covers = json!({"area":"covers","id":id});
    for panel in [&edit, &covers] {
        command(&p, &p.reader, panel.clone(), 404).await;
    }
    let legacy = sign_in(&p.app, "manager").await;
    let other = legacy["accessToken"].as_str().unwrap();
    command(&p, other, edit.clone(), 404).await;
    let change = Pair::op(
        &p.e,
        "metadata",
        0,
        json!({"title":"Reviewed","audienceRevision":2}),
    );
    p.send(&change, 200).await;
    let pending = Pair::op(
        &p.e,
        "metadata",
        1,
        json!({"title":"Private draft","audienceRevision":2}),
    );
    p.send(
        &Pair::op(&p.e, "metadata", 1, json!({"title":"Old client"})),
        409,
    )
    .await;
    let form = command(&p, &p.token, edit.clone(), 200).await;
    assert!(
        action(&form, "save").unwrap()["confirmation"]
            .as_str()
            .unwrap()
            .contains("Private")
    );
    let mut values = fields(&form);
    values["title"] = json!("Private draft");
    let save =
        json!({"area":"edit","id":id,"action":"save","revision":form["revision"],"values":values});
    let restore = json!({"area":"edit","id":id,"action":"restore","revision":form["revision"]});
    let panel = command(&p, &p.token, covers.clone(), 200).await;
    let token = panel["revision"].as_str();
    upload(&p, &p.token, "covers", id, &png(), 409).await;
    let preview = upload_at(&p, &p.token, "covers", id, &png(), token, 200).await;
    let pick = action(&preview, "save").unwrap();
    let path = format!("/v1/art/image/{}", pick["image"].as_str().unwrap());
    jpeg(&p, &path).await;
    get(&p.app, &path, other, 410).await;
    get(&p.app, &path, &p.reader, 410).await;
    let apply = json!({"area":"covers","id":id,"action":"save","revision":preview["revision"],"values":pick["values"]});
    for library in [shared, &private] {
        move_edition(&c, id, library);
        for stale in [&save, &restore, &apply] {
            command(&p, &p.token, stale.clone(), 409).await;
        }
        p.send(&pending, 409).await;
        p.send(&change, 409).await; // An old successful receipt cannot bypass the gate.
        get(&p.app, &path, &p.token, 409).await;
        upload_at(&p, &p.token, "covers", id, &png(), token, 409).await;
        let current = command(&p, &p.token, edit.clone(), 200).await;
        assert_ne!(current["revision"], form["revision"]);
        assert_eq!(fields(&current)["title"], "Reviewed");
    }
    p.send(
        &Pair::op(
            &p.e,
            "metadata",
            1,
            json!({"title":"Reviewed again","audienceRevision":4}),
        ),
        200,
    )
    .await;
}

#[tokio::test]
async fn portrait_tracks_the_author_books_even_when_the_author_remains_visible() {
    let p = Pair::new().await;
    let (c, private) = managed(&p).await;
    c.execute(
        "UPDATE items SET author=(SELECT author FROM items WHERE kind='epub') WHERE kind='audio'",
        [],
    )
    .unwrap();
    let id = p.e["contributors"][0]["id"].as_str().unwrap();
    let panel = json!({"area":"portraits","id":id});
    let mut page = command(&p, &p.token, panel.clone(), 200).await;
    for status in [200, 409] {
        let preview = upload_at(
            &p,
            &p.token,
            "portraits",
            id,
            &png(),
            page["revision"].as_str(),
            200,
        )
        .await;
        let pick = action(&preview, "save").unwrap();
        let save = json!({"area":"portraits","id":id,"action":"save","revision":preview["revision"],"values":pick["values"]});
        if status == 409 {
            let path = format!("/v1/art/image/{}", pick["image"].as_str().unwrap());
            move_edition(&c, p.e["id"].as_str().unwrap(), &private);
            get(&p.app, &path, &p.token, 409).await;
            let restore =
                json!({"area":"portraits","id":id,"action":"restore","revision":page["revision"]});
            command(&p, &p.token, restore, 409).await;
            let fresh = command(&p, &p.token, panel.clone(), 200).await;
            assert_ne!(fresh["revision"], page["revision"]);
            move_edition(
                &c,
                p.e["id"].as_str().unwrap(),
                p.e["library"].as_str().unwrap(),
            );
            get(&p.app, &path, &p.token, 409).await;
        }
        command(&p, &p.token, save, status).await;
        page = command(&p, &p.token, panel.clone(), 200).await;
    }
}

#[tokio::test]
async fn private_portrait_never_follows_a_promoted_book() {
    let p = Pair::new().await;
    let (c, private) = managed(&p).await;
    let item = p.e["id"].as_str().unwrap();
    move_edition(&c, item, &private);
    let book = p.item(&p.e).await;
    let id = book["contributors"][0]["id"].as_str().unwrap();
    assert_ne!(id, p.e["contributors"][0]["id"]);
    let panel = json!({"area":"portraits","id":id});
    let page = command(&p, &p.token, panel.clone(), 200).await;
    let preview = upload_at(
        &p,
        &p.token,
        "portraits",
        id,
        &png(),
        page["revision"].as_str(),
        200,
    )
    .await;
    let pick = action(&preview, "save").unwrap();
    command(&p,&p.token,json!({"area":"portraits","id":id,"action":"save","revision":preview["revision"],"values":pick["values"]}),200).await;
    let photo = format!("/v1/portraits/{id}");
    jpeg(&p, &photo).await;
    command(&p, &p.reader, panel, 404).await;
    get(&p.app, &photo, &p.reader, 404).await;
    move_edition(&c, item, p.e["library"].as_str().unwrap());
    get(&p.app, &photo, &p.reader, 404).await;
    let shared = p.e["contributors"][0]["id"].as_str().unwrap();
    get(&p.app, &format!("/v1/portraits/{shared}"), &p.reader, 404).await;
}

#[tokio::test]
async fn metadata_requires_current_access_and_respects_explicit_shared_denial() {
    let p = Pair::new().await;
    let (c, private) = managed(&p).await;
    let id = p.e["id"].as_str().unwrap();
    let edit = json!({"area":"edit","id":id});
    let covers = json!({"area":"covers","id":id});
    c.execute_batch(
        "UPDATE users SET role='user' WHERE username='manager';
        INSERT INTO user_permissions(user,metadata) SELECT id,1 FROM users WHERE username='manager'
        ON CONFLICT(user) DO UPDATE SET metadata=1;",
    )
    .unwrap();
    command(&p, &p.token, edit.clone(), 200).await;
    c.execute_batch(
        "INSERT INTO library_permissions(user,manage_shared)
        SELECT id,0 FROM users WHERE username='manager'
        ON CONFLICT(user) DO UPDATE SET manage_shared=0;",
    )
    .unwrap();
    command(&p, &p.token, edit.clone(), 403).await;
    command(&p, &p.token, covers.clone(), 403).await;
    move_edition(&c, id, &private);
    command(&p, &p.token, edit.clone(), 200).await;
    command(&p, &p.token, covers, 200).await;
    command(&p, &p.reader, edit.clone(), 404).await;
    c.execute_batch(
        "UPDATE library_permissions SET manage_shared=1;
        UPDATE user_permissions SET metadata=0;",
    )
    .unwrap();
    command(&p, &p.token, edit.clone(), 403).await;
    move_edition(&c, id, p.e["library"].as_str().unwrap());
    command(&p, &p.token, edit, 403).await;
}

#[tokio::test]
async fn private_metadata_save_and_restore_reconcile_only_the_owners_match() {
    let p = Pair::new().await;
    let (c, private) = managed(&p).await;
    let id = p.e["id"].as_str().unwrap();
    move_edition(&c, id, &private);
    c.execute(
        "UPDATE items SET title='River', author='Ann' WHERE kind='audio'",
        [],
    )
    .unwrap();
    let matches = |name: &str| {
        c.prepare(
        "SELECT 1 FROM joined_books j JOIN users u ON u.id=j.user WHERE u.username=? AND j.ebook=?",
    ).unwrap().exists([name,id]).unwrap()
    };
    p.send(
        &Pair::op(
            &p.e,
            "metadata",
            0,
            json!({"audienceRevision":2,"title":"River","author":"Ann"}),
        ),
        200,
    )
    .await;
    assert!(matches("manager"));
    assert!(!matches("reader"));
    let panel = command(&p, &p.token, json!({"area":"edit","id":id}), 200).await;
    command(
        &p,
        &p.token,
        json!({"area":"edit","id":id,"revision":panel["revision"],"action":"restore"}),
        200,
    )
    .await;
    assert!(!matches("manager"));
    assert!(!matches("reader"));
}

#[tokio::test]
async fn web_review_and_uploaded_preview_expire_on_promotion() {
    let p = Pair::new().await;
    let (c, private) = managed(&p).await;
    let id = p.e["id"].as_str().unwrap();
    move_edition(&c, id, &private);
    let cookie = p.open_browser().await;
    let edit = p.browser(&format!("/edit/{id}"), &cookie, "", 200).await.1;
    let covers = p
        .browser(&format!("/covers/{id}"), &cookie, "", 200)
        .await
        .1;
    let hidden = |html: &str, key: &str| {
        html.split_once(&format!("name=\"{key}\" value=\""))
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .to_owned()
    };
    let csrf = hidden(&edit, "csrf");
    let revision = hidden(&edit, "revision");
    assert_eq!(hidden(&covers, "revision"), revision);
    assert!(edit.contains("only in Private"));
    let mut body = Vec::new();
    for (name, value) in [("csrf", &csrf), ("revision", &revision)] {
        body.extend_from_slice(
            format!("--art\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(b"--art\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.png\"\r\nContent-Type: image/png\r\n\r\n");
    body.extend(png());
    body.extend_from_slice(b"\r\n--art--\r\n");
    let preview = async || {
        let req = Request::post(format!("/web/art/upload/covers/{id}"))
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("origin", "https://localhost")
            .header("content-type", "multipart/form-data; boundary=art")
            .body(Body::from(body.clone()))
            .unwrap();
        p.app.clone().oneshot(req).await.unwrap()
    };
    let response = preview().await;
    assert_eq!(response.status(), 200);
    let html = String::from_utf8(
        to_bytes(response.into_body(), 2_000_000)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let nonce = hidden(&html, "nonce");
    let image = format!("/web/art/image/{nonce}");
    let req = Request::get(&image)
        .header("host", "localhost")
        .header("cookie", &cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(p.app.clone().oneshot(req).await.unwrap().status(), 200);
    move_edition(&c, id, p.e["library"].as_str().unwrap());
    p.browser(&image, &cookie, "", 409).await;
    assert_eq!(preview().await.status(), 409);
    let target = format!("csrf={csrf}&item={id}&revision={revision}");
    for (path, values) in [
        ("/web/metadata", "op=save"),
        ("/web/metadata", "op=restore"),
        ("/web/match", "query="),
        ("/web/art/search", "kind=covers&source=open&query="),
        ("/web/art/save", &format!("kind=covers&nonce={nonce}")),
    ] {
        let (_, html) = p
            .browser(path, &cookie, &format!("{target}&{values}"), 409)
            .await;
        assert!(html.contains("Reload library") || html.contains("Choose an image"));
    }
    let edit = p.browser(&format!("/edit/{id}"), &cookie, "", 200).await.1;
    assert!(edit.contains("for everyone in this library"));
    let current = hidden(&edit, "revision");
    let form = format!(
        "csrf={csrf}&item={id}&revision={current}&op=save&title=Shared&author=Ann&subtitle=&seriesName=&sequence=&publisher=&publishedYear=&language=&isbn=&asin=&genres=&tags=&narrators=&description="
    );
    p.browser("/web/metadata", &cookie, &form, 303).await;
    assert_eq!(p.item(&p.e).await["title"], "Shared");
}
