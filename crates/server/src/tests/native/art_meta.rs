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
    let mut body = b"--art\r\nContent-Disposition: form-data; name=\"file\"; filename=\"preview.png\"\r\nContent-Type: image/png\r\n\r\n".to_vec();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n--art--\r\n");
    let request = Request::builder()
        .method("POST")
        .uri(format!("/v1/preview/{area}/{id}"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "multipart/form-data; boundary=art")
        .body(Body::from(body))
        .unwrap();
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
