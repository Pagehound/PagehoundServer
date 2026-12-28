use super::*;
use rusqlite::params;
use sha2::{Digest, Sha256};

#[tokio::test]
async fn directory_and_activity_match_visible_memberships() {
    let mut p = Pair::new().await;
    p.join().await;
    let c = p.store.connect().unwrap();
    let audio = p.a["id"].as_str().unwrap();
    let ebook = p.e["id"].as_str().unwrap();
    let info = json!({"contributors":["River"],"series":[
        {"id":"a","name":"Journey","sequence":"2.5"},{"id":"b","name":"Journey","sequence":null}],
        "genres":" Essays ", "publishedYear":1995,"tags":["Sea",null],"isbn":"0123"});
    c.execute(
        "INSERT INTO metadata VALUES(?,?,'{}',1,1,'test',NULL,NULL)",
        params![audio, info.to_string()],
    )
    .unwrap();
    c.execute_batch(
        "INSERT INTO profiles SELECT id,'River','Writes essays',x'99',NULL FROM libraries;",
    )
    .unwrap();
    let b = p.item(&p.a).await;
    assert_eq!(b["series"], "Journey");
    assert_eq!(
        b["seriesList"],
        json!([{"id":"a","name":"Journey","number":"2.5"},{"id":"b","name":"Journey","number":""}])
    );
    assert_eq!(b["tags"], json!(["Sea"]));
    assert_eq!(b["genres"], json!(["Essays"]));
    assert_eq!(b["publishedYear"], "1995");
    assert_eq!(b["isbn"], "0123");
    let author = &b["contributors"][0];
    let path = format!("/v1/authors/{}", author["id"].as_str().unwrap());
    let profile = get(&p.app, &path, &p.reader, 200).await;
    assert_eq!(profile["description"], "Writes essays");
    assert_eq!(profile["portrait"], author["portrait"]);
    assert_eq!(profile["libraryId"], b["library"]);
    let manager = get(&p.app, "/v1/me", &p.token, 200).await;
    let reader = get(&p.app, "/v1/me", &p.reader, 200).await;
    for k in ["admin", "upload", "invite", "convert", "install"] {
        assert_eq!(manager[k], true);
        assert_eq!(reader[k], false);
    }
    for (name, kind, other, state, updated) in [
        ("old", "align", Some(ebook), "mismatch", 1),
        ("latest", "align", Some(ebook), "ready", 2),
        ("one", "m4b", None, "running", 3),
        ("many", "opus", None, "ready", 4),
    ] {
        c.execute(
            "INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated,expires,note)
            SELECT ?,id,?,?,?,?,0,0,?,1,'not for API' FROM users WHERE username='manager'",
            params![name, audio, other, kind, state, updated],
        )
        .unwrap();
    }
    let jobs = get(&p.app, "/v1/activity", &p.token, 200).await;
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 3);
    assert_eq!(jobs["jobs"][1]["id"], "many");
    assert_eq!(jobs["jobs"][1]["expired"], true);
    assert!(!jobs.to_string().contains("not for API"));
    let jobs = get(&p.app, "/v1/activity", &p.reader, 200).await;
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(jobs["jobs"][0]["id"], "one");
    assert_eq!(jobs["jobs"][1]["id"], "latest");
    assert_eq!(jobs["jobs"][1]["state"], "complete");
    c.execute("DELETE FROM pairs", []).unwrap();
    assert_eq!(
        get(&p.app, "/v1/activity", &p.reader, 200).await["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    c.execute(
        "DELETE FROM grants WHERE user=?",
        [reader["userId"].as_str().unwrap()],
    )
    .unwrap();
    get(&p.app, &path, &p.reader, 404).await;
    assert_eq!(
        get(&p.app, "/v1/activity", &p.reader, 200).await["jobs"],
        json!([])
    );
}

#[tokio::test]
async fn snapshot_upgrade_refreshes_metadata_without_invalidating_queued_changes() {
    let p = Pair::new().await;
    let queued = Pair::op(&p.e, "rating", 0, json!({"stars":4}));
    let a = get(&p.app, "/v1/catalog", &p.token, 200).await;
    let n = a["snapshot"].as_str().unwrap().split_once('-').unwrap().0;
    let old = format!(
        "{}/{}/{}/{n}",
        a["instance"],
        a["generation"],
        a["userId"].as_str().unwrap()
    );
    let stale = format!("{n}-{:x}", Sha256::digest(old));
    get(&p.app, &format!("/v1/changes?since={stale}"), &p.token, 410).await;
    let app = http::router(p.store.clone()).unwrap();
    let delta = get(
        &app,
        &format!("/v1/changes?since={}", a["snapshot"].as_str().unwrap()),
        &p.token,
        200,
    )
    .await;
    assert_eq!(delta["generation"], a["generation"]);
    assert_eq!(delta["items"], json!([]));
    call(&app, "POST", "/v1/change", &p.token, queued, 200).await;
}

#[tokio::test]
async fn bookmark_edits_and_undo_preserve_the_original_anchor_and_deadline() {
    let p = Pair::new().await;
    let add = Pair::op(
        &p.e,
        "bookmark",
        0,
        json!({"spine":0,"paragraph":3,"anchor":{"word":17}}),
    );
    let id = p.send(&add, 200).await["bookmark"].clone();
    let op = |kind, base| Pair::op(&p.e, kind, base, json!({"bookmark":id,"label":"Here"}));
    let note = op("bookmarkNote", 1);
    let mut invalid = note.clone();
    invalid["label"] = Value::Null;
    p.send(&invalid, 400).await;
    call(
        &p.app,
        "POST",
        "/v1/change",
        &p.reader,
        op("bookmarkNote", 0),
        409,
    )
    .await;
    p.send(&note, 200).await;
    p.send(&op("bookmarkNote", 1), 409).await;
    let remove = op("removeBookmark", 2);
    let receipt = p.send(&remove, 200).await;
    assert!(receipt["undoUntil"].as_i64().unwrap() > storage::now());
    assert_eq!(p.item(&p.e).await["bookmarks"], json!([]));
    p.send(&op("removeBookmark", 3), 409).await;
    p.send(&op("bookmarkNote", 3), 409).await;
    call(
        &p.app,
        "POST",
        "/v1/change",
        &p.reader,
        op("restoreBookmark", 0),
        409,
    )
    .await;
    let restore = op("restoreBookmark", 3);
    let restored = p.send(&restore, 200).await;
    let b = p.item(&p.e).await;
    let mark = &b["bookmarks"][0];
    assert_eq!(mark["id"], id);
    assert_eq!(mark["label"], "Here");
    assert_eq!(mark["anchor"]["word"], 17);
    assert_eq!(b["place"]["revision"], 0);
    let mut clear = op("bookmarkNote", 4);
    clear["label"] = json!("");
    p.send(&clear, 200).await;
    assert_eq!(p.item(&p.e).await["bookmarks"][0]["label"], "");
    p.send(&op("removeBookmark", 5), 200).await;
    let c = p.store.connect().unwrap();
    c.execute("UPDATE removed_marks SET until=0", []).unwrap();
    let current = p.item(&p.e).await["bookmarksRevision"].as_i64().unwrap();
    p.send(&op("restoreBookmark", current), 409).await;
    assert_eq!(p.send(&remove, 200).await, receipt);
    assert_eq!(p.send(&restore, 200).await, restored);
    c.execute(
        "DELETE FROM marks WHERE id IN (SELECT id FROM removed_marks WHERE until<1)",
        [],
    )
    .unwrap();
    p.send(
        &Pair::op(&p.e, "bookmark", current, json!({"spine":0,"paragraph":1})),
        409,
    )
    .await;
}

#[tokio::test]
async fn reading_preferences_use_the_same_web_revision_and_preserve_the_rest() {
    let mut p = Pair::new().await;
    p.join().await;
    let path = "/v1/reading";
    let cookie = p.open_browser().await;
    let key = |s: &str| {
        format!(
            "{:x}",
            Sha256::digest(format!("form:{}", s.split_once('=').unwrap().1))
        )
    };
    let csrf = key(&cookie);
    let account = async || get(&p.app, path, &p.token, 200).await;
    let save = async |body: Value, status| call(&p.app, "PUT", path, &p.token, body, status).await;
    let appearance = async || get(&p.app, "/v1/appearance", &p.token, 200).await;
    p.browser(path, &cookie, "", 401).await;
    let before = account().await;
    assert_eq!(before["follow"], "ask");
    assert_eq!(before["highlight"], false);
    let rev = before["revision"].as_str().unwrap();
    let html = p.browser("/settings", &cookie, "", 200).await.1;
    assert!(html.contains(&format!("name=\"readingRevision\" value=\"{rev}\"")));
    save(
        json!({"revision":rev,"follow":"other","highlight":false}),
        400,
    )
    .await;
    save(json!({"revision":rev,"follow":"apart","highlight":0}), 422).await;
    save(
        json!({"revision":rev,"follow":"apart","highlight":false,"theme":"paper"}),
        422,
    )
    .await;
    save(get(&p.app, path, &p.reader, 200).await, 409).await;
    p.send(
        &Pair::op(
            &p.e,
            "follow",
            p.e["followRevision"].as_i64().unwrap(),
            json!({"mode":"apart"}),
        ),
        200,
    )
    .await;
    let catalog = async || get(&p.app, "/v1/catalog", &p.token, 200).await;
    let snapshot = catalog().await;
    let style = appearance().await;
    let marked = save(json!({"revision":rev,"follow":"ask","highlight":true}), 200).await;
    assert_eq!(account().await, marked);
    assert_eq!(catalog().await, snapshot);
    save(before.clone(), 409).await;
    let form = format!(
        "csrf={csrf}&page=personal&mode=dark&theme=paper&night=paper&follow=ask&finishRevision=0&markRead=on"
    );
    for suffix in [format!("&readingRevision={rev}"), String::new()] {
        let body = p
            .browser("/web/settings", &cookie, &format!("{form}{suffix}"), 409)
            .await
            .1;
        assert!(body.contains("Review preferences"));
        assert_eq!(catalog().await, snapshot);
        assert_eq!(appearance().await, style);
    }
    p.browser(
        "/web/settings",
        &cookie,
        &format!("{form}&highlight=on"),
        303,
    )
    .await;
    let chosen = appearance().await;
    assert_eq!(chosen["mode"], "dark");
    let mut together = marked;
    together["follow"] = json!("together");
    let saved = save(together, 200).await;
    assert_eq!(appearance().await, chosen);
    assert_eq!(p.item(&p.a).await["follow"], "apart");
    assert_eq!(p.item(&p.a).await["place"], p.a["place"]);
    assert_eq!(catalog().await["markRead"], true);
    get(
        &p.app,
        &format!(
            "/v1/changes?since={}",
            snapshot["snapshot"].as_str().unwrap()
        ),
        &p.token,
        410,
    )
    .await;
    let base = saved["revision"].as_str().unwrap();
    p.browser(
        "/web/settings",
        &cookie,
        &format!("csrf={csrf}&page=reading&follow=ask&readingRevision={base}"),
        303,
    )
    .await;
    assert_eq!(account().await, before);
    assert_eq!(get(&p.app, path, &p.reader, 200).await["highlight"], false);
}
