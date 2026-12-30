use super::*;
use std::collections::HashMap;
type Fields = HashMap<String, String>;

mod management;
pub(super) mod policy;
pub(super) use management::{admin_revision, native};
pub(super) use policy::private_usage;

pub(super) fn install(c: &Connection, u: &User) -> Api<bool> {
    Ok(rights(c, u)?.install)
}
fn choices(name: &str) -> &'static [(&'static str, &'static str)] {
    match name {
        "mode" => &[
            ("system", "System"),
            ("light", "Light"),
            ("dark", "Dark"),
            ("day", "Day & Night"),
            ("contrast", "High contrast"),
        ],
        "follow" => &[
            ("ask", "Ask me"),
            ("together", "Keep together"),
            ("apart", "Keep separate"),
        ],
        "scan" => &[
            ("default", "Server interval"),
            ("hour", "Every hour"),
            ("night", "Every night"),
            ("manual", "Manually"),
        ],
        "processor" => &[("auto", "Auto"), ("cpu", "CPU"), ("nvidia", "NVIDIA")],
        "hours" => &[
            ("any", "Any time"),
            ("night", "10 pm – 6 am UTC"),
            ("late", "Midnight – 5 am UTC"),
        ],
        "jobs" => &[
            ("1", "1 at a time"),
            ("2", "2 at a time"),
            ("3", "3 at a time"),
        ],
        "format" => &[
            ("m4b", "M4B"),
            ("mp3", "MP3 chapters"),
            ("opus", "Opus chapters"),
        ],
        "bitrate" => jobs::BITRATES,
        "zip" => &[("7", "7 days"), ("1", "1 day"), ("30", "30 days")],
        "destination" => &[("shared", "Shared"), ("private", "Private")],
        "pair" | "manage_manager" => &[("yes", "On"), ("no", "Off")],
        _ => &[("no", "Off"), ("yes", "On")],
    }
}
pub(super) fn select(name: &str, cur: &str) -> Markup {
    html! {select name=(name) id=(name){@for (k,v) in choices(name){option value=(k) selected[*k==cur]{(v)}}}}
}
pub(super) fn prefs(c: &Connection, u: &User) -> Api<(String, String, String, bool)> {
    Ok(c.query_row(
        "SELECT mode,theme,follow,highlight FROM preferences WHERE user=?",
        [&u.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()?
    .unwrap_or_else(|| ("system".into(), String::new(), "ask".into(), false)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reading {
    revision: String,
    follow: String,
    highlight: bool,
}
impl Reading {
    fn load(c: &Connection, u: &User) -> Api<Self> {
        let (_, _, follow, highlight) = prefs(c, u)?;
        let generation: i64 =
            c.query_row("SELECT generation FROM native_identity", [], |r| r.get(0))?;
        let revision = digest(&json!(["reading", generation, u.id, follow, highlight]).to_string());
        Ok(Self {
            revision,
            follow,
            highlight,
        })
    }
    fn response(self) -> Json<Value> {
        Json(json!({"revision":self.revision,"follow":self.follow,"highlight":self.highlight}))
    }
}

fn save_reading(
    c: &Connection,
    u: &User,
    revision: Option<&str>,
    follow: &str,
    highlight: bool,
) -> Api<()> {
    if !choices("follow").iter().any(|v| v.0 == follow) {
        return Err(BAD);
    }
    let old = Reading::load(c, u)?;
    // Older web forms may save other choices only if these fields still match.
    let changed = old.follow != follow || old.highlight != highlight;
    if revision.map_or(changed, |r| r != old.revision) {
        return Err(CONFLICT);
    }
    if changed {
        c.execute(
            "INSERT INTO preferences(user,follow,highlight) VALUES(?,?,?)
            ON CONFLICT(user) DO UPDATE SET follow=excluded.follow,highlight=excluded.highlight",
            params![u.id, follow, highlight],
        )?;
    }
    Ok(())
}

pub(super) async fn get_reading(State(s): State<App>, h: HeaderMap) -> Reply {
    s.request(&h, false, |c, u| Ok(Reading::load(c, u)?.response()))
        .await
}
pub(super) async fn put_reading(
    State(s): State<App>,
    h: HeaderMap,
    Json(f): Json<Reading>,
) -> Reply {
    s.request(&h, true, move |c, u| {
        save_reading(c, u, Some(&f.revision), &f.follow, f.highlight)?;
        sessions::record(c, &u.login)?;
        Ok(Reading::load(c, u)?.response())
    })
    .await
}

pub(super) fn night(c: &Connection, u: &User) -> Api<String> {
    Ok(c.query_row(
        "SELECT theme FROM dark_preferences WHERE user=?",
        [&u.id],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or_else(|| "same".into()))
}
pub(super) fn themes(c: &Connection, cur: &str, personal: bool, name: &str) -> Api<Markup> {
    let mut st = c.prepare("SELECT id,name FROM palettes ORDER BY name COLLATE NOCASE")?;
    Ok(html! {select name=(name) id=(name){
        @if name=="night"{option value="same" selected[cur=="same"]{"Same as light"}}
        @if personal{option value="" selected[cur.is_empty()]{"Server default"}}
        option value="paper" selected[cur=="paper"]{"Pagehound · Paper & Ink"}
        @for r in st.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?{
            @let (id,name)=r?;
            option value=(id) selected[cur==id]{(name)}
        }
    }})
}
pub(super) fn appearance(c: &Connection, u: &User, key: &str) -> Api<Markup> {
    let (mode, theme, follow, highlight) = prefs(c, u)?;
    Ok(
        html! {form #account-settings method="post" action="/web/settings"{
            (field("csrf",key))(field("page","personal"))(field("appearanceRevision",&appearance::Appearance::load(c,u)?.revision))
            h2{"Appearance"}
            div.native-look{
                label{"Theme"(themes(c,&theme,true,"theme")?)}
                label{"Dark theme"(themes(c,&night(c,u)?,true,"night")?)}
                label{"Style"(select("mode",&mode))}
            }
            div.account-look{
                button.line type="button" data-look="theme" aria-controls="theme-picker" aria-haspopup="dialog"{strong.grow{"Theme"}span #theme-name{}"›"}
                button.line type="button" data-look="mode" aria-controls="mode-picker" aria-haspopup="dialog"{strong.grow{"Style"}span #style-name{}"›"}
            }
            h2 #switching{"Reading and listening"}
            (field("readingRevision",&Reading::load(c,u)?.revision))
            label.line{strong.grow{"When switching formats"}(select("follow",&follow))}
            (field("finishRevision",&native::finish_revision(c,u)?.to_string()))
            label.line{strong.grow{"Mark the ebook as read when I finish listening"}input type="checkbox" name="markRead" checked[c.prepare("SELECT 1 FROM native_finish WHERE user=? AND mark")?.exists([&u.id])?];}
            label.line{strong.grow{"Mark the narrated paragraph"}input type="checkbox" name="highlight" checked[highlight];}
            button.primary{span.saved-all{"Save preferences"}span.saved-reading{"Save reading preferences"}}
        }},
    )
}
type Field = (&'static str, &'static str, &'static str);
fn fields(section: &str) -> &'static [Field] {
    match section {
        "library" => &[
            (
                "pair",
                "Join matching editions",
                "Only unique matches with the same title and author.",
            ),
            (
                "scan",
                "Scan for new books",
                "Original files stay in their folders.",
            ),
        ],
        "analysis" => &[
            (
                "auto",
                "Analyze new pairs automatically",
                "Start when both editions are available.",
            ),
            (
                "processor",
                "Processor",
                "Auto tries NVIDIA and falls back to CPU.",
            ),
            (
                "hours",
                "Run automatic analysis",
                "Manually started jobs take priority.",
            ),
            (
                "jobs",
                "Concurrent books",
                "Lower this if playback slows down.",
            ),
        ],
        "conversion" => &[
            (
                "format",
                "Audio format",
                "M4B copies appear under Editions.",
            ),
            (
                "bitrate",
                "Bitrate",
                "Match source targets the recording’s average bitrate. You can override it for each book.",
            ),
            (
                "zip",
                "Keep ZIP downloads for",
                "Expired downloads can be created again.",
            ),
        ],
        "permissions" => &[
            (
                "invite_manager",
                "Managers can add readers",
                "They can grant read-only access to their shared libraries.",
            ),
            ("private_manager", "Managers can upload privately", ""),
            ("private_reader", "Readers can upload privately", ""),
            (
                "upload_manager",
                "Managers can contribute to shared libraries",
                "",
            ),
            (
                "upload_reader",
                "Readers can contribute to shared libraries",
                "",
            ),
            ("manage_manager", "Managers can manage shared libraries", ""),
            ("manage_reader", "Readers can manage shared libraries", ""),
            (
                "allow_reader",
                "Readers can install themes",
                "Install themes for everyone.",
            ),
            (
                "allow_manager",
                "Managers can install themes",
                "Install themes for everyone.",
            ),
        ],
        _ => &[],
    }
}
const SECTIONS: [(&str, &str); 8] = [
    ("general", "General"),
    ("users", "Users"),
    ("library", "Library"),
    ("private-libraries", "Private libraries"),
    ("analysis", "Analysis"),
    ("conversion", "Conversion"),
    ("themes", "Themes"),
    ("permissions", "Permissions"),
];
fn offered_fields(section: &str, capable: bool) -> impl Iterator<Item = Field> {
    fields(section)
        .iter()
        .copied()
        .filter(move |(name, _, _)| capable || !name.starts_with("private_"))
}
pub(super) fn admin_page(c: &Connection, u: &User, key: &str, q: &Options) -> Api<Markup> {
    if !admin(u) {
        return Err(FORBIDDEN);
    }
    let (page, title) = SECTIONS
        .iter()
        .find(|v| v.0 == q.view)
        .copied()
        .unwrap_or(SECTIONS[0]);
    let capable = libraries::capable(c, u)?;
    if page == "private-libraries" && !capable {
        return Err(FORBIDDEN);
    }
    Ok(html! {
        a.back href="/library"{"Back to library"}
        div.manage{nav{h2{"Administration"}
            @for (id,name) in SECTIONS{
              @if capable || id!="private-libraries"{a href=(format!("/admin?view={id}")) aria-current=[(page==id).then_some("page")]{(name)}}
            }
        }
        section{
            @if page=="users"{(members::list(c,u,key,q)?)}@else{
            h1{(if page=="analysis"{"Read Along analysis"}else{title})}
            @if page=="conversion" && u.download{a.line href="/epub"{"Convert a DRM-free ebook to EPUB"}}
            @if page=="analysis"{p{"These defaults apply to new analysis jobs."}}
            @if page=="permissions"{p{"Reader defaults include guests. Change individual permissions in " a href="/admin?view=users"{"Users"}"."}
                p{"Contributors can upload and share books. Managers of a shared library can join editions and withdraw uploads. Both need access to that library."}
            }
            form method="post" action="/web/settings"{
                (field("csrf",key))(field("page",page))
                @if page=="general"{
                    label{"Server name" input name="name" required maxlength="36" value=(setting(c,"name","Pagehound")?);}
                    a.line href="/activity"{"Background activity"}
                }
                @if page=="library"{
                    @let mut st=c.prepare("SELECT name,root FROM shared_libraries ORDER BY name")?;
                    @for r in st.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?{
                        @let (name,path)=r?;
                        div.line{strong.grow{(name)}small{(path)" · Read only"}}
                    }
                }
                @if page=="private-libraries"{(policy::Policy::load(c)?.form())}
                @for (name,label,hint) in offered_fields(page,capable){
                    label.line{span.grow{strong{(label)}@if !hint.is_empty(){small{(hint)}}}(select(name,&setting(c,name,choices(name)[0].0)?))}
                }
                @if page=="themes"{label{"Server default"(themes(c,&setting(c,"theme","paper")?,false,"theme")?)}p{"Readers with a personal choice keep it."}}
                div.row.actions{button.primary{"Save changes"}button type="reset"{"Reset changes"}}
            }
            @if page=="library"{form method="post" action="/web/settings"{(field("csrf",key))(field("page","scan"))button{"Scan now"}}}
            @if page=="themes"{
                h2{"Installed themes"}a href="/themes"{"Install a theme"}
                @let mut st=c.prepare("SELECT id,name,source,(SELECT count(*) FROM preferences WHERE theme=p.id OR user IN (SELECT user FROM dark_preferences WHERE theme=p.id)) FROM palettes p ORDER BY name")?;
                @for r in st.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?)))?{
                    @let (id,name,source,count)=r?;
                    details{summary{(name)}p{(source)}p{(count)" personal selections will revert to the server default."}
                    @if setting(c,"theme","paper")?==id{p{"Select another server default to remove this theme."}}@else{form method="post" action="/web/settings"{(field("csrf",key))(field("page","remove"))(field("id",&id))button{"Remove theme"}}}}
                }
            }
          }
        }}
    })
}
fn check_theme(c: &Connection, id: &str) -> Api<()> {
    if !matches!(id, "" | "paper")
        && !c
            .prepare("SELECT 1 FROM palettes WHERE id=?")?
            .exists([id])?
    {
        return Err(BAD);
    }
    Ok(())
}
fn save_night(c: &Connection, u: &User, night: &str) -> Api<()> {
    if night == "same" {
        c.execute("DELETE FROM dark_preferences WHERE user=?", [&u.id])?;
    } else {
        check_theme(c, night)?;
        c.execute("INSERT INTO dark_preferences VALUES(?,?) ON CONFLICT(user) DO UPDATE SET theme=excluded.theme",params![u.id,night])?;
    }
    Ok(())
}
pub(super) fn save_appearance(
    c: &Connection,
    u: &User,
    mode: &str,
    theme: &str,
    night: &str,
) -> Api<()> {
    if !choices("mode").iter().any(|v| v.0 == mode) {
        return Err(BAD);
    }
    check_theme(c, theme)?;
    save_night(c, u, night)?;
    c.execute("INSERT INTO preferences(user,mode,theme) VALUES(?,?,?) ON CONFLICT(user) DO UPDATE SET mode=excluded.mode,theme=excluded.theme",params![u.id,mode,theme])?;
    Ok(())
}

fn save_finish(c: &Connection, u: &User, base: i64, mark: bool) -> Api<()> {
    if base != native::finish_revision(c, u)? {
        return Err(CONFLICT);
    }
    // No row already means off. Only advance the clock on a real change.
    if mark {
        c.execute("INSERT INTO native_finish VALUES(?,1) ON CONFLICT(user) DO UPDATE SET mark=1 WHERE mark=0",[&u.id])?;
    } else {
        c.execute(
            "UPDATE native_finish SET mark=0 WHERE user=? AND mark=1",
            [&u.id],
        )?;
    }
    Ok(())
}

pub(super) fn remove_theme(c: &Connection, u: &User, id: &str) -> Api<()> {
    if !admin(u) {
        return Err(FORBIDDEN);
    }
    if id == setting(c, "theme", "paper")? {
        return Err(CONFLICT);
    }
    if c.execute("DELETE FROM palettes WHERE id=?", [id])? == 0 {
        return Err(MISSING);
    }
    c.execute("UPDATE preferences SET theme='' WHERE theme=?", [id])?;
    c.execute("UPDATE dark_preferences SET theme='' WHERE theme=?", [id])?;
    c.execute(
        "DELETE FROM server_options WHERE name='theme' AND value=?",
        [id],
    )?;
    Ok(())
}

fn pick(name: &str, value: &str) -> Api<&'static str> {
    choices(name)
        .iter()
        .find(|v| v.0 == value)
        .map(|v| v.0)
        .ok_or(BAD)
}

fn save_admin<'a>(c: &Connection, u: &User, page: &'a str, f: &Fields) -> Api<&'a str> {
    if !admin(u) {
        return Err(FORBIDDEN);
    }
    let get = |n: &str| f.get(n).map(String::as_str).unwrap_or_default();
    let save =
        |n: &str, v: &str| c.execute("INSERT OR REPLACE INTO server_options VALUES(?,?)", [n, v]);
    match page {
        "general" => {
            let name = get("name").trim();
            if name.is_empty() || name.len() > 144 {
                return Err(BAD);
            }
            save("name", name)?;
        }
        "themes" if !get("theme").is_empty() => {
            check_theme(c, get("theme"))?;
            save("theme", get("theme"))?;
        }
        "remove" => {
            // An already removed theme is a no-op for old browser forms.
            match remove_theme(c, u, get("id")) {
                Err(Error(Code::NOT_FOUND)) => (),
                result => result?,
            }
            return Ok("themes");
        }
        "scan" => {
            save("pending_scan", "yes")?;
            return Ok("library");
        }
        "private-libraries" => {
            if !libraries::capable(c, u)? {
                return Err(FORBIDDEN);
            }
            policy::Policy::save(c, f)?;
        }
        _ if !fields(page).is_empty() => {
            let capable = libraries::capable(c, u)?;
            for (name, _, _) in offered_fields(page, capable) {
                save(name, pick(name, get(name))?)?;
            }
            if page == "analysis" && get("processor") != "nvidia" {
                c.execute(
                    "UPDATE work SET note='' WHERE kind='align' AND state='queued' AND note<>''",
                    [],
                )?;
            }
        }
        _ => return Err(BAD),
    }
    Ok(page)
}

pub(super) async fn update(
    State(s): State<App>,
    h: HeaderMap,
    Form(f): Form<Fields>,
) -> Api<Response> {
    let raw = validate(&s, &h, f.get("csrf").ok_or(BAD)?)?;
    let policy_form = f.get("page").is_some_and(|v| v == "private-libraries");
    let personal = matches!(
        f.get("page").map(String::as_str),
        Some("reading" | "personal")
    );
    let result=request(&s,raw,true,move|c,u,_|{
        let get=|n:&str|f.get(n).map(String::as_str).unwrap_or_default();
        let page=get("page");
        if matches!(page,"reading"|"personal") && let Some(base)=f.get("finishRevision"){
            save_finish(c,u,base.parse::<i64>().map_err(|_|BAD)?,get("markRead")=="on")?;
        }
        if personal {
            save_reading(c,u,f.get("readingRevision").map(String::as_str),get("follow"),get("highlight")=="on")?;
        }
        if page=="reading"{
            return Ok("/settings?notice=saved".into())
        }
        let theme=get("theme");
        if matches!(page,"appearance"|"personal"){
            let current=appearance::Appearance::load(c,u)?;
            let base=f.get("appearanceRevision");
            if base.is_some_and(|rev|rev!=&current.revision){return Err(CONFLICT)}
            if f.contains_key("night") && !f.contains_key("theme"){return Err(BAD)}
            if page=="appearance"{
                // Older tabs submit just a style or a theme without a revision.
                if !f.contains_key("mode") && !f.contains_key("theme"){return Err(BAD)}
                let mode=f.get("mode").unwrap_or(&current.mode);
                let theme=f.get("theme").unwrap_or(&current.theme);
                let night=f.get("night").unwrap_or(&current.night);
                save_appearance(c,u,mode,theme,night)?;
                return Ok(if base.is_some(){format!("saved:{}",appearance::Appearance::load(c,u)?.revision)}else{"saved".into()})
            }
            if let Some(dark)=f.get("night"){save_night(c,u,dark)?}
        }
        check_theme(c,theme)?;
        if page=="personal"{
            c.execute("INSERT INTO preferences(user,mode,theme) VALUES(?,?,?) ON CONFLICT(user) DO UPDATE SET mode=excluded.mode,theme=excluded.theme",params![u.id,pick("mode",get("mode"))?,theme])?;
            return Ok("/settings?notice=saved".to_owned())
        }
        let view=save_admin(c,u,page,&f)?;
        Ok(format!("/admin?view={view}&notice=saved"))
    }).await;
    let path = match result {
        Err(Error(code @ (Code::CONFLICT | Code::BAD_REQUEST))) if policy_form => return Ok((
            code, document("Private libraries",html!{
                main.message{h1{"Private library settings unchanged"}
                    p{(if code==Code::CONFLICT {"Settings changed elsewhere. Review the current values before saving."}
                      else {"Check the upload settings. Use a whole number such as 5 GB or leave the limit blank."})}
                    a href="/admin?view=private-libraries"{"Review settings"}}
            },false)
        ).into_response()),
        Err(Error(Code::CONFLICT)) if personal => return Ok((
            Code::CONFLICT,
            document(
                "Preferences changed",
                html! {
                    main.message{h1{"Preferences changed elsewhere"}
                        p{"Your changes were not saved. Review your current choices and try again."}
                        a href="/settings"{"Review preferences"}
                    }
                },
                false,
            ),
        )
            .into_response()),
        other => other?,
    };
    if path == "saved" || path.starts_with("saved:") {
        return Ok(path.into_response());
    }
    Ok(Redirect::to(&path).into_response())
}

// A personal choice changes only the palette and style. Installing a theme
// still goes through the separately permissioned theme administration route.
pub(super) fn picker(look: &appearance::Appearance) -> Markup {
    let themes = &look.choices;
    let (theme, night, mode) = (&look.theme[..], &look.night[..], &look.mode[..]);
    let options = |field: &str, selected: &str| {
        html! {
            div.choices.palette-list role="radiogroup" aria-label=(if field=="night"{"Dark theme"}else{"Theme"}){
                @for (id,name,l,d) in themes{
                    @let [light,dark]=variants::pair(l,d);
                    label{
                        input type="radio" name=(field) value=(id) data-name=(name) data-auto=(if l.is_empty(){"Light"}else if d.is_empty(){"Dark"}else{""}) checked[selected==id];
                        span.swatch aria-hidden="true" data-variant="Light" data-sample=(light){"Aa"}
                        span.swatch aria-hidden="true" data-variant="Dark" data-sample=(dark){"Aa"}
                        span.grow{(if id.is_empty(){"Follow server default"}else{name})}
                        span.tick aria-hidden="true"{"✓"}
                    }
                }
            }
        }
    };
    let dialog = |name: &str, title: &str, options: Markup| {
        html! {
            dialog.sheet.look id=(format!("{name}-picker")) aria-labelledby=(format!("{name}-title")){
                button.dismiss type="button" data-dismiss aria-label="Close"{"×"}
                h2 id=(format!("{name}-title")){(title)}
                form.personal-look method="dialog" data-choice=(name){
                    (options)
                    p.error role="alert" hidden{}
                    div.row.end{
                        button type="button" data-dismiss{"Cancel"}button.primary type="submit"{(if name=="theme"{"Apply theme"}else{"Apply style"})}
                    }
                }
            }
        }
    };
    html! {
        (dialog("theme","Theme",html!{
            div.samples{
                @for side in ["Light","Dark"]{
                    div.preview data-side=(side) data-variant=(side){
                        div.row{strong.grow{(side)}small data-auto-label hidden{"Generated"}}
                        span.preview-name{}
                        p{"The last light faded over the hills."}
                        strong{"Continue reading"}
                    }
                }
            }
            p.contrast-hint{"High contrast is on. Switch Style to see these colors in the library."}
            label.split-check{input type="checkbox" #split-colors checked[night!="same"];"Choose separate light and dark themes"}
            div.theme-lists{
                div{h3{"Light theme"}(options("theme",theme))}
                div{h3{"Dark theme"}(options("night",if night=="same"{theme}else{night}))}
            }
        }))
        (dialog("mode","Style",html!{
            div.choices.styles role="radiogroup" aria-labelledby="mode-title"{
                @for (id,name) in choices("mode"){
                    label{input type="radio" name="mode" value=(*id) data-name=(*name) checked[mode==*id];span.mode data-icon=(*id){}
                    span.grow{strong{(name)}small{(match *id{"system"=>"Follow this device","day"=>"Light at sunrise, dark at sunset","contrast"=>"Black text on white, regardless of theme","light"=>"Always use the light style",_=>"Always use the dark style"})}}
                    span.tick aria-hidden="true"{"✓"}}
                }
            }
            small #sunrise hidden{}
        }))
    }
}
