use super::*;

#[derive(Default)]
pub(super) struct Place {
    pub seconds: f64,
    pub spine: usize,
    pub paragraph: usize,
    pub revision: i64,
    pub finished: bool,
    pub manual: bool,
    pub hidden: bool,
    pub updated: i64,
}
// Match the listener's end window on reopen, even after Mark unfinished.
pub(super) fn at_end(seconds: f64, duration: f64) -> bool {
    seconds >= duration || duration > 15. && duration - seconds <= 10.
}
impl Place {
    pub(super) fn resume_time(&self, b: &Book) -> f64 {
        if at_end(self.seconds, b.duration()) {
            0.
        } else {
            self.seconds
        }
    }
}
pub(super) fn place(c: &Connection, u: &User, b: &Book) -> Api<Place> {
    let sql = if b.kind == "audio" {
        "SELECT seconds,0,0,p.revision,finished,updated,finished AND m.revision IS NOT NULL,hidden
         FROM places p LEFT JOIN native_manual m USING(user,item,revision) WHERE user=? AND item=?"
    } else {
        "SELECT 0,spine,paragraph,p.revision,finished,updated,finished AND m.revision IS NOT NULL,0
         FROM reading p LEFT JOIN native_manual m USING(user,item,revision) WHERE user=? AND item=?"
    };
    Ok(c.query_row(sql, params![u.id, b.id], |r| {
        Ok(Place {
            seconds: r.get(0)?,
            spine: r.get::<_, u32>(1)? as usize,
            paragraph: r.get::<_, u32>(2)? as usize,
            revision: r.get(3)?,
            finished: r.get(4)?,
            updated: r.get(5)?,
            manual: r.get(6)?,
            hidden: r.get(7)?,
        })
    })
    .optional()?
    .unwrap_or_default())
}
#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct Action {
    csrf: String,
    item: String,
    op: String,
    inline: bool,
    stars: i64,
    base: i64,
    generation: Option<String>,
    both: Option<bool>,
    pair_revision: Option<i64>,
    other: Option<String>,
    other_generation: Option<String>,
    other_base: Option<i64>,
    held_revision: i64,
    seconds: f64,
    spine: usize,
    paragraph: usize,
    label: String,
    key: String,
}

fn update(c: &Connection, u: &User, b: &Book, a: &Action) -> Api<i64> {
    let p = place(c, u, b)?;
    if p.revision != a.base {
        return Err(CONFLICT);
    }
    let finished = a.op == "finish";
    if b.kind == "audio" {
        let length = b.duration();
        let sec = if finished { length } else { a.seconds };
        if !sec.is_finite() || sec < 0. || sec > length + 1. {
            return Err(BAD);
        }
        let mut rev = save(c, u, b, sec.min(length), a.base)?;
        if finished && !p.finished {
            let at = now();
            if rev == p.revision {
                rev += 1;
                c.execute(
                    "INSERT INTO events(user,item,revision,seconds,updated) VALUES(?,?,?,?,?)",
                    params![u.id, b.id, rev, p.seconds, at],
                )?;
            }
            c.execute("UPDATE places SET finished=?,finished_at=?,revision=?,updated=?,hidden=0 WHERE user=? AND item=?",params![finished,finished.then_some(at),rev,at,u.id,b.id])?;
        }
        Ok(rev)
    } else {
        let (spine, para) = if finished {
            (p.spine, p.paragraph)
        } else {
            (a.spine, a.paragraph)
        };
        if spine > 49999 || para > 100000 {
            return Err(BAD);
        }
        if (p.spine, p.paragraph, p.finished) == (spine, para, finished) {
            return Ok(p.revision);
        }
        c.execute(
            "INSERT INTO reading(user,item,spine,paragraph,revision,updated,finished)
            VALUES(?,?,?,?,?,?,?) ON CONFLICT(user,item) DO UPDATE SET
            spine=excluded.spine,paragraph=excluded.paragraph,revision=excluded.revision,
            updated=excluded.updated,finished=excluded.finished",
            params![
                u.id,
                b.id,
                spine as i64,
                para as i64,
                p.revision + 1,
                now(),
                finished
            ],
        )?;
        Ok(p.revision + 1)
    }
}

pub(super) async fn position(
    State(s): State<App>,
    h: HeaderMap,
    Form(a): Form<Action>,
) -> Api<Response> {
    let raw = validate(&s, &h, &a.csrf)?;
    if !a.op.is_empty() && a.op != "finish" {
        return Err(BAD);
    }
    request(&s, raw, true, move |c, u, _| {
        let b = book(c, &u.id, &a.item)?;
        let next = update(c, u, &b, &a)?;
        let mut response = next.to_string().into_response();
        let status = |done| header::HeaderValue::from_static(if done { "true" } else { "false" });
        if next != a.base {
            // A pending manual form may adopt a companion revision only
            // when this save moved it from the exact base in the form.
            let mate = other(c, u, &b)?;
            let before = mate.as_ref().map(|m| place(c, u, m)).transpose()?;
            native::external(c, u, &b, a.base, next)?;
            if let (Some(m), Some(prior)) = (mate, before) {
                let after = place(c, u, &m)?;
                if after.revision != prior.revision {
                    let headers = response.headers_mut();
                    headers.insert("x-pagehound-companion", m.id.parse().map_err(|_| BAD)?);
                    headers.insert("x-pagehound-companion-previous", prior.revision.into());
                    headers.insert("x-pagehound-companion-base", after.revision.into());
                    headers.insert("x-pagehound-companion-finished", status(after.finished));
                }
            }
            response.extensions_mut().insert(Interaction);
        }
        response
            .headers_mut()
            .insert("x-pagehound-finished", status(place(c, u, &b)?.finished));
        Ok(response)
    })
    .await
}

pub(super) async fn change(
    State(s): State<App>,
    h: HeaderMap,
    Form(a): Form<Action>,
) -> Api<Response> {
    let raw = validate(&s, &h, &a.csrf)?;
    let inline = a.inline && matches!(a.op.as_str(), "bookmark" | "rate" | "unrate");
    let label = a.label.trim().to_owned();
    if label.len() > 300 {
        return Err(BAD);
    }
    let result = request(&s, raw, true, move |c, u, _| {
        let mut dest = "/collections".to_string();
        match a.op.as_str() {
            "create" if !label.is_empty() => {
                let key = id();
                c.execute(
                    "INSERT OR IGNORE INTO collections VALUES(?,?,?)",
                    params![key, u.id, label],
                )?;
                let col: String = c.query_row(
                    "SELECT id FROM collections WHERE user=? AND name=?",
                    params![u.id, label],
                    |r| r.get(0),
                )?;
                if !a.item.is_empty(){
                    let b=book(c,&u.id,&a.item)?;
                    c.execute("INSERT OR IGNORE INTO membership VALUES(?,?,?)",params![col,b.id,now()])?;
                }
                dest = format!("/library?collection={col}");
            }
            "rename" if !label.is_empty() => {
                if c.execute(
                    "UPDATE OR IGNORE collections SET name=? WHERE id=? AND user=?",
                    params![label, a.key, u.id],
                )? == 0
                {
                    return Err(CONFLICT);
                }
            }
            "delete" => {
                c.execute(
                    "DELETE FROM collections WHERE id=? AND user=?",
                    params![a.key, u.id],
                )?;
            }
            "revoke" => {
                members::revoke(c, &u.id, &u.login)?;
                dest = "/settings?notice=revoked".into();
            }
            _ => {
                let b = book(c, &u.id, &a.item)?;
                dest = format!("/book/{}", b.id);
                match a.op.as_str() {
                    "keep"|"accept"=>native::resolve(c,u,&b,a.base,&a.key,a.held_revision,&a.op)?,
                    "rate" | "unrate" => {
                        let stars = if a.op=="unrate" {None} else {Some(a.stars)};
                        ratings::save(c,u,&b,stars)?;
                        if inline {return Ok("rated".into())}
                    }
                    "join"|"split"=> editions::web_join(c,u,&b,&a.key,a.op=="split")?,
                    "add" | "remove" => {
                        if !c.query_row(
                            "SELECT EXISTS(SELECT 1 FROM collections WHERE id=? AND user=?)",
                            params![a.key, u.id],
                            |r| r.get::<_, bool>(0),
                        )? {
                            return Err(MISSING);
                        }
                        if a.op == "add" {
                            c.execute(
                                "INSERT OR IGNORE INTO membership VALUES(?,?,?)",
                                params![a.key, b.id, now()],
                            )?;
                        } else {
                            c.execute(
                                "DELETE FROM membership WHERE collection=? AND item=?",
                                params![a.key, b.id],
                            )?;
                        }
                    }
                    "bookmark" => {
                        if !a.seconds.is_finite()
                            || a.seconds < 0.
                            || a.seconds > b.duration() + 1.
                            || a.spine >= 50000
                            || a.paragraph > 100000
                        {
                            return Err(BAD);
                        }
                        c.execute("DELETE FROM marks WHERE id IN (SELECT id FROM removed_marks WHERE until<?)",[now()])?;
                        let existing=c.query_row("SELECT id FROM marks WHERE user=? AND item=? AND spine=? AND paragraph=? AND abs(seconds-?)<0.8 ORDER BY added DESC LIMIT 1",params![u.id,b.id,a.spine as i64,a.paragraph as i64,a.seconds],|r|r.get::<_,String>(0)).optional()?;
                        let mark=if let Some(mark)=existing{
                            c.execute("DELETE FROM removed_marks WHERE id=?",[&mark])?;
                            if !label.is_empty(){c.execute("UPDATE marks SET label=? WHERE id=?",params![label,mark])?;}
                            mark
                        }else{
                            let mark=id();
                            c.execute("INSERT INTO marks VALUES(?,?,?,?,?,?,?,?)",params![mark,u.id,b.id,label,a.seconds,a.spine as i64,a.paragraph as i64,now()])?;
                            mark
                        };
                        if inline{return Ok(mark)}
                    }
                    "unmark" => {
                        c.execute(
                            "INSERT OR REPLACE INTO removed_marks SELECT id,?4 FROM marks WHERE id=?1 AND user=?2 AND item=?3",
                            params![a.key, u.id, b.id,now()+60000],
                        )?;
                    }
                    "restore"=>{
                        if c.execute("DELETE FROM removed_marks WHERE id=? AND until>=? AND id IN (SELECT id FROM marks WHERE user=? AND item=?)",params![a.key,now(),u.id,b.id])?!=1{return Err(CONFLICT)}
                    }
                    "note"=>{
                        c.execute("UPDATE marks SET label=? WHERE id=? AND item=? AND user=?",params![label,a.key,b.id,u.id])?;
                    }
                    "finish" | "unfinished" | "reset" => {
                        let command = json!({"generation":a.generation, "action":a.op, "both":a.both,
                            "pairRevision":a.pair_revision, "other":a.other,
                            "otherGeneration":a.other_generation, "otherBase":a.other_base});
                        native::progress(c,u,&b,&command,a.base)?;
                        if a.op=="finish"{dest.push_str("?notice=finished");}
                    }
                    "save" => { update(c,u,&b,&a)?; }
                    _ => return Err(BAD),
                }
            }
        }
        Ok(dest)
    })
    .await;
    match result{
        Ok(mark) if inline=>Ok(mark.into_response()),
        Ok(path)=>Ok(Redirect::to(&path).into_response()),
        Err(Error(Code::CONFLICT))=>Ok((Code::CONFLICT,document("Change not saved",html!{main.message{h1{"Change not saved"}p{"Your place changed on another device or the collection name is already in use."} a href="/"{"Return to library"}}},false)).into_response()),
        Err(e)=>Err(e)
    }
}
