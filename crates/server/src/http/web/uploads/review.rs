//! A review is a snapshot of an inspected draft, never an authority to write.
//! Only this login can reach the draft. Changing the destination or identity
//! replaces the decision, even if a later request changes back.
use super::*;
mod evidence;
pub(super) use evidence::evidence;

#[derive(Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::http::web) struct Info {
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub restoring: bool,
    #[serde(default)]
    pub library: String,
    #[serde(default)]
    pub decision_id: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub operation_id: String,
}

impl Info {
    pub(super) fn validate(&self, allow_empty: bool) -> Api<()> {
        if (!allow_empty && self.title.trim().is_empty())
            || self.title.len() + self.author.len() > 16384
            || self
                .title
                .chars()
                .chain(self.author.chars())
                .any(char::is_control)
        {
            return Err(BAD);
        }
        Ok(())
    }
}

#[derive(PartialEq)]
pub(super) struct Edition {
    pub item: String,
    pub library: String,
    pub missing: bool,
    pub data: Value,
    // The wire response does not expose these or any file identity.
    digest: String,
    revision: i64,
    audience: i64,
}

pub(super) struct Decision {
    pub id: String,
    pub title: String,
    pub author: String,
    pub target: Value,
    pub recording: String,
    pub existing: Option<Edition>,
    pub candidate: Option<Edition>,
}

impl Draft {
    pub(super) fn kind(&self) -> Api<&'static str> {
        Ok(
            if self
                .tracks
                .first()
                .ok_or(CONFLICT)?
                .mime
                .starts_with("audio/")
            {
                "audio"
            } else {
                "epub"
            },
        )
    }
    fn extracted(&self) -> Api<(String, String)> {
        let first = self.tracks.first().ok_or(CONFLICT)?;
        let title = if !first.album.is_empty() {
            first.album.clone()
        } else if first
            .rel
            .rsplit_once('.')
            .is_some_and(|(stem, _)| stem == first.title)
        {
            // A filename is neither match evidence nor approved metadata.
            String::new()
        } else {
            first.title.clone()
        };
        Ok((title, first.author.clone()))
    }
    pub(super) fn bytes(&self) -> i64 {
        self.tracks.iter().map(|t| t.bytes as i64).sum()
    }
}

fn edition(c: &Connection, u: &User, item: &str, duplicate: bool) -> Api<Edition> {
    c.query_row("SELECT i.library,coalesce(l.name,'Private'),i.kind,i.title,i.author,i.active,
        raw.digest,i.revision,coalesce(m.revision,0)
        FROM editions i JOIN items raw ON raw.id=i.id
        JOIN library_access g ON g.library=i.library
        LEFT JOIN shared_libraries l ON l.id=i.library LEFT JOIN managed_editions m ON m.item=i.id
        WHERE i.id=? AND g.user=? AND i.active IN (1,2)", params![item,u.id], |r|{
        let library:String=r.get(0)?;
        let data=json!({"library":library,"name":r.get::<_,String>(1)?,"kind":r.get::<_,String>(2)?,
            "title":r.get::<_,String>(3)?,"author":r.get::<_,String>(4)?,"item":item,"duplicate":duplicate});
        Ok(Edition{item:item.into(),library,data,missing:r.get::<_,i64>(5)?==2,digest:r.get(6)?,revision:r.get(7)?,audience:r.get(8)?})
    }).optional()?.ok_or(CONFLICT)
}

// The recording fingerprint covers all bytes, lengths and track order. Paths,
// titles and authors are deliberately absent. Search only a verified destination.
pub(super) fn existing(c: &Connection, u: &User, d: &Draft, library: &str) -> Api<Option<Edition>> {
    let recording = catalog::recording(&d.tracks);
    let id=c.query_row("SELECT id FROM items WHERE library=?1 AND active IN (1,2) AND
        (digest IN (?2,'copy:upload:'||?2) OR (?3 AND digest='copy:'||?4)) ORDER BY active,id LIMIT 1",
        params![library,recording,d.tracks.len()==1,d.tracks.first().ok_or(CONFLICT)?.digest],
        |r| r.get::<_,String>(0)).optional()?;
    id.map(|id| edition(c, u, &id, true)).transpose()
}

pub(super) fn candidate(
    c: &Connection,
    u: &User,
    d: &Draft,
    title: &str,
    author: &str,
) -> Api<Option<Edition>> {
    // A visible byte-for-byte duplicate takes priority over a different format.
    // An exact copy may be opened even if the reader cannot contribute there.
    let mut st = c.prepare(
        "SELECT i.id FROM items i JOIN grants g ON g.library=i.library
        JOIN shared_libraries l ON l.id=g.library WHERE g.user=?1 AND i.active=1 AND
        (i.digest IN (?2,'copy:upload:'||?2) OR (?3 AND i.digest='copy:'||?4)) LIMIT 2",
    )?;
    let ids = st
        .query_map(
            params![
                u.id,
                catalog::recording(&d.tracks),
                d.tracks.len() == 1,
                d.tracks.first().ok_or(CONFLICT)?.digest
            ],
            |r| r.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match ids.as_slice() {
        [item] => return Ok(Some(edition(c, u, item, true)?)),
        [] => {}
        _ => return Ok(None),
    }
    if title.is_empty() || author.is_empty() || !rights(c, u)?.upload {
        return Ok(None);
    }
    let Some(item) = editions::suggestion(c, &u.id, d.kind()?, title, author, &d.evidence)? else {
        return Ok(None);
    };
    let e = edition(c, u, &item, false)?;
    if e.missing || libraries::private(c, &e.library)? || existing(c, u, d, &e.library)?.is_some() {
        return Ok(None);
    }
    destination(c, u, &e.library)?;
    Ok(Some(e))
}

fn details(d: &Draft, mut title: String, mut author: String, existing: Option<&Edition>) -> Value {
    let restoring = existing.is_some_and(|e| e.missing);
    if let Some(e) = existing.filter(|e| e.missing) {
        title = e.data["title"].as_str().unwrap_or_default().to_owned();
        author = e.data["author"].as_str().unwrap_or_default().to_owned();
    }
    json!({"title":title,"author":author,"files":d.names,"restoring":restoring,
        "existing":existing.filter(|e|!e.missing).map(|e|&e.data)})
}

pub(super) fn checked(c: &Connection, u: &User, d: &Draft) -> Reply {
    let (title, author) = d.extracted()?;
    let options = destinations(c, u)?;
    let lib = options
        .iter()
        .find(|x| x["id"] == d.manifest.library)
        .map(|_| d.manifest.library.as_str());
    let current = lib.map(|lib| existing(c, u, d, lib)).transpose()?.flatten();
    if current.as_ref().is_some_and(|e| !e.missing)
        && !d.manifest.review
        && !libraries::activated(c)?
        && (!tools::eligible(c, u)? || !libraries::capable(c, u)?)
    {
        return Err(CONFLICT);
    }
    let mut response = details(d, title, author, current.as_ref());
    response["library"] = json!(lib);
    response["destinations"] = json!(options);
    Ok(Json(response))
}

pub(in crate::http::web) async fn review(
    State(s): State<App>,
    session: Session,
    Path(key): Path<String>,
    Json(info): Json<Info>,
) -> Reply {
    session
        .with_draft(&s, key, move |c, u, key, slot| {
            let mut d = slot.try_lock().map_err(|_| BUSY)?;
            d.decision = None;
            d.manifest.review = true;
            info.validate(true)?;
            let target = destination(c, u, &info.library)?;
            let current = existing(c, u, &d, &info.library)?;
            let (title, author) = if info.restoring && !current.as_ref().is_some_and(|e| e.missing)
            {
                d.extracted()?
            } else {
                (info.title.trim().to_owned(), info.author.trim().to_owned())
            };
            let mut response = details(&d, title, author, current.as_ref());
            let title = response["title"].as_str().unwrap_or_default().to_string();
            let author = response["author"].as_str().unwrap_or_default().to_string();
            // A destination can change before the reader has filled in the title.
            // Incomplete metadata never produces an actionable sharing suggestion.
            let candidate = if target["visibility"] == "private" && current.is_none() {
                candidate(c, u, &d, &title, &author)?
            } else {
                None
            };
            let charge = if current.is_some() {
                0
            } else {
                d.bytes() as u64
            };
            reserve(c, u, key, &target, charge)?;
            d.manifest.library.clone_from(&info.library);
            let decision = Decision {
                id: id(),
                title,
                author,
                target,
                recording: catalog::recording(&d.tracks),
                existing: current,
                candidate,
            };
            response["decisionId"] = json!(decision.id);
            response["library"] = json!(info.library);
            response["destination"] = decision.target.clone();
            response["match"] = json!(decision.candidate.as_ref().map(|e| &e.data));
            response["analysis"] = json!(
                cfg!(feature = "speech")
                    && decision
                        .candidate
                        .as_ref()
                        .is_some_and(|e| e.data["duplicate"] == false)
                    && setting(c, "pair", "yes")? == "yes"
                    && (rights(c, u)?.analyze || setting(c, "auto", "no")? == "yes")
            );
            d.decision = Some(decision);
            Ok(Json(response))
        })
        .await
}
