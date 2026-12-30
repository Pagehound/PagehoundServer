//! Web administration for shared libraries. No host path is accepted from a browser.
use super::*;
use crate::storage::originals;
use std::fs::File;

mod change;
mod collect;
#[cfg(test)]
mod tests;
mod ui;

pub(in crate::http::web) use collect::cleanup;
pub(super) use ui::panel;
const BACK: &str = "/admin?view=library";
const LOCKED: Error = Error(Code::LOCKED);

struct Library {
    id: String,
    name: String,
    root: String,
    count: usize,
    members: Vec<String>,
    granted: bool,
    protected: bool,
}

fn list(c: &Connection, u: &User) -> Api<Vec<Library>> {
    let mut q = c.prepare(
        "SELECT id,name,root,(SELECT count(*) FROM items WHERE library=l.id AND active IN (1,2))
         FROM shared_libraries l ORDER BY name COLLATE NOCASE,id",
    )?;
    let mut users = c.prepare(
        "SELECT id,username,role,active FROM users JOIN grants g ON g.user=id
         WHERE library=? ORDER BY username COLLATE NOCASE,id",
    )?;
    let mut out = Vec::new();
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let mut l = Library {
            id: r.get(0)?,
            name: r.get(1)?,
            root: r.get(2)?,
            count: r.get::<_, i64>(3)? as usize,
            members: vec![],
            granted: false,
            protected: false,
        };
        let mut readers = users.query([&l.id])?;
        while let Some(person) = readers.next()? {
            let me = person.get::<_, String>(0)? == u.id;
            l.granted |= me;
            l.protected |= !me && person.get::<_, String>(2)? == "root";
            if person.get::<_, bool>(3)? {
                l.members.push(person.get(1)?);
            }
        }
        out.push(l);
    }
    Ok(out)
}

fn roster(c: &Connection, u: &User) -> Api<Vec<(String, String, String)>> {
    Ok(c.prepare(
        "SELECT id,username,role FROM users WHERE active=1 AND (role!='root' OR id=?1)
        ORDER BY id<>?1,username COLLATE NOCASE,id",
    )?
    .query_map([&u.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
    .collect::<rusqlite::Result<_>>()?)
}

fn get<'a>(f: &'a Fields, k: &str) -> Api<&'a str> {
    f.get(k).map(String::as_str).ok_or(BAD)
}

fn create(c: &Connection, u: &User, f: &Fields) -> Api<()> {
    let name = get(f, "name")?.trim();
    let normalized = name.to_lowercase();
    if name.is_empty()
        || name.chars().count() > 64
        || name.chars().any(char::is_control)
        || matches!(normalized.as_str(), "private" | "shared" | "all books")
        || normalized.starts_with("@pagehound/")
    {
        return Err(BAD);
    }
    if list(c, u)?
        .iter()
        .any(|l| l.name.trim().to_lowercase() == normalized)
    {
        return Err(Error(Code::UNPROCESSABLE_ENTITY));
    }
    let people = roster(c, u)?;
    if digest(&json!(people).to_string()) != get(f, "roster")? {
        return Err(CONFLICT);
    }
    let mut selected = vec![];
    for (key, value) in f {
        if let Some(user) = key.strip_prefix("member-") {
            if value != "on" || !people.iter().any(|p| p.0 == user) {
                return Err(FORBIDDEN);
            }
            selected.push(user);
        }
    }
    if selected.is_empty() {
        return Err(BAD);
    }
    let library = id();
    c.execute(
        "INSERT INTO libraries(id,name,root) VALUES(?1,?2,'uploads:'||?1)",
        params![library, name],
    )?;
    for user in selected {
        c.execute(
            "INSERT INTO grants(user,library) VALUES(?,?)",
            params![user, library],
        )?;
    }
    Ok(())
}

// A reviewed decision belongs to one login and a specific pair of audiences.
// Frame the variable fields as JSON. Stream through tracks instead of building
// one large snapshot of the catalog in memory.
fn revision(c: &Connection, u: &User, source: &str, choice: &str, stage: &str) -> Api<String> {
    let access: String = c.query_row(
        "SELECT access FROM logins WHERE id=? AND user=?",
        params![u.login, u.id],
        |r| r.get(0),
    )?;
    let mut hash = Sha256::new();
    hash.update(json!(["libraries", u.id, u.login, u.role, source, choice, stage]).to_string());
    let mut stmt=c.prepare(
        "SELECT json_array(l.id,l.name,l.root) FROM shared_libraries l WHERE l.id=?1 OR l.id=?2
         UNION ALL SELECT json_array(g.library,user,username,role,active) FROM grants g JOIN users ON user=id
           WHERE library=?1 OR library=?2
         UNION ALL SELECT json_array(i.id,i.library,i.active,i.digest,i.tracks,p.root,m.revision)
           FROM items i LEFT JOIN pinned_media p ON p.item=i.id LEFT JOIN metadata m ON m.item=i.id
           WHERE i.library IN (?1,?2) AND i.active IN (1,2)
         UNION ALL SELECT json_array('shelf',id,name,description) FROM shelves WHERE library=?1
         UNION ALL SELECT json_array('entry',shelf,item,rank) FROM shelf_books JOIN shelves ON id=shelf WHERE library=?1
         UNION ALL SELECT json_array('profile',name,biography,asin,length(photo)) FROM profiles WHERE library=?1
         UNION ALL SELECT json_array('portrait',name,revision) FROM portrait_edits WHERE library=?1
         UNION ALL SELECT json_array('preview',id) FROM ebook_preview WHERE library=?1
         ORDER BY 1")?;
    let mut rows = stmt.query(params![source, choice.strip_prefix("move:")])?;
    while let Some(row) = rows.next()? {
        hash.update(row.get_ref(0)?.as_bytes().map_err(|_| BAD)?);
    }
    hash.update(access);
    Ok(format!("{:x}", hash.finalize()))
}

fn dispatch(
    c: &Connection,
    u: &User,
    key: &str,
    f: &Fields,
    store: &Store,
    prepared: Option<&Connection>,
) -> Api<(Response, Option<File>)> {
    if !admin(u) {
        return Err(FORBIDDEN);
    }
    let op = get(f, "op")?;
    let done = || Redirect::to(BACK).into_response();
    match op {
        "create" => {
            create(c, u, f)?;
            return Ok((done(), None));
        }
        "retry" => return Ok((done(), None)),
        "review" | "confirm" | "erase" => (),
        _ => return Err(BAD),
    }
    let list = list(c, u)?;
    let source = list
        .iter()
        .find(|l| Some(&l.id) == f.get("source"))
        .ok_or(CONFLICT)?;
    if source.protected || (!source.granted && source.count > 0) {
        return Err(FORBIDDEN);
    }
    let choice = get(f, "choice")?;
    let target = match choice {
        "remove" => None,
        _ if let Some(to) = choice.strip_prefix("move:")
            && source.count > 0
            && to != source.id =>
        {
            Some(
                list.iter()
                    .find(|l| l.id == to && l.granted)
                    .ok_or(FORBIDDEN)?,
            )
        }
        _ => return Err(BAD),
    };
    let erase = op == "erase";
    let check = f.contains_key("originals");
    if (check && op != "confirm") || ((check || erase) && target.is_some()) {
        return Err(BAD);
    }
    let stamp = revision(
        c,
        u,
        &source.id,
        choice,
        if erase { "erase" } else { "confirm" },
    )?;
    if op != "review" && get(f, "revision")? != stamp {
        return Err(CONFLICT);
    }
    if op == "review" || check {
        let html = if check {
            if originals::can_delete(c, &source.id).map_err(|_| CONFLICT)? != Some(true) {
                return Err(CONFLICT);
            }
            ui::erase(
                c,
                key,
                source,
                &revision(c, u, &source.id, choice, "erase")?,
            )?
        } else {
            ui::review(c, key, source, target, &stamp)?
        };
        return Ok((
            view::shell(
                c,
                u,
                key,
                "/admin",
                &Options::default(),
                "Delete library",
                html,
            )?,
            None,
        ));
    }
    let lock = File::open(&store.0).map_err(|_| LOCKED)?;
    lock.try_lock().map_err(|_| LOCKED)?;
    change::apply(
        c,
        u,
        &source.id,
        target.map(|t| t.id.as_str()),
        erase,
        prepared,
    )?;
    // Keep the scanner out until the enclosing transaction has committed.
    Ok((done(), Some(lock)))
}

async fn keep(s: &App, raw: String, f: Fields) -> Api<Response> {
    let (files, reviewed) = request(s, raw.clone(), true, move |c, u, _| {
        if !admin(u) {
            return Err(FORBIDDEN);
        }
        let spec = get(&f, "files")?;
        if get(&f, "revision")? != collect::revision(spec, u) {
            return Err(CONFLICT);
        }
        let (count, batches) = spec.split_once('-').ok_or(BAD)?;
        Ok((
            originals::keep(c, batches)?,
            count.parse::<usize>().map_err(|_| BAD)?,
        ))
    })
    .await?;
    request(s,raw,false,move|c,u,key|{
        if !admin(u){return Err(FORBIDDEN);}
        let gone=reviewed.saturating_sub(files.len());
        let recovery:Vec<_>=files.iter().filter_map(originals::Kept::recovery).collect();
        if gone==0 && recovery.is_empty(){return Ok(Redirect::to(BACK).into_response());}
        view::shell(c,u,key,"/admin",&Options::default(),"File cleanup",html!{
            section.panel.library-review{
                h1{"File cleanup"}
                @if gone>0{p{(gone)@if gone==1{" file was"}@else{" files were"}" no longer pending."}}
                @if !recovery.is_empty(){
                    p{"Save these paths. If an original is missing, move the file back from the second path to the first."}
                    @for (original,stage) in recovery {div.line{span{(original)small{(stage)}}}}
                }
                a.back href=(BACK){"Back to libraries"}
            }
        })
    }).await
}

pub(in crate::http::web) async fn save(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<Fields>,
) -> Api<Response> {
    let raw = validate(&s, &h, get(&f, "csrf")?)?;
    let op = get(&f, "op")?;
    if op == "keep" {
        return keep(&s, raw, f).await;
    }
    let retry = op == "retry";
    let bad_request = match op {
        "create" if !f.keys().any(|k| k.starts_with("member-")) => "Choose at least one member.",
        "create" => "Choose another library name.",
        _ => "Choose where the books should go.",
    };
    let store = s.store.clone();
    let write =
        matches!(op, "erase" | "create") || (op == "confirm" && !f.contains_key("originals"));
    let moving =
        op == "confirm" && get(&f, "choice")?.starts_with("move:") && !f.contains_key("originals");
    let result = async {
        let prepared = if moving {
            let form = f.clone();
            Some(
                request(&s, raw.clone(), false, move |c, u, _| {
                    if !admin(u) {
                        return Err(FORBIDDEN);
                    }
                    let source = get(&form, "source")?;
                    let choice = get(&form, "choice")?;
                    if revision(c, u, source, choice, "confirm")? != get(&form, "revision")? {
                        return Err(CONFLICT);
                    }
                    if !list(c, u)?
                        .iter()
                        .any(|l| l.id == source && l.granted && !l.protected)
                    {
                        return Err(FORBIDDEN);
                    }
                    change::prepare(c, source)
                })
                .await?,
            )
        } else {
            None
        };
        request(&s, raw.clone(), write, move |c, u, key| {
            dispatch(c, u, key, &f, &store, prepared.as_ref())
        })
        .await
    }
    .await;
    match result {
        Ok((response, lock)) => {
            if lock.is_some() || retry {
                drop(lock);
                let store = s.store.clone();
                let work = tokio::task::spawn_blocking(move || {
                    if let Ok(mut c) = store.connect() {
                        cleanup(&store, &mut c);
                    }
                });
                // Give fast retries time to finish before refreshing the count.
                // A large audiobook may continue hashing in the background.
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), work).await;
            }
            Ok(response)
        }
        Err(Error(status)) => {
            let text = match status {
                Code::CONFLICT => "The library changed. Review it again.",
                Code::LOCKED => "A scan or backup is running. Try again in a moment.",
                Code::UNPROCESSABLE_ENTITY => "That library name is taken.",
                Code::BAD_REQUEST => bad_request,
                _ => return Err(Error(status)),
            };
            request(&s,raw,false,move |c,u,key|{
                if !admin(u){return Err(FORBIDDEN);}
                let mut page=view::shell(c,u,key,"/admin",&Options::default(),"Libraries",html!{
                    section.panel{h1{"Libraries"}p role="alert"{(text)}a.back href=(BACK){"Back to libraries"}}
                })?;
                *page.status_mut()=status;
                Ok(page)
            }).await
        }
    }
}
