use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::params;

fn store(p: &Pair, item: &str, generation: &Value, levels: Option<Vec<u8>>) {
    p.store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO native_waveforms(item,generation,levels,tried) VALUES(?,?,?,1)
             ON CONFLICT(item) DO UPDATE SET levels=excluded.levels",
            params![item, generation.as_str().unwrap(), levels],
        )
        .unwrap();
}

#[tokio::test]
async fn finished_waveforms_reach_every_reader_of_the_recording() {
    let p = Pair::new().await;
    let id = p.a["id"].as_str().unwrap();
    let path = format!("/v1/waveforms/{id}");
    assert_eq!(p.a["waveform"], Value::Null);
    assert_eq!(p.e["waveform"], Value::Null);
    get(&p.app, &path, &p.reader, 404).await;
    let start = get(&p.app, "/v1/catalog", &p.reader, 200).await;
    let delta = format!("/v1/changes?since={}", start["snapshot"].as_str().unwrap());

    // A failed attempt is not a change.
    store(&p, id, &p.a["generation"], None);
    let same = get(&p.app, &delta, &p.reader, 200).await;
    assert_eq!(same["items"], json!([]));
    assert_eq!(same["snapshot"], start["snapshot"]);
    get(&p.app, &path, &p.reader, 404).await;

    let levels: Vec<u8> = (0..=255).collect();
    store(&p, id, &p.a["generation"], Some(levels.clone()));
    let changed = get(&p.app, &delta, &p.reader, 200).await;
    assert_eq!(changed["items"].as_array().unwrap().len(), 1);
    assert_eq!(changed["items"][0]["waveform"], path);

    // Streaming accounts see the shape of what they can already play.
    p.store
        .connect()
        .unwrap()
        .execute("UPDATE users SET download=0 WHERE username='reader'", [])
        .unwrap();
    let wave = get(&p.app, &path, &p.reader, 200).await;
    let seconds: f64 = p.a["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["seconds"].as_f64().unwrap())
        .sum();
    assert_eq!(
        wave,
        json!({"version":1,"item":id,"generation":p.a["generation"],"seconds":seconds,
            "bucketMs":500,"floorDb":-60.0,"count":256,"levels":STANDARD.encode(&levels)})
    );
    get(&p.app, &path, "", 401).await;
    let preview = call(
        &p.app,
        "POST",
        "/v1/session",
        "",
        json!({"username":"reader","password":PASSWORD,"preview":true}),
        200,
    )
    .await;
    get(&p.app, &path, preview["accessToken"].as_str().unwrap(), 401).await;
    let ebook = format!("/v1/waveforms/{}", p.e["id"].as_str().unwrap());
    get(&p.app, &ebook, &p.reader, 404).await;
    p.store
        .connect()
        .unwrap()
        .execute(
            "DELETE FROM grants WHERE user=(SELECT id FROM users WHERE username='reader')",
            [],
        )
        .unwrap();
    get(&p.app, &path, &p.reader, 404).await;
}

#[tokio::test]
async fn background_waveforms_do_not_restart_a_catalog_walk() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let id = p.a["id"].as_str().unwrap();
    c.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<60)
        INSERT INTO items SELECT 'copy-'||i,library,'digest-'||i,active,added,title,author,kind,tracks
        FROM n CROSS JOIN items WHERE id=?",
        [id],
    )
    .unwrap();
    let first = get(&p.app, "/v1/catalog", &p.reader, 200).await;
    let next = format!("/v1/catalog?cursor={}", first["cursor"].as_str().unwrap());
    store(&p, id, &p.a["generation"], Some(vec![1, 2]));
    let last = get(&p.app, &next, &p.reader, 200).await;
    assert!(last["cursor"].is_null());
    assert_eq!(first["snapshot"], last["snapshot"]);
    // The result that arrived during the walk is the next delta.
    let delta = format!("/v1/changes?since={}", last["snapshot"].as_str().unwrap());
    let changed = get(&p.app, &delta, &p.reader, 200).await;
    let items = changed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], id);
    // The same holds for a paged delta, and for a retry that succeeds.
    store(&p, "copy-9", &p.a["generation"], None);
    c.execute(
        "UPDATE items SET title='New' WHERE id LIKE 'copy-%' AND id<>'copy-9'",
        [],
    )
    .unwrap();
    let delta = format!(
        "/v1/changes?since={}",
        changed["snapshot"].as_str().unwrap()
    );
    let head = get(&p.app, &delta, &p.reader, 200).await;
    store(&p, "copy-9", &p.a["generation"], Some(vec![3]));
    let rest = format!("{delta}&cursor={}", head["cursor"].as_str().unwrap());
    let tail = get(&p.app, &rest, &p.reader, 200).await;
    assert!(tail["cursor"].is_null());
    assert_eq!(tail["items"].as_array().unwrap().len(), 9);
    assert!(!tail["items"].to_string().contains("\"copy-9\""));
    let delta = format!("/v1/changes?since={}", tail["snapshot"].as_str().unwrap());
    let late = get(&p.app, &delta, &p.reader, 200).await;
    assert_eq!(late["items"].as_array().unwrap().len(), 1);
    assert_eq!(late["items"][0]["id"], "copy-9");
    // Any other edit still invalidates the open cursor.
    c.execute("UPDATE items SET title='Edited' WHERE id='copy-7'", [])
        .unwrap();
    get(&p.app, &next, &p.reader, 410).await;
}

#[tokio::test]
async fn web_player_draws_the_recording_and_never_a_made_up_shape() {
    let p = Pair::new().await;
    let cookie = p.open_browser().await;
    let id = p.a["id"].as_str().unwrap();
    let listen = format!("/listen/{id}");
    // Two seek bars, each with a base and a played layer.
    let page = p.browser(&listen, &cookie, "", 200).await.1;
    assert_eq!(page.matches("M2 34v4M7 34v4").count(), 4);
    // Quiet first half, loud second half.
    let levels = [vec![90; 200], vec![180; 200]].concat();
    store(&p, id, &p.a["generation"], Some(levels));
    let page = p.browser(&listen, &cookie, "", 200).await.1;
    assert_eq!(page.matches("M2 29v14M7 29v14").count(), 4);
    assert_eq!(page.matches("M477 3v66").count(), 4);
    assert!(!page.contains("M2 34v4"));
}
