use super::*;
use std::collections::{HashMap, HashSet, VecDeque};

pub(super) fn pair<'a>(b: &'a Book, m: &'a Book) -> (&'a Book, &'a Book) {
    if b.kind == "epub" { (b, m) } else { (m, b) }
}
pub(in crate::http::web) fn follow(
    c: &Connection,
    u: &User,
    e: &Book,
    a: &Book,
) -> Api<(String, i64)> {
    let mode=c.query_row("SELECT coalesce((SELECT mode FROM native_follow WHERE user=?1 AND ebook=audio AND ebook IN (?2,?3) AND mode='apart'),(SELECT mode FROM native_follow WHERE user=?1 AND ebook=?2 AND audio=?3),(SELECT follow FROM preferences WHERE user=?1 AND ?2<>?3),'ask')",params![u.id,e.id,a.id],|r|r.get(0))?;
    let revision = rev(c, "preference", &u.id, "")?
        + rev(c, "follow", &u.id, &e.id)?
        + if e.id != a.id {
            rev(c, "follow", &u.id, &a.id)?
        } else {
            0
        };
    Ok((mode, revision))
}
fn job_state(state: &str) -> &str {
    match state {
        "ready" => "complete",
        "mismatch" => "failed",
        other => other,
    }
}

pub(super) async fn activity(State(s): State<App>, h: HeaderMap) -> Reply {
    s.request(&h, false, |c, u| {
        let mut stmt = activity::visible_jobs(c)?;
        let mut rows = stmt.query(params![u.id, "", rights(c, u)?.convert])?;
        let mut jobs = vec![];
        let at = now();
        while let Some(row) = rows.next()? {
            let text = |name: &str| row.get::<_, String>(name);
            let mut entry = json!({
                "id":text("id")?, "item":text("item")?,
                "ebook":row.get::<_,Option<String>>("ebook")?.unwrap_or_default(),
                "kind":text("kind")?, "state":job_state(&text("state")?),
                "progress":row.get::<_,i64>("progress")?, "updated":row.get::<_,i64>("updated")?,
                "expired":row.get::<_,Option<i64>>("expires")?.is_some_and(|t|t<=at)
            });
            if entry["kind"] == "align" {
                entry["revision"] = json!(rev(c, "analysis", &u.id, &text("item")?)?);
                if let Some(cause) = jobs::analysis_issue(&text("state")?, &text("note")?).0 {
                    entry["cause"] = json!(cause);
                }
            }
            jobs.push(entry);
        }
        Ok(Json(
            json!({"jobs":jobs,"waveforms":waveforms::summary(c, u)?}),
        ))
    })
    .await
}

pub(super) async fn author(State(s): State<App>, h: HeaderMap, Path(id): Path<String>) -> Reply {
    s.request(&h, false, move |c, u| {
        let profile = directories::lookup(c, u, &id)?;
        let portrait = if profile["imagePath"].is_string() {
            format!("/v1/portraits/{id}")
        } else {
            String::new()
        };
        Ok(Json(json!({"id":id, "libraryId":profile["libraryId"], "name":profile["name"],
            "description":profile["description"].as_str().unwrap_or_default(), "portrait":portrait})))
    }).await
}

pub(super) fn job(c: &Connection, u: &User, e: &Book, a: &Book) -> Api<Option<Value>> {
    let rev = rev(c, "analysis", &u.id, &a.id)?;
    let analyze = rights(c, u)?.analyze;
    Ok(c.query_row("SELECT id,state,progress,note,cursor,owner=user FROM reader_analysis WHERE user=? AND kind='align' AND item=? AND ebook=? ORDER BY updated DESC,rowid DESC LIMIT 1",
        params![u.id,a.id,e.id],|r| job_data(r,rev,analyze)).optional()?)
}

fn job_data(r: &rusqlite::Row<'_>, rev: i64, analyze: bool) -> rusqlite::Result<Value> {
    let state = r.get::<_, String>(1)?;
    let name = job_state(&state);
    let progress = r.get::<_, i64>(2)?;
    let (cause, note) = jobs::analysis_issue(&state, &r.get::<_, String>(3)?);
    Ok(
        json!({"id":r.get::<_,String>(0)?,"state":name,"progress":progress,
        "note":note,"cause":cause,"revision":rev,
        "canCancel":jobs::cancelable(&state) && (analyze || r.get::<_,bool>(5)?),
        "checkpoint":{"cursor":r.get::<_,i64>(4)?,"progress":progress}}),
    )
}
pub(in crate::http::web) use jobs::map_id;
pub(super) fn map_and_tie(
    c: &Connection,
    u: &User,
    e: &Book,
    a: &Book,
    mode: &str,
) -> Api<(Option<String>, bool)> {
    if u.download
        && let Some(map) = map_id(c, u, e, a)?
    {
        let tied = mode != "apart" && !blocked(c, u, e, a)? && positions::tied(c, u, e, a, &map)?;
        return Ok((Some(map), tied));
    }
    Ok((None, false))
}
fn marks(c: &Connection, u: &User, b: &Book, revision: i64) -> Api<Vec<Value>> {
    let mut stmt=c.prepare("SELECT m.id,m.seconds,m.spine,m.paragraph,m.label,n.anchor,m.added FROM marks m LEFT JOIN native_mark n ON m.id=n.id WHERE user=? AND item=? AND NOT EXISTS(SELECT 1 FROM removed_marks r WHERE r.id=m.id) ORDER BY m.added,m.id")?;
    let rows=stmt.query_map(params![u.id,b.id],|r|{
        let anchor=r.get::<_,Option<String>>(5)?.and_then(|s|serde_json::from_str::<Value>(&s).ok());
        Ok(json!({"id":r.get::<_,String>(0)?,"seconds":r.get::<_,f64>(1)?,"spine":r.get::<_,i64>(2)?,
             "paragraph":r.get::<_,i64>(3)?,"label":r.get::<_,String>(4)?,"anchor":anchor,"revision":revision,"added":r.get::<_,i64>(6)?}))
    })?;
    let mut list: Vec<Value> = rows.collect::<rusqlite::Result<_>>()?;
    if b.kind == "epub" && !list.is_empty() {
        let order = profiles::order(c, b)?;
        for mark in &mut list {
            let raw = mark["spine"].as_u64().ok_or(CONFLICT)? as usize;
            mark["spine"] = json!(order.binary_search(&raw).ok());
        }
    }
    Ok(list)
}

pub(super) fn current(c: &Connection, u: &User, b: &Book) -> Api<Value> {
    let p = place(c, u, b)?;
    let spine = if b.kind == "epub" && p.revision > 0 {
        profiles::order(c, b)?.binary_search(&p.spine).ok()
    } else {
        Some(p.spine)
    };
    let anchor = c
        .query_row(
            "SELECT anchor FROM native_anchor WHERE user=? AND item=? AND revision=?",
            params![u.id, b.id, p.revision],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    Ok(
        json!({"revision":p.revision,"seconds":p.seconds,"spine":spine,"paragraph":p.paragraph,"updated":p.updated,"finished":p.finished,"manual":p.manual,"anchor":anchor}),
    )
}
fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

// Some imported catalogs store a single genre as a string.
fn names(value: &Value) -> Vec<&str> {
    let values = value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(value));
    values
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .collect()
}

fn describe(c: &Connection, u: &User, b: &Book, opening: Option<&Opening>) -> Api<Value> {
    let mut offset = 0.;
    let path = if u.download { "files" } else { "playback" };
    let tracks=b.tracks.iter().enumerate().map(|(i,t)|{
        let url=format!("/v1/{path}/{}/{}",b.id,i+1);
        let value=json!({"path":if !u.download && b.kind!="audio"{""}else{&url},"mime":t.mime,"bytes":t.bytes,"seconds":t.secs,"offset":offset,"sha256":t.digest,"title":t.title});
        offset+=t.secs;
        value
    }).collect::<Vec<_>>();
    let times = if b.kind == "audio" {
        media::chapters(b)
    } else {
        vec![]
    };
    let chapters=times.iter().enumerate().map(|(i,(start,title))|
        json!({"start":start,"title":title,"end":times.get(i+1).map(|v|v.0).unwrap_or(offset)})
    ).collect::<Vec<_>>();
    let mut contributors = directories::contributors(b);
    for person in &mut contributors {
        person["portrait"] = json!(format!(
            "/v1/portraits/{}",
            person["id"].as_str().unwrap_or_default()
        ));
    }
    let mut stmt = c.prepare("SELECT source,external FROM edition_aliases WHERE item=?")?;
    let aliases = stmt
        .query_map([&b.id], |r| {
            Ok(json!({"source":r.get::<_,String>(0)?,"id":r.get::<_,String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stmt=c.prepare("SELECT id,seconds,revision,updated FROM native_held WHERE user=? AND item=? ORDER BY updated,id")?;
    let held=stmt.query_map(params![u.id,b.id],|r|Ok(json!({"id":r.get::<_,String>(0)?,"seconds":r.get::<_,f64>(1)?,"revision":r.get::<_,i64>(2)?,"updated":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mr = rev(c, "marks", &u.id, &b.id)?;
    let metadata: i64 = c.query_row("SELECT revision FROM editions WHERE id=?", [&b.id], |r| {
        r.get(0)
    })?;
    let series = &b.info["series"][0];
    let mut result = json!({
        "id":b.id,"library":b.library,"kind":b.kind,"generation":recording(&b.tracks),"title":b.title,
        "author":b.author,"contributors":contributors,"aliases":aliases,"added":b.added,"cover":format!("/v1/covers/{}",b.id),
        "series":series["name"].as_str().unwrap_or_default(),"number":series["sequence"].as_str().unwrap_or_default(),
        "description":b.info["description"].as_str().unwrap_or_default(),"genres":names(&b.info["genres"]),
        "narrators":b.info["narrators"].as_array().cloned().unwrap_or_default(),"metadataRevision":metadata,
        "tracks":tracks,"chapters":chapters,"place":current(c,u,b)?,"held":held,"progressActionsV1":true,
        "pair":null,"previous":null,"tied":false,"pairRevision":editions::pair_rev(c,&u.id,&b.id)?,"mapId":null,"analysis":null,
        "rating":ratings::get(c,u,b)?.unwrap_or_default(),"ratingRevision":rev(c,"rating",&u.id,&b.id)?,
        "bookmarks":marks(c,u,b,mr)?,"bookmarksRevision":mr,"follow":"ask","followRevision":0,
        "waveform":waveforms::path(c,b)?,"copies":profiles::copies(c,u,b)?
    });
    if libraries::capable(c, u)? {
        result["visibility"] = json!(if libraries::private(c, &b.library)? {
            "private"
        } else {
            "shared"
        });
        result["libraryId"] = json!(b.library);
        let revision: i64 = c.query_row(
            "SELECT coalesce((SELECT revision FROM managed_editions WHERE item=?),0)",
            [&b.id],
            |r| r.get(0),
        )?;
        result["audienceRevision"] = json!(revision);
        if libraries::activated(c)? && tools::eligible(c, u)? {
            result["sharingActions"] = json!(sharing::actions(c, u, &b.id)?);
        }
    }
    for field in [
        "subtitle",
        "isbn",
        "asin",
        "publisher",
        "publishedYear",
        "language",
    ] {
        result[field] = json!(text(&b.info[field]));
    }
    result["tags"] = json!(names(&b.info["tags"]));
    result["seriesList"] = Value::Array(
        b.info["series"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| s["name"].as_str().is_some_and(|v| !v.trim().is_empty()))
            .map(|s| json!({"id":text(&s["id"]), "name":s["name"], "number":text(&s["sequence"])}))
            .collect(),
    );
    // A freshly indexed profile and its extracted description belong to the
    // next delta. Spine offsets are identical: order() reads the same linear
    // package spine before indexing and from that generation's cache after.
    if b.kind == "epub" && !opening.is_some_and(|v| v.unindexed.contains(&b.id)) {
        let row = c
            .query_row(
                "SELECT profile,description FROM native_text WHERE item=? AND generation=?",
                params![b.id, recording(&b.tracks)],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((profile, description)) = row {
            if u.download
                && let Some(data) = profile
            {
                result["textProfile"] = serde_json::from_str(&data).map_err(|_| CONFLICT)?;
            }
            if b.info["description"].is_null() {
                result["description"] = json!(description);
            }
        }
    }
    if let Some(mate) = other(c, u, b)? {
        let (e, a) = pair(b, &mate);
        let (mode, revision) = follow(c, u, e, a)?;
        result["pair"] = json!(mate.id);
        result["follow"] = json!(mode);
        result["followRevision"] = json!(revision);
        result["analysis"] = match opening {
            Some(view) => view
                .jobs
                .get(&a.id)
                .map(|s| serde_json::from_str(s))
                .transpose()
                .map_err(|_| EXPIRED)?
                .unwrap_or_default(),
            None => json!(job(c, u, e, a)?),
        };
        let migration = c
            .query_row(
                "SELECT hold_id,first FROM native_migration WHERE user=? AND ebook=? AND audio=?",
                params![u.id, e.id, a.id],
                |r| Ok(json!({"id":r.get::<_,String>(0)?,"first":r.get::<_,String>(1)?})),
            )
            .optional()?;
        result["migrationHeld"] = json!(migration.is_some());
        result["migrationHold"] = json!(migration);
        if b.kind == "epub" {
            result["listeningHeld"] = json!(
                c.prepare("SELECT 1 FROM native_held WHERE user=? AND item=?")?
                    .exists(params![u.id, a.id])?
            );
        }
        let (map, tied) = map_and_tie(c, u, e, a, &mode)?;
        result["tied"] = json!(tied);
        result["previous"] = positions::previous::read(
            c,
            u,
            b,
            &mate,
            &result["place"],
            map.as_deref().filter(|_| mode != "apart"),
        )?;
        result["mapId"] = json!(map);
    } else {
        let (mode, revision) = follow(c, u, b, b)?;
        result["follow"] = json!(mode);
        result["followRevision"] = json!(revision);
    }
    Ok(result)
}

fn collections(c: &Connection, u: &User) -> Api<Vec<Value>> {
    let mut stmt=c.prepare("SELECT id,name,0 FROM collections WHERE user=?1 UNION ALL SELECT id,name,1 FROM shelves WHERE library IN (SELECT library FROM library_access WHERE user=?1) ORDER BY name,id")?;
    let mut out = vec![];
    for row in stmt.query_map([&u.id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, bool>(2)?,
        ))
    })? {
        let (key, name, shared) = row?;
        let (sql, revision) = if shared {
            (
                "SELECT item FROM shelf_books WHERE shelf=?1 AND item IN (SELECT id FROM items JOIN library_access USING(library) WHERE user=?2 AND active=1) ORDER BY rank,item",
                rev(c, "shelf", "", &key)?,
            )
        } else {
            (
                "SELECT item FROM membership WHERE collection=?1 AND item IN (SELECT id FROM items JOIN library_access USING(library) WHERE user=?2 AND active=1) ORDER BY added,item",
                rev(c, "collection", &u.id, &key)?,
            )
        };
        let items = c
            .prepare(sql)?
            .query_map(params![key, u.id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out.push(json!({"id":key,"name":name,"shared":shared,"revision":revision,"items":items}));
    }
    Ok(out)
}

#[derive(Deserialize)]
pub(super) struct Page {
    cursor: Option<String>,
    since: Option<String>,
}
const EXPIRED: Error = Error(Code::GONE);

// Only analysis checkpoints can move without changing a resource revision.
// Keep those fields from page one, never whole books, connections or WAL readers.
// A cache miss has the original 410/restart behavior. Every page authenticates,
// rechecks grants and reads all other fields in a fresh SQLite transaction.
#[derive(Default)]
pub(in crate::http) struct Catalogs(Mutex<VecDeque<Cached>>);
struct Cached {
    opening: Arc<Opening>,
    used: Instant,
}
impl Cached {
    fn valid(&self) -> bool {
        self.used.elapsed() < Duration::from_secs(300)
            && self.opening.at.elapsed() < Duration::from_secs(1800)
    }
}
struct Opening {
    at: Instant,
    prefix: String,
    seq: i64,
    clocks: HashMap<String, (i64, i64)>,
    jobs: HashMap<String, String>,
    unindexed: HashSet<String>,
}
impl Catalogs {
    fn remember(&self, c: &Connection, u: &User, prefix: String, seq: i64) -> Api<()> {
        let mut view = Opening {
            at: Instant::now(),
            prefix,
            seq,
            clocks: HashMap::new(),
            jobs: HashMap::new(),
            // Retain only IDs, never the contents of profiles or books.
            unindexed: c
                .prepare(
                    "SELECT i.id FROM items i JOIN library_access g USING(library) WHERE g.user=? AND i.active AND i.kind='epub'
                AND NOT EXISTS(SELECT 1 FROM native_text t WHERE t.item=i.id)",
                )?
                .query_map([&u.id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?,
        };
        let mut clocks =
            c.prepare("SELECT item,rev,seq FROM native_versions WHERE user=? AND kind='analysis'")?;
        let mut rows = clocks.query([&u.id])?;
        while let Some(r) = rows.next()? {
            view.clocks.insert(r.get(0)?, (r.get(1)?, r.get(2)?));
        }
        // Same newest-job ordering and public fields as job(). A pair and its
        // permissions cannot change without expiring the opening.
        let analyze = rights(c, u)?.analyze;
        let mut stmt = c.prepare(
            "SELECT w.id,w.state,w.progress,w.note,w.cursor,w.owner=w.user,w.item
            FROM reader_analysis w JOIN joined_books j ON j.audio=w.item AND j.ebook=w.ebook AND j.user=w.user
            WHERE j.user=? AND w.kind='align' ORDER BY w.updated DESC,w.rowid DESC",
        )?;
        let mut rows = stmt.query([&u.id])?;
        while let Some(r) = rows.next()? {
            let audio: String = r.get(6)?;
            if !view.jobs.contains_key(&audio) {
                let rev = view.clocks.get(&audio).map_or(0, |v| v.0);
                view.jobs
                    .insert(audio, job_data(r, rev, analyze)?.to_string());
            }
        }
        let mut cache = self.0.lock().map_err(|_| BUSY)?;
        cache.retain(|x| x.opening.prefix != view.prefix && x.valid());
        cache.push_front(Cached {
            opening: Arc::new(view),
            used: Instant::now(),
        });
        // Limit both concurrent walks and retained history for large libraries.
        // One large walk can always complete. Job JSON has only a UUID, numbers
        // and bounded public status strings, never the worker's diagnostics.
        cache.truncate(32);
        let mut records = 0;
        let keep = cache
            .iter()
            .take_while(|x| {
                records +=
                    x.opening.clocks.len() + x.opening.jobs.len() + x.opening.unindexed.len();
                records <= 65536
            })
            .count();
        cache.truncate(keep.max(1));
        Ok(())
    }
    fn find(&self, prefix: &str) -> Api<Arc<Opening>> {
        let cache = self.0.lock().map_err(|_| BUSY)?;
        let entry = cache
            .iter()
            .find(|x| x.opening.prefix == prefix && x.valid())
            .ok_or(EXPIRED)?;
        Ok(entry.opening.clone())
    }
    fn touch(&self, prefix: &str) -> Api<()> {
        let mut cache = self.0.lock().map_err(|_| BUSY)?;
        if let Some(idx) = cache.iter().position(|x| x.opening.prefix == prefix)
            && let Some(mut entry) = cache.remove(idx)
        {
            entry.used = Instant::now();
            cache.push_front(entry);
        }
        Ok(())
    }
}
impl Opening {
    // A heartbeat can overwrite the analysis sequence again after a state
    // transition. Always compare the control revision, not just the last tick.
    fn validate(&self, c: &Connection, u: &User, since: i64) -> Api<Vec<String>> {
        let mut changes =
            c.prepare("SELECT kind,item,rev FROM native_versions WHERE user IN ('',?) AND seq>?")?;
        let mut rows = changes.query(params![u.id, self.seq])?;
        let mut late = Vec::new();
        while let Some(r) = rows.next()? {
            let item: String = r.get(1)?;
            match r.get::<_, String>(0)?.as_str() {
                // Only the first background INSERT can be deferred. A new
                // edition, correction or removal still expires the cursor.
                "profile" if r.get::<_, i64>(2)? == 1 && self.unindexed.contains(&item) => continue,
                // Waveforms finish one by one after a scan. Each belongs to the
                // next delta and must not restart a walk through the catalog.
                // Copies of a book are found the same way.
                "waveform" | "copies" if r.get::<_, i64>(2)? == 1 => continue,
                "analysis" => (),
                _ => return Err(EXPIRED),
            }
            let &(rev, previous) = self.clocks.get(&item).ok_or(EXPIRED)?;
            if r.get::<_, i64>(2)? != rev {
                return Err(EXPIRED);
            }
            // Do not introduce a newly-changed item into an in-flight delta.
            if previous <= since {
                late.push(item);
            }
        }
        Ok(late)
    }
}

pub(super) async fn list(State(s): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let app = s.clone();
    preview_request(&s, &h, false, move |c, u| page(c, u, q, &app.catalogs)).await
}
fn page(c: &Connection, u: &User, q: Page, cache: &Catalogs) -> Reply {
    let mut v = account_info(c, u)?;
    let seq: i64 = c.query_row(
        "SELECT coalesce(max(seq),0) FROM native_versions WHERE user IN ('',?)",
        [&u.id],
        |r| r.get(0),
    )?;
    let snapshot = |n: i64| {
        format!(
            "{n}-{}",
            digest(&format!(
                "catalog-4/{}/{}/{}/{}/{n}",
                v["instance"], v["generation"], u.id, v["privateLibrariesV1"]
            ))
        )
    };
    let since = if let Some(token) = q.since {
        let n = token
            .split_once('-')
            .and_then(|(n, _)| n.parse::<i64>().ok())
            .ok_or(EXPIRED)?;
        if n>seq||snapshot(n)!=token||c.prepare("SELECT 1 FROM native_versions WHERE user IN ('',?) AND kind IN ('reset','preference') AND seq>?")?.exists(params![u.id,n])?{
                return Err(EXPIRED)
            }
        n
    } else {
        -1
    };
    let prefix_for = |n| digest(&format!("{}:{since}", snapshot(n)));
    let mut opening = None;
    let mut late = Vec::new();
    let after = if let Some(cursor) = &q.cursor {
        let (prefix, key) = cursor.split_once('.').ok_or(EXPIRED)?;
        if key.is_empty() {
            return Err(EXPIRED);
        }
        if prefix != prefix_for(seq) {
            let view = cache.find(prefix)?;
            if view.seq >= seq || prefix != prefix_for(view.seq) {
                return Err(EXPIRED);
            }
            late = view.validate(c, u, since)?;
            opening = Some(view);
        }
        key
    } else {
        ""
    };
    let pinned = opening.as_ref().map_or(seq, |frame| frame.seq);
    let token = snapshot(pinned);
    let prefix = prefix_for(pinned);
    if after.is_empty() {
        v["collections"] = json!(collections(c, u)?);
    }
    // Delta rows replace complete editions, including the bookmark list.
    // Grant changes invalidate the whole snapshot, even midway through a page.
    let mut list = c.prepare(
        "WITH changed(item) AS MATERIALIZED (
        SELECT DISTINCT item FROM native_versions WHERE ?3>=0 AND user IN ('',?1) AND seq>?3
        AND (kind NOT IN ('profile','waveform','copies') OR seq<=?5)
        AND (kind<>'analysis' OR item NOT IN (SELECT value FROM json_each(?4)))
    ), affected(item) AS (
        SELECT item FROM changed
        UNION SELECT ebook FROM joined_books WHERE user=?1 AND audio IN changed
        UNION SELECT audio FROM joined_books WHERE user=?1 AND ebook IN changed
    )
    SELECT i.id,i.active=1 FROM items i JOIN library_access g ON g.library=i.library
    WHERE g.user=?1 AND i.id>?2 AND i.kind IN ('epub','audio') AND
        ((?3<0 AND i.active=1) OR (?3>=0 AND i.id IN affected)) ORDER BY i.id LIMIT 51",
    )?;
    let mut items = vec![];
    let mut removed = vec![];
    let mut last = String::new();
    let mut size = v.to_string().len() + 256;
    let mut cursor = None;
    for row in list.query_map(
        params![u.id, after, since, json!(late).to_string(), pinned],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
    )? {
        let (key, active) = row?;
        let row = if active {
            describe(c, u, &book(c, &u.id, &key)?, opening.as_deref())?
        } else {
            json!(key)
        };
        size += row.to_string().len() + 1;
        if size > 8 * 1024 * 1024 || items.len() + removed.len() >= 50 {
            if last.is_empty() {
                return Err(Error(Code::PAYLOAD_TOO_LARGE));
            }
            cursor = Some(format!("{prefix}.{last}"));
            break;
        }
        if active {
            items.push(row)
        } else {
            removed.push(row)
        }
        last = key;
    }
    if q.cursor.is_none() && cursor.is_some() {
        cache.remember(c, u, prefix, seq)?;
    } else if q.cursor.is_some() {
        cache.touch(&prefix)?;
    }
    v["cursor"] = json!(cursor);
    v["snapshot"] = json!(token);
    v["items"] = Value::Array(items);
    v["removed"] = Value::Array(removed);
    Ok(Json(v))
}

pub(super) async fn detail(State(s): State<App>, h: HeaderMap, Path(key): Path<String>) -> Reply {
    preview_request(&s, &h, false, move |c, u| {
        describe(c, u, &book(c, &u.id, &key)?, None).map(Json)
    })
    .await
}
#[derive(Deserialize)]
pub(super) struct Selected {
    item: String,
}
pub(super) async fn bookmarks(
    State(s): State<App>,
    h: HeaderMap,
    Query(q): Query<Selected>,
) -> Reply {
    s.request(&h,false,move|c,u|{
        let b=book(c,&u.id,&q.item)?;
        let r=rev(c,"marks",&u.id,&b.id)?;
        Ok(Json(json!({"item":b.id,"generation":recording(&b.tracks),"revision":r,"bookmarks":marks(c,u,&b,r)?})))
    }).await
}
