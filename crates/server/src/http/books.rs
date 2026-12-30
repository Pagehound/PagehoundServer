use super::*;
use axum::body::Bytes;

fn accessible(c: &Connection, u: &User) -> Api<Vec<Value>> {
    let mut q=c.prepare("SELECT l.id,l.name FROM libraries l JOIN grants g ON l.id=g.library WHERE g.user=? ORDER BY l.name")?;
    let rows = q.query_map([&u.id], |r| {
        Ok(
            json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,
        "displayOrder":1,"icon":"audiobooks","mediaType":"book","folders":[],"settings":{}}),
        )
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
// A migrated client can retain its old library UUID. An alias changes
// lookup only. Every request still needs a current grant to the target.
pub(super) fn canonical(lib: &str) -> String {
    if let Ok(pair) = std::env::var("PAGEHOUND_LIBRARY_ALIAS")
        && let Some((old, current)) = pair.split_once('=')
        && old == lib
        && uuid::Uuid::parse_str(old).is_ok()
        && uuid::Uuid::parse_str(current).is_ok()
    {
        return current.to_owned();
    }
    lib.to_owned()
}
pub(super) fn shelf(c: &Connection, u: &User, id: &str) -> Api<Value> {
    let id = canonical(id);
    accessible(c, u)?
        .into_iter()
        .find(|v| v["id"] == id)
        .ok_or(MISSING)
}
pub(super) async fn libraries(State(s): State<App>, h: HeaderMap) -> Reply {
    s.listener(&h, false, |c, u| {
        Ok(Json(json!({"libraries":accessible(c,u)?})))
    })
    .await
}
pub(super) async fn library(State(s): State<App>, h: HeaderMap, Path(id): Path<String>) -> Reply {
    s.listener(&h, false, move |c, u| Ok(Json(shelf(c, u, &id)?)))
        .await
}

pub(super) fn book(c: &Connection, user: &str, id: &str) -> Api<Book> {
    c.query_row(
        &format!("{SELECT} AND i.id=?2"),
        params![user, id],
        Book::from_row,
    )
    .optional()?
    .ok_or(MISSING)
}
// Several clients key their now-playing entry by file inode across the
// whole library. Track order is relative to one item and is not an ID.
pub(super) fn file_id(key: &str, index: usize) -> String {
    let bytes = Sha256::digest(format!("file:{key}:{index}").as_bytes());
    // Fit exactly in a JavaScript Number, outside the legacy index range.
    ((u64::from_be_bytes(bytes[..8].try_into().unwrap()) >> 12) | (1 << 52)).to_string()
}
pub(super) fn item(b: &Book) -> Value {
    let mut offset = 0.;
    let mut files = Vec::new();
    let mut tracks = Vec::new();
    let mut chapters = Vec::new();
    for (i, t) in b.tracks.iter().enumerate() {
        let index = i + 1;
        let ino = file_id(&b.id, index);
        let name = t.filename();
        let ext = name.rsplit('.').next().unwrap_or_default().to_lowercase();
        let meta = json!({"filename":name,"ext":format!(".{ext}"),"path":format!("/{}/{name}",b.id),
            "relPath":name,"size":t.bytes,"mtimeMs":b.added,"ctimeMs":b.added,"birthtimeMs":b.added});
        files.push(json!({"ino":ino,"metadata":meta,"fileType":if b.kind=="audio"{"audio"}else{"ebook"},"addedAt":b.added,"updatedAt":b.added}));
        if b.kind == "audio" {
            tracks.push(json!({"id":ino,"index":index,"ino":ino,"metadata":meta,"duration":t.secs,"title":t.title,
                "startOffset":offset,"bitRate":(t.bytes as f64*8./t.secs.max(0.001)).round() as u64,"mimeType":t.mime,"codec":if t.mime=="audio/mp4"{"aac"}else{"mp3"},
                "contentUrl":format!("/api/items/{}/file/{ino}",b.id),"chapters":[],"metaTags":{},
                "addedAt":b.added,"updatedAt":b.added,"exclude":false,"manuallyVerified":false}));
            if b.tracks.len() > 1 {
                chapters.push(json!({"id":i,"title":t.title,"start":offset,"end":offset+t.secs}));
            }
            offset += t.secs;
        }
    }
    let ebook = if b.kind == "epub" {
        Some(
            json!({"ino":files[0]["ino"],"metadata":files[0]["metadata"],"ebookFormat":"epub","addedAt":b.added,"updatedAt":b.added}),
        )
    } else {
        None
    };
    if b.kind == "audio"
        && b.tracks
            .iter()
            .any(|t| t.chapters.as_ref().is_some_and(|v| !v.is_empty()))
    {
        let list = media::chapters(b);
        chapters = list
            .iter()
            .enumerate()
            .map(|(i, (start, title))| {
                let end = list.get(i + 1).map_or(b.duration(), |v| v.0);
                json!({"id":i,"start":start,"title":title,"end":end})
            })
            .collect();
        if tracks.len() == 1 {
            tracks[0]["chapters"] = json!(chapters);
        }
    }
    let authors = directories::contributors(b);
    let series = b.info["series"].as_array().cloned().unwrap_or_default();
    let names = |key: &str| b.info[key].as_array().cloned().unwrap_or_default();
    let narrators = names("narrators");
    let mut data = json!({"id":b.id,"libraryId":b.library,"folderId":b.library,"path":format!("/{}",b.id),"relPath":b.id,
        "ino":b.id,"isFile":b.tracks.len()==1,"isMissing":false,"isInvalid":false,"mediaType":"book",
        "numFiles":files.len(),"size":b.size(),"addedAt":b.added,"updatedAt":b.added,"libraryFiles":files,
        "media":{"id":b.id,"libraryItemId":b.id,"size":b.size(),"coverPath":format!("/api/items/{}/cover",b.id),"tags":names("tags"),
        "metadata":{"title":b.title,"titleIgnorePrefix":b.title,"authorName":b.author,"authors":authors,
        "narrators":narrators,"narratorName":narrators.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),"series":series,"seriesName":series.first().and_then(|s|s["name"].as_str()).unwrap_or_default(),"genres":names("genres"),"explicit":false,"abridged":false},
        "duration":b.duration(),"numTracks":tracks.len(),"numAudioFiles":tracks.len(),"tracks":tracks,"audioFiles":tracks,
        "chapters":chapters,"numChapters":chapters.len(),"ebookFile":ebook}});
    for key in [
        "isbn",
        "asin",
        "publisher",
        "publishedYear",
        "language",
        "description",
        "subtitle",
        "explicit",
        "abridged",
    ] {
        if !b.info[key].is_null() {
            data["media"]["metadata"][key] = b.info[key].clone();
        }
    }
    if let Some(at) = b.info["updated"].as_i64() {
        data["updatedAt"] = json!(at)
    }
    data
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Page {
    page: u32,
    limit: u32,
    q: String,
    filter: String,
    sort: String,
    desc: String,
}
impl Page {
    fn descending_sequence(&self) -> bool {
        self.filter.starts_with("series.") && self.sort == "sequence" && self.desc == "1"
    }
}
fn listing(
    c: &Connection,
    u: &User,
    lib: &str,
    q: &Page,
    recent: bool,
) -> Api<(Vec<Value>, i64, u32, i64)> {
    shelf(c, u, lib)?;
    let lib = canonical(lib);
    let limit = if q.limit == 0 { 50 } else { q.limit.min(100) };
    let start = i64::from(q.page) * i64::from(limit);
    if q.q.len() > 512 {
        return Err(BAD);
    }
    let group = directories::Group::parse(c, &lib, &q.filter)?;
    let (membership, key) = group.membership();
    let filter = format!(
        " AND i.library=?2 AND {membership} AND (instr(lower(i.title),lower(?4))>0 OR instr(lower(i.author),lower(?4))>0)"
    );
    let total=c.query_row(&format!("SELECT COUNT(*) FROM editions i JOIN grants g ON g.library=i.library WHERE i.active=1 AND g.user=?1{filter}"),params![u.id,lib,key,q.q],|r|r.get(0))?;
    let order = if recent {
        "i.added DESC,i.id".to_owned()
    } else {
        group.order(q.descending_sequence())
    };
    let mut stmt = c.prepare(&format!(
        "{SELECT}{filter} ORDER BY {order} LIMIT ?5 OFFSET ?6"
    ))?;
    let mut results = Vec::new();
    for b in stmt.query_map(params![u.id, lib, key, q.q, limit, start], Book::from_row)? {
        let mut row = item(&b?);
        if let directories::Group::Series(id) = &group
            && let Some(series) = row["media"]["metadata"]["series"]
                .as_array()
                .and_then(|all| all.iter().find(|s| s["id"] == *id))
        {
            row["series"] = series.clone();
        }
        results.push(row);
    }
    Ok((results, total, limit, start))
}
pub(super) async fn items(
    State(s): State<App>,
    h: HeaderMap,
    Path(lib): Path<String>,
    Query(mut q): Query<Page>,
) -> Reply {
    if q.limit == 0
        && h.get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.to_ascii_lowercase().contains("prologue"))
    {
        q.limit = 100
    }
    s.listener(&h, false, move |c, u| {
        let (results, total, limit, offset) = listing(c, u, &lib, &q, false)?;
        let mut response = json!({
            "results":results,"total":total,"limit":limit,"page":q.page,"offset":offset,
            "mediaType":"book","sortDesc":q.descending_sequence(),"minified":false,
            "collapseseries":false,"include":""
        });
        if !q.filter.is_empty() {
            response["filterBy"] = json!(q.filter);
        }
        Ok(Json(response))
    })
    .await
}
pub(super) async fn search(
    State(s): State<App>,
    h: HeaderMap,
    method: axum::http::Method,
    Path(lib): Path<String>,
    Query(q): Query<Page>,
) -> Reply {
    let searching = method == axum::http::Method::GET && !q.q.trim().is_empty();
    let (result, login) = s
        .listener(&h, false, move |c, u| {
            let (hits, _, _, _) = listing(c, u, &lib, &q, false)?;
            let books: Vec<_> = hits
                .into_iter()
                .map(|b| json!({"libraryItem":b,"matchKey":null,"matchText":null}))
                .collect();
            Ok((
                Json(json!({"book":books,"authors":[],"series":[],"tags":[],"narrators":[]})),
                u.login.clone(),
            ))
        })
        .await?;
    if searching {
        sessions::after(&s, login).await;
    }
    Ok(result)
}
pub(super) async fn shelves(State(s): State<App>, h: HeaderMap, Path(lib): Path<String>) -> Reply {
    s.listener(&h,false,move|c,u|{
        let lib=canonical(&lib);
        let (new,total,_,_)=listing(c,u,&lib,&Page{limit:12,..Page::default()},true)?;
        let mut shelves=vec![];
        let mut stmt=c.prepare(&format!("{SELECT} AND i.library=?2 AND i.id IN (SELECT item FROM places WHERE user=?1 AND seconds>0 AND finished=0 AND hidden=0) ORDER BY (SELECT updated FROM places WHERE user=?1 AND item=i.id) DESC LIMIT 12"))?;
        let mut active=Vec::new();
        for b in stmt.query_map(params![u.id,lib],Book::from_row)?{active.push(item(&b?))}
        if !active.is_empty(){
            shelves.push(json!({"id":"continue-listening","label":"Continue Listening","labelStringKey":"LabelContinueListening","type":"book","total":active.len(),"entities":active}));
        }
        if total>0{shelves.push(json!({"id":"recently-added","label":"Recently Added","labelStringKey":"LabelRecentlyAdded","type":"book","total":total,"entities":new}))}
        Ok(Json(json!(shelves)))
    }).await
}
pub(super) async fn detail(State(s): State<App>, h: HeaderMap, Path(id): Path<String>) -> Reply {
    let (b, place) = s
        .listener(&h, true, move |c, u| {
            let b = book(c, &u.id, &id)?;
            let place = position(c, &u.id, &b)?.unwrap_or_default();
            if b.kind == "audio" {
                offline::observe(c, u, &id, place["revision"].as_i64().unwrap_or(0))?;
            }
            Ok((b, place))
        })
        .await?;
    let mut detail = item(&b);
    detail["userMediaProgress"] = place;
    Ok(Json(detail))
}

fn position(c: &Connection, user: &str, b: &Book) -> Api<Option<Value>> {
    Ok(c.query_row("SELECT seconds,started,updated,revision,finished,finished_at,hidden FROM places WHERE user=? AND item=?",params![user,b.id],|r|{
        let cur=r.get::<_,f64>(0)?;
        Ok(json!({"id":format!("{user}-{}",b.id),"userId":user,"libraryItemId":b.id,"episodeId":null,
            "mediaItemType":"book","mediaItemId":b.id,"duration":b.duration(),"currentTime":cur,"progress":if b.duration()>0. {(cur/b.duration()).min(1.)}else{0.},
            "isFinished":r.get::<_,bool>(4)?,"hideFromContinueListening":r.get::<_,bool>(6)?,"ebookLocation":null,"ebookProgress":0,
            "startedAt":r.get::<_,i64>(1)?,"lastUpdate":r.get::<_,i64>(2)?,"revision":r.get::<_,i64>(3)?,"finishedAt":r.get::<_,Option<i64>>(5)?}))
    }).optional()?)
}
pub(super) fn account(c: &Connection, u: &User) -> Reply {
    let libraries = accessible(c, u)?;
    let ids: Vec<_> = libraries.iter().map(|l| &l["id"]).collect();
    let mut stmt = c.prepare(&format!(
        "{SELECT} AND i.id IN (SELECT item FROM places WHERE user=?1)"
    ))?;
    let mut places = Vec::new();
    for b in stmt.query_map([&u.id], Book::from_row)? {
        if let Some(p) = position(c, &u.id, &b?)? {
            places.push(p)
        }
    }
    Ok(Json(
        json!({"user":{"id":u.id,"type":u.role,"username":u.name,"isActive":true,"isLocked":false,
        "token":null,"mediaProgress":places,"bookmarks":directories::marks(c,u,"")?,"seriesHideFromContinueListening":[],
        "librariesAccessible":ids,"itemTagsSelected":[],"permissions":{"download":u.download,"accessAllLibraries":false,
        "accessAllTags":true,"accessExplicitContent":true,"update":false,"delete":false,"upload":false}},
        "userDefaultLibraryId":ids.first(),"serverSettings":{"serverName":web::name(c),"version":VERSION,"language":"en-us",
        "bookshelfView":1,"homeBookshelfView":1,"chromecastEnabled":false},"ereaderDevices":[]}),
    ))
}

pub(super) async fn me(State(s): State<App>, h: HeaderMap) -> Reply {
    s.listener(&h, false, |c, u| {
        let Json(mut profile) = account(c, u)?;
        Ok(Json(profile["user"].take()))
    })
    .await
}

pub(super) async fn progress(State(s): State<App>, h: HeaderMap, Path(id): Path<String>) -> Reply {
    s.listener(&h, true, move |c, u| {
        let p = position(c, &u.id, &book(c, &u.id, &id)?)?.ok_or(MISSING)?;
        offline::observe(c, u, &id, p["revision"].as_i64().ok_or(BAD)?)?;
        Ok(Json(p))
    })
    .await
}

pub(super) async fn play(
    State(s): State<App>,
    h: HeaderMap,
    Path(key): Path<String>,
    Json(body): Json<Value>,
) -> Reply {
    s.listener(&h,true,move|c,u|{
        let b=book(c,&u.id,&key)?;
        if b.kind!="audio" || body["forceTranscode"]==true{return Err(Error(Code::UNPROCESSABLE_ENTITY))}
        let item=item(&b);
        let time=now();
        let place=position(c,&u.id,&b)?.unwrap_or_default();
        let start=place["currentTime"].as_f64().unwrap_or_default();
        let rev=place["revision"].as_i64().unwrap_or_default();
        offline::observe(c,u,&key,rev)?;
        sessions::record(c,&u.login)?;
        let session=id();
        // Some listeners construct this route, others use the advertised
        // content URL. Neither needs file-download permission to play.
        let mut audio=item["media"]["tracks"].clone();
        for (i,track) in audio.as_array_mut().ok_or(BAD)?.iter_mut().enumerate(){
            track["contentUrl"]=json!(format!("/public/session/{session}/track/{}",i+1));
        }
        c.execute("DELETE FROM playback WHERE (login=? AND item=?) OR expires<=?",params![u.login,b.id,time])?;
        c.execute("INSERT INTO playback VALUES(?,?,?,?,?)",params![digest(&session),u.login,b.id,rev,time+HOUR])?;
        Ok(Json(json!({"id":session,"userId":u.id,"libraryId":b.library,"libraryItemId":b.id,"bookId":b.id,"episodeId":null,
            "mediaType":"book","mediaMetadata":item["media"]["metadata"],"chapters":item["media"]["chapters"],
            "displayTitle":b.title,"displayAuthor":b.author,"coverPath":format!("/api/items/{}/cover",b.id),"duration":b.duration(),"playMethod":0,
            "mediaPlayer":body["mediaPlayer"].as_str().unwrap_or("unknown"),"serverVersion":VERSION,"timeListening":0,
            "startTime":start,"currentTime":start,"startedAt":time,"updatedAt":time,"audioTracks":audio,
            "libraryItem":item,"deviceInfo":body["deviceInfo"]})))
    }).await
}

// Demuxers can disagree by a fraction of a second near the final frame.
pub(super) fn normalized(seconds: f64, duration: f64) -> Api<f64> {
    if duration <= 0. || !(0.0..=duration + 1.).contains(&seconds) {
        return Err(BAD);
    }
    Ok(seconds.min(duration))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    current_time: Option<f64>,
    updated_at: Option<i64>,
}
pub(super) async fn sync(
    State(s): State<App>,
    h: HeaderMap,
    Path((key, action)): Path<(String, String)>,
    data: Bytes,
) -> Api<&'static str> {
    if !matches!(action.as_str(), "sync" | "close") {
        return Err(MISSING);
    }
    let update = if data.is_empty() {
        Update {
            current_time: None,
            updated_at: None,
        }
    } else {
        serde_json::from_slice::<Update>(&data).map_err(|_| BAD)?
    };
    let applied = s
        .listener(&h, true, move |c, u| {
            let ticket = digest(&key);
            let (item, base) = c
                .query_row(
                    "SELECT item,base FROM playback WHERE ticket=? AND login=? AND expires>?",
                    params![ticket, u.login, now()],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()?
                .ok_or(MISSING)?;
            let b = book(c, &u.id, &item)?;
            if let Some(seconds) = update.current_time {
                let stamp = update.updated_at.unwrap_or(0);
                let at = now();
                let seconds = normalized(seconds,b.duration())?;
                if stamp < 0 || stamp > at + 60_000 {
                    return Err(BAD);
                }
                // A delayed retransmission must not borrow the base revision
                // advanced by a later write on this same ticket. Legacy sync
                // payloads may lack a clock or sequence. Hold an exact return
                // to a previous second in that case, allowing distinct rewinds.
                let (last, seen): (i64, bool) = c.query_row(
                    "SELECT coalesce(max(client_time),0),coalesce(max(seconds=?),0)
                 FROM playback_updates WHERE ticket=? AND outcome='applied'",
                    params![seconds, ticket],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let same = c.query_row(
                    "SELECT seconds FROM places WHERE item=? AND user=?",
                    params![item, u.id], |r| r.get::<_,f64>(0),
                ).optional()?.is_some_and(|current| same_position(current,seconds,b.duration()));
                let ordered = stamp > last && last > 0;
                let ambiguous = !same && ((last > 0 && stamp <= last) || (seen && !ordered));
                let result = if ambiguous {
                    Err(Error(Code::CONFLICT))
                } else {
                    save(c, u, &b, seconds, base)
                };
                let next = match result {
                    Ok(rev) => Some(rev),
                    Err(Error(Code::CONFLICT)) => None,
                    Err(e) => return Err(e),
                };
                // After a conflict the shared place belongs to another device.
                // A newer timestamp on the same paused ticket isn't movement.
                let moved = match next {
                    Some(rev) => rev != base,
                    None if !ambiguous => {
                        let (prior, time) = c.query_row(
                            "SELECT seconds,client_time FROM playback_updates WHERE ticket=?
                             ORDER BY client_time DESC,rowid DESC LIMIT 1",
                            [&ticket], |r| Ok((r.get::<_,f64>(0)?, r.get::<_,i64>(1)?)),
                        ).optional()?.unwrap_or((0.,0));
                        (time == 0 || stamp > time) && !same_position(prior,seconds,b.duration())
                    }
                    None => false,
                };
                let fresh = c.execute(
                    "INSERT OR IGNORE INTO playback_updates VALUES(?,?,?,?,?,?,?)",
                    params![
                        ticket,
                        u.id,
                        item,
                        seconds,
                        stamp,
                        at,
                        if next.is_some() { "applied" } else { "held" }
                    ],
                )?;
                if fresh == 1 && moved {
                    sessions::record(c, &u.login)?;
                }
                let Some(next) = next else {
                    if fresh == 1 && !ambiguous {
                        web::native::hold(c,u,&b,seconds,&format!("live:{ticket}"),stamp)?;
                    }
                    return Ok(false);
                };
                web::native::external(c,u,&b,base,next)?;
                offline::observe(c, u, &item, next)?;
                if next != base {
                    // Only this device's own move can advance an existing
                    // download. Sessions begun before that move stay held.
                    c.execute("UPDATE downloads SET base=?,first_request=?,generation=? WHERE login=? AND item=? AND base=?",
                        params![next,at+offline::CLOCK_SKEW_MS+1,id(),u.login,item,base])?;
                }
                c.execute(
                    "UPDATE playback SET base=?,expires=? WHERE ticket=?",
                    params![next, at + HOUR, ticket],
                )?;
            } else if action != "close" {
                return Err(BAD);
            }
            if action == "close" {
                c.execute("DELETE FROM playback WHERE ticket=?", [ticket])?;
            }
            Ok(true)
        })
        .await?;
    if applied {
        Ok("OK")
    } else {
        Err(Error(Code::CONFLICT))
    }
}

pub(super) fn same_position(current: f64, seconds: f64, duration: f64) -> bool {
    current == seconds || (current >= duration && seconds == duration)
}

pub(super) fn save(c: &Connection, u: &User, book: &Book, seconds: f64, base: i64) -> Api<i64> {
    let item = &book.id;
    let duration = book.duration();
    let (current, rev) = c
        .query_row(
            "SELECT seconds,revision FROM places WHERE user=? AND item=?",
            params![u.id, item],
            |r| Ok((r.get::<_, f64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .unwrap_or((0., 0));
    if rev != base {
        return Err(Error(Code::CONFLICT));
    }
    // A player echoing the end of a recording may round down to the
    // scanned duration. Keep the exact imported place and finish time.
    if same_position(current, seconds, duration) {
        return Ok(rev);
    }
    let at = now();
    let next = rev + 1;
    c.execute("INSERT INTO places(user,item,seconds,revision,started,updated) VALUES(?1,?2,?3,?4,?5,?5) ON CONFLICT(user,item) DO UPDATE SET seconds=excluded.seconds,revision=excluded.revision,updated=excluded.updated,
        finished=CASE WHEN excluded.seconds < ?6 THEN 0 ELSE finished END,
        finished_at=CASE WHEN excluded.seconds < ?6 THEN NULL ELSE finished_at END, hidden=0",
        params![u.id,item,seconds,next,at,duration])?;
    c.execute(
        "INSERT INTO events(user,item,revision,seconds,updated) VALUES(?,?,?,?,?)",
        params![u.id, item, next, seconds, at],
    )?;
    Ok(next)
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Index {
    limit: Option<u32>,
    page: Option<u32>,
    items_per_page: Option<u32>,
}
pub(super) async fn index_page(
    State(s): State<App>,
    h: HeaderMap,
    Path(lib): Path<String>,
    Query(q): Query<Index>,
) -> Reply {
    s.listener(&h,false,move|c,u|{
        shelf(c,u,&lib)?;
        Ok(Json(json!({"results":[],"total":0,"limit":q.limit.unwrap_or(0),"page":q.page.unwrap_or(0),"sortDesc":false,"minified":false})))
    }).await
}

pub(super) async fn in_progress(
    State(s): State<App>,
    h: HeaderMap,
    Query(q): Query<Index>,
) -> Reply {
    s.listener(&h,false,move |c,u|{
        let mut stmt=c.prepare(&format!("{SELECT} AND i.kind='audio' AND i.id IN (SELECT item FROM places WHERE user=?1 AND seconds>0 AND finished=0 AND hidden=0) ORDER BY (SELECT updated FROM places WHERE user=?1 AND item=i.id) DESC LIMIT ?2"))?;
        let mut rows=Vec::new();
        for row in stmt.query_map(params![u.id,q.limit.unwrap_or(25).clamp(1,100)],Book::from_row)?{
            let b=row?;
            let mut v=item(&b);
            if let Some(p)=position(c,&u.id,&b)?{v["progressLastUpdate"]=p["lastUpdate"].clone();}
            rows.push(v)
        }
        Ok(Json(json!({"libraryItems":rows})))
    }).await
}
pub(super) async fn history(State(s): State<App>, h: HeaderMap, Query(q): Query<Index>) -> Reply {
    // A progress event is not a listening session. No historical sessions were imported.
    s.listener(&h,false,move|_,_|Ok(Json(json!({"total":0,"numPages":0,"page":q.page.unwrap_or(0),"itemsPerPage":q.items_per_page.unwrap_or(10),"sessions":[]})))).await
}
#[derive(Deserialize)]
pub(super) struct Batch {
    #[serde(rename = "libraryItemIds")]
    ids: Vec<String>,
}
pub(super) async fn batch(State(s): State<App>, h: HeaderMap, Json(q): Json<Batch>) -> Reply {
    if q.ids.is_empty() || q.ids.len() > 500 {
        return Err(BAD);
    }
    s.listener(&h, false, move |c, u| {
        let mut result = vec![];
        for id in q.ids {
            match book(c, &u.id, &id) {
                Ok(b) => result.push(item(&b)),
                Err(Error(Code::NOT_FOUND)) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(Json(json!({"libraryItems":result})))
    })
    .await
}
pub(super) async fn book_history(
    State(s): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<Index>,
) -> Reply {
    s.listener(&h,false,move|c,u|{
        book(c,&u.id,&id)?;
        Ok(Json(json!({"total":0,"numPages":0,"page":q.page.unwrap_or(0),"itemsPerPage":q.items_per_page.unwrap_or(10),"sessions":[]})))
    }).await
}
