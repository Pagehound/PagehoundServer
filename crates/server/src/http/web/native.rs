//! Native clients use the same grants, positions, jobs and files as the
//! browser and listeners. Browser cookies are never accepted on this router.
use super::*;
use crate::catalog::recording;
mod catalog;
pub(in crate::http) use catalog::Catalogs;
mod change;
mod maps;
mod positions;
pub(crate) mod profiles;
pub(super) use catalog::{follow, map_id};
pub(super) use maps::web_ranges;
pub(super) use positions::{blocked, resolve, tied, web_cue, web_page};
pub(in crate::http) use positions::{external, hold};
pub(in crate::http) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/info", get(info))
        .route("/v1/maps/{id}", get(maps::get_map))
        .route("/v1/change", post(change::apply))
        .route("/v1/catalog", get(catalog::list))
        .route("/v1/changes", get(catalog::list))
        .route("/v1/items/{id}", get(catalog::detail))
        .route("/v1/authors/{id}", get(catalog::author))
        .route("/v1/activity", get(catalog::activity))
        .route("/v1/bookmarks", get(catalog::bookmarks))
        .route("/v1/session", post(session))
        .route("/v1/session/activity", post(sessions::activity))
        .route("/v1/activate", post(activate))
        .route("/v1/refresh", post(rotate))
        .route("/v1/logout", post(close))
        .route("/v1/me", get(profile))
        .route("/v1/appearance", get(appearance::get).put(appearance::put))
        .route(
            "/v1/reading",
            get(settings::get_reading).put(settings::put_reading),
        )
        .route("/v1/tools", post(tools::begin))
        .route("/v1/tools/close", post(tools::close))
        .route("/v1/files/{item}/{index}", get(original))
        .route("/v1/playback/{item}/{index}", get(original))
        .route("/v1/covers/{id}", get(art))
        .route("/v1/portraits/{id}", get(portrait))
        .layer(DefaultBodyLimit::max(128 * 1024))
        .merge(manage::routes())
}

pub(crate) fn init(c: &mut Connection) -> rusqlite::Result<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(include_str!("native/schema.sql"))?;
    // Retry missing profiles once after the cover and charset fixes, including
    // upgrades from the charset-only build. Preserve pending offline retries.
    if !tx.table_exists(None, "native_profile_retry")? {
        if tx.table_exists(None, "native_charset_retry")? {
            tx.execute_batch("ALTER TABLE native_charset_retry RENAME TO native_profile_retry")?;
        } else {
            tx.execute_batch("CREATE TABLE native_profile_retry(item TEXT PRIMARY KEY REFERENCES native_text(item) ON DELETE CASCADE) STRICT;")?;
        }
        tx.execute("INSERT OR IGNORE INTO native_profile_retry SELECT item FROM native_text WHERE profile IS NULL", [])?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO native_identity VALUES(1,?,1+(random() & 4611686018427387903),0)",
        [id()],
    )?;
    if !tx
        .prepare("SELECT 1 FROM pragma_table_info('native_migration') WHERE name='hold_id'")?
        .exists([])?
    {
        // Existing unfinished imports still need an identity for an explicit release.
        tx.execute_batch(
            "ALTER TABLE native_migration ADD COLUMN hold_id TEXT NOT NULL DEFAULT '';
            UPDATE native_migration SET hold_id=lower(hex(randomblob(16)));",
        )?;
    }
    if !tx
        .prepare("SELECT 1 FROM pragma_table_info('native_held') WHERE name='client_time'")?
        .exists([])?
    {
        tx.execute_batch("ALTER TABLE native_held ADD COLUMN client_time INTEGER NOT NULL DEFAULT 0;
            UPDATE native_held SET revision=revision+1, client_time=coalesce(
              (SELECT max(updated) FROM offline_updates WHERE user=native_held.user AND item=native_held.item AND 'offline:'||session=native_held.source),
              (SELECT max(client_time) FROM playback_updates WHERE user=native_held.user AND item=native_held.item AND 'live:'||ticket=native_held.source),0);")?;
    }
    if !tx
        .prepare("SELECT 1 FROM pragma_table_info('native_tie') WHERE name='positions'")?
        .exists([])?
    {
        tx.execute_batch("ALTER TABLE native_tie ADD COLUMN positions TEXT")?;
    }
    // Replace the earlier trigger that ignored windows within the same percent.
    tx.execute_batch("DROP TRIGGER IF EXISTS native_work_UPDATE")?;
    // The first theme choice inserts a row with the implicit follow policy.
    // Upgrade existing triggers so this cannot invalidate a pending position.
    tx.execute_batch("DROP TRIGGER IF EXISTS native_preferences_INSERT")?;
    // Web, CLI imports and listeners can all change the same resources.
    // Maintain the clocks in SQLite so they cannot miss another writer.
    for (table, kind, user, keys) in [
        ("ratings", "rating", "$.user", "$.item"),
        ("reading", "place", "$.user", "$.item"),
        ("places", "place", "$.user", "$.item"),
        ("marks", "marks", "$.user", "$.item"),
        (
            "removed_marks",
            "marks",
            "(SELECT user FROM marks WHERE id=$.id)",
            "(SELECT item FROM marks WHERE id=$.id)",
        ),
        ("native_tie", "tie", "$.user", "$.ebook|$.audio"),
        ("native_way_back", "previous", "$.user", "$.item"),
        ("native_migration", "migration", "$.user", "$.ebook|$.audio"),
        ("native_held", "held", "$.user", "$.item"),
        ("pairs", "pair", "''", "$.ebook|$.audio"),
        ("work", "analysis", "''", "$.item|$.ebook"),
        ("native_text", "profile", "''", "$.item"),
        ("metadata", "metadata", "''", "$.item"),
        ("edition_aliases", "alias", "''", "$.item"),
        ("items", "edition", "''", "$.id"),
        ("native_follow", "follow", "$.user", "$.ebook|$.audio"),
        ("preferences", "preference", "$.user", "''"),
        ("native_finish", "finish", "$.user", "''"),
        ("collections", "collection", "$.user", "$.id"),
        (
            "membership",
            "collection",
            "(SELECT user FROM collections WHERE id=$.collection)",
            "$.collection",
        ),
        ("shelves", "shelf", "''", "$.id"),
        ("shelf_books", "shelf", "''", "$.shelf"),
        ("libraries", "reset", "''", "''"),
        ("grants", "reset", "$.user", "''"),
        ("users", "reset", "$.id", "''"),
        ("profiles", "reset", "''", "''"),
        ("portrait_edits", "reset", "''", "''"),
        ("managers", "reset", "$.user", "''"),
        ("user_permissions", "reset", "$.user", "''"),
        ("server_options", "reset", "''", "''"),
    ] {
        for (op, row) in [("INSERT", "NEW"), ("DELETE", "OLD"), ("UPDATE", "NEW")] {
            let user = user.replace('$', row);
            let mut body = String::new();
            for key in keys.split('|') {
                let key = key.replace('$', row);
                // Progress ticks advance the delta clock but leave controls
                // usable until the actual state or job identity changes.
                let increment = if table == "work" && op == "UPDATE" {
                    "(NEW.state<>OLD.state)"
                } else {
                    "1"
                };
                body+=&format!("INSERT INTO native_versions SELECT '{kind}',{user},{key},1,seq FROM native_identity WHERE {key} IS NOT NULL AND {user} IS NOT NULL
                 ON CONFLICT(kind,user,item) DO UPDATE SET seq=excluded.seq,rev=rev+{increment};");
            }
            let condition = match (table, op) {
                ("work", "UPDATE") => {
                    "WHEN NEW.kind='align' AND (NEW.state<>OLD.state OR NEW.progress<>OLD.progress OR NEW.cursor<>OLD.cursor OR NEW.note<>OLD.note)"
                }
                ("work", "INSERT") => "WHEN NEW.kind='align'",
                ("work", "DELETE") => "WHEN OLD.kind='align'",
                ("preferences", "INSERT") => "WHEN NEW.follow<>'ask'",
                ("preferences", "UPDATE") => "WHEN NEW.follow<>OLD.follow",
                _ => "",
            };
            tx.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS native_{table}_{op} AFTER {op} ON {table} {condition}
                BEGIN UPDATE native_identity SET seq=seq+1;{body} END;"
            ))?;
        }
    }
    tx.commit()
}

fn rev(c: &Connection, kind: &str, user: &str, item: &str) -> Api<i64> {
    Ok(c.query_row(
        "SELECT rev FROM native_versions WHERE kind=? AND user=? AND item=?",
        params![kind, user, item],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or_default())
}

fn identity(c: &Connection) -> Api<Value> {
    Ok(c.query_row("SELECT instance,generation FROM native_identity",[],|r|Ok(json!({"product":"Pagehound","version":1,"instance":r.get::<_,String>(0)?,"generation":r.get::<_,i64>(1)?})))?)
}
pub(super) fn finish_revision(c: &Connection, u: &User) -> Api<i64> {
    rev(c, "finish", &u.id, "")
}
fn account_info(c: &Connection, u: &User) -> Api<Value> {
    let p = rights(c, u)?;
    let mut v = identity(c)?;
    v["userId"] = json!(u.id);
    v["username"] = json!(u.name);
    v["download"] = json!(u.download);
    v["manage"] = json!(manager(c, u)?);
    v["analyze"] = json!(p.analyze);
    v["metadata"] = json!(p.metadata);
    v["admin"] = json!(admin(u));
    v["invite"] = json!(p.invite);
    v["upload"] = json!(p.upload);
    v["install"] = json!(p.install);
    v["convert"] = json!(p.convert);
    v["bookmarkNotes"] = json!(true);
    let native = tools::eligible(c, u)?;
    v["tools"] = json!(native);
    v["nativeManage"] = json!(native);
    v["markRead"] = json!(
        c.prepare("SELECT 1 FROM native_finish WHERE user=? AND mark")?
            .exists([&u.id])?
    );
    v["finishRevision"] = json!(rev(c, "finish", &u.id, "")?);
    let mut q = c.prepare(
        "SELECT id,name FROM libraries JOIN grants ON library=id WHERE user=? ORDER BY id",
    )?;
    let libs = q
        .query_map([&u.id], |r| {
            Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    v["libraries"] = json!(libs);
    Ok(v)
}
async fn info(State(s): State<App>) -> Reply {
    s.run(|c| identity(c).map(Json)).await
}
async fn profile(State(s): State<App>, h: HeaderMap) -> Reply {
    preview_request(&s, &h, false, |c, u| account_info(c, u).map(Json)).await
}
fn tokens(c: &Connection, login: &str) -> Reply {
    let (u, access, refresh) = issue_tokens(c, login)?;
    let mut v = account_info(c, &u)?;
    v["accessToken"] = json!(access);
    v["refreshToken"] = json!(refresh);
    Ok(Json(v))
}

// Preview tokens have no corresponding bearer or refresh credential on any
// other API. Only catalog, account, activation and sign-out accept them.
async fn preview_request(
    s: &App,
    h: &HeaderMap,
    write: bool,
    work: impl FnOnce(&Connection, &User) -> Reply + Send + 'static,
) -> Reply {
    let token = bearer(h)?;
    s.run(move |c| {
        let tx = c.transaction_with_behavior(if write {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let access = tx
            .query_row(
                "SELECT access FROM logins JOIN native_preview ON login=id WHERE token=?",
                [&token],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or(token);
        let user = authenticate(&tx, &access)?;
        let reply = work(&tx, &user)?;
        tx.commit()?;
        Ok(reply)
    })
    .await
}
#[derive(Deserialize)]
struct SignIn {
    #[serde(flatten)]
    credentials: Credentials,
    #[serde(default)]
    preview: bool,
}
async fn activate(State(s): State<App>, h: HeaderMap) -> Reply {
    preview_request(&s, &h, true, |c, u| {
        if c.execute("DELETE FROM native_preview WHERE login=?", [&u.login])? != 1 {
            return Err(DENIED);
        }
        c.execute(
            "UPDATE logins SET expires=? WHERE id=?",
            params![now() + sessions::WINDOW, u.login],
        )?;
        c.execute("INSERT INTO native_devices VALUES(?)", [&u.login])?;
        tokens(c, &u.login)
    })
    .await
}
async fn session(State(s): State<App>, h: HeaderMap, Json(f): Json<SignIn>) -> Reply {
    if h.contains_key(header::AUTHORIZATION) {
        return Err(DENIED);
    }
    open_login(s, f.credentials, move |c, login| {
        if !f.preview {
            c.execute("INSERT INTO native_devices VALUES(?)", [login])?;
            return tokens(c, login);
        }
        let (u, _, _) = issue_tokens(c, login)?;
        let token = format!("{}{}", id(), id());
        c.execute(
            "UPDATE logins SET expires=? WHERE id=?",
            params![now() + HOUR / 4, login],
        )?;
        c.execute(
            "INSERT INTO native_preview VALUES(?,?)",
            params![login, digest(&token)],
        )?;
        let mut v = account_info(c, &u)?;
        v["accessToken"] = json!(token);
        v["refreshToken"] = Value::Null;
        v["preview"] = json!(true);
        Ok(Json(v))
    })
    .await
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Refresh {
    refresh_token: String,
}
async fn rotate(State(s): State<App>, Json(f): Json<Refresh>) -> Reply {
    s.run(move |c| {
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let login = tx
            .query_row(
                "SELECT id FROM logins WHERE refresh=? AND expires>?",
                params![digest(&f.refresh_token), now()],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or(DENIED)?;
        let v = tokens(&tx, &login)?;
        tx.commit()?;
        Ok(v)
    })
    .await
}
async fn close(State(s): State<App>, h: HeaderMap) -> Reply {
    let app = s.clone();
    preview_request(&s, &h, true, move |c, u| {
        c.execute("DELETE FROM logins WHERE id=?", [&u.login])?;
        app.uploads.discard(&u.login);
        Ok(Json(json!({"ok":true})))
    })
    .await
}
async fn original(
    State(s): State<App>,
    h: HeaderMap,
    method: Method,
    uri: OriginalUri,
    Path((key, index)): Path<(String, usize)>,
) -> Api<Response> {
    let download = uri.path().starts_with("/v1/files/");
    let (b, login) = s
        .request(&h, false, move |c, u| {
            let b = book(c, &u.id, &key)?;
            if (download && !u.download) || (!download && b.kind != "audio") {
                return Err(FORBIDDEN);
            }
            Ok((b, u.login.clone()))
        })
        .await?;
    let played = !download && method == Method::GET;
    let response = stream::browser(s.clone(), h, method, b, index, login.clone(), download).await?;
    if played && response.status().is_success() {
        sessions::after(&s, login).await;
    }
    Ok(response)
}
async fn art(State(s): State<App>, h: HeaderMap, Path(key): Path<String>) -> Api<Response> {
    let _slot = s.image_slot().await?;
    let b = s
        .request(&h, false, move |c, u| book(c, &u.id, &key))
        .await?;
    media::render_cover(&s, b).await
}

async fn portrait(State(s): State<App>, h: HeaderMap, Path(key): Path<String>) -> Api<Response> {
    let _slot = s.image_slot().await?;
    s.request(&h, false, move |c, u| directories::portrait(c, u, &key))
        .await
}
