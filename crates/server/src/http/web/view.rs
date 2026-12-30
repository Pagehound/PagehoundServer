use super::*;
use stacks::Directory;

struct Tile {
    book: Book,
    place: Place,
    mate: Option<Book>,
}

pub(super) fn clock(seconds: f64) -> String {
    let t = seconds as u64;
    if t < 3600 {
        format!("{}:{:02}", t / 60, t % 60)
    } else {
        format!("{}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60)
    }
}
pub(super) fn length(sec: f64) -> String {
    let min = (sec / 60.).round() as u64;
    if min >= 60 {
        format!("{} hr {} min", min / 60, min % 60)
    } else if min > 0 {
        format!("{min} min")
    } else {
        clock(sec)
    }
}
// Shared with Pagehound Mobile's Android drawables and iOS template icons.
pub(super) enum Icon {
    Home,
    Library,
    Volume,
    Author,
    Series,
    Genre,
    Collections,
    Activity,
    Server,
    Download,
    Appearance,
    SignOut,
    Read,
    Listen,
    Along,
}

impl Icon {
    pub(super) fn svg(&self, size: u8) -> Markup {
        let (bounds, stroke) = match self {
            Self::Along => ("0 0 32 32", "2"),
            _ => ("0 0 24 24", "1.8"),
        };
        let d = match self {
            Self::Home => "M2 11L12 2L22 11 M5 9V21H10V15H14V21H19V9",
            Self::Library => "M3 4h4v16h-4z M7 6h4v14h-4z M13 5l4 -1 4 15 -4 1z",
            Self::Volume => {
                "M19 17H7Q5 17 5 19Q5 21 7 21H19 M5 19V5Q5 3 7 3H19V17 M17 17V21 M10 3V11L12.5 9L15 11V3"
            }
            Self::Author => {
                "M16 7A4 4 0 0 1 8 7A4 4 0 0 1 16 7Z M4 21V20Q4 14 12 14Q20 14 20 20V21"
            }
            Self::Series => {
                "M19 3H5Q2 3 2 6Q2 9 5 9H19 M17 3V9 M5 9H19Q22 9 22 12Q22 15 19 15H5 M7 9V15 M19 15H5Q2 15 2 18Q2 21 5 21H19 M17 15V21"
            }
            Self::Genre => {
                "M3 5Q3 3 5 3H12L21 12Q22 13 21 14L14 21Q13 22 12 21L3 12Z M9 7.5A1.5 1.5 0 0 1 6 7.5A1.5 1.5 0 0 1 9 7.5Z"
            }
            Self::Collections => {
                "M3 10Q3 8 5 8H19Q21 8 21 10V19Q21 21 19 21H5Q3 21 3 19Z M5 5H19 M8 2H16"
            }
            Self::Activity => "M12 2a10 10 0 1 0 10 10H12V2m4 1v1m4 2v1m2 2v1",
            Self::Server => {
                "M5 3H19Q21 3 21 5V8Q21 10 19 10H5Q3 10 3 8V5Q3 3 5 3Z M5 14H19Q21 14 21 16V19Q21 21 19 21H5Q3 21 3 19V16Q3 14 5 14Z M7 6.5H8 M7 17.5H8"
            }
            Self::Download => "M12 3V15 M7 10L12 15L17 10 M3 15V19Q3 21 5 21H19Q21 21 21 19V15",
            Self::Appearance => {
                "M12 2a10 10 0 1 0 0 20c4 0-1-4 2-6 2-1 8 1 8-5 0-5-5-9-10-9Z M6.7 12a.7 .7 0 1 0 -1.4 0a.7 .7 0 1 0 1.4 0Z M9.7 7a.7 .7 0 1 0 -1.4 0a.7 .7 0 1 0 1.4 0Z M14.7 6a.7 .7 0 1 0 -1.4 0a.7 .7 0 1 0 1.4 0Z M18.7 10a.7 .7 0 1 0 -1.4 0a.7 .7 0 1 0 1.4 0Z"
            }
            Self::SignOut => "M10 3H5Q3 3 3 5V19Q3 21 5 21H10 M9 12H21 M16 7L21 12L16 17",
            Self::Read => "M12 6Q8 3 2 5V19Q7 17 12 20Q17 17 22 19V5Q16 3 12 6V20",
            Self::Listen => {
                "M3 14V12A9 9 0 0 1 21 12V14 M3 14Q3 12 5 12H8V21H6Q3 21 3 18Z M21 14Q21 12 19 12H16V21H18Q21 21 21 18Z"
            }
            Self::Along => {
                "M2 20V16A14 14 0 0 1 30 16V20 M2 18Q2 16 4 16H5V25H4Q2 25 2 22Z M30 18Q30 16 28 16H27V25H28Q30 25 30 22Z M16 16Q12 13 8.5 14V26Q12 25 16 28Q20 25 23.5 26V14Q20 13 16 16V28"
            }
        };
        html! {svg.format viewBox=(bounds) width=(size) height=(size) aria-hidden="true" stroke="currentColor" fill="none" stroke-width=(stroke) stroke-linecap="round" stroke-linejoin="round"{path d=(d){}}}
    }
}
fn icon(audio: bool) -> Markup {
    if audio { Icon::Listen } else { Icon::Read }.svg(17)
}
// A byline can occur in several libraries. The author page covers the
// whole filtered shelf, so display one card, preferring an available portrait.
fn author_cards(c: &Connection, u: &User) -> Api<Vec<Value>> {
    let mut authors = directories::profiles(c, u, "", -1, 0)?;
    authors.dedup_by(|next, previous| {
        if previous["name"] != next["name"] {
            return false;
        }
        if previous["imagePath"].is_null() && !next["imagePath"].is_null() {
            std::mem::swap(previous, next);
        }
        true
    });
    Ok(authors)
}

pub(super) fn scoped(url: &str, scope: &str) -> String {
    if scope.is_empty() {
        return url.to_owned();
    }
    format!(
        "{url}{}scope={scope}",
        if url.contains('?') { '&' } else { '?' }
    )
}
fn browse(section: &str, scope: &str) -> Markup {
    html! {
        nav.browse aria-label="Browse by" {
            @for (name,url,icon) in [
                ("Books","/library",Icon::Volume),
                ("Authors","/authors",Icon::Author),
                ("Series","/series",Icon::Series),
                ("Genres","/genres",Icon::Genre)
            ] {
                a href=(scoped(url,scope)) aria-label=(name) title=(name) aria-current=[(section==name).then_some("page")] {
                    (icon.svg(22)) span{(name)}
                }
            }
        }
    }
}
pub(super) fn cover(b: &Book, eager: bool) -> Markup {
    jacket_art(&b.id, &b.title, &b.author, b.kind == "audio", eager)
}
pub(super) fn jacket_art(id: &str, title: &str, author: &str, square: bool, eager: bool) -> Markup {
    html! {div.jacket.square[square]{
        div.lettering aria-hidden="true"{span{(title)}small{(author)}}
        img src=(format!("/web/cover/{id}")) loading=(if eager{"eager"}else{"lazy"}) decoding="async" alt="";
    }}
}
fn author(b: &Book) -> Markup {
    html! {div.row{@for a in directories::contributors(b){
        a.author href=(format!("/author/{}",a["id"].as_str().unwrap_or_default())){(a["name"].as_str().unwrap_or_default())}
    }}}
}
pub(super) fn narrators(b: &Book) -> String {
    b.info["narrators"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .collect::<Vec<_>>()
        .join(" & ")
}
fn chapter_name(s: String) -> String {
    if let Ok(n) = s.trim().parse::<u32>() {
        format!("Chapter {n}")
    } else {
        s
    }
}
fn resume(b: &Book, p: &Place) -> Markup {
    let start = p.revision == 0;
    let (route, label) = if b.kind == "audio" {
        (
            "listen",
            if p.finished {
                "Listen again"
            } else if start {
                "Listen"
            } else {
                "Resume listening"
            },
        )
    } else {
        (
            "read",
            if p.finished {
                "Read again"
            } else if start {
                "Read"
            } else {
                "Resume reading"
            },
        )
    };
    html! {a.primary href=(format!("/{route}/{}",b.id)){(icon(b.kind=="audio"))(label)}}
}
fn buttons(c: &Connection, u: &User, b: &Book, p: &Place, mate: Option<&Book>) -> Api<Markup> {
    if tools::embedded(u) {
        return Ok(html! {});
    }
    let Some(m) = mate else {
        return Ok(resume(b, p));
    };
    let mp = place(c, u, m)?;
    let (a, ap, e, ep) = if b.kind == "audio" {
        (b, p, m, &mp)
    } else {
        (m, &mp, b, p)
    };
    Ok(handoff::modes(
        e,
        a,
        handoff::Mode::Book(ep.updated >= ap.updated),
    ))
}
fn jacket<'a>(b: &'a Book, m: Option<&'a Book>) -> &'a Book {
    m.filter(|m| m.kind == "epub").unwrap_or(b)
}
fn state(b: &Book, p: &Place) -> Markup {
    html! {
        @if p.finished{"Finished"}
        @else if b.kind=="audio"{
            @if p.revision>0{ (length((b.duration()-p.seconds).max(0.))) " left" }
            @else {"Audiobook, " (length(b.duration()))}
        }@else if p.revision>0{"Section "(p.spine+1)}
        @else{"Ebook"}
    }
}
fn progress(b: &Book, p: &Place) -> Markup {
    html! {@if b.kind=="epub" && p.revision>0 && !p.finished{
        @if let Ok(section)=media::section(b,p.spine){
            @let pct=(p.spine as f64 + p.paragraph as f64 / section.text.len().max(1) as f64) / section.toc.len().max(1) as f64;
            progress aria-label="Approximate reading progress by section" max="1" value=(pct.min(1.)){}
        }
    }@else if b.kind=="audio" && p.revision>0 && !p.finished{
        (activity::wave((p.seconds/b.duration().max(0.01)*100.).clamp(0.,100.),true))
    }}
}
fn cards(tiles: &[Tile], list: bool) -> Markup {
    html! {div.books.list[list]{@for t in tiles{
        @let b=&t.book;
        a.tile href=(format!("/book/{}",b.id)){
            div.stage{(cover(jacket(b,t.mate.as_ref()),false))}
            div.caption{
                h3 title=(b.title){(b.title)}
                small{
                    @if b.kind=="epub"||t.mate.is_some(){(icon(false))}
                    @if b.kind=="audio"||t.mate.is_some(){(icon(true))}
                    @if list&&t.place.revision>0{(state(b,&t.place))}@else{(b.author)}
                }
                (progress(b,&t.place))
            }
        }
    }}}
}
fn groups(c: &Connection, u: &User) -> Api<Vec<(String, String, i64)>> {
    let mut st=c.prepare("SELECT x.id,x.name,COUNT(i.id) FROM collections x LEFT JOIN membership m ON x.id=m.collection
        LEFT JOIN items i ON i.id=m.item AND i.active=1 AND i.library IN (SELECT library FROM library_access WHERE user=?1)
        WHERE x.user=?1 GROUP BY x.id ORDER BY x.name COLLATE NOCASE")?;
    Ok(st
        .query_map([&u.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}
const JOINS: &str = " LEFT JOIN places p ON p.item=i.id AND p.user=?1 LEFT JOIN reading r ON r.item=i.id AND r.user=?1 ";
fn tiles(c: &Connection, u: &User, q: &Options) -> Api<(Vec<Tile>, i64)> {
    let filter=" AND (?2='' OR i.kind=?2
        OR (j.ebook IS NOT NULL AND ?2 IN ('both','audio','epub'))
        OR (?2='missing-audio' AND i.kind='epub' AND j.ebook IS NULL)
        OR (?2='missing-ebook' AND i.kind='audio' AND j.ebook IS NULL))
        AND (?3='' OR instr(lower(i.title),lower(?3)) OR instr(lower(i.author),lower(?3))
        OR instr(lower(json_extract(i.data,'$.series')),lower(?3)) OR instr(lower(json_extract(i.data,'$.isbn')),lower(?3))
        OR instr(lower(json_extract(i.data,'$.genres')),lower(?3)) OR instr(lower(json_extract(i.data,'$.tags')),lower(?3))
        OR EXISTS(SELECT 1 FROM shelf_books m JOIN shelves x ON x.id=m.shelf WHERE x.library=i.library AND m.item=i.id AND instr(lower(x.name),lower(?3)))
        OR EXISTS(SELECT 1 FROM membership m JOIN collections x ON x.id=m.collection WHERE x.user=?1 AND m.item=i.id AND instr(lower(x.name),lower(?3))))
        AND (?6='' OR EXISTS(SELECT 1 FROM json_each(i.data,'$.series') x WHERE x.value->>'id'=?6))
        AND (?7='' OR EXISTS(SELECT 1 FROM bylines b WHERE b.name=?7 AND b.id=i.id))
        AND (?8='' OR rw.work IN (SELECT work FROM book_genres WHERE user=?1 AND name=?8 COLLATE NOCASE))
        AND (?4='' OR EXISTS(SELECT 1 FROM shelf_books m JOIN shelves x ON x.id=m.shelf WHERE m.item=i.id AND x.library=i.library AND x.id=?4) OR EXISTS(SELECT 1 FROM membership m JOIN collections x ON x.id=m.collection WHERE x.user=?1 AND m.item=i.id AND x.id=?4))
        AND CASE ?5 WHEN 'current' THEN coalesce(p.finished,r.finished)=0 AND coalesce(p.hidden,0)=0 AND (p.seconds>0 OR r.spine>0 OR r.paragraph>0)
        WHEN 'finished' THEN coalesce(p.finished,r.finished)=1 WHEN 'new' THEN NOT EXISTS(SELECT 1 FROM places x WHERE x.item=j.audio AND x.user=?1 AND (x.seconds>0 OR x.finished)) AND NOT EXISTS(SELECT 1 FROM reading x WHERE x.item=j.ebook AND x.user=?1 AND (x.spine>0 OR x.paragraph>0 OR x.finished)) AND (coalesce(p.revision,r.revision,0)=0 OR (coalesce(p.seconds,0)=0 AND coalesce(r.spine,0)=0 AND coalesce(r.paragraph,0)=0 AND coalesce(r.finished,p.finished,0)=0))
        ELSE 1 END";
    let inner=SELECT.replace(" WHERE i.active",&format!("{JOINS} JOIN reader_works rw ON rw.user=?1 AND rw.item=i.id LEFT JOIN joined_books j ON j.user=?1 AND j.ebook=rw.work WHERE i.active")).replace("i.data FROM", "i.data,coalesce(p.updated,r.updated,0) last_open, row_number() OVER (PARTITION BY rw.work ORDER BY (i.id IN (j.ebook,j.audio)) DESC,coalesce(p.updated,r.updated,0) DESC,i.kind='epub' DESC,i.id) rn FROM")+filter;
    let sql = format!("SELECT * FROM ({inner}) i WHERE rn=1");
    let p = params![
        u.id,
        q.format,
        q.q.trim(),
        q.collection,
        q.state,
        q.series,
        q.author,
        q.genre
    ];
    let total = c.query_row(&format!("SELECT count(*) FROM ({sql})"), p, |r| r.get(0))?;
    let order = match q.sort.as_str() {
        "recent" => "last_open DESC",
        "added" => "i.added DESC",
        "author" => "i.author COLLATE NOCASE",
        _ => "i.title COLLATE NOCASE",
    };
    let order = if !q.series.is_empty() && q.sort.is_empty() {
        "(SELECT cast(x.value->>'sequence' AS REAL) FROM json_each(i.data,'$.series') x WHERE x.value->>'id'=?6)"
    } else if !q.collection.is_empty() && q.sort.is_empty() {
        "(SELECT rank FROM shelf_books WHERE item=i.id AND shelf=?4)"
    } else {
        order
    };
    let mut stmt = c.prepare(&format!(
        "{sql} ORDER BY {order},i.title COLLATE NOCASE,i.id LIMIT 24 OFFSET {}",
        u64::from(q.page) * 24
    ))?;
    let mut list = vec![];
    for b in stmt.query_map(p, Book::from_row)? {
        let b = b?;
        list.push(Tile {
            place: place(c, u, &b)?,
            mate: other(c, u, &b)?,
            book: b,
        })
    }
    Ok((list, total))
}

fn genre_url(name: &str) -> String {
    if name.is_empty() {
        "/library".into()
    } else {
        format!("/library?genre={}", enc(name))
    }
}
const FORMATS: &[(&str, &str)] = &[
    ("", "All formats"),
    ("epub", "Ebooks"),
    ("audio", "Audiobooks"),
    ("both", "Both formats"),
    ("missing-audio", "Missing audiobook"),
    ("missing-ebook", "Missing ebook"),
];
const PROGRESS: &[(&str, &str)] = &[
    ("", "Any progress"),
    ("current", "In progress"),
    ("new", "Not started"),
    ("finished", "Finished"),
];

const SCOPES: &[(&str, &str)] = &[
    ("", "All books"),
    ("shared", "Shared"),
    ("private", "Private"),
];
fn scope_field(scope: &str) -> Markup {
    html! {label{"Library" select name="scope"{@for (value,title) in SCOPES{
        option value=(value) selected[*value==scope]{(title)}
    }}}}
}
pub(super) fn scope_filter(path: &str, q: &Options, enabled: bool) -> Markup {
    html! {@if enabled {
        details.refine{summary{(if q.scope=="private"{"Private"}else if q.scope=="shared"{"Shared"}else{"Filter"})}
            form.filters action=(path){(scope_field(&q.scope)) button.primary{"Apply"}}
        }
    }}
}
fn filters(q: &Options, enabled: bool) -> Markup {
    html! {form.filters action="/library"{
        (field("q",&q.q))(field("collection",&q.collection))(field("series",&q.series))(field("author",&q.author))
        @if !q.genre.is_empty(){(field("genre",&q.genre))}
        @if enabled{(scope_field(&q.scope))}
        @for (name,label,current,values) in [
            ("format","Format",&q.format,FORMATS),
            ("state","Progress",&q.state,PROGRESS),
            ("sort","Sort by",&q.sort,&[("","Title"),("author","Author"),("added","Date added"),("recent","Last opened")][..]),
            ("view","Layout",&q.view,&[("","Covers"),("list","List")][..])
        ]{
            label{(label)select name=(name){@for (val,text) in values{option value=(val) selected[*val==current]{(text)}}}}
        }
        button.primary{"Apply"}
        @if !q.scope.is_empty()|| !q.q.is_empty()|| !q.format.is_empty()|| !q.state.is_empty() || !q.sort.is_empty() || !q.collection.is_empty() {a href=(genre_url(&q.genre)){"Clear filters"}}
    }}
}
fn shelf(c: &Connection, u: &User, q: &Options, home: bool) -> Api<Markup> {
    if home {
        let (mut current, _) = tiles(
            c,
            u,
            &Options {
                state: "current".into(),
                sort: "recent".into(),
                ..Default::default()
            },
        )?;
        if !current.is_empty() {
            let Tile {
                book: b,
                place: p,
                mate,
            } = current.remove(0);
            let (recent, _) = tiles(
                c,
                u,
                &Options {
                    state: "new".into(),
                    sort: "added".into(),
                    ..Default::default()
                },
            )?;
            let chapter = if b.kind == "audio" {
                media::chapters(&b)
                    .into_iter()
                    .rev()
                    .find(|x| x.0 <= p.seconds)
                    .map(|x| chapter_name(x.1))
                    .filter(|s| s != &b.title)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            return Ok(html! {
                h1.sr{"Continue"}
                div.opening.solo[current.is_empty()]{
                    article.feature.lead{
                        a href=(format!("/book/{}",b.id)) aria-label=(format!("Details for {}",b.title)){(cover(jacket(&b,mate.as_ref()),true))}
                        div{
                            h2{a href=(format!("/book/{}",b.id)){(b.title)}}
                            (author(&b))
                            @if !chapter.is_empty(){p.chaptername{(chapter)}}
                            (progress(&b,&p))
                            p.remaining{(state(&b,&p))}
                            div.row.actions{(buttons(c,u,&b,&p,mate.as_ref())?) a.dots aria-label="Book details" href=(format!("/book/{}",b.id)){"•••"}}
                        }
                    }
                    @if !current.is_empty(){
                        aside{
                            div.row.between{h2{"In progress"}@if current.len()>3{a href="/library?state=current&sort=recent"{"See all"}}}
                            (cards(&current[..current.len().min(3)],true))
                        }
                    }
                }
                @if !recent.is_empty(){
                    div.row.between{h2{"Recently added"}a href="/library?sort=added"{"See all"}}
                    (cards(&recent[..recent.len().min(6)],false))
                }
            });
        }
        let (recent, _) = tiles(
            c,
            u,
            &Options {
                sort: "added".into(),
                ..Default::default()
            },
        )?;
        return Ok(html! {
            div.row.between.first{h1{"Recently added"}a href="/library"{"Browse library"}}
            @if recent.is_empty(){p{"No books here yet."}}
            @else{(cards(&recent[..recent.len().min(12)],false))}
        });
    }
    let (list, total) = tiles(c, u, q)?;
    let mut title = "Library".to_owned();
    if !q.genre.is_empty() {
        title.clone_from(&q.genre);
    } else if !q.collection.is_empty() || !q.series.is_empty() {
        let series = !q.series.is_empty();
        let wanted = if series { &q.series } else { &q.collection };
        title = directories::lists(c, u, "", series)?
            .into_iter()
            .find(|g| g["id"] == *wanted)
            .and_then(|v| v["name"].as_str().map(String::from))
            .or_else(|| {
                groups(c, u)
                    .ok()?
                    .into_iter()
                    .find(|g| g.0 == q.collection)
                    .map(|g| g.1)
            })
            .ok_or(MISSING)?;
    }
    let url = |n: u32| {
        scoped(
            &format!(
                "/library?q={}&format={}&state={}&sort={}&view={}&collection={}&series={}&author={}&genre={}&page={n}",
                enc(&q.q),
                enc(&q.format),
                enc(&q.state),
                enc(&q.sort),
                enc(&q.view),
                enc(&q.collection),
                enc(&q.series),
                enc(&q.author),
                enc(&q.genre)
            ),
            &q.scope,
        )
    };
    let library = q.collection.is_empty() && q.series.is_empty() && q.genre.is_empty();
    let filtered = !q.scope.is_empty()
        || !q.format.is_empty()
        || !q.state.is_empty()
        || !q.sort.is_empty()
        || !q.q.is_empty()
        || !q.author.is_empty();
    Ok(html! {
        @if !q.genre.is_empty(){a.back href=(scoped("/genres",&q.scope)){"Genres"}}
        div.shelftop{
            h1{(title)}
            @if !q.genre.is_empty()&&!filtered{small{(total)(if total==1{" book"}else{" books"})}}
            @if library{(browse("Books",&q.scope))}
            @if q.scope!="shared"{(sharing::series_action(c,u,&q.series)?)}
            @if library && libraries::destinations(c,u)?.as_array().is_some_and(|ds|ds.iter().any(|d|q.scope!="private"||d["visibility"]=="private")) {a.upload-link href=(scoped("/upload",&q.scope)){"+ Upload book"}}
            details.refine{summary{svg viewBox="0 0 24 24" fill="none" stroke-width="1.7" stroke="currentColor" width="19" height="19" aria-hidden="true"{path d="M2 8h5m4 0h11M2 16h11m4 0h5"{}circle cx="9" cy="8" r="2"{}circle cx="15" cy="16" r="2"{}}"Filter and sort"}(filters(q,libraries::activated(c)? && libraries::capable(c,u)?))}
        }
        @if filtered{
            p.row{
                span.muted{(total)(if total==1{" result"}else{" results"}) @if !q.q.is_empty(){" for “"(q.q)"”"}}
                @for (value, options) in [(&q.scope, SCOPES), (&q.format, FORMATS), (&q.state, PROGRESS)] {
                    @if let Some((_, label)) = options.iter().find(|(key, _)| !key.is_empty() && key == value) {
                        span{(label)}
                    }
                }
                a href=(genre_url(&q.genre)){"Clear"}
            }
        }
        @if list.is_empty(){
            @if !q.q.is_empty()|| !q.state.is_empty()|| !q.format.is_empty()|| q.page>0{p{"No books match. Try another title or clear the filters."}}
            @else if !q.collection.is_empty(){p{"Open a book and choose this collection to add it."}a href="/library"{"Browse books"}}
            @else {p{"No books here yet."}}
        }@else{(cards(&list,q.view=="list"))}
        @if total>24 || q.page>0{nav.paging aria-label="Library pages"{
            @if q.page>0{a href=(url(q.page-1)){"Previous"}}
            span{"Page "(u64::from(q.page)+1)" of "((total+23)/24)}
            @if (i64::from(q.page)+1)*24<total{a href=(url(q.page+1)){"Next"}}
        }}
    })
}

fn controls(b: &Book, p: &Place, key: &str) -> Markup {
    html! {(field("csrf",key))(field("item",&b.id))(field("base",&p.revision.to_string()))}
}
pub(super) fn bookmarks(c: &Connection, u: &User, b: &Book, key: &str) -> Api<Markup> {
    let mate = other(c, u, b)?;
    let mut st=c.prepare("SELECT m.id,label,seconds,spine,paragraph,item,x.until FROM marks m LEFT JOIN removed_marks x ON x.id=m.id WHERE user=?1 AND item IN (?2,?3) AND (x.until IS NULL OR x.until>?4) ORDER BY added DESC")?;
    let mut rows = st.query(params![u.id, b.id, mate.as_ref().map(|m| &m.id), now()])?;
    let mut marks = vec![];
    while let Some(r) = rows.next()? {
        let id = r.get::<_, String>(0)?;
        let label = r.get::<_, String>(1)?;
        let time = r.get::<_, f64>(2)?;
        let spine = r.get::<_, i64>(3)?;
        let para = r.get::<_, i64>(4)?;
        let item = r.get::<_, String>(5)?;
        let audio = if item == b.id {
            b.kind == "audio"
        } else {
            b.kind != "audio"
        };
        let (to, location) = if audio {
            (format!("/listen/{item}?at={time}"), clock(time))
        } else {
            (
                format!("/read/{item}?spine={spine}&paragraph={para}"),
                format!("Section {}, paragraph {}", spine + 1, para + 1),
            )
        };
        let controls = html! {(field("csrf",key))(field("item",&item))(field("key",&id))};
        marks.push(html!{div.line{
            @if r.get::<_,Option<i64>>(6)?.is_some(){
                span.grow{"Bookmark removed"}form method="post" action="/web/change"{(controls)button name="op" value="restore"{"Undo"}}
            }@else{
                a.grow href=[(!tools::embedded(u)).then_some(to)]{(icon(audio))" "(location)@if !label.is_empty(){p{(label)}}}
                details id=(format!("mark-{id}")){summary{"Edit"}form method="post" action="/web/change"{(controls)
                    label{"Private note" input name="label" value=(label) maxlength="100";}
                    button name="op" value="note"{"Save note"}button name="op" value="unmark"{"Remove"}
                }}
            }
        }});
    }
    Ok(
        html! {details.saved #bookmarks{summary{"Bookmarks ("(marks.len())")"}
            @if marks.is_empty(){p{"Save a passage while you read or listen. Only you can see it."}}
            @for mark in marks{(mark)}
        }},
    )
}

fn detail(c: &Connection, u: &User, b: &Book, p: &Place, key: &str, finished: bool) -> Api<Markup> {
    let groups = groups(c, u)?;
    let mate = other(c, u, b)?;
    let genres = c
        .prepare(
            "SELECT min(name) FROM book_genres WHERE user=? AND item IN (?,?)
             GROUP BY name COLLATE NOCASE ORDER BY name COLLATE NOCASE",
        )?
        .query_map(params![u.id, b.id, mate.as_ref().map(|m| &m.id)], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let choices = editions::choices(c, u, b)?;
    let manage = editions::can_join(c, u, b)?;
    let audio = if b.kind == "audio" {
        Some(b)
    } else {
        mate.as_ref()
    };
    let ebook = if b.kind == "epub" {
        Some(b)
    } else {
        mate.as_ref()
    };
    let mut edits = vec![];
    for (id, name, _) in groups {
        let added = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM membership WHERE item=? AND collection=?)",
            params![b.id, id],
            |r| r.get::<_, bool>(0),
        )?;
        edits.push(html! {form.line method="post" action="/web/change"{
            (controls(b,p,key))(field("key",&id))span.grow{(name)}
            button name="op" value=(if added{"remove"}else{"add"}){(if added{"Remove"}else{"Add"})}
        }});
    }
    Ok(html! {
        div.row{a.back.grow href="/library"{"Library"}a.bookmark-link href="#marks" data-show-marks{svg width="18" height="20" viewBox="0 0 20 22" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true"{path d="M4 2h12v18l-6-4-6 4Z"{}}"Bookmarks"}}
        @if let Some(audio)=audio && let Some((held,seconds,version))=c.query_row(
            "SELECT id,seconds,revision FROM native_held WHERE user=? AND item=? ORDER BY updated,id LIMIT 1",
            params![u.id,audio.id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,f64>(1)?,r.get::<_,i64>(2)?))).optional()?{
            @let saved=place(c,u,audio)?;
            section aria-label="Listening progress" {
                h2{"Where should listening resume?"}
                p.muted{"Your listening app sent a different place. Read Along syncing is paused until you choose."}
                form.row.actions method="post" action="/web/change"{
                    (controls(audio,&saved,key))(field("key",&held))(field("held_revision",&version.to_string()))
                    button name="op" value="keep"{"Keep "(clock(saved.seconds))" in Pagehound"}
                    button name="op" value="accept"{"Use "(clock(seconds))" from the app"}
                }
            }
        }
        @let stars=ratings::get(c,u,b)?;
        @if finished&&stars.is_none(){(ratings::prompt(b,key))}
        section.detailbody{
        article.feature.detail data-edition=(b.id) data-companion=[mate.as_ref().map(|m|&m.id)]{
            (cover(jacket(b,mate.as_ref()),true))
            div{h1{(b.title)}(author(b))
                @if let Some(a)=audio{
                    @let voices=narrators(a);
                    @if !voices.is_empty(){p.byline{"Narrated by "(voices)}}
                }
                (ratings::form(b,key,stars))
                @if mate.is_none(){
                    @if p.revision>0||b.kind=="audio"{p.byline{(state(b,p)) @if b.kind=="audio"&&p.revision>0{" of "(length(b.duration()))}}}
                    (progress(b,p))
                }
                div.row.actions{
                    (buttons(c,u,b,p,mate.as_ref())?)
                    details.more{
                        summary.dots aria-label="More options"{"•••"}
                        (sharing::book_actions(c,u,&choices)?)
                        @if let Some(a)=audio && rights(c,u)?.convert{a.line href=(format!("/convert/{}",a.id)){"Convert audio"}}
                        @if manage&&mate.is_none(){a.line href=(format!("/join/{}",b.id)){"Join editions"}}
                        details{summary{"Add to collection"}@for form in edits{(form)}
                            form.row method="post" action="/web/change"{
                                (controls(b,p,key))(field("op","create"))
                                label{"New collection" input name="label" maxlength="100" required;}
                                button{"Create and add"}
                            }
                        }
                        form method="post" action="/web/change"{(controls(b,p,key))
                            button name="op" value=(if p.finished{"unfinished"}else{"finish"}){(if p.finished{"Mark unfinished"}else{"Mark finished"})}
                        }
                        @if u.download && !tools::embedded(u){details{summary{(Icon::Download.svg(17)) " Download"}
                            @for (index,t) in b.tracks.iter().enumerate(){a.line download href=(format!("/web/download/{}/{}",b.id,index+1)){(t.filename())}}
                        }}
                        @if metadata::can_edit(c,u,&jacket(b,mate.as_ref()).library)?{a.line href=(format!("/covers/{}",jacket(b,mate.as_ref()).id)){"Change cover"}} @if metadata::can_edit(c,u,&b.library)?{a.line href=(format!("/edit/{}",b.id)){"Edit metadata"}}
                        @if p.revision>0{details{summary{"Reset progress"}p{"Clear this edition’s saved place on every device? Your bookmarks will stay."}
                            form method="post" action="/web/change"{(controls(b,p,key))button name="op" value="reset"{"Reset this edition"}}
                        }}
                    }
                }
            }
        }
        div.panes{
            @if let (Some(a),Some(e))=(audio,ebook){
                section #activity{
                    (activity::status(c,u,a,key,&Options{job:e.id.clone(),..Default::default()})?)
                    @if !tools::embedded(u) { (handoff::summary(c,u,e,a)?) }
                }
            }
            section.editions{
                h2{"Editions"}
                div.row{@for ed in &choices{
                    a.edition href=(format!("/book/{}",ed.id)){
                        (cover(ed,false)) span{(if ed.kind=="audio"{"Audiobook"}else{"Ebook"})
                            @if libraries::private(c,&ed.library)?{
                                small.audience{svg width="16" height="16" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.75" fill="none" aria-hidden="true" {rect x="5" y="10" width="14" height="11" rx="2"{}path d="M8 10V7a4 4 0 018 0v3"{}} "Private"}
                            }@else if libraries::activated(c)?{
                                small{(c.query_row("SELECT name FROM shared_libraries WHERE id=?",[&ed.library],|r|r.get::<_,String>(0))?)}
                            }
                            small{@if ed.kind=="audio"{@let voices=narrators(ed);(if voices.is_empty(){length(ed.duration())}else{voices})}@else{"EPUB"}}
                        }
                    }
                }}
                @if let Some(a)=audio{(activity::editions(c,u,a,key)?)}
                details.manage-editions{summary aria-label="Manage editions"{"Manage"}
                    @for ed in &choices{
                        p{(ed.tracks[0].filename())}
                        (sharing::edition_actions(c,u,ed)?)
                        @if u.download && !tools::embedded(u){@for (i,t) in ed.tracks.iter().enumerate(){
                            a.line download href=(format!("/web/download/{}/{}",ed.id,i+1)){(Icon::Download.svg(17)) "Download "(t.filename())}
                        }}
                        @if ed.kind=="audio" && rights(c,u)?.convert{a.line href=(format!("/convert/{}",ed.id)){"Convert audio"}}
                    }
                    @if let Some(m)=&mate && editions::can_split(c,u,b,m)?{
                        details{summary{"Separate editions"}p{
                            @if editions::personal(c,u,b,m)?{"This separates the editions only for you. "}
                            @else{"This separates the editions for everyone using the shared match. "}
                            "Both saved places and bookmarks stay intact."}
                            form method="post" action="/web/change"{(controls(b,p,key))(field("key",&editions::choice(c,u,b,m)?))button name="op" value="split"{"Confirm separation"}}
                        }
                    }
                    @if manage{a.line href=(format!("/join/{}",b.id)){(if mate.is_some(){"Use my edition"}else{"Join editions"})}}
                    @else if let Some(m)=&mate && editions::can_join(c,u,m)?{a.line href=(format!("/join/{}",m.id)){"Use my edition"}}
                }
            }
        }
        section #marks{(bookmarks(c,u,b,key)?)}

        @for list in b.info["series"].as_array().into_iter().flatten(){
            a.line href=(format!("/library?series={}",enc(list["id"].as_str().unwrap_or_default()))){(list["name"].as_str().unwrap_or_default()) " " (list["sequence"].as_str().unwrap_or_default())}
        }
        @let description=b.info["description"].as_str().filter(|s|!s.is_empty()).map(String::from).unwrap_or_else(||if b.kind=="epub"{crate::abs_catalog::plain(&media::description(b))}else{String::new()});
        p.description{(description)}
        @if !genres.is_empty(){div.line{small{"Genres"}@for genre in &genres{a href=(genre_url(genre)){(genre)}}}}
        @for (k,label) in [("publisher","Publisher"),("publishedYear","Published"),("language","Language"),("isbn","ISBN"),("asin","ASIN"),("tags","Tags"),("narrators","Narrated by")]{
            @let v=&b.info[k];
            @let text=v.as_str().map(String::from).unwrap_or_else(||v.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", "));
            @if !text.is_empty(){div.line{small{(label)}span{(text)}}}
        }
    }})
}

pub(super) fn listen(b: &Book, p: &Place, key: &str, q: &Options, links: Markup) -> Api<Markup> {
    if b.kind != "audio" {
        return Err(MISSING);
    }
    let start = q.at.unwrap_or(if p.finished { 0. } else { p.seconds });
    if !start.is_finite() || start < 0. || start > b.duration() + 1. {
        return Err(BAD);
    }
    let mut offset = 0.;
    let mut track = 0;
    for (i, t) in b.tracks.iter().enumerate() {
        if start < offset + t.secs || i + 1 == b.tracks.len() {
            track = i;
            break;
        }
        offset += t.secs;
    }
    let chapters = media::chapters(b);
    let mut at = 0.;
    let speed = || html! {select.speed aria-label="Playback speed"{@for rate in ["0.75","1","1.25","1.5","1.75","2","2.5","3"]{option value=(rate) selected[rate=="1"]{(rate)"×"}}}};
    let play = || {
        html! {button.toggle type="button" aria-label="Play"{
            svg width="25" height="25" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"{path d="M6 3v18l15-9z"{}}
        }}
    };
    let seek = || {
        html! {
            div.seektrack{
                div.bars aria-hidden="true"{
                    (activity::wave(0.,true))
                    div.played{(activity::wave(100.,true))}
                }
                input.seek type="range" min="0" max=(b.duration()) step="0.1" value=(start) aria-label="Listening position";
            }
        }
    };
    let mark = || {
        html! {form.enhanced #audio-mark method="post" action="/web/change"{
            (controls(b,p,key))(field("seconds",&start.to_string()))
            button name="op" value="bookmark" title="Bookmark time" aria-label="Bookmark time"{
                svg width="21" height="21" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true"{path d="M5 3h14v18l-7-4-7 4z"{}}
            }
        }}
    };
    Ok(html! {
        div #transport data-book=(b.id) data-base=(p.revision) data-track=(track) data-length=(b.duration()) data-at=(start)
            data-seek[q.seek || (q.at.is_some() && q.via!="along")]
            data-transient[q.via=="along" && !q.seek && (q.spine.is_some() || q.at.is_some())]{
            a.now href=(format!("/listen/{}",b.id)){(b.title)}
            audio #sound controls preload="metadata" src=(format!("/web/audio/{}/{}#t={:.3}",b.id,track+1,(start-offset).max(0.))){"Audio playback requires a modern browser."}
            div.audio.enhanced{
                button data-skip="-15" aria-label="Back 15 seconds"{"−15"}(play())button data-skip="15" aria-label="Forward 15 seconds"{"+15"}
                time.elapsed{(clock(start))}(seek())time.left{"−"(clock(b.duration()-start))}
                (speed())button #close-player aria-label="Close player"{"×"}
            }
            div #play-note role="status"{}
            @for (i,t) in b.tracks.iter().enumerate(){
                span hidden id=(format!("track-{i}")) data-start=(at) data-url=(format!("/web/audio/{}/{}",b.id,i+1)){}
                @let _= {at+=t.secs;at};
            }
        }
        @if q.via=="along"{(mark())}@else{
            div #handoff{
                a.back href=(format!("/book/{}",b.id)){"Book"}
                (links)
            }
            div.listening{
                article.nowplaying{
                    (cover(b,true))
                    h1{(b.title)}(author(b))
                    div.enhanced{
                        p #chapter-title{(chapters.iter().rev().find(|v|v.0<=start).map(|v|v.1.as_str()).unwrap_or(""))}
                        (seek())
                        div.row{time.grow.elapsed{(clock(start))}time.left{"−"(clock(b.duration()-start))}}
                        div.transport{
                            (speed())
                            button data-skip="-15" aria-label="Back 15 seconds"{"−15"}(play())
                            button data-skip="15" aria-label="Forward 15 seconds"{"+15"}
                            (mark())
                        }
                        p #full-note role="status"{}
                    }
                }
                section.chapters{
                    div.row{h2.grow{"Chapters"}a href="#bookmarks" data-show-marks{"Bookmarks"}}
                    @for (i,(seconds,title)) in chapters.iter().enumerate(){
                        @let end=chapters.get(i+1).map_or(b.duration(),|v|v.0);
                        a.line.chapter data-jump=(seconds) data-end=(end) data-name=(title) aria-current=[(*seconds<=start&&start<end).then_some("true")] href=(format!("/listen/{}?at={seconds}",b.id)){
                            span{(i+1)"."}span.grow{(title)}time{(clock(end-seconds))}
                        }
                    }
                }
            }
        }
    })
}

fn text_settings(sample: &str, publisher: Option<&str>) -> Markup {
    let options = |name: &str, title: &str, choices: &[(&str, &str)]| {
        html! {
            fieldset {
                legend{(title)}
                div.choices {
                    @for (i,(value,label)) in choices.iter().enumerate() {
                        label {
                            input type="radio" name=(name) value=(value) checked[i==0];
                            span{(label)}
                        }
                    }
                }
            }
        }
    };
    html! {
        details.typography {
            summary{"Text settings"}
            div.sample aria-hidden="true"{span{(sample.chars().take(160).collect::<String>())}}
            div.pointsize {
                label for="size"{"Text size"}
                output for="size" #size-value{"22 px"}
                button type="button" data-step="-1" aria-label="Smaller text"{"−"}
                input #size type="range" min="10" max="32" step="1" value="22";
                button type="button" data-step="1" aria-label="Larger text"{"+"}
            }
            (options("face","Typeface",&[("serif","Source Serif"),("literata","Literata"),("atkinson","Atkinson"),("sans","System sans"),("book","Book’s own")]))
            small.book-face-note{
                @if publisher.is_some() { "Uses the book’s typeface when available on this device." }
                @else { "No typeface specified for this section. Using the browser’s serif font." }
            }
            (options("spacing","Line spacing",&[("normal","Normal"),("wide","Wide")]))
            (options("measure","Page width",&[("standard","Standard"),("narrow","Narrow"),("wide","Wide")]))
        }
    }
}

pub(super) fn read(b: &Book, p: &Place, key: &str, q: &Options, modes: Markup) -> Api<Markup> {
    if b.kind != "epub" {
        return Err(MISSING);
    }
    let mut part = q.spine.unwrap_or(if p.finished { 0 } else { p.spine });
    if q.spine.is_none() && (p.revision == 0 || p.finished) {
        part = media::first_text(b);
    }
    let index = q.paragraph.unwrap_or(if q.spine.is_some() || p.finished {
        0
    } else {
        p.paragraph
    });
    let Ok(section) = media::reader_section(b, part) else {
        return Ok(html! {
            h1{(b.title)}p{"This section could not be read. Check the original EPUB or try another section."}
            a.back href=(format!("/book/{}",b.id)){"Book details"}
            @if part>0{a href=(format!("/read/{}?spine=0",b.id)){"First section"}}
            a href=(format!("/read/{}?spine={}",b.id,part.saturating_add(1))){"Next section"}
        });
    };
    let title = &section.toc[part];
    let first = index.min(section.text.len().saturating_sub(1));
    let needle = q.find.to_lowercase();
    let chapter = |i: usize| {
        format!(
            "/{}/{}?spine={i}",
            if q.via == "along" { "along" } else { "read" },
            b.id
        )
    };
    let nav = || {
        html! {nav.paging aria-label="Section navigation"{
            @if part>0{a href=(chapter(part-1)){"Previous"}}
            span{(part+1)" of "(section.toc.len())}
            @if part+1<section.toc.len(){a href=(chapter(part+1)){"Next section"}}
            @else{form method="post" action="/web/change"{(controls(b,p,key))button name="op" value="finish"{"Mark finished"}}}
        }}
    };
    let mark = |op: &str, word: &str| {
        html! {
            form method="post" action="/web/change"{
                (controls(b,p,key))(field("spine",&part.to_string()))(field("paragraph",&first.to_string()))
                button name="op" value=(op){(word)}
            }
        }
    };
    Ok(html! {
        div.reader #reader data-publisher=[section.publisher.as_deref()] data-book=(b.id) data-base=(p.revision) data-spine=(part) data-first=(first) data-navigate=[(q.spine.is_some() && q.via!="along" && q.paragraph.is_none()).then_some("yes")]{
            a.back href=(format!("/book/{}",b.id)){(b.title)}
            div.tools{
                details{summary{"Contents"}ol{
                    @for (i,name) in section.toc.iter().enumerate(){li{a href=(chapter(i)) aria-current=[(i==part).then_some("page")]{(name)}}}
                }}
                (text_settings(section.text.first().map(String::as_str).unwrap_or(&b.title), section.publisher.as_deref()))
                details open[!needle.is_empty()]{summary{"Find in section"}
                    form.row{(field("spine",&part.to_string()))label{"Search this section" input name="find" value=(q.find) required maxlength="120";}button{"Find"}}
                    @if !needle.is_empty(){
                        @let mut count=0;
                        @for (i,line) in section.text.iter().enumerate().filter(|(_,s)|s.to_lowercase().contains(&needle)).take(40){
                            @let _={count+=1;count};
                            a.line href=(format!("#p{i}")){(line.chars().take(140).collect::<String>())}
                        }
                        @if count==0{p{"No matches in this section."}}
                    }
                }
            }
            div.sticky{
                (modes)
                @if q.via=="along"{
                    button #return-voice hidden{"Return to narration"}
                    button #from-here hidden{"Listen from here"}
                    span #gap role="status"{}
                }
                (mark("bookmark",if q.via=="along"{"Bookmark page"}else{"Bookmark"}))
                a href="#bookmarks" data-show-marks{"Bookmarks"}small #read-note role="status"{}
            }
            article.prose{
                h1{(title)}
                @if section.text.is_empty(){p{"This section has no readable text."}}
                @for (i,line) in section.text.iter().enumerate(){
                    p id=(format!("p{i}")) data-para=(i){(line)}
                }
            }
            (nav())
        }
    })
}

fn settings(c: &Connection, u: &User, key: &str, q: &Options) -> Api<Markup> {
    let devices = c.query_row(
        "SELECT count(*) FROM account_devices WHERE user=?1 AND expires>?2 AND id<>?3 AND browser IS NOT ?3",
        params![u.id, now(), u.login],
        |r| r.get::<_, i64>(0),
    )?;
    let mut st=c.prepare("SELECT l.name,sum(i.kind='audio'),sum(i.kind='epub') FROM shared_libraries l JOIN grants g ON l.id=g.library LEFT JOIN items i ON i.library=l.id AND i.active=1 WHERE g.user=? GROUP BY l.id ORDER BY l.name")?;
    let rows = st
        .query_map([&u.id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                r.get::<_, Option<i64>>(2)?.unwrap_or(0),
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(html! {section.settings{
        h1{"Account"}
        div.preferences{
            aside{
                div.identity{
                    span.avatar aria-hidden="true"{(u.name.chars().next().unwrap_or('?').to_uppercase())}
                    h2{(u.name)}
                }
                @if !rows.is_empty(){
                    h2{"Libraries"}
                    @for (name,audio,epub) in rows{
                        div.line{span.grow{strong{(name)}small{
                            (epub)(if epub==1{" ebook"}else{" ebooks"})", "(audio)(if audio==1{" audiobook"}else{" audiobooks"})
                        }}}
                    }
                }
                (settings::private_usage(c,u)?)
                h2{"Devices"}
                a.line href="/connect"{"Connect app"}
                @if devices>0{details{summary{"Other sessions ("(devices)")"}p{"Signing out other sessions stops playback on those devices."}
                    form method="post" action="/web/change"{(field("csrf",key))button name="op" value="revoke"{"Sign out other sessions"}}
                }}@else if q.notice=="revoked"{p role="status"{"Other sessions signed out."}}
                @if !tools::embedded(u){form method="post" action="/web/sign-out"{(field("csrf",key))button{(Icon::SignOut.svg(20)) "Sign out"}}}
                p{a.muted href="/privacy"{"Privacy policy"}}
            }
            (settings::appearance(c,u,key)?)
        }
    }})
}

fn server_tools(c: &Connection, u: &User) -> Api<Markup> {
    let p = rights(c, u)?;
    if admin(u) || !(p.install || p.invite || p.convert) {
        return Err(FORBIDDEN);
    }
    Ok(html! {section.panel{
        h1{"Server tools"}
        @if p.invite{a.line href="/add-reader"{"Add reader"}}
        @if p.convert{a.line href="/epub"{"Convert to EPUB"}}
        @if p.install{a.line href="/themes"{"Install a theme"}}
    }})
}

pub(super) fn render(
    c: &Connection,
    u: &User,
    key: &str,
    path: &str,
    mut q: Options,
) -> Api<Response> {
    if q.q.len() > 512 || q.find.len() > 512 {
        return Err(BAD);
    }
    let enabled = libraries::activated(c)? && libraries::capable(c, u)?;
    if !matches!(q.scope.as_str(), "" | "all" | "private" | "shared") {
        return Err(BAD);
    }
    if q.scope == "all" {
        q.scope.clear();
    }
    if !q.scope.is_empty() && !enabled {
        return Err(FORBIDDEN);
    }
    if matches!(
        path,
        "/library" | "/series" | "/genres" | "/collections" | "/authors"
    ) || path.starts_with("/author/")
    {
        libraries::filter(c, &q.scope)?;
    }
    let (title, body) = match path {
        "/" => ("Continue".to_owned(), shelf(c, u, &q, true)?),
        "/library" if !q.genre.is_empty() => {
            let name: Option<String> = c.query_row(
                "SELECT min(name) FROM book_genres WHERE user=? AND name=? COLLATE NOCASE",
                params![u.id, q.genre.trim_ascii()],
                |r| r.get(0),
            )?;
            let Some(name) = name else {
                let body = html! {h1{"Genre unavailable"}a href="/genres"{"Browse genres"}};
                let mut page = shell(c, u, key, path, &q, "Genre unavailable", body)?;
                *page.status_mut() = Code::NOT_FOUND;
                return Ok(page);
            };
            q.genre = name;
            (q.genre.clone(), shelf(c, u, &q, false)?)
        }
        "/library" => ("Library".to_owned(), shelf(c, u, &q, false)?),
        "/authors" => (
            "Authors".into(),
            html! {
                div.shelftop{h1{"Library"}(browse("Authors",&q.scope))(scope_filter(path,&q,enabled))}
                div.photos{@for a in author_cards(c,u)?{
                    @let id=a["id"].as_str().unwrap_or_default();
                    @let name=a["name"].as_str().unwrap_or_default();
                    a href=(scoped(&format!("/author/{id}"),&q.scope)){
                        @if !a["imagePath"].is_null(){img.face alt="" loading="lazy" src=(format!("/web/photo/{id}"));}
                        @else{span.face aria-hidden="true"{(name.chars().next().unwrap_or('?'))}}
                        (name)
                    }
                }}
            },
        ),
        "/series" => (
            "Series".into(),
            html! {
                div.shelftop{h1{"Library"}(browse("Series",&q.scope))(scope_filter(path,&q,enabled))}
                (stacks::index(c,u,key,Directory::Series,&q.scope)?)
            },
        ),
        "/genres" => (
            "Genres".into(),
            html! {
                div.shelftop{h1{"Library"}(browse("Genres",&q.scope))(scope_filter(path,&q,enabled))}
                (stacks::index(c,u,key,Directory::Genres,&q.scope)?)
            },
        ),
        _ if path.starts_with("/portraits/") || path.starts_with("/covers/") => {
            let (kind, id) = path[1..].split_once('/').ok_or(MISSING)?;
            ("Artwork".into(), artwork::page(c, u, key, kind, id)?)
        }
        _ if path.starts_with("/author/") => {
            let id = &path[8..];
            let a = directories::lookup(c, u, id)?;
            let name = a["name"].as_str().unwrap_or_default();
            let (list, total) = tiles(
                c,
                u,
                &Options {
                    author: name.to_string(),
                    ..Default::default()
                },
            )?;
            (
                name.into(),
                html! {
                    a.back href=(scoped("/authors",&q.scope)){"Authors"}
                    article.feature{
                        @if !a["imagePath"].is_null(){img.face alt="" src=(format!("/web/photo/{id}"));}
                        div{h1{(name)}p{(a["description"].as_str().unwrap_or_default())}
                        @if metadata::can_edit(c,u,a["libraryId"].as_str().unwrap_or_default())?{a href=(format!("/portraits/{id}")){(if a["imagePath"].is_null(){"Find portrait"}else{"Change portrait"})}}}
                    }
                    h2{"Books"}
                    (cards(&list,false))
                    @if total>24{a.line href=(scoped(&format!("/library?author={}",enc(name)),&q.scope)){"All books"}}
                },
            )
        }
        "/activity" => ("Activity".into(), activity::page(c, u, key, &q)?),
        "/collections" => (
            "Collections".to_owned(),
            stacks::index(c, u, key, Directory::Collections, &q.scope)?,
        ),
        "/epub" => ("Convert to EPUB".into(), import::page(c, u, key, &q)?),
        "/upload" => (
            "Upload book".into(),
            uploads::page(c, u, key, q.scope == "private")?,
        ),
        "/add-reader" => ("Add reader".into(), members::add_reader(c, u, key, &q)?),
        "/admin" => (
            "Administration".into(),
            settings::admin_page(c, u, key, &q)?,
        ),
        "/themes" => ("Themes".into(), themes::page(c, u, key, &q)?),
        "/settings" => ("Account".to_owned(), settings(c, u, key, &q)?),
        "/server-tools" => ("Server tools".to_owned(), server_tools(c, u)?),
        _ => {
            let (page, id) = path.rsplit_once('/').ok_or(MISSING)?;
            let b = book(c, &u.id, id)?;
            let p = place(c, u, &b)?;
            let content = match page {
                "/join" => chooser(c, u, &b, key, &q)?,
                "/convert" => activity::convert(c, u, &b, key, &q)?,
                "/along" => handoff::along(c, u, &b, key, &q)?,
                "/switch" => handoff::switch(c, u, &b, &p, key, &q)?,
                "/edit" => metadata::edit(c, u, &b, key, None)?,
                "/book" => detail(c, u, &b, &p, key, q.notice == "finished" && p.finished)?,
                "/read" => handoff::reader(c, u, &b, &p, key, &q)?,
                "/listen" => handoff::player(c, u, &b, &p, key, &q)?,
                _ => return Err(MISSING),
            };
            (b.title, content)
        }
    };
    shell(c, u, key, path, &q, &title, body)
}
pub(super) fn shell(
    c: &Connection,
    u: &User,
    key: &str,
    path: &str,
    q: &Options,
    title: &str,
    body: Markup,
) -> Api<Response> {
    let reading = path.starts_with("/read/") || path.starts_with("/along/") || q.via == "read";
    let server_page = matches!(
        path,
        "/admin" | "/server-tools" | "/themes" | "/epub" | "/add-reader"
    );
    let access = rights(c, u)?;
    let active = if server_page || matches!(path, "/settings" | "/activity" | "/connect") {
        ""
    } else if path == "/" {
        "/"
    } else if path == "/collections" || !q.collection.is_empty() {
        "/collections"
    } else {
        "/library"
    };
    let look = appearance::Appearance::load(c, u)?;
    let appearance::Appearance {
        mode,
        theme,
        night,
        palettes,
        revision,
        ..
    } = &look;
    let app = html! {
        div #view data-mode=(mode) data-theme-id=(theme) data-night=(night) data-palettes=(palettes) data-appearance-revision=(revision) data-csrf=(key) data-reading[reading] data-player[path.starts_with("/listen/")||q.via=="listen"] {
            header{
                a.brand href="/"{
                    @if !reading{img src="/pagehound.png" alt="" width="44" height="44";}
                    "Pagehound"
                }
                nav.rail aria-label="Main"{
                    @for (url,label,icon) in [
                        ("/","Home",Icon::Home),
                        ("/library","Library",Icon::Library),
                        ("/collections","Collections",Icon::Collections)
                    ]{
                        a href=(scoped(url,if url=="/"{""}else{&q.scope})) aria-label=(label) title=(label) aria-current=[(active==url).then_some("page")]{
                            (icon.svg(22)) span{(label)}
                        }
                    }
                }
                a.activity href="/activity" aria-label="Activity" title="Activity" aria-current=[(path=="/activity").then_some("page")]{(Icon::Activity.svg(22)) span{"Activity"}}
                details.quicksearch{
                    summary #find aria-haspopup="dialog" aria-label="Search library"{svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"{circle cx="10" cy="10" r="7"{}path d="m15 15 6 6"{}}"Search"}
                    form.search action="/library" role="search"{
                        @if !q.scope.is_empty(){(field("scope",&q.scope))}
                        label.sr for="query"{"Search books, authors and collections"}
                        input #query type="search" name="q" value=(q.q) placeholder="Search your library" maxlength="160";
                        button aria-label="Search" {svg width="21" height="21" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"{circle cx="10" cy="10" r="7"{}path d="m15 15 6 6"{}}}
                    }
                }
                @if admin(u) || access.install || access.invite || access.convert {
                    @let (url,label)=if admin(u){("/admin","Administration")}else{("/server-tools","Server tools")};
                    a.server href=(url) aria-label=(label) title=(label) aria-current=[server_page.then_some("page")]{
                        (Icon::Server.svg(22))
                    }
                }
                div.personal{
                    a href="/settings#theme" data-look="theme" aria-controls="theme-picker" title="Theme" aria-label="Theme" aria-haspopup="dialog"{
                        (Icon::Appearance.svg(22))
                    }
                    a href="/settings#mode" data-look="mode" aria-controls="mode-picker" title="Style" aria-label="Style" aria-haspopup="dialog"{
                        svg width="22" height="22" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.65" fill="none" aria-hidden="true"{
                            circle cx="12" cy="12" r="9"{}path d="M12 3a9 9 0 0 1 0 18Z" fill="currentColor"{}
                        }
                    }
                }
                a.account href="/settings" aria-label=(format!("Account · {}",u.name)) title=(u.name){span.avatar{(u.name.chars().next().unwrap_or('?').to_uppercase().to_string())}span.username{(u.name)}}
                @if !reading{(settings::picker(&look))}
            }
            div.frame{
                main tabindex="-1"{div #feedback role="status" hidden{}@if q.notice=="installed"{p role="status"{"Theme installed. Readers can now select it."}}@if q.notice=="saved"{p role="status"{"Changes saved."}}(body)}
            }
        }
        div #dock{}
    };
    Ok(appearance::shell(title, app, look))
}
