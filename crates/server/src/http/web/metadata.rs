//! Operator-initiated lookup. Source files remain immutable and edits are
//! bound to the reviewed edition and audience, separately from the scanner.
use super::*;
use std::collections::HashMap;

mod management;
pub(super) use management::{native, native_text};

const FIELDS: [(&str, &str); 13] = [
    ("title", "Title"),
    ("author", "Authors, separated by semicolons"),
    ("subtitle", "Subtitle"),
    ("seriesName", "Series"),
    ("sequence", "Number in series"),
    ("publisher", "Publisher"),
    ("publishedYear", "Publication year"),
    ("language", "Language"),
    ("isbn", "ISBN"),
    ("asin", "ASIN"),
    ("genres", "Genres"),
    ("tags", "Tags"),
    ("narrators", "Narrators"),
];
pub(super) fn can_edit(c: &Connection, u: &User, library: &str) -> Api<bool> {
    let p = rights(c, u)?;
    // Preserve delegated metadata access unless shared curation was explicitly
    // denied. Neither permission confers access to a library.
    Ok(p.metadata
        && c.prepare(
            "SELECT 1 FROM library_access WHERE user=?1 AND library=?2 AND
          (?3 OR EXISTS(SELECT 1 FROM private_libraries WHERE library=?2 AND owner=?1)
              OR NOT EXISTS(SELECT 1 FROM library_permissions WHERE user=?1 AND manage_shared=0))",
        )?
        .exists(params![u.id, library, p.manage_shared])?)
}

// A metadata row can disappear on a move or return with its old revision.
// Keep its optimistic write counter separate from the opaque editor revision.
#[derive(Clone, PartialEq)]
pub(super) struct Review {
    pub number: i64,
    pub token: String,
    pub private: bool,
    pub requires_header: bool,
}
impl Review {
    pub(super) fn new(
        c: &Connection,
        u: &User,
        library: &str,
        number: i64,
        subject: Value,
        managed: bool,
    ) -> Api<Self> {
        if !can_edit(c, u, library)? {
            return Err(FORBIDDEN);
        }
        let private = libraries::private(c, library)?;
        let token = digest(
            &json!([
                u.id,
                u.login,
                libraries::capable(c, u)?,
                library,
                private,
                number,
                subject
            ])
            .to_string(),
        );
        Ok(Self {
            number,
            token,
            private,
            requires_header: managed && libraries::activated(c)?,
        })
    }
    pub(super) fn check(&self, token: &str) -> Api<()> {
        if token != self.token {
            return Err(CONFLICT);
        }
        Ok(())
    }
    pub(super) fn audience(&self) -> &'static str {
        if self.private {
            "only in Private"
        } else {
            "for everyone in this library"
        }
    }
}

pub(super) fn revision(c: &Connection, u: &User, b: &Book) -> Api<(Review, String, bool)> {
    let (number, source, edited, audience): (i64, String, bool, i64) = c
        .query_row(
            "SELECT coalesce(m.revision,0),coalesce(m.source,'File'),
                m.cover IS NOT m.original_cover,coalesce(a.revision,0)
           FROM items i LEFT JOIN metadata m ON m.item=i.id
           LEFT JOIN managed_editions a ON a.item=i.id
          WHERE i.id=? AND i.library=? AND i.active=1",
            params![b.id, b.library],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or(MISSING)?;
    let subject = json!([
        "edition",
        b.id,
        crate::catalog::recording(&b.tracks),
        audience
    ]);
    Ok((
        Review::new(c, u, &b.library, number, subject, audience != 0)?,
        source,
        edited,
    ))
}

fn reviewed(c: &Connection, u: &User, item: &str, token: &str) -> Api<(Book, i64)> {
    let b = book(c, &u.id, item)?;
    let (review, _, _) = revision(c, u, &b)?;
    review.check(token)?;
    Ok((b, review.number))
}
fn stored(b: &Book) -> Value {
    let mut data = b.info.clone();
    data["title"] = json!(b.title);
    data["author"] = json!(b.author);
    data
}
fn details(b: &Book) -> Value {
    let mut data = stored(b);
    if b.kind == "epub" && data["description"].is_null() {
        data["description"] = json!(crate::abs_catalog::plain(&media::description(b)));
    }
    data
}
fn joined(v: &Value, sep: &str) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(sep)
}
fn show(v: &Value, k: &str) -> String {
    match k {
        "seriesName" => v["series"][0]["name"].as_str().unwrap_or_default().into(),
        "sequence" => v["series"][0]["sequence"]
            .as_str()
            .unwrap_or_default()
            .into(),
        "author" if v["contributors"].is_array() => joined(&v["contributors"], "; "),
        "genres" | "tags" | "narrators" => joined(&v[k], ", "),
        _ => v[k].as_str().unwrap_or_default().to_owned(),
    }
}

pub(super) fn edit(
    c: &Connection,
    u: &User,
    b: &Book,
    csrf: &str,
    proposal: Option<&Value>,
) -> Api<Markup> {
    let (rev, source, _) = revision(c, u, b)?;
    let target = html! {(field("csrf",csrf))(field("item",&b.id))(field("revision",&rev.token))};
    let data = details(b);
    let search = if show(&data, "isbn").is_empty() {
        format!("{} {}", b.title, b.author)
    } else {
        show(&data, "isbn")
    };
    Ok(html! {div.editor{
        a.back href=(format!("/book/{}",b.id)){(b.title)}
        h1{(if proposal.is_some(){"Review match"}else{"Edit metadata"})}
        @if proposal.is_none(){
            form method="post" action="/web/match"{
                (&target)
                label{"Search by title, author or ISBN" input type="search" name="query" value=(search) maxlength="240" required;}
                p.muted{"Only this search is sent to Open Library. Choose a result to review its details."}
                button{"Find matches"}
            }
        }@else{
            p{"The current value appears next to each proposed change."}
        }
        form method="post" action="/web/metadata"{
            (&target)
            h2{"Book details"}
            p.muted{"Source · "(source)}
            div.fields{
                @for (k,label) in FIELDS{
                    @let old=show(&data,k);
                    @let new=proposal.map(|v|show(v,k)).filter(|s|!s.is_empty()&&*s!=old);
                    label.wide[k=="title"||k=="author"]{
                        (label)
                        input name=(k) maxlength="1024" value=(new.as_ref().unwrap_or(&old)) required[k=="title"];
                        @if new.is_some(){small{"Current value · "(if old.is_empty(){"Empty"}else{old.as_str()})}button type="button" class="enhanced" data-keep=(old){"Keep current"}}
                    }
                }
                @let description=show(&data,"description");
                @let replacement=proposal.map(|v|show(v,"description")).filter(|s|!s.is_empty()&&*s!=description);
                label.wide{"Description" textarea name="description" rows="7" maxlength="32000"{(replacement.as_ref().unwrap_or(&description))}
                    @if replacement.is_some(){small{"Current description · "(description)}button type="button" class="enhanced" data-keep=(description){"Keep current"}}
                }
            }
            @if let Some(m)=proposal{
                (field("edition",m["edition"].as_str().unwrap_or_default()))
                @if let Some(id)=m["cover"].as_i64().filter(|i|*i>0){
                    label{span{input type="checkbox" name="cover" value=(id);"Use the Open Library cover for this edition"}}
                    a href=(format!("https://covers.openlibrary.org/b/id/{id}-L.jpg")) rel="noreferrer" target="_blank"{"Preview cover"}
                }
            }
            p.muted{"Changes apply "(rev.audience())". Original files stay unchanged."}
            div.row{button.primary name="op" value="save"{"Save changes"}a href=(format!("/book/{}",b.id)){"Cancel"}}
        }
        @if rev.number>0{
            details{summary{"Restore original metadata"}
                p{"This replaces your edits and cover with the first imported or scanned details."}
                form method="post" action="/web/metadata"{
                    (target)
                    button name="op" value="restore"{"Restore original"}
                }
            }
        }
    }})
}

pub(super) fn fetch(url: &str, max: u64, redirects: u32) -> anyhow::Result<Vec<u8>> {
    // Use the same crate-selected TLS provider as the server.
    // ureq's rustls-no-provider feature requires explicit initialization.
    #[allow(deprecated)] // The server and client share the existing ring provider.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .user_agent(concat!(
            "Pagehound/0.1 (+",
            env!("CARGO_PKG_REPOSITORY"),
            ")"
        ))
        .timeout_global(Some(Duration::from_secs(12)))
        .max_redirects(redirects)
        .build()
        .into();
    let mut res = agent.get(url).call()?;
    anyhow::ensure!(res.status() == 200, "unexpected provider response");
    Ok(res.body_mut().with_config().limit(max).read_to_vec()?)
}
pub(super) fn lookup(path: &str) -> anyhow::Result<Value> {
    Ok(serde_json::from_slice(&fetch(
        &format!("https://openlibrary.org/{path}"),
        2_097_152,
        0,
    )?)?)
}
fn edition_id(s: &str) -> bool {
    s.len() <= 19
        && s.strip_prefix("OL")
            .and_then(|s| s.strip_suffix('M'))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|v| v.is_ascii_digit()))
}
fn match_data(edition: &str, authors: &str, doc: &Value) -> Value {
    let year = doc["publish_date"]
        .as_str()
        .unwrap_or_default()
        .split(|ch: char| !ch.is_ascii_digit())
        .find(|s| s.len() == 4);
    let lang = doc["languages"][0]["key"]
        .as_str()
        .and_then(|s| s.strip_prefix("/languages/"));
    let description = doc["description"]
        .as_str()
        .or_else(|| doc["description"]["value"].as_str())
        .unwrap_or("");
    let isbn = doc["isbn_13"][0]
        .as_str()
        .or_else(|| doc["isbn_10"][0].as_str());
    json!({"title":doc["title"],"subtitle":doc["subtitle"],"author":authors,"edition":edition,
        "cover":doc["covers"][0],"isbn":isbn,"publisher":doc["publishers"][0],"publishedYear":year,"language":lang,
        "description":crate::abs_catalog::plain(description)})
}
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Match {
    csrf: String,
    item: String,
    revision: String,
    query: String,
    edition: String,
    authors: String,
}
fn problem(b: &Book, reason: &str) -> Response {
    (Code::BAD_GATEWAY,document("Lookup unavailable",html!{main.message{
        h1{"Lookup unavailable"}p{(reason)}a href=(format!("/edit/{}",b.id)){"Return to metadata"}
    }},false)).into_response()
}
fn lookup_path(edition: &str, query: &str, authors: &str) -> Api<String> {
    Ok(if edition.is_empty() {
        let q = query.trim();
        if q.is_empty() || q.len() > 512 {
            return Err(BAD);
        }
        format!(
            "search.json?q={}&fields=title,author_name,first_publish_year,cover_edition_key,edition_key&limit=8",
            enc(q)
        )
    } else if edition_id(edition) && authors.len() < 2048 {
        format!("books/{edition}.json")
    } else {
        return Err(BAD);
    })
}
async fn search_provider(s: &App, url: String) -> Api<Value> {
    let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
    tokio::task::spawn_blocking(move || {
        let _gate = gate;
        let started = Instant::now();
        let value = lookup(&url);
        std::thread::sleep(Duration::from_secs(1).saturating_sub(started.elapsed()));
        value
    })
    .await
    .map_err(|_| BUSY)?
    .map_err(|_| Error(Code::BAD_GATEWAY))
}

pub(super) async fn search(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<Match>,
) -> Api<Response> {
    editor_response(matches(s, h, f).await)
}

// A stale form can fail before the provider call or after it returns. Give
// the reader the same way back in either case, without echoing the draft.
fn editor_response(result: Api<Response>) -> Api<Response> {
    match result {
        Err(Error(Code::CONFLICT)) => Ok((Code::CONFLICT,document("Metadata changed",html!{main.message{
            h1{"Metadata changed"}
            p{"The edition or its audience changed. Review the latest details before saving."}
            a href="/library"{"Reload library"}
        }},false)).into_response()),
        other => other,
    }
}

async fn matches(s: App, h: HeaderMap, f: Match) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    let key = f.item.clone();
    let token = f.revision.clone();
    let b = request(&s, raw.clone(), false, move |c, u, _| {
        Ok(reviewed(c, u, &key, &token)?.0)
    })
    .await?;
    let edition = f.edition;
    let url = lookup_path(&edition, &f.query, &f.authors)?;
    let response = match search_provider(&s, url).await {
        Ok(response) => response,
        Err(Error(Code::BAD_GATEWAY)) => {
            return Ok(problem(
                &b,
                "Open Library did not return a result. Try again later or edit the fields yourself.",
            ));
        }
        Err(e) => return Err(e),
    };
    let content=request(&s,raw,false,move|c,u,csrf|{
        let (b,_) = reviewed(c,u,&b.id,&f.revision)?;
        if !edition.is_empty(){
            let proposal=match_data(&edition,&f.authors,&response);
            return edit(c,u,&b,csrf,Some(&proposal));
        }
        let mut shown=0;
        Ok(html!{div.editor{
            a.back href=(format!("/edit/{}",b.id)){"Edit metadata"}
            h1{"Open Library matches"}
            p{(f.query)}
            @for doc in response["docs"].as_array().into_iter().flatten().take(8){
                @if let Some(code)=doc["cover_edition_key"].as_str().or_else(||doc["edition_key"][0].as_str()).filter(|s|edition_id(s)){
                    @let _={shown+=1;shown};
                    @let names=joined(&doc["author_name"],"; ");
                    form.line method="post" action="/web/match"{
                        (field("csrf",csrf))(field("item",&b.id))(field("revision",&f.revision))(field("edition",code))(field("authors",&names))
                        div.grow{h3{(doc["title"].as_str().unwrap_or_default())}small{(names)" · "(code)}}
                        button{"Review"}
                    }
                }
            }
            @if shown==0{p{"No matching editions. Try a shorter title or search by ISBN."}}
        }})
    }).await?;
    Ok(document(
        "Match metadata",
        html! {main.message.editor{(content)}},
        true,
    ))
}

fn split(v: &str, delim: char) -> Vec<&str> {
    v.split(delim)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}
async fn edition_cover(s: &App, id: u64) -> Api<Vec<u8>> {
    let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
    tokio::task::spawn_blocking(move || {
        let _gate = gate;
        media::thumbnail(fetch(
            &format!("https://covers.openlibrary.org/b/id/{id}-L.jpg?default=false"),
            8388608,
            5,
        )?)
    })
    .await
    .map_err(|_| BUSY)?
    .map_err(|_| Error(Code::BAD_GATEWAY))
}

pub(super) async fn update(
    State(s): State<App>,
    h: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Api<Response> {
    editor_response(submit(s, h, form).await)
}

async fn submit(s: App, h: HeaderMap, form: HashMap<String, String>) -> Api<Response> {
    let get = |k: &str| form.get(k).map(|s| s.trim()).unwrap_or_default();
    let raw = validate(&s, &h, get("csrf"))?;
    let key = get("item").to_string();
    let token = get("revision").to_owned();
    let restore = match get("op") {
        "restore" => true,
        "save" => false,
        _ => return Err(BAD),
    };
    let b = request(&s, raw.clone(), false, move |c, u, _| {
        Ok(reviewed(c, u, &key, &token)?.0)
    })
    .await?;
    let cover = if !restore && !get("cover").is_empty() {
        let id = get("cover").parse::<u64>().map_err(|_| BAD)?;
        match edition_cover(&s, id).await {
            Ok(bytes) => Some(bytes),
            Err(Error(Code::BAD_GATEWAY)) => {
                return Ok(problem(
                    &b,
                    "The cover could not be saved. No changes were made.",
                ));
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    request(&s, raw, true, move |c, u, _| {
        let (b, rev) = reviewed(c, u, &b.id, form.get("revision").ok_or(CONFLICT)?)?;
        if restore {
            restore_original(c, &b, rev)?;
        } else {
            save_metadata(c, u, &b, &form, rev, cover, |_| false)?;
        }
        Ok(Redirect::to(&format!("/book/{}", b.id)).into_response())
    })
    .await
}

fn restore_original(c: &Connection, b: &Book, rev: i64) -> Api<()> {
    let restored = c.execute(
        "UPDATE metadata SET data=json_set(original,'$.updated',?1),cover=original_cover,
            revision=revision+1,updated=?1,source='Original' WHERE item=?2 AND revision=?3",
        params![now(), b.id, rev],
    )?;
    if restored != 1 {
        return Err(CONFLICT);
    }
    editions::reconcile(c)
}

fn save_metadata(
    c: &Connection,
    u: &User,
    b: &Book,
    form: &HashMap<String, String>,
    rev: i64,
    cover: Option<Vec<u8>>,
    unchanged: impl Fn(&str) -> bool,
) -> Api<()> {
    let get = |k: &str| form.get(k).map(|s| s.trim()).unwrap_or_default();
    let at = now();
    if get("title").is_empty()
        || get("description").len() > 64000
        || FIELDS
            .iter()
            .any(|(k, _)| get(k).len() > 4096 || !form.contains_key(*k))
    {
        return Err(BAD);
    }
    let mut data = b.info.clone();
    if !unchanged("author") {
        let names = split(get("author"), ';');
        data["contributors"] = json!(names);
        data["author"] = json!(names.join(", "));
    }
    for k in ["genres", "tags", "narrators"] {
        if !unchanged(k) {
            data[k] = json!(split(get(k), ','));
        }
    }
    for k in [
        "title",
        "subtitle",
        "publisher",
        "isbn",
        "asin",
        "language",
        "publishedYear",
        "description",
    ] {
        if !unchanged(k) {
            data[k] = json!(get(k));
        }
    }
    let same_name = unchanged("seriesName");
    if !same_name || !unchanged("sequence") {
        let name = if same_name {
            show(&data, "seriesName")
        } else {
            get("seriesName").to_owned()
        };
        set_series(c, u, b, &mut data, &name, get("sequence"))?;
    }
    data["updated"] = json!(at);
    let source = if edition_id(get("edition")) {
        format!("Open Library · {}", get("edition"))
    } else {
        "Manual edit".into()
    };
    persist(c, b, &data, &source, cover, rev, at)
}

fn set_series(
    c: &Connection,
    u: &User,
    b: &Book,
    data: &mut Value,
    name: &str,
    sequence: &str,
) -> Api<()> {
    let mut series = data["series"].as_array().cloned().unwrap_or_default();
    if name.is_empty() {
        if !series.is_empty() {
            series.remove(0);
        }
    } else {
        let mut list = if let Some(v) = series.first().filter(|v| v["name"] == name) {
            v.clone()
        } else {
            directories::lists(c, u, &b.library, true)?
                .into_iter()
                .find(|v| v["name"] == name)
                .map(|v| json!({"id":v["id"],"name":name}))
                .unwrap_or_else(|| json!({"id":id(),"name":name}))
        };
        list["sequence"] = json!(sequence);
        if series.is_empty() {
            series.push(list)
        } else {
            series[0] = list
        }
    }
    data["series"] = json!(series);

    Ok(())
}
fn persist(
    c: &Connection,
    b: &Book,
    data: &Value,
    source: &str,
    cover: Option<Vec<u8>>,
    rev: i64,
    at: i64,
) -> Api<()> {
    let n=c.execute("INSERT INTO metadata(item,data,original,revision,updated,source,cover) SELECT ?1,?2,'{}',1,?3,?4,?5
            WHERE ?6=0 OR EXISTS(SELECT 1 FROM metadata WHERE item=?1 AND revision=?6)
            ON CONFLICT(item) DO UPDATE SET data=excluded.data,revision=revision+1,updated=excluded.updated,
                source=excluded.source,cover=coalesce(excluded.cover,metadata.cover) WHERE metadata.revision=?6",
            params![b.id,data.to_string(),at,source,cover,rev])?;
    if n != 1 {
        return Err(CONFLICT);
    }
    editions::reconcile(c)
}
// Check before serving a replayed receipt too. A legacy command without an
// audience is only safe on a mount or a never-moved, pre-activation upload.
pub(super) fn check_edit(c: &Connection, u: &User, b: &Book, f: &Value) -> Api<()> {
    if !can_edit(c, u, &b.library)? {
        return Err(FORBIDDEN);
    }
    let current: i64 = c.query_row(
        "SELECT coalesce((SELECT revision FROM managed_editions WHERE item=?),0)",
        [&b.id],
        |r| r.get(0),
    )?;
    match f.get("audienceRevision") {
        Some(v) if v.as_i64() == Some(current) => Ok(()),
        None if current == 0
            || (current == 1
                && !libraries::activated(c)?
                && !libraries::private(c, &b.library)?) =>
        {
            Ok(())
        }
        _ => Err(CONFLICT),
    }
}
pub(super) fn native_edit(c: &Connection, u: &User, b: &Book, f: &Value, base: i64) -> Api<i64> {
    check_edit(c, u, b, f)?;
    let mut data = b.info.clone();
    let at = now();
    for field in ["title", "author", "description"] {
        if let Some(x) = f.get(field) {
            let value = x.as_str().ok_or(BAD)?.trim();
            if value.len() > if field == "description" { 64000 } else { 4096 }
                || field == "title" && value.is_empty()
            {
                return Err(BAD);
            }
            if field == "author" && b.author != value {
                data["contributors"] = json!(split(value, ';'));
            }
            data[field] = json!(value);
        }
    }
    if let Some(genres) = f.get("genres") {
        let list = genres.as_array().ok_or(BAD)?;
        if list.len() > 256
            || list
                .iter()
                .any(|g| g.as_str().is_none_or(|g| g.len() > 256))
        {
            return Err(BAD);
        }
        data["genres"] = genres.clone();
    }
    if f.get("series").is_some() || f.get("number").is_some() {
        let name = f["series"]
            .as_str()
            .unwrap_or_else(|| b.info["series"][0]["name"].as_str().unwrap_or_default())
            .trim();
        let number = f["number"]
            .as_str()
            .unwrap_or_else(|| b.info["series"][0]["sequence"].as_str().unwrap_or_default())
            .trim();
        if name.len() > 4096 || number.len() > 128 {
            return Err(BAD);
        }
        set_series(c, u, b, &mut data, name, number)?;
    }
    data["updated"] = json!(at);
    persist(c, b, &data, "Manual edit", None, base, at)?;
    Ok(base + 1)
}
