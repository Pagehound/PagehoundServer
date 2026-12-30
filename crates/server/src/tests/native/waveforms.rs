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

#[tokio::test]
async fn activity_lists_each_book_once_with_its_waveform() {
    let mut p = Pair::new().await;
    p.join().await;
    let c = p.store.connect().unwrap();
    let id = p.a["id"].as_str().unwrap().to_owned();
    for (item, title) in [("busy", "Now Drawing"), ("broken", "Unreadable")] {
        c.execute(
            "INSERT INTO items SELECT ?,library,?,1,added,?,author,kind,tracks FROM items WHERE id=?",
            params![item, item, title, id],
        )
        .unwrap();
    }
    for (job, kind, ebook) in [
        ("match", "align", p.e["id"].as_str()),
        ("copy", "m4b", None),
    ] {
        c.execute(
            "INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated)
             SELECT ?,id,?,?,?,'ready',0,2,1 FROM users WHERE username='manager'",
            params![job, id, ebook, kind],
        )
        .unwrap();
    }
    store(&p, &id, &p.a["generation"], Some(vec![9; 40]));
    c.execute(
        "INSERT INTO native_waveforms(item,generation,tried,levels) VALUES('broken','x',?,NULL)",
        [storage::now()],
    )
    .unwrap();
    c.execute(
        "UPDATE waveform_pass SET item='busy',started=?,speed=1",
        [storage::now()],
    )
    .unwrap();

    let cookie = p.open_browser().await;
    let page = p.browser("/activity", &cookie, "", 200).await.1;
    let main = page.split_once("id=\"activity\"").unwrap().1;
    assert!(main.contains("1 of 3 ready"));
    assert!(main.contains("1 left to draw") && main.contains("1 needs attention"));
    // Read Along, a conversion and the waveform share one entry and one title.
    assert_eq!(main.matches("<section class=\"job\"").count(), 3);
    let link = format!("<h2><a href=\"/book/{id}\">");
    assert_eq!(main.matches(&link).count(), 1);
    let entry = main.split_once(&link).unwrap().1;
    let entry = entry.split_once("</section>").unwrap().0;
    for part in [
        "<small>Read Along analysis</small>",
        "<small>Convert to M4B</small>",
        ">Waveform ready</p>",
    ] {
        assert_eq!(entry.matches(part).count(), 1);
    }
    let at = |text: &str| main.find(text).unwrap();
    assert!(at("Now Drawing") < at("Unreadable") && at("Unreadable") < at(&link));
    assert!(main.contains("Drawing now") && main.contains("Needs attention"));

    let v = get(&p.app, "/v1/activity", &p.token, 200).await;
    let waves = &v["waveforms"];
    assert_eq!(waves["ready"], 1);
    assert_eq!(waves["total"], 3);
    assert_eq!(waves["waiting"], 1);
    assert_eq!(waves["current"], "busy");
    assert_eq!(waves["failed"][0]["item"], "broken");
    assert!(waves["failed"][0]["retryAt"].as_i64().unwrap() > storage::now());
    // Strict clients decode an integer.
    assert!(waves["secondsLeft"].as_i64().unwrap() > 0);
    assert_eq!(waves["resting"], false);
    let manage = json!({"area":"activity"});
    let native = call(&p.app, "POST", "/v1/manage", &p.token, manage, 200).await;
    let text = native["sections"].to_string();
    assert_eq!(text.matches("Now Drawing").count(), 1);
    assert_eq!(text.matches("Waveform · Ready").count(), 1);
    // Apps already installed reject the panel, and with it every conversion,
    // if it has any other action. This account can analyze and has a failure.
    let sections = native["sections"].as_array().unwrap();
    let actions: Vec<_> = sections
        .iter()
        .flat_map(|s| s["actions"].as_array().unwrap())
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert!(!actions.is_empty());
    assert!(
        actions
            .iter()
            .all(|a| ["pause", "resume", "cancel", "discard"].contains(a))
    );

    // Only someone who can start analysis may ask for another try.
    let retry = json!({"area":"activity","action":"retry-waveforms","values":{}});
    call(&p.app, "POST", "/v1/manage", &p.reader, retry.clone(), 403).await;
    // An item retries that book alone, and only one that this account can open.
    let one =
        |item: &str| json!({"area":"activity","action":"retry-waveforms","values":{"item":item}});
    call(&p.app, "POST", "/v1/manage", &p.token, one("nothing"), 404).await;
    call(&p.app, "POST", "/v1/manage", &p.token, one("busy"), 200).await;
    let v = get(&p.app, "/v1/activity", &p.token, 200).await;
    assert_eq!(v["waveforms"]["failed"][0]["item"], "broken");
    call(&p.app, "POST", "/v1/manage", &p.token, one("broken"), 200).await;
    let v = get(&p.app, "/v1/activity", &p.token, 200).await;
    assert_eq!(v["waveforms"]["retrying"], json!(["broken"]));
    c.execute(
        "UPDATE native_waveforms SET tried=? WHERE item='broken'",
        [storage::now()],
    )
    .unwrap();
    let csrf = page.split_once("data-csrf=\"").unwrap().1;
    let csrf = csrf.split_once('"').unwrap().0;
    let form = format!("csrf={csrf}&item=broken");
    p.browser("/web/waveforms", &cookie, &form, 303).await;
    let v = get(&p.app, "/v1/activity", &p.token, 200).await;
    assert_eq!(v["waveforms"]["failed"], json!([]));
    assert_eq!(v["waveforms"]["waiting"], 2);
    // The request stays visible until its turn.
    assert_eq!(v["waveforms"]["retrying"], json!(["broken"]));
    let page = p.browser("/activity", &cookie, "", 200).await.1;
    assert!(page.contains("Unreadable") && page.contains("Waiting to start"));
    call(&p.app, "POST", "/v1/manage", &p.token, retry, 200).await;
}

#[tokio::test]
async fn waveform_status_counts_only_books_the_reader_can_open() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    c.execute(
        "INSERT INTO libraries VALUES('hidden','Hidden','/hidden')",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO items SELECT 'secret','hidden','secret',1,added,'Secret Title',author,kind,tracks
         FROM items WHERE id=?",
        [p.a["id"].as_str().unwrap()],
    )
    .unwrap();
    c.execute("UPDATE waveform_pass SET item='secret'", [])
        .unwrap();
    let v = get(&p.app, "/v1/activity", &p.token, 200).await;
    assert_eq!(v["waveforms"]["total"], 1);
    assert_eq!(v["waveforms"]["current"], Value::Null);
    let cookie = p.open_browser().await;
    let page = p.browser("/activity", &cookie, "", 200).await.1;
    assert!(!page.contains("Secret Title"));
    // The player says why its line is even, and stops once there is a shape.
    let listen = format!("/listen/{}", p.a["id"].as_str().unwrap());
    let page = p.browser(&listen, &cookie, "", 200).await.1;
    assert!(page.contains("Waveform waiting its turn."));
    store(
        &p,
        p.a["id"].as_str().unwrap(),
        &p.a["generation"],
        Some(vec![9; 40]),
    );
    let page = p.browser(&listen, &cookie, "", 200).await.1;
    assert!(!page.contains("wave-note"));
}

fn recordings(p: &Pair, names: &[(&str, &str, f64)]) {
    let c = p.store.connect().unwrap();
    for (item, title, seconds) in names {
        c.execute(
            "INSERT INTO items SELECT ?1,library,?1,1,added,?2,author,kind,
             json_set(tracks,'$[0].secs',?3) FROM items WHERE id=?4",
            params![item, title, seconds, p.a["id"].as_str().unwrap()],
        )
        .unwrap();
    }
}
fn activity(page: &str) -> &str {
    page.split_once("id=\"activity\"").unwrap().1
}

#[tokio::test]
async fn waveform_news_leads_activity_even_for_books_with_older_jobs() {
    let p = Pair::new().await;
    recordings(
        &p,
        &[
            ("drawn", "Old Convert", 60.),
            ("broken", "Old Failure", 60.),
            ("other", "Newest Job", 60.),
        ],
    );
    let c = p.store.connect().unwrap();
    for (n, item) in ["drawn", "broken", "other"].iter().enumerate() {
        c.execute(
            "INSERT INTO work(id,owner,item,kind,state,bitrate,channels,updated)
             SELECT ?,id,?,'m4b','ready',0,2,? FROM users WHERE username='manager'",
            params![item, item, n as i64],
        )
        .unwrap();
    }
    c.execute(
        "INSERT INTO native_waveforms(item,generation,tried) VALUES('broken','x',?)",
        [storage::now()],
    )
    .unwrap();
    c.execute(
        "UPDATE waveform_pass SET item='drawn',started=?",
        [storage::now()],
    )
    .unwrap();
    let cookie = p.open_browser().await;
    let page = p.browser("/activity", &cookie, "", 200).await.1;
    let at = |text: &str| activity(&page).find(text).unwrap();
    assert!(at("Old Convert") < at("Old Failure") && at("Old Failure") < at("Newest Job"));
    // Within the entry, the failure comes before the finished conversion.
    let entry = activity(&page).split_once("Old Failure</a>").unwrap().1;
    assert!(entry.find("Needs attention").unwrap() < entry.find("Convert to M4B").unwrap());
}

#[tokio::test]
async fn many_failures_share_one_entry_and_one_retry() {
    let p = Pair::new().await;
    let names = ["n1", "n2", "n3", "n4", "n5"].map(|n| (n, n, 60.));
    recordings(&p, &names);
    let c = p.store.connect().unwrap();
    for (item, _, _) in names {
        c.execute(
            "INSERT INTO native_waveforms(item,generation,tried) VALUES(?,'x',?)",
            params![item, storage::now()],
        )
        .unwrap();
    }
    c.execute(
        "INSERT INTO work(id,owner,item,kind,state,bitrate,channels,updated)
         SELECT 'copy',id,'n2','m4b','ready',0,2,1 FROM users WHERE username='manager'",
        [],
    )
    .unwrap();
    let cookie = p.open_browser().await;
    let page = p.browser("/activity", &cookie, "", 200).await.1;
    assert!(activity(&page).contains("5 books couldn’t be read"));
    // The one with a job has its own entry, and is not named twice.
    assert_eq!(activity(&page).matches(">n2</a>").count(), 1);
    assert_eq!(activity(&page).matches(">n3</a>").count(), 1);
    // A refresh compares these keys. They must change with the failures.
    let keys = |page: &str| -> Vec<String> {
        let parts = page.split("data-meter=\"").skip(1);
        parts
            .map(|s| s.split_once('"').unwrap().0.to_owned())
            .filter(|k| k.starts_with("waveforms") || k.starts_with("failures"))
            .collect()
    };
    let before = keys(&page);
    recordings(&p, &[("n6", "n6", 60.)]);
    c.execute(
        "INSERT INTO native_waveforms(item,generation,tried) VALUES('n6','x',?)",
        [storage::now()],
    )
    .unwrap();
    let page = p.browser("/activity", &cookie, "", 200).await.1;
    let after = keys(&page);
    assert_eq!((before.len(), after.len()), (2, 2));
    assert!(before[0] != after[0] && before[1] != after[1]);
    assert_eq!(page.matches("action=\"/web/waveforms\"").count(), 1);
    let csrf = page.split_once("data-csrf=\"").unwrap().1;
    let csrf = csrf.split_once('"').unwrap().0;
    p.browser(
        "/web/waveforms",
        &cookie,
        &format!("csrf={csrf}&item="),
        303,
    )
    .await;
    let v = get(&p.app, "/v1/activity", &p.token, 200).await;
    assert_eq!(v["waveforms"]["failed"], json!([]));
    assert_eq!(v["waveforms"]["waiting"], 7);
    // Asking for all of them again must not flood the page either.
    let page = p.browser("/activity", &cookie, "", 200).await.1;
    assert_eq!(activity(&page).matches("<section class=\"job\"").count(), 1);
}

#[tokio::test]
async fn quiet_states_do_not_contradict_the_summary() {
    let p = Pair::new().await;
    recordings(&p, &[("omnibus", "Endless Omnibus", 400_000.)]);
    let c = p.store.connect().unwrap();
    let cookie = p.open_browser().await;
    // Between recordings nothing is current, but work remains.
    let page = p.browser("/activity", &cookie, "", 200).await.1;
    assert!(page.contains("0 of 1 ready") && page.contains("1 left to draw"));
    assert!(!page.contains("No jobs here yet"));
    // A recording that is too long is explained in its player. It is neither
    // a failure nor part of the total.
    assert!(!page.contains("Endless Omnibus"));
    let page = p.browser("/listen/omnibus", &cookie, "", 200).await.1;
    assert!(page.contains("too long for a waveform") && !page.contains("See progress"));
    assert!(!page.contains("data-drawing"));
    let v = get(&p.app, "/v1/activity", &p.token, 200).await;
    assert_eq!(v["waveforms"]["unavailable"], json!(["omnibus"]));

    // A marker left behind by an interrupted write is not work in progress.
    let id = p.a["id"].as_str().unwrap();
    c.execute("UPDATE waveform_pass SET item=?,started=1", [id])
        .unwrap();
    store(&p, id, &p.a["generation"], None);
    c.execute("UPDATE native_waveforms SET tried=?", [storage::now()])
        .unwrap();
    let v = get(&p.app, "/v1/activity", &p.token, 200).await;
    assert_eq!(v["waveforms"]["current"], Value::Null);
    assert_eq!(v["waveforms"]["failed"][0]["item"], id);
    // Only failures remain, so nothing waits for the analysis hours.
    c.execute(
        "INSERT OR REPLACE INTO server_options VALUES('hours','late')",
        [],
    )
    .unwrap();
    let v = get(&p.app, "/v1/activity", &p.token, 200).await;
    assert_eq!(v["waveforms"]["resting"], false);

    store(&p, id, &p.a["generation"], Some(vec![9; 40]));
    let page = p.browser("/activity", &cookie, "", 200).await.1;
    assert!(page.contains("All 1 ready") && page.contains("Nothing else is running."));
}
