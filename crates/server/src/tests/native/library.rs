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

fn library_link(html: &str, label: &str) -> String {
    html.split_once(&format!(">{label}</a>"))
        .unwrap()
        .0
        .rsplit_once("href=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
        .replace("&amp;", "&")
}

#[tokio::test]
async fn web_library_clear_filters_and_search_are_independent() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    c.execute_batch(
        "INSERT INTO libraries VALUES('field&sea','Field & Sea','/other');
         INSERT INTO grants SELECT id,'field&sea' FROM users WHERE username='reader';
         UPDATE items SET library='field&sea',title='Low tide & rock',author='Fern Green'
         WHERE kind='audio';
         INSERT INTO metadata SELECT id,
            '{\"series\":[{\"id\":\"s+1\",\"name\":\"Coasts\"}],\"genres\":[\"Essays\"]}',
            '{}',1,1,'test',NULL,NULL FROM items WHERE kind='audio';
         INSERT INTO shelves VALUES('c/1','field&sea','Beaches','',0);
         INSERT INTO shelf_books SELECT 'c/1',id,1 FROM items WHERE kind='audio';",
    )
    .unwrap();
    let reader = p.open_browser_as("reader").await;
    let visit = async |path: &str| p.browser(path, &reader, "", 200).await.1;
    let context = "genre=Essays&series=s%2B1&collection=c%2F1&author=Fern%20Green";
    let scope = "scope=library%3Afield%26sea";
    let initial = format!(
        "/library?{context}&q=tide%20%26&{scope}&format=epub&state=current&sort=author&view=list&page=2"
    );
    let page = visit(&initial).await;
    let clear = library_link(&page, "Clear filters");
    assert_eq!(
        clear,
        format!("/library?{context}&q=tide%20%26&{scope}&sort=author&view=list")
    );
    assert_eq!(
        library_link(&page, "Clear search"),
        format!("/library?{context}&{scope}&format=epub&state=current&sort=author&view=list")
    );
    let search = page
        .split_once(r#"role="search">"#)
        .unwrap()
        .1
        .split_once("</form>")
        .unwrap()
        .0;
    for (name, value) in [
        ("scope", "library:field&amp;sea"),
        ("author", "Fern Green"),
        ("series", "s+1"),
        ("collection", "c/1"),
        ("genre", "Essays"),
        ("format", "epub"),
        ("state", "current"),
        ("sort", "author"),
        ("view", "list"),
    ] {
        assert!(search.contains(&format!(r#"name="{name}" value="{value}""#)));
    }
    assert!(!page.contains(r#"name="page""#));
    let cleared = visit(&clear).await;
    assert!(cleared.contains("1 result") && cleared.contains("Low tide &amp; rock"));
    assert!(cleared.contains(r#"class="books list""#));
    assert!(!cleared.contains("Clear filters"));
    let both = visit(&library_link(&cleared, "Clear search")).await;
    assert!(!both.contains("Clear search"));
    assert!(both.contains(r#"value="author" selected>Author"#));
    assert!(both.contains(r#"value="library:field&amp;sea" selected>Field &amp; Sea"#));
    for (path, link) in [
        ("series", "series=s%2B1"),
        ("genres", "genre=Essays"),
        ("collections", "collection=c%2F1"),
    ] {
        let index = visit(&format!("/{path}?{scope}")).await;
        assert!(index.contains(&format!("/library?{link}&amp;{scope}")));
    }
    let authors = visit(&format!("/authors?{scope}")).await;
    assert!(authors.contains("Fern Green") && authors.contains(&format!("/genres?{scope}")));
    let author = visit(&library_link(&authors, "Fern Green")).await;
    assert!(author.contains(r#"name="author" value="Fern Green""#));
    assert!(author.contains(r#"class="filters" action="/library""#));
}

#[tokio::test]
async fn web_library_named_scope_is_per_login_and_rechecks_grants() {
    let mut p = Pair::new().await;
    p.join().await;
    let reader = p.open_browser_as("reader").await;
    let manager = p.open_browser().await;
    let c = p.store.connect().unwrap();
    c.execute_batch(
        "UPDATE library_policy SET enabled=1;
         INSERT INTO libraries VALUES('other','Household','/other');
         INSERT INTO grants SELECT id,'other' FROM users;
         UPDATE items SET library='other',title='Recording' WHERE kind='audio';
         UPDATE items SET title='Paperback' WHERE kind='epub';
         INSERT INTO reading SELECT u.id,i.id,0,2,1,2,1 FROM users u,items i
         WHERE u.username='reader' AND i.kind='epub';",
    )
    .unwrap();
    let path = "/library?scope=library%3Aother";
    let page = p.browser(path, &reader, "", 200).await.1;
    assert!(page.contains(r#"value="library:other" selected>Household"#));
    assert!(page.contains("<span>Household</span>"));
    assert!(page.contains("Recording") && !page.contains("Paperback"));
    assert!(!page.contains("+ Upload book"));
    assert!(page.contains(r#"href="/authors?scope=library%3Aother""#));
    assert!(page.contains(r#"href="/collections?scope=library%3Aother""#));
    for (query, count) in [
        ("format=both", 0),
        ("format=missing-ebook&state=new", 1),
        ("state=finished", 0),
    ] {
        let body = p
            .browser(&format!("{path}&{query}"), &reader, "", 200)
            .await
            .1;
        assert_eq!(body.matches(r#"class="tile""#).count(), count);
    }
    let req = Request::get(path)
        .header("cookie", &reader)
        .header("accept", "text/html")
        .body(Body::empty())
        .unwrap();
    let response = p.app.clone().oneshot(req).await.unwrap();
    let saved = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|h| h.to_str().unwrap())
        .find(|h| h.starts_with("__Host-pagehound-scope="))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let remembered = format!("{reader}; {saved}");
    let visit = async |url: &str| p.browser(url, &remembered, "", 200).await.1;
    assert!(visit("/").await.contains("Paperback"));
    assert!(visit("/library").await.contains("<span>Household</span>"));
    assert!(
        !visit("/library?scope=all")
            .await
            .contains("<span>Household</span>")
    );
    let all = visit("/library?scope=all&state=new").await;
    assert_eq!(library_link(&all, "Clear filters"), "/library?scope=all");
    assert!(all.contains(r#"href="/series?scope=all""#));
    assert!(all.contains(r#"name="scope" value="all""#));
    assert!(
        visit(&library_link(&all, "Clear filters"))
            .await
            .contains("Paperback")
    );
    let peer = p
        .browser("/library", &format!("{manager}; {saved}"), "", 200)
        .await
        .1;
    assert!(!peer.contains("<span>Household</span>"));
    assert!(peer.contains("+ Upload book"));
    c.execute("DELETE FROM grants WHERE library='other'", [])
        .unwrap();
    assert!(!visit("/library").await.contains("Household"));
    let revoked = p.browser(path, &remembered, "", 404).await.1;
    let unknown = p
        .browser("/library?scope=library%3Amissing", &remembered, "", 404)
        .await
        .1;
    assert_eq!(revoked, unknown);
    assert!(revoked.contains("Library unavailable") && !revoked.contains("Household"));
}

#[tokio::test]
async fn web_library_counts_finished_pairs_once_while_home_continues_the_other_edition() {
    let mut p = Pair::new().await;
    p.join().await;
    let c = p.store.connect().unwrap();
    let cookie = p.open_browser().await;
    c.execute_batch(
        "UPDATE items SET title='Narrated' WHERE kind='audio';
         INSERT INTO reading SELECT u.id,i.id,0,2,1,20,1 FROM users u,items i
         WHERE u.username='manager' AND i.kind='epub';
         INSERT INTO places(user,item,seconds,revision,started,updated)
         SELECT u.id,i.id,3,1,1,10 FROM users u,items i
         WHERE u.username='manager' AND i.kind='audio';",
    )
    .unwrap();
    let visit = async |path: &str| p.browser(path, &cookie, "", 200).await.1;
    let count = async |state: &str| {
        visit(&format!("/library?state={state}"))
            .await
            .matches(r#"class="tile""#)
            .count()
    };
    for (current, mode) in [(&p.a, "listen"), (&p.e, "read")] {
        assert_eq!(count("finished").await, 1);
        assert_eq!(count("current").await, 0);
        assert_eq!(count("new").await, 0);
        let finished = visit("/library?format=both&q=Narrated&state=finished&view=list").await;
        assert!(finished.contains("1 result") && finished.contains("Finished</small>"));
        let home = visit("/").await;
        let id = current["id"].as_str().unwrap();
        assert!(home.contains(&format!(r#"href="/book/{id}""#)));
        assert!(home.contains(&format!(
            r#"class="preferred" href="/switch/{id}?via={mode}""#
        )));
        c.execute_batch(
            "UPDATE reading SET finished=0,updated=10; UPDATE places SET finished=1,updated=20;",
        )
        .unwrap();
    }
    c.execute_batch("UPDATE places SET finished=0;").unwrap();
    let audio = p.a["id"].as_str().unwrap();
    assert!(
        visit("/")
            .await
            .contains(&format!(r#"href="/book/{audio}""#))
    );
    assert_eq!(count("current").await, 1);
    c.execute_batch("UPDATE places SET seconds=0;").unwrap();
    assert_eq!(count("current").await, 1);
    // A reset uses the first linear chapter, which can follow front matter.
    c.execute_batch(
        "UPDATE reading SET spine=2,paragraph=0;
         INSERT INTO native_anchor SELECT user,item,revision,'{\"reset\":true}' FROM reading;",
    )
    .unwrap();
    assert_eq!(count("new").await, 1);
    assert_eq!(count("current").await, 0);
    assert!(!visit("/").await.contains(">Continue</h1>"));
    c.execute_batch("UPDATE reading SET revision=2;").unwrap();
    assert_eq!(count("current").await, 1);
}

#[tokio::test]
async fn web_library_sort_uses_the_latest_visible_edition_for_dates() {
    let mut p = Pair::new().await;
    p.join().await;
    let c = p.store.connect().unwrap();
    let cookie = p.open_browser().await;
    c.execute_batch(
        "UPDATE items SET title='Sea',author='Adams',added=CASE kind WHEN 'audio' THEN 30 ELSE 10 END;
         INSERT INTO items SELECT 'river',library,'copy',1,20,'River','Young',kind,tracks
         FROM items WHERE kind='audio';
         INSERT INTO reading SELECT u.id,i.id,0,2,1,10,1 FROM users u,items i
         WHERE u.username='manager' AND i.kind='epub';
         INSERT INTO places(user,item,seconds,revision,started,updated)
         SELECT u.id,i.id,3,1,1,CASE i.id WHEN 'river' THEN 20 ELSE 30 END FROM users u,items i
         WHERE u.username='manager' AND i.kind='audio';",
    )
    .unwrap();
    let first = async |sort: &str| {
        let page = p
            .browser(&format!("/library?sort={sort}"), &cookie, "", 200)
            .await
            .1;
        assert_eq!(page.matches(r#"class="tile""#).count(), 2);
        page.split_once(r#"class="tile" href="/book/"#)
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .to_owned()
    };
    assert_eq!(first("title").await, "river");
    for sort in ["author", "recent", "added"] {
        assert_ne!(first(sort).await, "river", "{sort}");
    }
    c.execute(
        "UPDATE items SET active=0 WHERE kind='audio' AND id<>'river'",
        [],
    )
    .unwrap();
    for sort in ["recent", "added"] {
        assert_eq!(first(sort).await, "river", "{sort}");
    }
}

#[tokio::test]
async fn web_library_filter_apply_and_clear_preserve_series_and_collection_order() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let cookie = p.open_browser().await;
    c.execute_batch(
        "UPDATE items SET title=CASE kind WHEN 'epub' THEN 'Zebra' ELSE 'Apple' END;
         INSERT INTO metadata SELECT id,
            json_object('series',json_array(json_object('id','z','name','Animals',
            'sequence',CASE kind WHEN 'epub' THEN 1 ELSE 2 END))),
            '{}',1,1,'test',NULL,NULL FROM items;
         INSERT INTO shelves SELECT 'animals',library,'Wildlife','',0 FROM items LIMIT 1;
         INSERT INTO shelf_books SELECT 'animals',id,CASE kind WHEN 'epub' THEN 1 ELSE 2 END FROM items;",
    ).unwrap();
    let visit = async |url: &str| p.browser(url, &cookie, "", 200).await.1;
    for (filter, label) in [
        ("series=z", "Series order"),
        ("collection=animals", "Collection order"),
    ] {
        let url = format!("/library?{filter}");
        let page = visit(&url).await;
        assert!(page.contains(&format!(r#"<option value="" selected>{label}</option>"#)));
        let applied = visit(&format!("{url}&state=new&sort=")).await;
        let clear = library_link(&applied, "Clear filters");
        for view in [page, applied, visit(&clear).await] {
            assert!(
                view.find("Zebra").unwrap() < view.find("Apple").unwrap(),
                "{filter}"
            );
        }
        let sorted = visit(&format!("{url}&sort=title")).await;
        assert!(sorted.find("Apple").unwrap() < sorted.find("Zebra").unwrap());
    }
}

#[tokio::test]
async fn first_paragraph_native_fraction_counts_as_progress_only_for_a_current_anchor() {
    let p = Pair::new().await;
    let c = p.store.connect().unwrap();
    let cookie = p.open_browser().await;
    c.execute_batch("INSERT INTO reading SELECT u.id,i.id,0,0,1,11,0 FROM users u,items i
        WHERE u.username='manager' AND i.kind='epub';
        INSERT INTO native_anchor SELECT user,item,revision,'{\"locator\":{},\"fraction\":0.3}' FROM reading;").unwrap();
    let page = async |url: &str| p.browser(url, &cookie, "", 200).await.1;
    assert!(page("/").await.contains(">Continue</h1>"));
    assert!(
        page("/library?state=current")
            .await
            .contains("class=\"tile\"")
    );
    c.execute_batch("UPDATE native_anchor SET anchor='{\"total\":0.01}';")
        .unwrap();
    assert!(page("/").await.contains(">Continue</h1>"));
    c.execute_batch("UPDATE native_anchor SET anchor='{\"fraction\":0.3,\"reset\":true}';")
        .unwrap();
    assert!(!page("/").await.contains(">Continue</h1>"));
    c.execute_batch("UPDATE native_anchor SET anchor='{\"fraction\":0.3}',revision=2;")
        .unwrap();
    assert!(!page("/").await.contains(">Continue</h1>"));
}
