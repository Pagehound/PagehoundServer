use super::*;

impl Pair {
    fn progress(&self, audio: bool, action: &str, both: bool) -> Value {
        let (item, mate) = if audio {
            (&self.a, &self.e)
        } else {
            (&self.e, &self.a)
        };
        let mut op = Pair::op(
            item,
            "progress",
            item["place"]["revision"].as_i64().unwrap(),
            json!({"action":action,"both":both}),
        );
        if item["pair"].is_string() {
            op["otherGeneration"] = mate["generation"].clone();
            op["otherBase"] = mate["place"]["revision"].clone();
        }
        op
    }

    async fn submit_progress(&mut self, audio: bool, action: &str, both: bool) -> Value {
        let result = self.send(&self.progress(audio, action, both), 200).await;
        self.refresh().await;
        result
    }
}

fn assert_saved(place: &Value, before: &Value, finished: bool) {
    for key in ["spine", "paragraph", "anchor", "seconds"] {
        assert_eq!(place[key], before[key], "{key}");
    }
    assert_eq!(place["finished"], finished);
    assert_eq!(place["manual"], finished);
    assert_eq!(place["revision"], before["revision"].as_i64().unwrap() + 1);
}

#[tokio::test]
async fn standalone_progress_checks_scope_and_recovers_a_lost_receipt() {
    let mut p = Pair::new().await;
    let catalog = get(&p.app, "/v1/catalog", &p.token, 200).await;
    assert_eq!(catalog["progressActionsV1"], true);
    for item in catalog["items"].as_array().unwrap() {
        assert_eq!(item["progressActionsV1"], true);
        assert_eq!(p.item(item).await["progressActionsV1"], true);
        assert_eq!(item["place"]["manual"], false);
    }
    let spot = json!({"seconds":12.375,"anchor":{"track":0,"offset":12.375,"sha256":p.a["tracks"][0]["sha256"]}});
    p.send(&Pair::op(&p.a, "place", 0, spot), 200).await;
    p.refresh().await;
    let mut op = p.progress(true, "finish", false);
    for (field, value, status) in [
        ("both", Value::Null, 400),
        ("both", json!("false"), 400),
        ("both", json!(true), 409),
        ("action", json!("save"), 400),
        ("pairRevision", Value::Null, 409),
        ("otherBase", json!(0), 409),
    ] {
        let mut invalid = op.clone();
        invalid[field] = value;
        p.send(&invalid, status).await;
    }
    // No client-provided coordinate may replace the stored time or anchor.
    op["seconds"] = json!(0);
    op["anchor"] = json!({"reset":true});
    let ack = p.send(&op, 200).await;
    assert_saved(&ack["place"], &p.a["place"], true);
    assert_eq!(ack["tied"], false);
    assert_eq!(ack.get("previous"), Some(&Value::Null));
    assert_eq!(ack.get("otherPrevious"), Some(&Value::Null));
    assert!(ack.get("otherPlace").is_none());
    p.app = http::router(p.store.clone()).unwrap();
    assert_eq!(p.item(&p.a).await["place"], ack["place"]);
    assert_eq!(p.send(&op, 200).await, ack);
    p.send(&p.progress(true, "reset", false), 409).await;
    p.refresh().await;
    let back = p.submit_progress(true, "unfinished", false).await;
    assert_saved(&back["place"], &ack["place"], false);
    assert_eq!(p.send(&op, 200).await, ack);
    assert_eq!(p.item(&p.a).await["place"], back["place"]);
    op["action"] = json!("reset");
    p.send(&op, 409).await;
    let events: i64 = p
        .store
        .connect()
        .unwrap()
        .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(events, 1);
}

#[tokio::test]
async fn manual_progress_does_not_follow_or_erase_bookmarks_in_any_mode() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mark_read().await;
    for (item, position) in [
        (&p.e, json!({"spine":0,"paragraph":1})),
        (&p.a, json!({"seconds":5.5})),
    ] {
        p.send(&Pair::op(item, "bookmark", 0, position), 200).await;
    }
    for mode in ["ask", "together", "apart"] {
        p.mode(mode).await;
        let page = json!({"spine":0,"paragraph":2,"anchor":{"word":2,"quote":"a precise passage"}});
        p.send(&p.movement(false, page), 200).await;
        p.refresh().await;
        p.send(&p.movement(true, json!({"seconds":8.125})), 200)
            .await;
        p.refresh().await;
        let page = p.e["place"].clone();
        let time = p.a["place"].clone();
        let one = p.submit_progress(true, "finish", false).await;
        assert_saved(&one["place"], &time, true);
        assert!(one.get("otherRevision").is_none());
        assert_eq!(p.e["place"], page);
        let time = p.submit_progress(true, "unfinished", false).await;
        assert_saved(&time["place"], &one["place"], false);
        let both = p.submit_progress(false, "finish", true).await;
        assert_saved(&both["place"], &page, true);
        assert_saved(&both["otherPlace"], &time["place"], true);
        assert_eq!(both["otherRevision"], p.a["place"]["revision"]);
        let undo = p.submit_progress(true, "unfinished", true).await;
        assert_saved(&undo["place"], &both["otherPlace"], false);
        assert_saved(&undo["otherPlace"], &both["place"], false);
        let reset = p.submit_progress(true, "reset", true).await;
        assert_eq!(reset["tied"], false);
        assert_eq!(reset["place"]["seconds"], 0.);
        assert_eq!(reset["otherPlace"]["paragraph"], 0);
        for edition in [&p.e, &p.a] {
            assert_eq!(edition["place"]["anchor"]["reset"], true);
            assert_eq!(edition["place"]["manual"], false);
            assert_eq!(edition["bookmarks"].as_array().unwrap().len(), 1);
        }
    }
}

#[tokio::test]
async fn manual_progress_carries_verified_ties_and_notes_until_reset() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    let page = json!({"spine":0,"paragraph":1,"anchor":{"word":1,"quote":"direct"}});
    p.send(&p.movement(false, page), 200).await;
    p.refresh().await;
    p.send(&p.movement(true, json!({"seconds":2.})), 200).await;
    p.refresh().await;
    let note = p.e["previous"].clone();
    assert_eq!(note["place"]["anchor"]["quote"], "direct");
    let original = p.e["place"].clone();
    let audio = p.a["place"].clone();
    let marked = p.submit_progress(false, "finish", false).await;
    assert_saved(&marked["place"], &original, true);
    assert_eq!(marked["previous"], note);
    assert_eq!(marked["tied"], true);
    assert_eq!(p.a["place"], audio);
    let both = p.submit_progress(true, "finish", true).await;
    assert_saved(&both["place"], &audio, true);
    assert_eq!(both["tied"], true);
    assert!(both.get("otherPlace").is_none());
    assert_eq!(p.e["place"], marked["place"]);
    let undone = p.submit_progress(false, "unfinished", true).await;
    assert_eq!(undone["previous"], note);
    assert_eq!(undone["tied"], true);
    let stale = p.restore(false);
    let reset = p.submit_progress(true, "reset", false).await;
    assert_eq!(reset["place"]["anchor"]["reset"], true);
    assert_eq!(reset["tied"], false);
    assert_eq!(reset["otherPrevious"], Value::Null);
    assert_eq!(p.e["previous"], Value::Null);
    assert_eq!(p.e["place"], undone["place"]);
    p.send(&stale, 409).await;
}

#[tokio::test]
async fn paired_progress_rechecks_both_editions_and_suspension_even_on_replay() {
    let mut p = Pair::new().await;
    p.join().await;
    let first = p.progress(false, "finish", true);
    for field in [
        "pairRevision",
        "generation",
        "base",
        "otherGeneration",
        "otherBase",
        "other",
    ] {
        let mut bad = first.clone();
        bad[field] = json!(90);
        p.send(&bad, 409).await;
    }
    for key in ["otherGeneration", "otherBase"] {
        let mut op = p.progress(false, "finish", false);
        op.as_object_mut().unwrap().remove(key);
        p.send(&op, 409).await;
    }
    let player = p.player().await;
    let ack = p.send(&first, 200).await;
    p.refresh().await;
    let stale = p.progress(false, "reset", true);
    p.sync(&player, 4., 409).await;
    p.send(&stale, 409).await;
    let c = p.store.connect().unwrap();
    c.execute("DELETE FROM native_held", []).unwrap();
    c.execute("UPDATE items SET active=2 WHERE kind='audio'", [])
        .unwrap();
    p.send(&first, 409).await;
    p.send(&stale, 409).await;
    c.execute("UPDATE items SET active=1 WHERE kind='audio'", [])
        .unwrap();
    assert_eq!(p.send(&first, 200).await, ack);
    c.execute("DELETE FROM pairs", []).unwrap();
    p.send(&first, 409).await;
    p.send(&stale, 409).await;
    assert_eq!(p.item(&p.e).await["place"], ack["place"]);
    assert_eq!(p.item(&p.a).await["place"], ack["otherPlace"]);
}

// Submit exactly the fields the server rendered, including the revision
// guarded by the confirmation when another tab is still open.
fn manual_form(page: &str, button: &str) -> String {
    let form = page
        .split("<form ")
        .skip(1)
        .map(|s| s.split_once("</form>").unwrap().0)
        .find(|s| s.contains("data-progress") && s.contains(&format!(">{button}</button>")))
        .unwrap_or_else(|| panic!("Missing {button}"));
    form.split("name=\"")
        .skip(1)
        .map(|f| {
            let (key, rest) = f.split_once("\" value=\"").unwrap();
            let (value, _) = rest.split_once('"').unwrap();
            format!("{key}={value}")
        })
        .collect::<Vec<_>>()
        .join("&")
}

#[tokio::test]
async fn web_progress_reopens_manual_positions_and_restarts_natural_ends() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.send(
        &p.movement(
            false,
            json!({"spine":0,"paragraph":2,"anchor":{"word":2,"quote":"the meadow"}}),
        ),
        200,
    )
    .await;
    p.refresh().await;
    p.send(&p.movement(true, json!({"seconds":12.375})), 200)
        .await;
    p.refresh().await;
    let cookie = p.open_browser().await;
    let audio = p.a["id"].as_str().unwrap().to_owned();
    let ebook = p.e["id"].as_str().unwrap().to_owned();
    let book = format!("/book/{audio}");
    let listen = format!("/listen/{audio}");
    let read = format!("/read/{ebook}");
    let page = p.browser(&book, &cookie, "", 200).await.1;
    assert!(page.contains("Reset ebook progress"));
    assert!(page.contains("Reset audiobook progress"));
    assert!(page.contains("Reset both editions"));
    assert!(!page.contains("Mark audiobook unfinished"));
    let finish = manual_form(&page, "Mark both editions finished");
    let stale = manual_form(&page, "Reset ebook progress");
    p.browser("/web/change", &cookie, &finish, 303).await;
    p.browser("/web/change", &cookie, &stale, 409).await;
    let saved = p.item(&p.e).await;
    assert_saved(&saved["place"], &p.e["place"], true);
    assert_saved(&p.item(&p.a).await["place"], &p.a["place"], true);
    let reader = p.browser(&read, &cookie, "", 200).await.1;
    assert!(reader.contains("data-first=\"2\""));
    let mark = manual_form(&reader, "Mark ebook unfinished");
    assert!(mark.contains("other_base=2"));
    p.browser("/web/change", &cookie, &mark, 303).await;
    assert_saved(&p.item(&p.e).await["place"], &saved["place"], false);
    assert!(
        p.browser(&listen, &cookie, "", 200)
            .await
            .1
            .contains("data-at=\"12.375\"")
    );
    let csrf = page
        .split_once("data-csrf=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    p.browser(
        "/web/position",
        &cookie,
        &format!("csrf={csrf}&base=2&item={audio}&op=finish"),
        200,
    )
    .await;
    p.refresh().await;
    assert_eq!(p.a["place"]["seconds"], p.a["tracks"][0]["seconds"]);
    assert_eq!(p.a["place"]["finished"], true);
    assert_eq!(p.a["place"]["manual"], false);
    let page = p.browser(&book, &cookie, "", 200).await.1;
    assert!(!page.contains("Mark audiobook finished"));
    p.browser(
        "/web/change",
        &cookie,
        &manual_form(&page, "Mark audiobook unfinished"),
        303,
    )
    .await;
    let back = p.item(&p.a).await;
    assert_eq!(back["place"]["seconds"], p.a["place"]["seconds"]);
    assert_eq!(back["place"]["finished"], false);
    assert!(
        p.browser(&listen, &cookie, "", 200)
            .await
            .1
            .contains("data-at=\"0\"")
    );
    let page = p.browser(&book, &cookie, "", 200).await.1;
    p.browser(
        "/web/change",
        &cookie,
        &manual_form(&page, "Reset ebook progress"),
        303,
    )
    .await;
    assert_eq!(p.item(&p.a).await["place"], back["place"]);
    assert_eq!(p.item(&p.e).await["place"]["anchor"]["reset"], true);
    let page = p.browser(&book, &cookie, "", 200).await.1;
    p.browser(
        "/web/change",
        &cookie,
        &manual_form(&page, "Reset both editions"),
        303,
    )
    .await;
    assert_eq!(p.item(&p.a).await["place"]["seconds"], 0.);
    let player = p.player().await;
    let end = p.a["tracks"][0]["seconds"].as_f64().unwrap();
    p.sync(&player, end - 10.01, 200).await;
    assert_eq!(p.item(&p.a).await["place"]["finished"], false);
    p.sync(&player, end - 10., 200).await;
    assert_eq!(p.item(&p.a).await["place"]["finished"], true);
    let along = format!("/along/{ebook}");
    let html = p.browser(&along, &cookie, "", 200).await.1;
    assert!(html.contains("data-at=\"0\""));
    assert!(html.contains("data-replay"));
    assert!(manual_form(&html, "Mark ebook finished").contains(&format!("other={audio}")));
}

#[tokio::test]
async fn web_progress_reports_only_companion_revisions_moved_by_this_save() {
    let mut p = Pair::new().await;
    p.mapped().await;
    p.mode("together").await;
    let cookie = p.open_browser().await;
    let page = p.browser("/", &cookie, "", 200).await.1;
    let csrf = page
        .split_once("data-csrf=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let audio = p.a["id"].as_str().unwrap();
    for (base, seconds, moved) in [(0, 1, true), (1, 1, false), (1, 2, true), (2, 21, false)] {
        let body = format!("csrf={csrf}&item={audio}&base={base}&seconds={seconds}");
        let request = Request::post("/web/position")
            .header("origin", "https://localhost")
            .header("host", "localhost")
            .header("cookie", &cookie)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap();
        let r = p.app.clone().oneshot(request).await.unwrap();
        assert_eq!(r.status(), 200);
        let headers = r.headers();
        assert_eq!(headers["X-Pagehound-Finished"], "false");
        if moved {
            assert_eq!(headers["X-Pagehound-Companion-Finished"], "false");
            assert_eq!(
                headers["X-Pagehound-Companion"],
                p.e["id"].as_str().unwrap()
            );
            assert_eq!(headers["X-Pagehound-Companion-Previous"], base.to_string());
            assert_eq!(
                headers["X-Pagehound-Companion-Base"],
                (base + 1).to_string()
            );
        } else {
            assert!(!headers.contains_key("X-Pagehound-Companion"));
        }
    }
}

#[tokio::test]
async fn progress_preserves_non_linear_web_pages_until_a_new_observation() {
    let mut p = Pair::new().await;
    let cookie = p.open_browser().await;
    let ebook = p.e["id"].as_str().unwrap().to_owned();
    let html = p.browser("/", &cookie, "", 200).await.1;
    let csrf = html
        .split_once("data-csrf=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    p.browser(
        "/web/position",
        &cookie,
        &format!("csrf={csrf}&item={ebook}&base=0&spine=0&paragraph=1"),
        200,
    )
    .await;
    p.refresh().await;
    assert!(p.e["place"]["spine"].is_null());
    let before = p.e["place"].clone();
    let mark = p.submit_progress(false, "finish", false).await;
    assert_saved(&mark["place"], &before, true);
    let page = p
        .browser(&format!("/read/{ebook}"), &cookie, "", 200)
        .await
        .1;
    assert!(page.contains("data-spine=\"0\""));
    let fresh = Pair::op(
        &p.e,
        "place",
        2,
        json!({"spine":0,"paragraph":1,"anchor":{"word":1}}),
    );
    let next = p.send(&fresh, 200).await;
    assert_eq!(next["place"]["manual"], false);
    assert_eq!(next["place"]["finished"], false);
    p.refresh().await;
    p.submit_progress(false, "finish", false).await;
    let legacy = Pair::op(
        &p.e,
        "place",
        4,
        json!({"spine":0,"paragraph":1,"anchor":{"word":1},"finished":true}),
    );
    let next = p.send(&legacy, 200).await;
    assert_eq!(next["place"]["manual"], false);
    assert_eq!(next["place"]["finished"], true);
    assert_eq!(next["revision"], 5);
    let old = Pair::op(&p.a, "place", 0, json!({"seconds":1.5,"action":"finish"}));
    let old = p.send(&old, 200).await;
    assert_eq!(old["place"]["seconds"], p.a["tracks"][0]["seconds"]);
    assert_eq!(old["place"]["manual"], false);
}

#[tokio::test]
async fn progress_rejects_hidden_pairs_and_a_pending_import() {
    let mut p = Pair::new().await;
    p.join().await;
    let import = Pair::op(&p.a, "import", 0, json!({"seconds":2.0,"hold":true}));
    p.send(&import, 200).await;
    p.refresh().await;
    p.send(&p.progress(false, "reset", true), 409).await;
    p.send(&p.progress(true, "finish", false), 409).await;
    let c = p.store.connect().unwrap();
    c.execute_batch("UPDATE library_policy SET enabled=1;
        INSERT INTO items SELECT 'private-track',l.library,'private-track',1,i.added,i.title,i.author,i.kind,i.tracks
        FROM items i CROSS JOIN private_libraries l JOIN users u ON u.id=l.owner
        WHERE u.username='reader' AND i.kind='audio';
        INSERT INTO user_pairs SELECT u.id,i.id,'private-track',1 FROM users u CROSS JOIN items i
        WHERE i.kind='epub' AND u.username='reader';").unwrap();
    let legacy = p.reader.clone();
    let token = sign_in(&p.app, "reader").await["accessToken"]
        .as_str()
        .unwrap()
        .to_owned();
    call(
        &p.app,
        "POST",
        "/v1/session/capabilities",
        &token,
        json!({"capabilities":["privateLibrariesV1"]}),
        200,
    )
    .await;
    let url = format!("/v1/items/{}", p.e["id"].as_str().unwrap());
    let visible = get(&p.app, &url, &token, 200).await;
    let hidden = get(&p.app, &url, &legacy, 200).await;
    assert_eq!(visible["pair"], "private-track");
    assert!(hidden["pair"].is_null());
    let pair = Pair::op(
        &visible,
        "progress",
        0,
        json!({"action":"finish","both":true,
        "otherGeneration":p.a["generation"],"otherBase":0}),
    );
    let ack = call(&p.app, "POST", "/v1/change", &token, pair.clone(), 200).await;
    assert_eq!(ack["otherPlace"]["manual"], true);
    call(&p.app, "POST", "/v1/change", &legacy, pair, 409).await;
    let invalid = Pair::op(
        &hidden,
        "progress",
        1,
        json!({"action":"reset","both":true,
        "otherGeneration":p.a["generation"],"otherBase":1}),
    );
    call(&p.app, "POST", "/v1/change", &legacy, invalid, 409).await;
    let current = get(&p.app, "/v1/items/private-track", &token, 200).await;
    assert_eq!(current["place"], ack["otherPlace"]);
}

#[tokio::test]
async fn untouched_status_round_trip_does_not_start_a_book_with_front_matter() {
    let mut p = Pair::new().await;
    let cookie = p.open_browser().await;
    p.submit_progress(false, "finish", false).await;
    let undone = p.submit_progress(false, "unfinished", false).await;
    assert_eq!(undone["place"]["spine"], 0);
    let raw: i64 = p
        .store
        .connect()
        .unwrap()
        .query_row(
            "SELECT spine FROM reading WHERE item=?",
            [p.e["id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(raw > 0);
    let page = async |url: &str| p.browser(url, &cookie, "", 200).await.1;
    assert!(!page("/").await.contains(">Continue</h1>"));
    assert!(
        !page("/library?state=current")
            .await
            .contains("class=\"tile\"")
    );
    assert!(page("/library?state=new").await.contains("class=\"tile\""));
}
