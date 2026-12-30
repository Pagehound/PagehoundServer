use super::*;
use crate::catalog::Track;
use axum::{body::Body, http::Method};
use std::io::{Error as IoError, SeekFrom};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

#[derive(Clone)]
enum Access {
    File {
        login: String,
        revision: i64,
    },
    Session(String),
    Browser {
        login: String,
        download: bool,
        job: Option<String>,
    },
    NativeOutput {
        login: String,
        job: String,
    },
}

fn resolve(c: &Connection, access: &Access) -> Api<Book> {
    match access {
        Access::Session(ticket) => {
            let (user,key)=c.query_row("SELECT l.user,p.item FROM playback p JOIN logins l ON p.login=l.id JOIN users u ON u.id=l.user WHERE ticket=?1 AND p.expires>?2 AND l.expires>?2 AND u.active=1",
                params![ticket,now()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?.ok_or(MISSING)?;
            book(c, &user, &key)
        }
        _ => unreachable!(),
    }
}

pub(super) async fn file(
    State(s): State<App>,
    h: HeaderMap,
    method: Method,
    Path((key, file)): Path<(String, String)>,
    uri: axum::extract::OriginalUri,
) -> Api<Response> {
    let h = compat::media_headers(h, &uri)?;
    let restart = uri.path().ends_with("/download") && !h.contains_key(header::RANGE);
    let (b, index, access) = s
        .listener(&h, false, move |c, u| {
            let b = book(c, &u.id, &key)?;
            let index = (1..=b.tracks.len())
                .find(|&i| file == file_id(&b.id, i) || file == i.to_string())
                .ok_or(MISSING)?;
            if !u.download {
                return Err(Error(Code::FORBIDDEN));
            }
            let revision = c
                .query_row(
                    "SELECT revision FROM snapshots WHERE login=? AND item=?",
                    params![u.login, key],
                    |r| r.get(0),
                )
                .optional()?
                // Without a snapshot only an untouched item (revision zero)
                // can accept the upload. Any existing position wins a conflict.
                .unwrap_or(0);
            Ok((
                b,
                index,
                Access::File {
                    login: u.login.clone(),
                    revision,
                },
            ))
        })
        .await?;
    serve(s, h, method, b, index, access, restart && index == 1).await
}
pub(super) async fn track(
    State(s): State<App>,
    h: HeaderMap,
    method: Method,
    Path((key, index)): Path<(String, usize)>,
) -> Api<Response> {
    let access = Access::Session(digest(&key));
    let copy = access.clone();
    let b = s.run(move |c| resolve(c, &copy)).await?;
    serve(s, h, method, b, index, access, false).await
}

async fn recheck(s: &App, access: Access, item: String) -> Api<()> {
    s.run(move |c|{
        match access{
            Access::Session(ref ticket)=>{
                let ok=c.query_row("SELECT EXISTS(SELECT 1 FROM playback p JOIN logins l ON p.login=l.id JOIN users u ON u.id=l.user JOIN items i ON i.id=p.item JOIN grants g ON g.library=i.library AND g.user=l.user WHERE p.ticket=?1 AND i.id=?2 AND i.active=1 AND u.active=1 AND p.expires>?3 AND l.expires>?3)",params![ticket,item,now()],|r|r.get::<_,bool>(0))?;
                if !ok{return Err(MISSING)}
            }
            // Keep an established transfer alive across token rotation. Logout,
            // expiry, disable and grant changes all still end the transfer.
            Access::NativeOutput{login,job}=>{
                let ok=c.prepare("SELECT 1 FROM native_devices d JOIN logins l ON l.id=d.login
                    JOIN effective_permissions p ON p.id=l.user AND p.convert
                    JOIN users u ON u.id=l.user AND u.download AND u.active
                    JOIN library_access g ON g.user=l.user JOIN items i ON i.library=g.library
                    JOIN current_work w ON w.item=i.id AND w.id=?3 AND w.state='ready'
                    WHERE d.login=?1 AND (l.id IN (SELECT login FROM private_sessions) OR i.library NOT IN (SELECT library FROM private_libraries)) AND i.id=?2 AND i.active=1 AND w.kind IN ('m4b','mp3','opus')
                    AND (w.expires IS NULL OR w.expires>?4) AND l.expires>?4")?
                    .exists(params![login,item,job,now()])?;
                if !ok{return Err(MISSING)}
            }
            Access::Browser{login,download,job}=>{
                if let Some(job)=job && !c.prepare("SELECT 1 FROM current_work w JOIN logins l ON l.id=?
                    JOIN effective_permissions p ON p.id=l.user AND (w.kind='m4b' OR p.convert)
                    WHERE w.id=? AND w.item=? AND w.state='ready' AND w.kind IN ('m4b','mp3','opus')
                    AND (w.expires IS NULL OR w.expires>?)")?.exists(params![login,job,item,now()])?{
                    return Err(MISSING);
                }
                let ok=c.query_row("SELECT EXISTS(SELECT 1 FROM logins l JOIN users u ON u.id=l.user
                    JOIN library_access g ON g.user=u.id JOIN items i ON i.library=g.library
                    WHERE l.id=?1 AND (l.id IN (SELECT login FROM private_sessions) OR i.library NOT IN (SELECT library FROM private_libraries)) AND i.id=?2 AND i.active=1 AND u.active=1 AND (?4=0 OR u.download=1)
                    AND l.access_until>?3 AND l.expires>?3)",params![login,item,now(),download],|r|r.get::<_,bool>(0))?;
                if !ok{return Err(MISSING)}
            }
            Access::File{login,..}=>{
                let ok=c.query_row("SELECT EXISTS(SELECT 1 FROM logins l JOIN users u ON u.id=l.user
                    JOIN grants g ON g.user=u.id JOIN items i ON i.library=g.library
                    WHERE l.id=?1 AND i.id=?2 AND i.active=1 AND u.active=1 AND u.download=1
                    AND l.access_until>?3 AND l.expires>?3)",params![login,item,now()],|r|r.get::<_,bool>(0))?;
                if !ok{return Err(MISSING)}
            }
        }
        Ok(())
    }).await
}

fn parse_range(input: &str, len: u64) -> Option<(u64, u64)> {
    if input.contains(',') {
        return None;
    }
    match http_range_header::parse_range_header(input)
        .ok()?
        .validate(len)
    {
        Ok(r) if r.len() == 1 => Some((*r[0].start(), *r[0].end())),
        Err(http_range_header::RangeUnsatisfiableError::FileSuffixOutOfBounds) => {
            Some((0, len - 1))
        }
        _ => None,
    }
}

pub(super) async fn browser(
    s: App,
    h: HeaderMap,
    method: Method,
    b: Book,
    index: usize,
    login: String,
    download: bool,
) -> Api<Response> {
    serve(
        s,
        h,
        method,
        b,
        index,
        Access::Browser {
            login,
            download,
            job: None,
        },
        false,
    )
    .await
}

pub(super) async fn browser_output(
    s: App,
    h: HeaderMap,
    method: Method,
    b: Book,
    login: String,
    download: bool,
    job: String,
) -> Api<Response> {
    serve(
        s,
        h,
        method,
        b,
        1,
        Access::Browser {
            login,
            download,
            job: Some(job),
        },
        false,
    )
    .await
}

pub(super) async fn native_output(
    s: App,
    h: HeaderMap,
    method: Method,
    b: Book,
    login: String,
    job: String,
) -> Api<Response> {
    serve(
        s,
        h,
        method,
        b,
        1,
        Access::NativeOutput { login, job },
        false,
    )
    .await
}

async fn serve(
    s: App,
    h: HeaderMap,
    method: Method,
    b: Book,
    index: usize,
    access: Access,
    restart: bool,
) -> Api<Response> {
    let t: Track = b
        .tracks
        .get(index.checked_sub(1).ok_or(MISSING)?)
        .ok_or(MISSING)?
        .clone();
    let permit = s.streams.clone().try_acquire_owned().map_err(|_| BUSY)?;
    let len = t.bytes;
    let etag = format!("\"{}\"", t.digest);
    let mut builder = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_TYPE, &t.mime)
        .header(header::ETAG, &etag)
        .header("x-content-type-options", "nosniff");
    if matches!(
        access,
        Access::File { .. } | Access::Browser { download: true, .. } | Access::NativeOutput { .. }
    ) {
        let extension = match t.mime.as_str() {
            "audio/mp4" if t.filename().to_ascii_lowercase().ends_with(".m4a") => "m4a",
            "audio/mp4" => "m4b",
            "audio/mpeg" => "mp3",
            "application/zip" => "zip",
            _ => "epub",
        };
        builder = builder.header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}-{index}.{extension}\"", b.id),
        );
    }
    let (from, to) = if let Some(header) = h.get(header::RANGE).filter(|_| {
        method == Method::GET && h.get(header::IF_RANGE).is_none_or(|v| v == etag.as_str())
    }) {
        let Some((from, to)) = header.to_str().ok().and_then(|v| parse_range(v, len)) else {
            return Ok((
                Code::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{len}"))],
            )
                .into_response());
        };
        builder = builder
            .status(Code::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {from}-{to}/{len}"));
        (from, to)
    } else {
        (0, len - 1)
    };
    let file = tokio::task::spawn_blocking(move || t.file(&b.root).map(|f| (f, t)))
        .await
        .map_err(|_| BUSY)?
        .map_err(|_| MISSING)?;
    let (f, t) = file;
    // HEAD, rejected ranges and stale paths cannot pin the offline revision.
    // Keep the revision from before the open, even if another player moved.
    if method == Method::GET
        && b.kind == "audio"
        && let Access::File { login, revision } = &access
    {
        let (login, item, revision) = (login.clone(), b.id.clone(), *revision);
        s.run(move |c| offline::begin(c, &login, &item, revision, restart))
            .await?;
    }
    let mut left = to - from + 1;
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        let output = async_stream::try_stream! {
            let _permit=permit;
            let mut f=tokio::fs::File::from_std(f);
            f.seek(SeekFrom::Start(from)).await?;
            let mut checked=None::<Instant>;
            while left>0{
                if checked.is_none_or(|time|time.elapsed()>=Duration::from_secs(1)){
                    recheck(&s,access.clone(),b.id.clone()).await.map_err(|_|IoError::other("access ended"))?;
                    checked=Some(Instant::now());
                }
                let mut bytes=vec![0;left.min(128*1024) as usize];
                f.read_exact(&mut bytes).await?;
                if !t.matches(&f.metadata().await?){Err(IoError::other("media changed"))?}
                left-=bytes.len() as u64;
                yield bytes;
            }
        };
        fn into_body(
            x: impl futures_core::Stream<Item = std::io::Result<Vec<u8>>> + Send + 'static,
        ) -> Body {
            Body::from_stream(x)
        }
        into_body(output)
    };
    Ok(builder
        .header(header::CONTENT_LENGTH, to - from + 1)
        .body(body)
        .unwrap())
}
