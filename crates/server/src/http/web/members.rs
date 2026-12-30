//! Private account management. A delegated manager may only create a restricted reader.
use super::*;
use std::collections::HashMap;
type Fields = HashMap<String, String>;

mod management;
pub(super) use management::{native, sections};

pub(super) struct Rights {
    pub invite: bool,
    pub upload: bool,
    pub private_upload: bool,
    pub manage_shared: bool,
    pub analyze: bool,
    pub convert: bool,
    pub metadata: bool,
    pub install: bool,
}
pub(super) fn rights(c: &Connection, u: &User) -> Api<Rights> {
    Ok(c.query_row(
        "SELECT invite,upload,private_upload,manage_shared,analyze,convert,metadata,install
         FROM effective_permissions WHERE id=?",
        [&u.id],
        |r| {
            Ok(Rights {
                invite: r.get(0)?,
                upload: r.get(1)?,
                private_upload: r.get(2)?,
                manage_shared: r.get(3)?,
                analyze: r.get(4)?,
                convert: r.get(5)?,
                metadata: r.get(6)?,
                install: r.get(7)?,
            })
        },
    )?)
}

const RULES: [(&str, &str); 8] = [
    ("invite", "Add readers"),
    ("private_upload", "Upload to Private"),
    ("upload", "Upload to shared libraries"),
    ("manage_shared", "Manage shared libraries"),
    ("analyze", "Run Read Along analysis"),
    ("convert", "Convert audio and ebooks"),
    ("metadata", "Edit metadata and artwork"),
    ("install", "Install themes"),
];
type Rules = [Option<bool>; RULES.len()];
struct Account {
    id: String,
    name: String,
    role: String,
    download: bool,
    active: bool,
    rules: Rules,
    limit: String,
    libraries: Vec<String>,
    rev: String,
}
fn account(c: &Connection, id: &str) -> Api<Account> {
    let (mut a, hash) = c.query_row(
        "SELECT username, CASE WHEN role='user' AND EXISTS(SELECT 1 FROM managers WHERE user=u.id)
         THEN 'manager' ELSE role END, download,active,invite,private_upload,upload,manage_shared,
         analyze,convert,metadata,install,hash
         FROM users u LEFT JOIN user_permissions p ON p.user=u.id
         LEFT JOIN library_permissions l USING(user) WHERE u.id=?",
        [id], |r| Ok((Account {
            id:id.into(), name:r.get(0)?, role:r.get(1)?, download:r.get(2)?, active:r.get(3)?,
            rules:[r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?,r.get(11)?],
            limit:String::new(), libraries:vec![], rev:String::new()
        }, r.get::<_,String>(12)?))
    ).optional()?.ok_or(MISSING)?;
    a.limit = settings::policy::limit(c, id)?;
    a.libraries = c
        .prepare("SELECT library FROM grants WHERE user=? ORDER BY library")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let defaults:String=c.query_row("SELECT json_group_object(name,value) FROM (SELECT * FROM server_options WHERE name IN ('invite_manager','upload_manager','upload_reader','private_manager','private_reader','manage_manager','manage_reader','allow_manager','allow_reader') ORDER BY name)",[],|r|r.get(0))?;
    a.rev = digest(
        &json!([
            id,
            a.name,
            a.role,
            a.active,
            a.download,
            a.libraries,
            a.rules,
            a.limit,
            settings::policy::Policy::load(c)?,
            defaults,
            hash
        ])
        .to_string(),
    );
    Ok(a)
}
fn get<'a>(f: &'a Fields, key: &str) -> &'a str {
    f.get(key).map(String::as_str).unwrap_or("")
}
fn authorize(c: &Connection, u: &User, op: &str) -> Api<()> {
    if admin(u) || (op == "create" && rights(c, u)?.invite) {
        Ok(())
    } else {
        Err(FORBIDDEN)
    }
}
pub(super) fn revoke(c: &Connection, user: &str, keep: &str) -> Api<()> {
    c.execute(
        "DELETE FROM logins WHERE user=?1 AND id IN (
            SELECT id FROM account_devices WHERE user=?1 AND id<>?2 AND browser IS NOT ?2
        )",
        params![user, keep],
    )?;
    Ok(())
}
fn apply(c: &Connection, u: &User, f: &Fields, hash: Option<String>) -> Api<()> {
    let v = |k: &str| get(f, k);
    let op = v("op");
    authorize(c, u, op)?;
    let delegated = !admin(u);
    let new = op == "create";
    let uid = if new { id() } else { v("id").to_string() };
    let own = uid == u.id;
    let role = v("role");
    let grants: Vec<_> = f.keys().filter_map(|k| k.strip_prefix("lib-")).collect();
    let mut existing = Vec::new();
    let mut previous_rules: Rules = [None; RULES.len()];
    if !new {
        let a = account(c, &uid)?;
        if a.role == "root" && !own {
            return Err(FORBIDDEN);
        }
        if a.rev != v("rev") {
            return Err(CONFLICT);
        }
        if op != "edit" && v("confirm") != "on" {
            return Err(BAD);
        }
        match op {
            "edit" => {
                if own
                    && (role != a.role || a.libraries.iter().any(|l| !grants.contains(&l.as_str())))
                {
                    return Err(FORBIDDEN);
                }
                if role == "guest" && a.role != "guest" {
                    return Err(BAD);
                }
                existing = a.libraries;
                previous_rules = a.rules;
            }
            "disable" | "enable" if !own => {
                c.execute(
                    "UPDATE users SET active=? WHERE id=?",
                    params![op == "enable", uid],
                )?;
                return revoke(c, &uid, "");
            }
            "reset" => {
                c.execute(
                    "UPDATE users SET hash=? WHERE id=?",
                    params![hash.ok_or(BAD)?, uid],
                )?;
                return revoke(c, &uid, "");
            }
            "revoke" => {
                if v("session").is_empty() {
                    return revoke(c, &uid, "");
                }
                if c.execute(
                    "DELETE FROM logins WHERE id=? AND user=?",
                    params![v("session"), uid],
                )? != 1
                {
                    return Err(CONFLICT);
                }
                return Ok(());
            }
            _ => return Err(BAD),
        }
    }
    let name = v("username").trim();
    if name.is_empty() || name.len() > 120 || name.chars().any(char::is_control) {
        return Err(BAD);
    }
    if c.prepare("SELECT 1 FROM users WHERE username=? COLLATE NOCASE AND id!=?")?
        .exists(params![name, uid])?
    {
        return Err(CONFLICT);
    }
    if delegated
        && (role != "user"
            || f.contains_key("download")
            || f.contains_key("quota")
            || RULES.iter().any(|(k, _)| f.contains_key(*k)))
    {
        return Err(FORBIDDEN);
    }
    let stored = match role {
        "user" | "admin" => role,
        "manager" => "user",
        "guest" if !new => "guest",
        "root" if own && u.role == "root" => "root",
        _ => return Err(BAD),
    };
    let download = v("download") == "on";
    if new {
        c.execute(
            "INSERT INTO users(id,username,hash,role,download) VALUES(?,?,?,?,?)",
            params![uid, name, hash.ok_or(BAD)?, stored, download],
        )?;
    } else {
        c.execute(
            "UPDATE users SET username=?,role=?,download=? WHERE id=?",
            params![name, stored, download, uid],
        )?;
        revoke(c, &uid, if own { &u.login } else { "" })?;
        // Replacing an unchanged grant would transiently break the reader's pairs.
        for lib in &existing {
            if !grants.contains(&lib.as_str()) {
                c.execute(
                    "DELETE FROM grants WHERE user=? AND library=?",
                    params![uid, lib],
                )?;
            }
        }
        c.execute("DELETE FROM managers WHERE user=?", [&uid])?;
        c.execute("DELETE FROM user_permissions WHERE user=?", [&uid])?;
    }
    for lib in grants {
        if existing.iter().any(|old| old == lib) {
            continue;
        }
        if c.execute(
            "INSERT INTO grants SELECT ?1,id FROM shared_libraries
             WHERE id=?2 AND (?3 OR EXISTS(SELECT 1 FROM grants WHERE user=?4 AND library=?2))",
            params![uid, lib, !delegated, u.id],
        )? != 1
        {
            return Err(FORBIDDEN);
        }
    }
    if let Some(limit) = f.get("quota") {
        settings::policy::set_limit(c, &uid, limit)?;
    }
    if role == "manager" {
        c.execute("INSERT INTO managers VALUES(?)", [&uid])?;
    }
    if stored != "admin" && stored != "root" {
        let mut rules: Rules = [None; RULES.len()];
        for (i, (k, _)) in RULES.iter().enumerate() {
            rules[i] = if delegated {
                Some(false)
            } else if *k == "private_upload" && !f.contains_key(*k) {
                // Shared-only clients cannot view or replace this override.
                previous_rules[i]
            } else if *k == "invite" && role != "manager" {
                None
            } else {
                match v(k) {
                    "" | "default" => None,
                    "allow" => Some(true),
                    "deny" => Some(false),
                    _ => return Err(BAD),
                }
            };
        }
        let [
            invite,
            private_upload,
            upload,
            manage_shared,
            analyze,
            convert,
            metadata,
            install,
        ] = rules;
        c.execute("INSERT INTO user_permissions(user,invite,upload,analyze,convert,metadata,install) VALUES(?,?,?,?,?,?,?)",
            params![uid, invite, upload, analyze, convert, metadata, install])?;
        if private_upload.is_some() || manage_shared.is_some() {
            c.execute(
                "INSERT INTO library_permissions(user,private_upload,manage_shared) VALUES(?,?,?)",
                params![uid, private_upload, manage_shared],
            )?;
        }
    }
    Ok(())
}
async fn password_hash(s: &App, pass: String) -> Api<String> {
    if !(12..=1024).contains(&pass.len()) {
        return Err(BAD);
    }
    let permit = s.logins.clone().try_acquire_owned().map_err(|_| BUSY)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        hash_password(&pass)
    })
    .await
    .map_err(|_| BUSY)?
    .map_err(|_| BUSY)
}

pub(super) async fn save(
    State(s): State<App>,
    h: HeaderMap,
    Form(mut f): Form<Fields>,
) -> Api<Response> {
    let raw = validate(&s, &h, get(&f, "csrf"))?;
    let pass = f.remove("password").unwrap_or_default();
    let create = get(&f, "op") == "create";
    let reset = get(&f, "op") == "reset";
    let back = request(&s, raw.clone(), false, move |c, u, _| {
        authorize(
            c,
            u,
            if create {
                "create"
            } else if reset {
                "reset"
            } else {
                "edit"
            },
        )?;
        Ok(if admin(u) {
            "/admin?view=users"
        } else {
            "/add-reader"
        })
    })
    .await?;
    let problem = |e, msg: &str| problem(e, msg, back);
    let hash = if create || reset {
        match password_hash(&s, pass).await {
            Ok(hash) => Some(hash),
            Err(Error(Code::BAD_REQUEST)) => {
                return Ok(problem(BAD, "Use a password between 12 and 1,024 bytes."));
            }
            Err(e) => {
                return Ok(problem(
                    e,
                    "Sign-ins are busy. Please try again in a moment.",
                ));
            }
        }
    } else {
        None
    };
    match request(&s, raw, true, move |c, u, _| {
        if (f.contains_key("quota") || f.contains_key("private_upload"))
            && !libraries::capable(c, u)?
        {
            return Err(FORBIDDEN);
        }
        apply(c, u, &f, hash)?;
        Ok(if admin(u) {
            "/admin?view=users&notice=saved"
        } else {
            "/add-reader?notice=added"
        })
    })
    .await
    {
        Ok(path) => Ok(Redirect::to(path).into_response()),
        Err(e) if e.0 == Code::CONFLICT => Ok(problem(
            e,
            "That username is taken or this account changed. Reload the list and check the current settings.",
        )),
        Err(e) if e.0 == Code::BAD_REQUEST => Ok(problem(
            e,
            "Check the username, role and storage limit. Confirm any account actions.",
        )),
        Err(e) if e.0 == Code::FORBIDDEN => Ok(problem(
            e,
            "Check your account permissions and the libraries you can share.",
        )),
        Err(e) => Err(e),
    }
}
fn problem(e: Error, message: &str, back: &str) -> Response {
    (
        e.0,
        document(
            "Account unchanged",
            html! {main.message{h1{"Account unchanged"}p{(message)}a href=(back){"Try again"}}},
            false,
        ),
    )
        .into_response()
}
const ROLES: [(&str, &str); 5] = [
    ("user", "Reader"),
    ("manager", "Manager"),
    ("admin", "Administrator"),
    ("guest", "Guest"),
    ("root", "Owner"),
];
fn libraries(c: &Connection, u: &User) -> Api<Vec<(String, String)>> {
    let mut libs=c.prepare("SELECT id,name FROM shared_libraries WHERE ?1 OR id IN (SELECT library FROM grants WHERE user=?2) ORDER BY name COLLATE NOCASE, id")?;
    Ok(libs
        .query_map(params![admin(u), u.id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?)
}
fn access_fields(c: &Connection, u: &User, key: &str, a: Option<&Account>) -> Api<Markup> {
    let own = a.is_some_and(|a| a.id == u.id);
    let role = a.map_or("user", |a| a.role.as_str());
    let libs = libraries(c, u)?;
    let capable = libraries::capable(c, u)?;
    let yes = |k| setting(c, k, "no").map(|s| s == "yes");
    let defaults = [
        [
            false,
            yes("private_reader")?,
            yes("upload_reader")?,
            yes("manage_reader")?,
            false,
            false,
            false,
            yes("allow_reader")?,
        ],
        [
            yes("invite_manager")?,
            yes("private_manager")?,
            yes("upload_manager")?,
            setting(c, "manage_manager", "yes")? == "yes",
            true,
            true,
            false,
            yes("allow_manager")?,
        ],
    ];
    Ok(html! {form.member-form method="post" action="/web/users"{
       (field("csrf",key))
       @if let Some(a)=a{(field("op","edit"))(field("rev",&a.rev))(field("id",&a.id))}@else{(field("op","create"))}
       label{"Username" input name="username" autocapitalize="none" autocomplete="off" required maxlength="120" value=(a.map_or("",|a|a.name.as_str()));}
       @if a.is_none(){(password())}
       @if own||!admin(u){(field("role",role))}
       @else{label{"Role" select name="role"{
         @for (value,label) in ROLES{
           @if value!="root"&&(value!="guest"||role=="guest"){option value=(value) selected[value==role]{(label)}}
         }
       }}
       small.manager-note{"Choose whether managers can add readers under Custom permissions."}
       small.admin-note{"Administrators manage every account and server setting."}
       }
       fieldset.lib-choice{legend{"Shared libraries"}
           @for (id,name) in &libs{
             @let selected=a.map_or(libs.len()==1,|a|a.libraries.contains(id));
             label{input type="checkbox" name=(format!("lib-{id}")) checked[selected] required[own&&selected]; (name)}
           }
           @if libs.is_empty(){p{"No libraries are available to share."}}
       }
       @if admin(u){
           label.permission{input type="checkbox" name="download" checked[a.is_some_and(|a|a.download)];"Allow downloads"}
           @if capable {label{"Private storage limit"
             input name="quota" maxlength="32" value=(a.map_or("",|a|a.limit.as_str()));
             small{(settings::policy::LIMIT_HINT)}
           }}
           @if !own{
             div.custom-access{
              label.reveal{input type="checkbox";"Custom permissions" @if a.is_some_and(|a|a.rules.iter().any(Option::is_some)){small{"Edited"}}}
              div{
                small{"Role defaults follow server settings. Conversion also requires downloads."}
                @for (i,(k,label)) in RULES.iter().enumerate(){
                 @if capable || *k!="private_upload" {
                  @let rule=a.and_then(|a|a.rules[i]);
                  label.rule.invite[*k=="invite"].conversion[*k=="convert"]{span{(label)
                     @for (index,cls) in ["reader-default","manager-default"].iter().enumerate(){
                       small class=(cls){(if defaults[index][i]{"Allowed by role"}else{"Off by role"})}

                     }
                     @if *k=="convert"{small.download-note{"Requires downloads"}}
                  }
                  select name=(k){
                    option value="default" selected[rule.is_none()]{"Use role"}
                    option value="allow" selected[rule==Some(true)]{"Allow"}
                    option value="deny" selected[rule==Some(false)]{"Deny"}
                  }}
                 }
                }
              }
             }
           }
       }
       @if a.is_some()&&!own{small{"Saving signs this user out of all devices. Their progress is kept."}}
       button.primary{(if a.is_some(){"Save changes"}else if admin(u){"Add user"}else{"Add reader"})}
    }})
}
fn password() -> Markup {
    html! {label{"New password" input type="password" required minlength="12" autocomplete="new-password" name="password" placeholder="At least 12 characters";}}
}
fn control(key: &str, a: &Account, op: &str, label: &str, session: &str) -> Markup {
    html! {form.account-action method="post" action="/web/users"{
      (field("csrf",key))(field("id",&a.id))(field("rev",&a.rev))(field("op",op))(field("session",session))
      label.reveal{input name="confirm" type="checkbox" required;(label)}
      div{
       @if op=="reset"{(password())}
       @if op=="reset"||op=="disable"{small{"All sessions will end. Progress and bookmarks are kept."}}
       button{"Confirm "(label.to_lowercase())}
      }
    }}
}
fn actions(c: &Connection, u: &User, key: &str, a: &Account) -> Api<Markup> {
    let mut st = c.prepare(
        "SELECT id,access LIKE 'web:%',datetime(expires/1000,'unixepoch'),native,browser IS ?3
        FROM account_devices WHERE user=?1 AND expires>?2 ORDER BY expires DESC",
    )?;
    let mut rows = st.query(params![a.id, now(), u.login])?;
    let mut n = 0;
    Ok(html! {section.account-actions{
       h3{"Account access"}
       (control(key,a,"reset","Reset password",""))
       @if a.id!=u.id{(control(key,a,if a.active{"disable"}else{"enable"},if a.active{"Disable account"}else{"Reactivate account"},""))}
       @while let Some(r)=rows.next()?{
          @let login:String=r.get(0)?;
          @let label=if r.get::<_,bool>(4)?{"This Pagehound app"}else if r.get::<_,bool>(3)?{"Pagehound app"}else if login==u.login{"This browser"}else if r.get::<_,bool>(1)?{"Browser"}else{"Listening app"};
          @let expiry:String=r.get(2)?;
          @let number={n+=1;n};
          @if n==1{h3{"Signed-in devices"}}
          div.device{span{(label)" · "(number)small{"Expires "(expiry)" UTC"}}(control(key,a,"revoke","Sign out",&login))}
       }
       @if n>0{(control(key,a,"revoke","Sign out all devices",""))}
    }})
}
pub(super) fn list(c: &Connection, u: &User, key: &str, _q: &Options) -> Api<Markup> {
    if !admin(u) {
        return Err(FORBIDDEN);
    }
    let activated = libraries::activated(c)? && libraries::capable(c, u)?;
    let mut st = c.prepare("SELECT id FROM users ORDER BY active DESC,username COLLATE NOCASE")?;
    Ok(html! {
      div.row.people-title{h1.grow{"Users"}
        details.member{summary.primary aria-label="Add user"{"+ Add user"}(access_fields(c,u,key,None)?)}
      }
      @for id in st.query_map([],|r|r.get::<_,String>(0))?{
        @let a=account(c,&id?)?;
        @let can_edit=a.role!="root"||a.id==u.id;
        @let role=ROLES.iter().find(|r|r.0==a.role).ok_or(BAD)?.1;
        @let count=a.libraries.len();
        @let usage=activated.then(||settings::policy::usage(c,&a.id)).transpose()?;
        @let row=html!{
           span.avatar aria-hidden="true"{(a.name.chars().next().unwrap_or('?').to_uppercase())}
           span.grow{strong{(a.name)@if a.id==u.id{" (you)"}}
              small{(role)", "(count)(if count==1{" shared library"}else{" shared libraries"})}
              @if let Some(total)=&usage {small{(total)" in Private"}}
           }
           @if !a.active{span{"Disabled"}}
           @if can_edit{span.edit-label{"Manage"}}
        };
        @if can_edit{
          details.member{summary.line.person aria-label=(format!("Manage {}",a.name))
             aria-description=[usage.map(|total|format!("{total} in Private"))]{(row)}
             (access_fields(c,u,key,Some(&a))?)(actions(c,u,key,&a)?)
          }
        }@else{div.line.person{(row)}}
      }
    })
}
pub(super) fn add_reader(c: &Connection, u: &User, key: &str, q: &Options) -> Api<Markup> {
    if admin(u) || !rights(c, u)?.invite {
        return Err(FORBIDDEN);
    }
    Ok(
        html! {section.panel{a.back href="/server-tools"{"Server tools"}h1{"Add reader"}
          @if q.notice=="added"{p role="status"{"Reader added."}}
          (access_fields(c,u,key,None)?)
        }},
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn setup() -> (Connection, User) {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")
            .unwrap();
        c.execute_batch(include_str!("../../schema.sql")).unwrap();
        c.execute_batch(include_str!("../catalog.sql")).unwrap();
        c.execute_batch(include_str!("schema.sql")).unwrap();
        c.execute_batch("INSERT INTO users VALUES ('m','Sam','fake',1,1,'user'),('o','Owner','fake',1,1,'root');
        INSERT INTO managers VALUES('m'); INSERT INTO libraries VALUES('a','A','/A'),('b','B','/B');
        INSERT INTO grants VALUES('m','a'),('o','a');
        INSERT INTO logins VALUES('session','m','login','refresh',9999999999999,9999999999999);
        INSERT INTO server_options VALUES ('allow_reader','yes'),('upload_reader','yes');").unwrap();
        let u = authenticate(&c, "login").unwrap();
        (c, u)
    }
    fn submit(c: &mut Connection, u: &User, fields: &str) -> Api<()> {
        let tx = c.transaction().unwrap();
        let f = fields
            .split_whitespace()
            .map(|s| {
                let (k, v) = s.split_once('=').unwrap();
                (k.to_owned(), v.to_owned())
            })
            .collect();
        apply(&tx, u, &f, Some("new".into()))?;
        tx.commit()?;
        Ok(())
    }
    #[test]
    fn own_admin_edit_keeps_the_app_and_its_tools_together() {
        let (mut c, _) = setup();
        c.execute_batch(
            "INSERT INTO logins VALUES('app','o','native','r1',9999999999999,9999999999999),
            ('tool','o','web:tool','r2',9999999999999,9999999999999),
            ('other','o','other','r3',9999999999999,9999999999999);
            INSERT INTO native_devices VALUES('app');
            INSERT INTO native_tools VALUES('app','grant',NULL,0,'tool');
            CREATE TEMP TRIGGER keep_grant BEFORE DELETE ON grants WHEN OLD.user='o' AND OLD.library='a'
              BEGIN SELECT RAISE(ABORT,'unchanged grant removed'); END;",
        )
        .unwrap();
        let owner = authenticate(&c, "web:tool").unwrap();
        let revision = account(&c, "o").unwrap().rev;
        submit(
            &mut c,
            &owner,
            &format!(
                "op=edit id=o rev={revision} username=Owner role=root download=on lib-a=on lib-b=on"
            ),
        )
        .unwrap();
        assert!(authenticate(&c, "native").is_ok());
        assert!(authenticate(&c, "web:tool").is_ok());
        assert!(authenticate(&c, "other").is_err());
    }
    #[test]
    fn delegated_reader_cannot_inherit_elevated_access() {
        let (mut c, u) = setup();
        let create = "op=create role=user username=Taylor lib-a=on";
        assert!(submit(&mut c, &u, create).is_err());
        c.execute_batch(
            "INSERT INTO server_options VALUES('invite_manager','yes'),('private_reader','yes'),('manage_reader','yes');
            UPDATE library_policy SET enabled=1;"
        )
        .unwrap();
        for extra in [
            "role=admin",
            "role=manager",
            "role=root",
            "download=on",
            "upload=allow",
            "private_upload=allow",
            "manage_shared=allow",
            "quota=unlimited",
            "lib-b=on",
            "op=disable",
        ] {
            assert!(submit(&mut c, &u, &format!("{create} {extra}")).is_err());
        }
        submit(&mut c, &u, create).unwrap();
        for v in ["yes", "no", "yes"] {
            c.execute(
                "UPDATE server_options SET value=? WHERE name LIKE '%reader'",
                [v],
            )
            .unwrap();
            assert!(c.prepare("SELECT 1 FROM effective_permissions p JOIN users u USING(id) WHERE username='Taylor' AND NOT (invite OR download OR upload OR private_upload OR manage_shared OR install OR convert OR analyze OR metadata)").unwrap().exists([]).unwrap());
        }
    }
    #[test]
    fn activation_seeds_once_and_keeps_permissions_independent() {
        let (mut c, manager) = setup();
        c.execute_batch("INSERT INTO users VALUES ('d','Dee','fake',0,0,'user'),('r','Rae','fake',0,1,'user');
            INSERT INTO user_permissions(user,upload) VALUES('m',1),('r',1);
            INSERT INTO library_permissions(user,private_upload) VALUES('r',0);
            INSERT INTO logins VALUES('owner','o','owner','refresh-owner',9999999999999,9999999999999);").unwrap();
        let owner = authenticate(&c, "owner").unwrap();
        let before = rights(&c, &manager).unwrap();
        assert!(before.upload && before.manage_shared && !before.private_upload);
        assert!(!rights(&c, &owner).unwrap().private_upload);
        c.execute_batch(
            "UPDATE library_policy SET enabled=1;
            UPDATE server_options SET value='no' WHERE name='upload_reader';
            UPDATE user_permissions SET upload=0 WHERE user='m';
            UPDATE users SET active=1 WHERE id='d';",
        )
        .unwrap();
        let after = rights(&c, &manager).unwrap();
        assert!(!after.upload && after.manage_shared && after.private_upload);
        assert!(
            c.prepare(
                "SELECT 1 FROM effective_permissions WHERE id='r' AND upload AND NOT private_upload"
            )
            .unwrap()
            .exists([])
            .unwrap()
        );
        assert!(
            c.prepare(
                "SELECT 1 FROM effective_permissions WHERE id='d' AND NOT upload AND private_upload"
            )
            .unwrap()
            .exists([])
            .unwrap()
        );
        let rev = account(&c, "m").unwrap().rev;
        submit(&mut c,&owner,&format!("op=edit id=m username=Sam role=manager lib-a=on upload=allow manage_shared=deny private_upload=default rev={rev}")).unwrap();
        c.execute_batch(
            "UPDATE library_policy SET enabled=2; UPDATE library_policy SET enabled=1;",
        )
        .unwrap();
        c.execute_batch(include_str!("schema.sql")).unwrap();
        let resumed = rights(&c, &manager).unwrap();
        assert!(resumed.upload && !resumed.manage_shared && !resumed.private_upload);
        c.execute_batch(
            "INSERT INTO server_options VALUES('private_manager','yes'),('manage_manager','yes')",
        )
        .unwrap();
        let changed = rights(&c, &manager).unwrap();
        assert!(
            changed.private_upload
                && !changed.manage_shared
                && changed.analyze
                && !changed.metadata
        );
    }

    #[test]
    fn private_ids_are_never_grants_and_shared_access_is_optional() {
        let (mut c, manager) = setup();
        c.execute_batch("UPDATE library_policy SET enabled=1;
            INSERT INTO server_options VALUES ('invite_manager','yes');
            INSERT INTO libraries VALUES('p','Private','/shared');
            INSERT INTO logins VALUES('owner','o','owner','refresh-owner',9999999999999,9999999999999);").unwrap();
        let owner = authenticate(&c, "owner").unwrap();
        let private: String = c
            .query_row(
                "SELECT library FROM private_libraries WHERE owner='m'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            libraries(&c, &owner)
                .unwrap()
                .contains(&("p".into(), "Private (shared)".into()))
        );
        assert_eq!(
            libraries(&c, &manager).unwrap(),
            vec![("a".into(), "A".into())]
        );
        for actor in [&owner, &manager] {
            let form = access_fields(&c, actor, "test", None)
                .unwrap()
                .into_string();
            assert!(!form.contains(&private));
            assert!(matches!(
                submit(
                    &mut c,
                    actor,
                    &format!("op=create role=user username=Forged lib-{private}=on")
                ),
                Err(Error(Code::FORBIDDEN))
            ));
        }
        submit(
            &mut c,
            &owner,
            "op=create role=user username=PrivateOnly private_upload=allow upload=deny quota=2GB",
        )
        .unwrap();
        let id: String = c
            .query_row(
                "SELECT id FROM users WHERE username='PrivateOnly'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let reader = account(&c, &id).unwrap();
        assert!(reader.libraries.is_empty());
        assert_eq!(reader.limit, "2 GB");
        assert!(c.prepare("SELECT 1 FROM library_access l JOIN private_libraries p USING(library) WHERE l.user=? AND p.owner=l.user").unwrap().exists([&id]).unwrap());
        c.execute_batch("DELETE FROM grants; DELETE FROM libraries WHERE id IN ('a','b','p');")
            .unwrap();
        assert!(libraries(&c, &owner).unwrap().is_empty());
        submit(&mut c, &owner, "op=create role=user username=Another").unwrap();
        submit(&mut c, &manager, "op=create role=user username=Invited").unwrap();
    }
    #[test]
    fn stale_edit_revocation_and_owner_protection() {
        let (mut c, mut owner) = setup();
        owner.id = "o".into();
        owner.role = "root".into();
        let edit = format!(
            "op=edit id=m username=Sam role=manager lib-a=on analyze=deny convert=allow metadata=allow rev={}",
            account(&c, "m").unwrap().rev
        );
        submit(&mut c, &owner, &edit).unwrap();
        assert!(authenticate(&c, "login").is_err());
        assert!(matches!(
            submit(&mut c, &owner, &edit),
            Err(Error(Code::CONFLICT))
        ));
        assert!(c.prepare("SELECT 1 FROM effective_permissions WHERE id='m' AND NOT analyze AND NOT convert AND metadata").unwrap().exists([]).unwrap());
        let rev = account(&c, "o").unwrap().rev;
        for op in [
            "op=disable confirm=on",
            "op=edit username=Sam role=user lib-a=on",
            "op=edit username=Owner role=root lib-b=on",
        ] {
            assert!(submit(&mut c, &owner, &format!("id=o rev={rev} {op}")).is_err());
        }
        c.execute_batch("INSERT INTO logins VALUES('1','m','a','r1',9999999999999,9999999999999),('2','m','b','r2',9999999999999,9999999999999);").unwrap();
        for op in ["op=revoke session=1", "op=reset", "op=disable", "op=enable"] {
            let rev = account(&c, "m").unwrap().rev;
            submit(&mut c, &owner, &format!("id=m rev={rev} confirm=on {op}")).unwrap();
            assert!(authenticate(&c, "a").is_err());
            assert_eq!(authenticate(&c, "b").is_ok(), op.starts_with("op=revoke"));
            assert_eq!(account(&c, "m").unwrap().active, op != "op=disable");
        }
    }
}
