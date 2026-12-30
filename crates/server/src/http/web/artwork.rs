//! Edition covers and library-specific author portraits. Only the normalized
//! bytes reviewed by this login for the current audience can be saved.
use super::*;
use axum::extract::Multipart;
use metadata::Review;
use std::collections::VecDeque;

mod management;
pub(super) use management::{native, native_image, native_upload};

#[derive(Clone, PartialEq)]
struct Target {
    kind: String,
    item: String,
    revision: Review,
}
impl Target {
    fn portrait(&self) -> bool {
        self.kind == "portraits"
    }
    fn back(&self) -> String {
        format!(
            "/{}/{}",
            if self.portrait() { "author" } else { "book" },
            self.item
        )
    }
    fn path(&self) -> String {
        format!("/{}/{}", self.kind, self.item)
    }
}
struct Subject {
    target: Target,
    current: Markup,
    title: String,
    author: String,
    audio: bool,
    mate: Option<String>,
    edited: bool,
    library: String,
}
fn subject(c: &Connection, u: &User, kind: &str, item: &str) -> Api<Subject> {
    if !rights(c, u)?.metadata {
        return Err(FORBIDDEN);
    }
    match kind {
        "portraits" => {
            let person = directories::lookup(c, u, item)?;
            let library = person["libraryId"].as_str().ok_or(MISSING)?.to_owned();
            let title = person["name"].as_str().ok_or(MISSING)?.to_owned();
            let (rev, edited) = c.query_row(
                "SELECT revision,photo IS NOT NULL FROM portrait_edits WHERE library=? AND name=?",
                [&library, &title], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()?.unwrap_or_default();
            // The author can remain in the same library when only one of
            // several books moves. Bind the exact set, including round trips.
            let mut stmt = c.prepare(
                "SELECT DISTINCT b.id,coalesce(a.revision,0) FROM bylines b
                 LEFT JOIN managed_editions a ON a.item=b.id
                 WHERE b.library=? AND b.name=? ORDER BY b.id",
            )?;
            let books = stmt
                .query_map([&library, &title], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let managed = books.iter().any(|(_, rev)| *rev != 0);
            let revision = Review::new(
                c,
                u,
                &library,
                rev,
                json!(["portrait", item, books]),
                managed,
            )?;
            let target = Target {
                kind: kind.into(),
                item: item.into(),
                revision,
            };
            let current = html! {
                @if person["imagePath"].is_null(){div.initial{(title.chars().next().unwrap_or('?'))}}
                @else{img.face alt="Current portrait" src=(format!("/web/photo/{item}")); }
            };
            Ok(Subject {
                target,
                current,
                title,
                author: String::new(),
                audio: false,
                mate: None,
                edited,
                library,
            })
        }
        "covers" => {
            let b = book(c, &u.id, item)?;
            let (revision, _, edited) = metadata::revision(c, u, &b)?;
            let target = Target::cover(&b, &revision);
            let mate = match companion(c, u, &b)? {
                Some(id) if metadata::can_edit(c, u, &book(c, &u.id, &id)?.library)? => Some(id),
                _ => None,
            };
            Ok(Subject {
                target,
                current: view::cover(&b, true),
                mate,
                title: b.title,
                author: b.author,
                audio: b.kind == "audio",
                edited,
                library: b.library,
            })
        }
        _ => Err(BAD),
    }
}
const MAX: usize = 8 * 1024 * 1024;
struct Preview {
    when: Instant,
    user: String,
    login: String,
    target: Target,
    nonce: String,
    jpeg: Vec<u8>,
}
#[derive(Default)]
pub(crate) struct Previews(Mutex<VecDeque<Preview>>);
impl Previews {
    fn insert(&self, u: &User, t: &Target, jpeg: Vec<u8>) -> Api<String> {
        let mut queue = self.0.lock().map_err(|_| BUSY)?;
        while queue.len() >= 48 {
            queue.pop_front();
        }
        let nonce = id();
        queue.push_back(Preview {
            when: Instant::now(),
            user: u.id.clone(),
            login: u.login.clone(),
            target: t.clone(),
            nonce: nonce.clone(),
            jpeg,
        });
        Ok(nonce)
    }
    fn get(&self, u: &User, nonce: &str) -> Api<(Target, Vec<u8>)> {
        let queue = self.0.lock().map_err(|_| BUSY)?;
        let p = queue
            .iter()
            .find(|p| {
                p.nonce == nonce
                    && p.user == u.id
                    && p.login == u.login
                    && p.when.elapsed() < Duration::from_secs(900)
            })
            .ok_or(Error(Code::GONE))?;
        Ok((p.target.clone(), p.jpeg.clone()))
    }
}
pub(super) async fn image(
    State(s): State<App>,
    h: HeaderMap,
    Path(nonce): Path<String>,
) -> Api<Response> {
    let state = s.clone();
    request(&s, cookie(&h).ok_or(DENIED)?, false, move |c, u, _| {
        let (t, jpeg) = state.previews.get(u, &nonce)?;
        t.verify(c, u)?;
        Ok((
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "private, no-store"),
            ],
            jpeg,
        )
            .into_response())
    })
    .await
}
struct Photo {
    name: String,
    detail: String,
    url: String,
    redirects: u32,
}
fn olid(key: &str, end: char) -> bool {
    key.strip_prefix("OL")
        .and_then(|v| v.strip_suffix(end))
        .is_some_and(|v| (1..=16).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()))
}
fn audible(doc: &Value) -> Vec<Photo> {
    let mut photos = vec![];
    for v in doc["products"].as_array().into_iter().flatten().take(12) {
        let Some(url) = v["product_images"]["500"].as_str() else {
            continue;
        };
        let Some(code) = url
            .strip_prefix("https://m.media-amazon.com/images/I/")
            .and_then(|s| s.strip_suffix("._SL500_.jpg"))
        else {
            continue;
        };
        if !(1..=64).contains(&code.len())
            || !code
                .bytes()
                .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'-' | b'+'))
        {
            continue;
        }
        photos.push(Photo {
            name: v["title"].as_str().unwrap_or_default().to_owned(),
            detail: v["authors"][0]["name"].as_str().unwrap_or_default().into(),
            url: format!("https://m.media-amazon.com/images/I/{code}._SL500_.jpg"),
            redirects: 0,
        });
    }
    photos
}
fn lookup(source: &str, q: &str) -> anyhow::Result<Vec<Photo>> {
    let term = enc(q);
    if source == "audible" {
        let bytes = metadata::fetch(
            &format!(
                "https://api.audible.com/1.0/catalog/products?keywords={term}&num_results=8&response_groups=media,contributors&image_sizes=500"
            ),
            2_097_152,
            0,
        )?;
        return Ok(audible(&serde_json::from_slice(&bytes)?));
    }
    let mut photos = vec![];
    if source == "author" {
        let doc = metadata::lookup(&format!("search/authors.json?q={term}&limit=12"))?;
        for v in doc["docs"].as_array().into_iter().flatten().take(12) {
            let key = v["key"].as_str().unwrap_or_default();
            if !olid(key, 'A') {
                continue;
            }
            photos.push(Photo {
                name: v["name"].as_str().unwrap_or_default().into(),
                detail: v["top_work"].as_str().unwrap_or_default().into(),
                url: format!("https://covers.openlibrary.org/a/olid/{key}-L.jpg?default=false"),
                redirects: 5,
            });
        }
        photos.sort_by_key(|p| !p.name.eq_ignore_ascii_case(q));
        if photos
            .first()
            .is_some_and(|p| p.name.eq_ignore_ascii_case(q))
        {
            photos.retain(|p| p.name.eq_ignore_ascii_case(q));
        }
    } else {
        let doc = metadata::lookup(&format!(
            "search.json?q={term}&fields=title,author_name,cover_i,key&limit=8"
        ))?;
        for (index, v) in doc["docs"]
            .as_array()
            .into_iter()
            .flatten()
            .take(8)
            .enumerate()
        {
            let mut add = |n: u64| {
                if n > 0 {
                    photos.push(Photo {
                        name: v["title"].as_str().unwrap_or_default().into(),
                        detail: v["author_name"][0].as_str().unwrap_or_default().into(),
                        url: format!("https://covers.openlibrary.org/b/id/{n}-L.jpg?default=false"),
                        redirects: 5,
                    })
                }
            };
            if let Some(n) = v["cover_i"].as_u64() {
                add(n)
            }
            if index == 0
                && let Some(work) = v["key"]
                    .as_str()
                    .and_then(|k| k.strip_prefix("/works/"))
                    .filter(|k| olid(k, 'W'))
            {
                std::thread::sleep(Duration::from_secs(1));
                if let Ok(entry) = metadata::lookup(&format!("works/{work}.json")) {
                    for n in entry["covers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_u64)
                        .take(6)
                    {
                        add(n)
                    }
                }
            }
        }
    }
    Ok(photos)
}
#[derive(Deserialize)]
pub(super) struct Search {
    csrf: String,
    kind: String,
    item: String,
    #[serde(default)]
    revision: String,
    source: String,
    query: String,
}
struct Choice {
    name: String,
    detail: String,
    jpeg: Vec<u8>,
}
#[derive(Default)]
struct Results {
    query: String,
    source: String,
    message: String,
    photos: Vec<Choice>,
}
pub(super) async fn search(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<Search>,
) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    let t = request(&s, raw.clone(), false, move |c, u, _| {
        Ok(subject(c, u, &f.kind, &f.item)?.target)
    })
    .await?;
    if t.revision.token != f.revision {
        return Ok(conflict(&t));
    }
    let query = validate_search(&t, &f.source, &f.query)?;
    let mut results = Results {
        query: query.clone(),
        source: f.source.clone(),
        ..Results::default()
    };
    match choices(&s, f.source, query).await {
        Ok(photos) if photos.is_empty() => {
            results.message = "No images found. Try a different search or upload an image.".into()
        }
        Ok(photos) => results.photos = photos,
        Err(Error(Code::BAD_GATEWAY)) => {
            results.message = "Couldn’t reach the catalog. Try again or upload an image.".into()
        }
        Err(Error(Code::TOO_MANY_REQUESTS)) => {
            results.message = "Another lookup is running. Try again in a moment.".into()
        }
        Err(e) => return Err(e),
    }
    present(s, raw, t, results).await
}

fn validate_search(t: &Target, source: &str, query: &str) -> Api<String> {
    let q = query.trim();
    if q.is_empty()
        || q.len() > 512
        || !(if t.portrait() {
            source == "author"
        } else {
            matches!(source, "open" | "audible")
        })
    {
        return Err(BAD);
    }
    Ok(q.to_owned())
}

async fn choices(s: &App, source: String, query: String) -> Api<Vec<Choice>> {
    let gate = s.provider.clone().try_acquire_owned().map_err(|_| BUSY)?;
    // Blocking fetches can outlive the request if the client navigates away.
    let gate = Arc::new(gate);
    let permit = gate.clone();
    let list = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        lookup(&source, &query)
    })
    .await
    .map_err(|_| BUSY)?
    .map_err(|_| Error(Code::BAD_GATEWAY))?;
    let mut seen = std::collections::HashSet::new();
    let mut work = tokio::task::JoinSet::new();
    let slots = Arc::new(Semaphore::new(3));
    for (i, photo) in list
        .into_iter()
        .filter(|p| seen.insert(p.url.clone()))
        .take(8)
        .enumerate()
    {
        let limit = slots.clone();
        let hold = gate.clone();
        work.spawn(async move {
            let permit = limit.acquire_owned().await.ok()?;
            tokio::task::spawn_blocking(move || {
                let _hold = hold;
                let _permit = permit;
                let bytes = metadata::fetch(&photo.url, MAX as u64, photo.redirects).ok()?;
                let jpeg = media::thumbnail(bytes).ok()?;
                Some((
                    i,
                    Choice {
                        name: photo.name,
                        detail: photo.detail,
                        jpeg,
                    },
                ))
            })
            .await
            .ok()?
        });
    }
    let mut found = vec![];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(14);
    while let Ok(Some(next)) = tokio::time::timeout_at(deadline, work.join_next()).await {
        if let Ok(Some(photo)) = next {
            found.push(photo)
        }
    }
    found.sort_by_key(|(i, _)| *i);
    Ok(found.into_iter().map(|(_, p)| p).collect())
}

pub(super) async fn upload(
    State(s): State<App>,
    h: HeaderMap,
    Path((kind, item)): Path<(String, String)>,
    mut form: Multipart,
) -> Api<Response> {
    let csrf = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
    if csrf.name() != Some("csrf") {
        return Err(BAD);
    }
    let raw = validate(&s, &h, &csrf.text().await.map_err(|_| BAD)?)?;
    let t = request(&s, raw.clone(), false, move |c, u, _| {
        Ok(subject(c, u, &kind, &item)?.target)
    })
    .await?;
    let revision = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
    if revision.name() != Some("revision")
        || revision.text().await.map_err(|_| BAD)? != t.revision.token
    {
        return Ok(conflict(&t));
    }
    let file = form.next_field().await.map_err(|_| BAD)?.ok_or(BAD)?;
    if file.name() != Some("file") {
        return Err(BAD);
    }
    let bytes = file.bytes().await.map_err(|_| BAD)?;
    let mut results = Results {
        source: "upload".into(),
        ..Results::default()
    };
    if bytes.len() <= MAX {
        let permit = s.artwork.clone().acquire_owned().await.map_err(|_| BUSY)?;
        if let Ok(jpeg) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            media::thumbnail(bytes.to_vec())
        })
        .await
        .map_err(|_| BUSY)?
        {
            results.photos.push(Choice {
                name: "Uploaded image".into(),
                detail: String::new(),
                jpeg,
            });
        }
    }
    if results.photos.is_empty() {
        results.message = "Choose a JPEG, PNG or WebP up to 8 MB and 6,000 pixels per side.".into()
    }
    present(s, raw, t, results).await
}
async fn present(s: App, raw: String, t: Target, results: Results) -> Api<Response> {
    let state = s.clone();
    request(&s, raw, false, move |c, u, key| {
        let b = subject(c, u, &t.kind, &t.item)?;
        if b.target != t {
            return Ok(conflict(&t));
        }
        let picks = results
            .photos
            .into_iter()
            .map(|choice| {
                Ok((
                    state.previews.insert(u, &t, choice.jpeg)?,
                    choice.name,
                    choice.detail,
                ))
            })
            .collect::<Api<Vec<_>>>()?;
        let body = render(
            key,
            b,
            &results.query,
            &results.source,
            &results.message,
            picks,
        );
        view::shell(c, u, key, &t.path(), &Options::default(), "Artwork", body)
    })
    .await
}
pub(super) fn page(c: &Connection, u: &User, key: &str, kind: &str, item: &str) -> Api<Markup> {
    Ok(render(key, subject(c, u, kind, item)?, "", "", "", vec![]))
}
fn render(
    key: &str,
    b: Subject,
    query: &str,
    source: &str,
    message: &str,
    picks: Vec<(String, String, String)>,
) -> Markup {
    let t = &b.target;
    let person = t.portrait();
    let label = if person { "portrait" } else { "cover" };
    let edition = if person {
        "author"
    } else if b.audio {
        "audiobook"
    } else {
        "ebook"
    };
    let search = if query.is_empty() {
        format!("{} {}", b.title, b.author).trim().to_owned()
    } else {
        query.into()
    };
    let fields = html! {(field("csrf",key))(field("kind",&t.kind))(field("item",&t.item))(field("revision",&t.revision.token))};
    let confirm = |nonce: &str| {
        html! {
            form.art-confirm method="post" action="/web/art/save"{
                (&fields)(field("nonce",nonce))
                @if !nonce.is_empty(){img.portrait[person] src=(format!("/web/art/image/{nonce}")) alt=(format!("New {label}"));}
                p{"This changes the "(edition)" "(label)" "(t.revision.audience())"."}
                div.row{
                    button.primary{(if nonce.is_empty(){"Restore original"}else if person{"Use portrait"}else{"Use cover"})}
                    @if source=="upload"{a href=(t.path()){"Cancel"}}
                    @else{button.enhanced-cancel type="button" data-dismiss{"Cancel"}}
                }
            }
        }
    };
    html! {
        a.back href=(t.back()){(if person{"Author"}else{"Book"})}
        div.artwork{
            aside{
                (b.current)
                h2{(b.title)}
                @if !person{p.muted{(b.author)}}
                @if let Some(mate)=b.mate{
                    nav aria-label="Edition"{
                        @for (audio,name) in [(false,"Ebook"),(true,"Audiobook")]{
                            a href=(format!("/covers/{}",if audio==b.audio{&t.item}else{&mate})) aria-current=[(audio==b.audio).then_some("page")]{(name)}
                        }
                    }
                }@else if !person{small{(if b.audio{"Audiobook"}else{"Ebook"})}}
                @if b.edited{details{summary{"Restore original "(label)}(confirm(""))}}
            }
            section{
                @if source=="upload" && let Some((nonce,_,_))=picks.first(){
                    h1{"Preview "(label)}(confirm(nonce))
                }@else{
                    h1{"Change "(label)}
                    form.art-search method="post" action="/web/art/search"{
                        (fields)
                        label{(if person{"Author name"}else{"Title, author or ISBN"})
                            input type="search" name="query" maxlength="160" required value=(search);
                        }
                        div.row{
                            @if person{button.primary name="source" value="author"{"Search Open Library"}}
                            @else{
                                @let audible=source=="audible"||(source!="open"&&b.audio);
                                @for audio in [audible,!audible]{
                                    button.primary[audio==audible] name="source" value=(if audio{"audible"}else{"open"}){(if audio{"Search Audible"}else{"Search Open Library"})}
                                }
                            }
                        }
                    }
                    details.upload-art{summary{"Upload image"}
                    form.art-upload id="upload-art" enctype="multipart/form-data" method="post" action=(format!("/web/art/upload{}",t.path())){
                        (field("csrf",key))(field("revision",&t.revision.token))
                        label{"JPEG, PNG or WebP up to 8 MB" input type="file" name="file" accept="image/jpeg,image/png,image/webp" required;}
                        button.primary{"Preview "(label)}
                    }
                    }
                    @if !message.is_empty(){p role="status"{(message)}}
                    @else if picks.is_empty(){p.muted{"Only the search text is sent to the catalog you choose."}}
                    @else{
                        p.muted{(if source=="audible"{"Audible"}else{"Open Library"})" · Select an image to preview it."}
                        div.art-results{
                            @for (i,(nonce,name,detail)) in picks.iter().enumerate(){
                                details{
                                    summary aria-label=(format!("Preview {label} {} · {name}",i+1)){
                                        img.portrait[person] src=(format!("/web/art/image/{nonce}")) alt="";
                                        strong{(name)}small{(detail)}
                                    }
                                    (confirm(nonce))
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
#[derive(Deserialize)]
pub(super) struct Save {
    csrf: String,
    kind: String,
    item: String,
    #[serde(default)]
    revision: String,
    nonce: String,
}
fn conflict(t: &Target) -> Response {
    (Code::CONFLICT,document("Preview expired",html!{main.message{
        h1{"Refresh your preview"}p{"The preview expired or the library changed. Your selection hasn’t been applied."}
        a href=(t.path()){"Choose an image"}
    }},false)).into_response()
}
fn replace(c: &Connection, b: &Subject, photo: Option<Vec<u8>>) -> Api<()> {
    let t = &b.target;
    if photo.is_none() && !b.edited {
        return Err(BAD);
    }
    let at = now();
    let n = if t.portrait() {
        c.execute("INSERT INTO portrait_edits(library,name,photo,revision,updated) VALUES(?1,?2,?3,1,?4)
        ON CONFLICT(library,name) DO UPDATE SET photo=excluded.photo,revision=revision+1,updated=excluded.updated WHERE revision=?5",
        params![b.library,b.title,photo,at,t.revision.number])?
    } else {
        c.execute("INSERT INTO metadata(item,data,original,revision,updated,source,cover)
        VALUES(?1,json_object('updated',?2),'{}',1,?2,'Original',?3)
        ON CONFLICT(item) DO UPDATE SET cover=coalesce(excluded.cover,original_cover),revision=revision+1,updated=excluded.updated,
        data=json_set(metadata.data,'$.updated',?2) WHERE revision=?4",params![t.item,at,photo,t.revision.number])?
    };
    if n != 1 {
        return Err(CONFLICT);
    }
    Ok(())
}
pub(super) async fn save(State(s): State<App>, h: HeaderMap, Form(f): Form<Save>) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    let state = s.clone();
    request(&s, raw, true, move |c, u, _| {
        let b = subject(c, u, &f.kind, &f.item)?;
        let t = &b.target;
        if t.revision.token != f.revision {
            return Ok(conflict(t));
        }
        let photo = if f.nonce.is_empty() {
            None
        } else {
            let Ok((target, bytes)) = state.previews.get(u, &f.nonce) else {
                return Ok(conflict(t));
            };
            if target != *t {
                return Ok(conflict(t));
            }
            Some(bytes)
        };
        replace(c, &b, photo)?;
        Ok(Redirect::to(&t.back()).into_response())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_catalog_image_identifiers_are_accepted() {
        let product = |code: &str| json!({"product_images":{"500":format!("https://m.media-amazon.com/images/I/{code}._SL500_.jpg")}});
        let choices = audible(
            &json!({"products":[product("41rrXYM-wHL"),product("../other"),product("bad?query"),product("x#foo")]}),
        );
        assert_eq!(choices.len(), 1);
        assert!(olid("OL79034A", 'A'));
        assert!(!olid("OL79/034A", 'A'));
        assert!(!olid("OL79034W", 'A'));
    }
}
