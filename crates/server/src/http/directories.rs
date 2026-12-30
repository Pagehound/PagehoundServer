use super::*;

fn author_id(lib: &str, name: &str) -> String {
    digest(&format!("author:{lib}:{name}"))
}
pub(super) fn contributors(b: &Book) -> Vec<Value> {
    let names = if let Some(array) = b.info["contributors"].as_array() {
        array.iter().filter_map(Value::as_str).collect()
    } else if !b.author.is_empty() {
        vec![b.author.as_str()]
    } else {
        vec![]
    };
    names
        .into_iter()
        .map(|name| json!({"id":author_id(&b.library,name),"name":name}))
        .collect()
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Paging {
    limit: Option<u32>,
    page: Option<u32>,
}
impl Paging {
    fn bounds(&self) -> (i64, i64) {
        match self.limit {
            None | Some(0) => (-1, 0),
            Some(limit) => (
                i64::from(limit),
                i64::from(limit).saturating_mul(i64::from(self.page.unwrap_or(0))),
            ),
        }
    }
    fn wrap(&self, results: Vec<Value>, total: usize) -> Json<Value> {
        Json(
            json!({"results":results,"page":self.page.unwrap_or(0),"limit":self.limit.unwrap_or(0),"total":total,
            "sortDesc":false,"sortBy":"name","filterBy":"","include":"","minified":false}),
        )
    }
}

pub(super) fn profiles(
    c: &Connection,
    u: &User,
    lib: &str,
    limit: i64,
    offset: i64,
) -> Api<Vec<Value>> {
    let mut stmt=c.prepare("SELECT b.library,b.name,count(DISTINCT b.id),min(b.added),max(max(b.updated),coalesce(e.updated,0)),p.biography,p.asin,coalesce(e.photo,p.photo) IS NOT NULL
        FROM bylines b JOIN library_access g ON g.library=b.library LEFT JOIN profiles p ON p.library=b.library AND p.name=b.name
        LEFT JOIN portrait_edits e ON e.library=b.library AND e.name=b.name
        WHERE g.user=?1 AND (?2='' OR b.library=?2)
        GROUP BY b.library,b.name ORDER BY b.name COLLATE NOCASE,b.name,b.library LIMIT ?3 OFFSET ?4")?;
    let rows=stmt.query_map(params![u.id,lib,limit,offset],|r|{
        let library:String=r.get(0)?;
        let name:String=r.get(1)?;
        let id=author_id(&library,&name);
        let image=r.get::<_,bool>(7)?.then(||format!("/api/authors/{id}/image"));
        Ok(json!({"id":id,"libraryId":library,"name":name,"lastFirst":name,"numBooks":r.get::<_,i64>(2)?,
            "addedAt":r.get::<_,i64>(3)?,"updatedAt":r.get::<_,i64>(4)?,"description":r.get::<_,Option<String>>(5)?,
            "asin":r.get::<_,Option<String>>(6)?,"imagePath":image}))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
pub(super) async fn authors(
    State(s): State<App>,
    h: HeaderMap,
    Path(lib): Path<String>,
    Query(q): Query<Paging>,
) -> Reply {
    s.listener(&h, false, move |c, u| {
        shelf(c, u, &lib)?;
        let lib = canonical(&lib);
        if q.limit.is_some() && q.page.is_some() {
            let (limit, offset) = q.bounds();
            let total = c.query_row(
                "SELECT count(DISTINCT name) FROM bylines WHERE library=?",
                [&lib],
                |r| r.get::<_, i64>(0),
            )? as usize;
            Ok(q.wrap(profiles(c, u, &lib, limit, offset)?, total))
        } else {
            Ok(Json(json!({"authors":profiles(c,u,&lib,-1,0)?})))
        }
    })
    .await
}
pub(super) fn lookup(c: &Connection, u: &User, id: &str) -> Api<Value> {
    profiles(c, u, "", -1, 0)?
        .into_iter()
        .find(|v| v["id"] == id)
        .ok_or(MISSING)
}
pub(super) fn portrait(c: &Connection, u: &User, id: &str) -> Api<Response> {
    let author = lookup(c, u, id)?;
    let bytes: Vec<u8> = c
        .query_row(
            "SELECT photo FROM portrait_edits WHERE library=?1 AND name=?2 AND photo IS NOT NULL
             UNION ALL SELECT photo FROM profiles WHERE library=?1 AND name=?2 AND photo IS NOT NULL LIMIT 1",
            params![author["libraryId"].as_str(), author["name"].as_str()],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(MISSING)?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
pub(super) async fn photo(
    State(s): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    uri: axum::extract::OriginalUri,
) -> Api<Response> {
    let h = compat::media_headers(h, &uri)?;
    let _slot = s.image_slot().await?;
    s.listener(&h, false, move |c, u| portrait(c, u, &id)).await
}
pub(super) async fn profile(State(s): State<App>, h: HeaderMap, Path(id): Path<String>) -> Reply {
    s.listener(&h,false,move|c,u|{
        let mut row=lookup(c,u,&id)?;
        let mut stmt=c.prepare(&format!("{SELECT} AND i.library=?2 AND i.id IN(SELECT id FROM bylines WHERE name=?3) ORDER BY i.title"))?;
        let books=stmt.query_map(params![u.id,row["libraryId"].as_str(),row["name"].as_str()],Book::from_row)?
            .map(|b|b.map(|v|item(&v))).collect::<rusqlite::Result<Vec<_>>>()?;
        row["libraryItems"]=json!(books);
        Ok(Json(row))
    }).await
}

pub(super) fn lists(c: &Connection, u: &User, lib: &str, series: bool) -> Api<Vec<Value>> {
    let source = if series {
        "SELECT x.value->>'id',x.value->>'name',x.value->>'description',min(b.added),b.library,max(b.updated)
        FROM editions b JOIN library_access g ON b.library=g.library,json_each(b.data,'$.series') x
        WHERE b.active=1 AND g.user=?1 AND (?2='' OR b.library=?2)
        GROUP BY b.library,x.value->>'id' ORDER BY 2 COLLATE NOCASE,1"
    } else {
        "SELECT s.id,s.name,s.description,s.added,s.library,s.added FROM shelves s JOIN library_access g ON s.library=g.library
        WHERE g.user=?1 AND (?2='' OR s.library=?2)
        UNION ALL SELECT x.id,x.name,'',min(m.added),b.library,max(m.added)
        FROM collections x JOIN membership m ON x.id=m.collection JOIN editions b ON m.item=b.id JOIN library_access g ON b.library=g.library
        WHERE g.user=?1 AND x.user=?1 AND b.active=1 AND (?2='' OR b.library=?2) GROUP BY x.id,b.library ORDER BY 2 COLLATE NOCASE,1"
    };
    let mut stmt = c.prepare(source)?;
    let rows=stmt.query_map(params![u.id,lib],|r|Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"nameIgnorePrefix":r.get::<_,String>(1)?,
        "description":r.get::<_,Option<String>>(2)?,"addedAt":r.get::<_,i64>(3)?,"libraryId":r.get::<_,String>(4)?,"updatedAt":r.get::<_,i64>(5)?})))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// Directory expansions and /items?filter= must agree, even for multi-series books.
// ?1 is the signed-in user, ?2 the authorized library and ?3 the group key.
pub(super) enum Group {
    All,
    Series(String),
    Unassigned,
    Author(Option<String>),
    Collection(String),
}
impl Group {
    pub(super) fn parse(c: &Connection, lib: &str, filter: &str) -> Api<Self> {
        use base64::{Engine, engine::general_purpose as b64};
        let (kind, encoded) = filter.split_once('.').unwrap_or((filter, ""));
        if !matches!(kind, "series" | "authors" | "collections") {
            return Ok(Self::All);
        }
        if encoded.is_empty() || encoded.len() > 1024 {
            return Err(BAD);
        }
        // ABS uses percent-escaped Base64. Some clients also escape the whole query value.
        let raw = percent_encoding::percent_decode_str(encoded)
            .decode_utf8()
            .map_err(|_| BAD)?
            .replace(' ', "+");
        let key = if uuid::Uuid::try_parse(&raw).is_ok()
            || (kind == "authors" && raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            raw
        } else {
            let bytes = [
                b64::STANDARD,
                b64::STANDARD_NO_PAD,
                b64::URL_SAFE,
                b64::URL_SAFE_NO_PAD,
            ]
            .iter()
            .find_map(|engine| engine.decode(&raw).ok())
            .ok_or(BAD)?;
            String::from_utf8(bytes).map_err(|_| BAD)?
        };
        match kind {
            "series" if key == "no-series" => Ok(Self::Unassigned),
            "series" => Ok(Self::Series(key)),
            "collections" => Ok(Self::Collection(key)),
            "authors" => {
                let mut stmt = c.prepare("SELECT DISTINCT name FROM bylines WHERE library=?1")?;
                for row in stmt.query_map([lib], |r| r.get::<_, String>(0))? {
                    let name = row?;
                    if author_id(lib, &name) == key {
                        return Ok(Self::Author(Some(name)));
                    }
                }
                Ok(Self::Author(None))
            }
            _ => Err(BAD),
        }
    }

    pub(super) fn membership(&self) -> (&'static str, Option<&str>) {
        match self {
            Self::All => ("1", None),
            Self::Unassigned => (
                "NOT EXISTS(SELECT 1 FROM json_each(i.data,'$.series'))",
                None,
            ),
            Self::Series(id) => (
                "EXISTS(SELECT 1 FROM json_each(i.data,'$.series') x WHERE x.value->>'id'=?3)",
                Some(id),
            ),
            Self::Author(name) => (
                "i.id IN(SELECT id FROM bylines WHERE library=?2 AND name=?3)",
                name.as_deref(),
            ),
            Self::Collection(id) => (
                "(i.id IN(SELECT item FROM shelf_books JOIN shelves ON shelf=id WHERE shelf=?3 AND library=?2) OR i.id IN(SELECT item FROM membership m JOIN collections x ON x.id=m.collection WHERE x.user=?1 AND x.id=?3))",
                Some(id),
            ),
        }
    }

    pub(super) fn order(&self, descending: bool) -> String {
        let dir = if descending { "DESC" } else { "ASC" };
        let title = "i.title COLLATE NOCASE,i.id";
        match self {
            Self::Series(_) => format!(
                "(SELECT cast(nullif(x.value->>'sequence','') as real) FROM json_each(i.data,'$.series') x WHERE x.value->>'id'=?3) {dir} NULLS LAST,{title}"
            ),
            Self::Collection(_) => format!(
                "coalesce((SELECT rank FROM shelf_books WHERE item=i.id AND shelf=?3),(SELECT m.added FROM membership m JOIN collections x ON x.id=m.collection WHERE m.item=i.id AND x.id=?3 AND x.user=?1)) {dir},{title}"
            ),
            _ => title.to_owned(),
        }
    }
}

fn expand(c: &Connection, u: &User, mut row: Value, series: bool) -> Api<Value> {
    let id = row["id"].as_str().ok_or(BAD)?.to_owned();
    let group = if series {
        Group::Series(id)
    } else {
        Group::Collection(id)
    };
    let (filter, key) = group.membership();
    let order = group.order(false);
    let mut stmt = c.prepare(&format!(
        "{SELECT} AND i.library=?2 AND {filter} ORDER BY {order}"
    ))?;
    let books = stmt
        .query_map(
            params![u.id, row["libraryId"].as_str(), key],
            Book::from_row,
        )?
        .map(|b| b.map(|v| item(&v)))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    row["numBooks"] = json!(books.len());
    row["books"] = Value::Array(books);
    Ok(row)
}
pub(super) async fn groups(
    State(s): State<App>,
    h: HeaderMap,
    Path(lib): Path<String>,
    Query(q): Query<Paging>,
    uri: axum::extract::OriginalUri,
) -> Reply {
    s.listener(&h, false, move |c, u| {
        shelf(c, u, &lib)?;
        let series = uri.path().ends_with("/series");
        let rows = lists(c, u, &canonical(&lib), series)?;
        let total = rows.len();
        let (limit, start) = q.bounds();
        let results = rows
            .into_iter()
            .skip(start as usize)
            .take(limit as usize)
            .map(|v| expand(c, u, v, series))
            .collect::<Api<_>>()?;
        Ok(q.wrap(results, total))
    })
    .await
}
pub(super) async fn all(State(s): State<App>, h: HeaderMap) -> Reply {
    s.listener(&h, false, move |c, u| {
        let rows = lists(c, u, "", false)?
            .into_iter()
            .map(|v| expand(c, u, v, false))
            .collect::<Api<Vec<_>>>()?;
        Ok(Json(json!({"collections":rows})))
    })
    .await
}
pub(super) async fn one(
    State(s): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    uri: axum::extract::OriginalUri,
) -> Reply {
    s.listener(&h, false, move |c, u| {
        let series = uri.path().starts_with("/api/series/");
        let row = lists(c, u, "", series)?
            .into_iter()
            .find(|v| v["id"] == id)
            .ok_or(MISSING)?;
        Ok(Json(expand(c, u, row, series)?))
    })
    .await
}
pub(super) async fn series(
    State(s): State<App>,
    h: HeaderMap,
    Path((lib, id)): Path<(String, String)>,
) -> Reply {
    s.listener(&h, false, move |c, u| {
        shelf(c, u, &lib)?;
        let row = lists(c, u, &canonical(&lib), true)?
            .into_iter()
            .find(|v| v["id"] == id)
            .ok_or(MISSING)?;
        Ok(Json(expand(c, u, row, true)?))
    })
    .await
}

pub(super) fn marks(c: &Connection, u: &User, item: &str) -> Api<Vec<Value>> {
    let mut st=c.prepare("SELECT m.item,m.seconds,m.label,m.added FROM marks m JOIN items i ON i.id=m.item
       JOIN library_access g ON g.library=i.library WHERE i.active=1 AND i.kind='audio' AND m.user=?1 AND g.user=?1
       AND m.id NOT IN (SELECT id FROM removed_marks) AND (?2='' OR m.item=?2) ORDER BY m.added")?;
    let rows = st.query_map(params![u.id, item], |r| {
        Ok(
            json!({"libraryItemId":r.get::<_,String>(0)?,"time":r.get::<_,f64>(1)?,
        "title":r.get::<_,String>(2)?,"createdAt":r.get::<_,i64>(3)?}),
        )
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
pub(super) async fn bookmarks(
    State(s): State<App>,
    h: HeaderMap,
    id: Option<Path<String>>,
) -> Reply {
    let key = id.map(|v| v.0).unwrap_or_default();
    s.listener(&h, false, move |c, u| {
        if !key.is_empty() {
            book(c, &u.id, &key)?;
        }
        Ok(Json(json!({"bookmarks":marks(c,u,&key)?})))
    })
    .await
}
#[derive(Deserialize)]
pub(super) struct Mark {
    time: f64,
    title: String,
}
pub(super) async fn bookmark(
    State(s): State<App>,
    h: HeaderMap,
    Path(key): Path<String>,
    method: axum::http::Method,
    Json(mark): Json<Mark>,
) -> Reply {
    s.listener(&h,true,move|c,u|{
        let b=book(c,&u.id,&key)?;
        if b.kind!="audio"||mark.title.len()>512||!(0.0..=b.duration()).contains(&mark.time){return Err(BAD)}
        let existing=c.query_row("SELECT id,added FROM marks WHERE user=? AND item=? AND seconds=? ORDER BY added LIMIT 1",params![u.id,key,mark.time],
            |r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).optional()?;
        let at=if let Some((id,at))=existing{
            c.execute("DELETE FROM removed_marks WHERE id=?",[&id])?;
            c.execute("UPDATE marks SET label=? WHERE id=?",params![mark.title,id])?;
            at
        }else{
            if method==axum::http::Method::PATCH{return Err(MISSING)}
            let at=now();
            c.execute("INSERT INTO marks VALUES(?,?,?,?,?,0,0,?)",params![id(),u.id,key,mark.title,mark.time,at])?;
            at
        };
        sessions::record(c,&u.login)?;
        Ok(Json(json!({"libraryItemId":key,"time":mark.time,"title":mark.title,"createdAt":at})))
    }).await
}
pub(super) async fn unmark(
    State(s): State<App>,
    h: HeaderMap,
    Path((key, time)): Path<(String, f64)>,
) -> Reply {
    s.listener(&h,true,move|c,u|{
        if book(c,&u.id,&key)?.kind!="audio"{return Err(MISSING)}
        if c.execute("DELETE FROM marks WHERE id=(SELECT id FROM marks WHERE user=? AND item=? AND seconds=? ORDER BY added LIMIT 1)",params![u.id,key,time])?==0{return Err(MISSING)}
        sessions::record(c,&u.login)?;
        Ok(Json(json!({"success":true})))
    }).await
}
