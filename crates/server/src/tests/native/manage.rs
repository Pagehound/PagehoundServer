use super::*;

async fn post_bytes(
    app: &Router,
    path: &str,
    token: &str,
    mime: &str,
    bytes: Vec<u8>,
    status: u16,
) -> Value {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", mime)
        .body(Body::from(bytes))
        .unwrap();
    let res = app.clone().oneshot(request).await.unwrap();
    assert_eq!(res.status(), status, "{path}");
    assert!(!res.headers().contains_key("location") && !res.headers().contains_key("set-cookie"));
    let raw = to_bytes(res.into_body(), 2 << 20).await.unwrap();
    if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw).unwrap_or(Value::Null)
    }
}

#[tokio::test]
async fn management_needs_an_activated_device_and_never_returns_browser_content() {
    let p = Pair::new().await;
    let listener = login(&p.app, "manager").await;
    let preview = call(
        &p.app,
        "POST",
        "/v1/session",
        "",
        json!({"username":"manager","password":PASSWORD,"preview":true}),
        200,
    )
    .await;
    assert_eq!(preview["nativeManage"], false);
    assert_eq!(
        get(&p.app, "/v1/catalog", &p.token, 200).await["nativeManage"],
        true
    );
    assert_eq!(
        get(&p.app, "/v1/me", &listener, 200).await["nativeManage"],
        false
    );
    let c = p.store.connect().unwrap();
    c.execute("DELETE FROM native_devices WHERE login IN (SELECT id FROM logins WHERE user IN (SELECT id FROM users WHERE username='reader'))",[]).unwrap();
    assert_eq!(
        get(&p.app, "/v1/me", &p.reader, 200).await["nativeManage"],
        false
    );
    for area in [
        "settings",
        "admin",
        "add-reader",
        "themes",
        "convert",
        "edit",
        "covers",
        "portraits",
        "epub",
        "activity",
    ] {
        let mut command = json!({"area":area});
        if matches!(area, "edit" | "covers" | "portraits" | "convert") {
            command["id"] = p.a["id"].clone();
        }
        for (t, status) in [
            (&listener, 403),
            (&p.reader, 403),
            (&preview["accessToken"].as_str().unwrap().to_owned(), 401),
        ] {
            let v = call(&p.app, "POST", "/v1/manage", t, command.clone(), status).await;
            assert_eq!(v["code"], status, "{area}");
            assert!(v["message"].is_string());
        }
    }
    let cookie = Request::builder()
        .uri("/v1/manage")
        .method("POST")
        .header("authorization", format!("Bearer {}", p.token))
        .header("cookie", "x=y")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"area":"settings"}"#))
        .unwrap();
    assert_eq!(p.app.clone().oneshot(cookie).await.unwrap().status(), 401);
    let oversized = json!({"area":"settings","id":"x".repeat(512*1024)});
    assert_eq!(
        call(&p.app, "POST", "/v1/manage", &p.token, oversized, 413).await["code"],
        413
    );
    let active = call(
        &p.app,
        "POST",
        "/v1/activate",
        preview["accessToken"].as_str().unwrap(),
        Value::Null,
        200,
    )
    .await;
    assert_eq!(active["nativeManage"], true);
    let form = call(
        &p.app,
        "POST",
        "/v1/manage",
        &p.token,
        json!({"area":"admin"}),
        200,
    )
    .await;
    assert!(!form.to_string().contains(PASSWORD));
    assert!(!form.to_string().contains(p._dir.path().to_str().unwrap()));
}

#[tokio::test]
async fn upload_uses_device_identity_across_access_rotation_and_checks_grants_at_publish() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let session = sign_in(&p.app, "manager").await;
    let token = session["accessToken"].as_str().unwrap();
    let path = p._dir.path().join("sample.mp3");
    mp3(&path, 9);
    let data = fs::read(path).unwrap();
    let manifest =
        json!({"library":p.a["library"],"files":[{"name":"audio.mp3","size":data.len()}]});
    let begin = async |t: &str, status: u16| {
        call(&p.app, "POST", "/v1/uploads", t, manifest.clone(), status).await
    };
    begin(&login(&p.app, "manager").await, 403).await;
    begin(&p.reader, 403).await;
    let draft = begin(token, 200).await;
    let url = |suffix: &str| format!("/v1/uploads/{}/{suffix}", draft["id"].as_str().unwrap());
    let chunk = async |t: &str, status: u16| {
        post_bytes(
            &p.app,
            &url("chunk/0"),
            t,
            "application/octet-stream",
            data.clone(),
            status,
        )
        .await
    };
    chunk(&p.token, 404).await;
    c.execute(
        "UPDATE logins SET access_until=0 WHERE access=?",
        [format!(
            "{:x}",
            <sha2::Sha256 as sha2::Digest>::digest(token)
        )],
    )
    .unwrap();
    chunk(token, 401).await;
    // Beginning another upload performs the same cleanup as the periodic sweep.
    begin(&p.token, 429).await;
    let refreshed = call(
        &p.app,
        "POST",
        "/v1/refresh",
        "",
        json!({"refreshToken":session["refreshToken"]}),
        200,
    )
    .await;
    let t = refreshed["accessToken"].as_str().unwrap();
    chunk(t, 204).await;
    chunk(t, 409).await;
    let checked = call(&p.app, "POST", &url("check"), t, Value::Null, 200).await;
    assert_eq!(checked["files"], json!(["audio.mp3"]));
    let info = json!({"title":"Another story","author":"Test author"});
    c.execute("UPDATE users SET role='user' WHERE username='manager'", [])
        .unwrap();
    call(&p.app, "POST", &url("publish"), t, info.clone(), 403).await;
    c.execute("UPDATE users SET role='admin' WHERE username='manager'", [])
        .unwrap();
    let published = call(&p.app, "POST", &url("publish"), t, info.clone(), 200).await;
    assert!(published["item"].is_string());
    call(&p.app, "POST", &url("publish"), t, info, 404).await;

    let max = 8 << 20;
    let draft = call(
        &p.app,
        "POST",
        "/v1/uploads",
        t,
        json!({"library":p.a["library"],"files":[{"name":"long.m4b","size":max+1}]}),
        200,
    )
    .await;
    let base = format!("/v1/uploads/{}", draft["id"].as_str().unwrap());
    for (length, code) in [(max + 1, 413), (max, 204)] {
        post_bytes(
            &p.app,
            &format!("{base}/chunk/0"),
            t,
            "application/octet-stream",
            vec![0; length],
            code,
        )
        .await;
    }
    call(
        &p.app,
        "POST",
        &format!("{base}/cancel"),
        t,
        Value::Null,
        204,
    )
    .await;
    begin(t, 200).await;
    call(&p.app, "POST", "/v1/logout", t, Value::Null, 200).await;
    // The managed object store is a sibling of the per-edition directories.
    let folders = fs::read_dir(p.store.0.join("uploads"))
        .unwrap()
        .filter_map(|entry| {
            let path = entry.unwrap().path();
            path.file_name()?
                .to_str()?
                .starts_with(".book-")
                .then_some(path)
        })
        .collect::<Vec<_>>();
    assert_eq!(folders.len(), 1);
    assert!(!folders[0].join(".pending").exists());
    begin(&p.token, 200).await;
}

fn multipart(data: &[u8], permit: bool) -> Vec<u8> {
    let mut body=b"--upload\r\nContent-Disposition: form-data; name=\"file\"; filename=\"colors.json\"\r\nContent-Type: application/json\r\n\r\n".to_vec();
    body.extend_from_slice(data);
    if permit {
        body.extend_from_slice(
            b"\r\n--upload\r\nContent-Disposition: form-data; name=\"licensed\"\r\n\r\non",
        );
    }
    body.extend_from_slice(b"\r\n--upload--\r\n");
    body
}

#[tokio::test]
async fn device_themes_have_licensed_bounded_previews_and_explicit_confirmation() {
    let p = Pair::new().await;
    let data=br##"{"name":"Pine","colors":{"editor.background":"#fcfcfc","editor.foreground":"#252525","focusBorder":"#23594a"}}"##;
    let preview = async |t: &str, body: Vec<u8>, status: u16| {
        post_bytes(
            &p.app,
            "/v1/preview/themes",
            t,
            "multipart/form-data; boundary=upload",
            body,
            status,
        )
        .await
    };
    preview(&p.reader, multipart(data, true), 403).await;
    preview(&p.token, multipart(data, false), 400).await;
    preview(&p.token, multipart(&vec![0; (8 << 20) + 1], true), 413).await;
    // Exact file bound. The theme parser itself rejects a JSON document over 1 MiB.
    preview(&p.token, multipart(&vec![0; 8 << 20], true), 422).await;
    let v = preview(&p.token, multipart(data, true), 200).await;
    assert_eq!(v["changed"], false);
    let a = &v["sections"][0]["actions"][0];
    assert_eq!(a["id"], "install");
    assert_eq!(a["colors"].as_array().unwrap().len(), 6);
    let install =
        json!({"area":"themes","action":"install","revision":v["revision"],"values":a["values"]});
    let c = p.store.connect().unwrap();
    c.execute(
        "INSERT INTO user_permissions(user,install) SELECT id,1 FROM users WHERE username='reader'",
        [],
    )
    .unwrap();
    call(
        &p.app,
        "POST",
        "/v1/manage",
        &p.reader,
        install.clone(),
        410,
    )
    .await;
    let saved = call(&p.app, "POST", "/v1/manage", &p.token, install.clone(), 200).await;
    assert_eq!(saved["changed"], true);
    call(&p.app, "POST", "/v1/manage", &p.token, install, 410).await;
    let list = call(
        &p.app,
        "POST",
        "/v1/manage",
        &p.token,
        json!({"area":"themes"}),
        200,
    )
    .await;
    let remove = &list["sections"][1]["actions"][0];
    assert_eq!(remove["id"], "remove");
    let mut op = json!({"area":"themes","action":"remove","revision":list["revision"],"values":remove["values"]});
    call(&p.app, "POST", "/v1/manage", &p.reader, op.clone(), 403).await;
    op["revision"] = json!("stale");
    call(&p.app, "POST", "/v1/manage", &p.token, op.clone(), 409).await;
    op["revision"] = list["revision"].clone();
    call(&p.app, "POST", "/v1/manage", &p.token, op, 200).await;
}
