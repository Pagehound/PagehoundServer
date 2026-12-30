use super::*;
use view::Icon;

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn fields(key: &str, op: &str) -> Markup {
    html! {(field("csrf",key))(field("op",op))}
}

pub(in crate::http::web::settings) fn panel(c: &Connection, u: &User, key: &str) -> Api<Markup> {
    let list = list(c, u)?;
    let people = roster(c, u)?;
    let pending = collect::pending(c)?;
    let left = collect::originals_left(c)?;
    Ok(html! {
        div.row.people-title.library-title{
            h1.grow{"Libraries"}
            details.member{summary.primary aria-label="Add library"{(Icon::Add.svg(18))"Add library"}
                form.member-form method="post" action="/web/libraries"{
                    (fields(key,"create"))(field("roster",&digest(&json!(people).to_string())))
                    label{"Library name" input name="name" required maxlength="64" autocomplete="off";}
                    fieldset.lib-choice{legend{"Members"}
                        @for (uid,name,_) in people{
                            label{input type="checkbox" name=(format!("member-{uid}")) checked[uid==u.id]; (name) @if uid==u.id{" (you)"}}
                        }
                    }
                    button.primary{"Create library"}
                }
            }
        }
        @if pending>0{
            div.line.pending-files{
                span.grow role="status"{(count(pending,"file"))" awaiting deletion"}
                @if !left.is_empty(){
                    details.member{
                        summary aria-label="Keep remaining originals?"{"Keep originals"}
                        form.member-form method="post" action="/web/libraries"{
                            @let ids=left.iter().map(|p|p.0.as_str()).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(",");
                            @let ids=format!("{}-{}",left.iter().map(|row|row.2).sum::<usize>(),ids);
                            (fields(key,"keep"))(field("files",&ids))(field("revision",&collect::revision(&ids,u)))
                            @for group in left.chunk_by(|a,b|a.1==b.1){
                                div.line{span.grow{(group[0].1)}span{(count(group.iter().map(|row|row.2).sum(),"file"))}}
                            }
                            button.primary{"Keep originals"}
                        }
                    }
                }
                form method="post" action="/web/libraries"{(fields(key,"retry"))button{"Retry"}}
            }
        }
        @if list.is_empty(){p.muted{"No shared libraries."}}
        @for l in &list{
            div.line.library-entry{
                (Icon::Library.svg(23))
                span.grow{strong{(l.name)}
                    small{(count(l.members.len(),"member"))@if l.granted{", "(count(l.count,"edition"))}}
                    @if l.root.starts_with('/') {small{(l.root)}}
                }
                @if l.protected{small{"Only the owner can delete"}}
                @else if l.count>0 && !l.granted{small{"No access"}}
                @else{
                    @let title=format!("Delete {}?",l.name);
                    @if l.count==0{
                        form method="post" action="/web/libraries"{
                            (fields(key,"review"))(field("source",&l.id))(field("choice","remove"))
                            button.bin aria-label=(&title) title="Delete library"{(Icon::Trash.svg(21))}
                        }
                    }@else{
                        details.member{
                            summary.bin aria-label=(&title) title="Delete library"{(Icon::Trash.svg(21))}
                            form.member-form method="post" action="/web/libraries"{
                                (fields(key,"review"))(field("source",&l.id))
                                fieldset.lib-choice{legend{(count(l.count,"edition"))}
                                    @for to in list.iter().filter(|to|to.id!=l.id && to.granted){
                                        label{input type="radio" name="choice" value=(format!("move:{}",to.id)) required;span{"Move to "(to.name)}}
                                    }
                                    label{input type="radio" name="choice" value="remove" required;"Remove from Pagehound"}
                                }
                                button.primary{"Review"}
                            }
                        }
                    }
                }
            }
        }
    })
}

fn confirm(key: &str, l: &Library, to: Option<&Library>, rev: &str, op: &str) -> Markup {
    html! {
        (fields(key,op))(field("source",&l.id))(field("revision",rev))
        (field("choice",&to.map_or_else(||"remove".to_string(),|t|format!("move:{}",t.id))))
    }
}

fn names(label: &str, names: &[String]) -> Markup {
    html! {@if !names.is_empty(){div.line{strong{(label)} span{(names.join(", "))}}}}
}

pub(super) fn review(
    c: &Connection,
    key: &str,
    l: &Library,
    to: Option<&Library>,
    rev: &str,
) -> Api<Markup> {
    if let Some(t) = to {
        let duplicates = change::conflicts(c, &l.id, &t.id)?;
        if !duplicates.is_empty() {
            return Ok(html! {section.panel.library-review{
                h1{"Can’t move to "(t.name)}
                p{"Matching editions already exist."}
                @for title in duplicates.iter().take(3){div.line{(title)}}
                @if duplicates.len()>3{p.muted{"And more matching editions."}}
                a.back href=(BACK){"Back to libraries"}
            }});
        }
    }
    let files = if to.is_none() {
        originals::can_delete(c, &l.id).map_err(|_| CONFLICT)?
    } else {
        None
    };
    let folders = originals::folders(c, &l.id).map_err(|_| CONFLICT)?;
    let shelves: usize = c.query_row(
        "SELECT count(*) FROM shelves WHERE library=?",
        [&l.id],
        |r| r.get::<_, i64>(0).map(|n| n as usize),
    )?;
    let edits=c.prepare("SELECT 1 FROM profiles WHERE library=?1 UNION ALL SELECT 1 FROM portrait_edits WHERE library=?1")?.exists([&l.id])?;
    Ok(html! {
        section.panel.library-review{
            h1{"Delete "(l.name)"?"}
            @if let Some(t)=to{
                p{(count(l.count,"edition"))" will move to "(t.name)"."}
                (names("Will have access",&t.members))
                (names("Will lose access",&l.members.iter().filter(|name|!t.members.contains(name)).cloned().collect::<Vec<_>>()))
            }@else{
                @if l.count>0{p{"Remove "(count(l.count,"edition"))" from Pagehound."}}
                (names("Will lose access",&l.members))
                (uploads(c,l)?)
            }
            @for (path,n) in &folders {
                div.line{span.grow{strong{(path)}@if to.is_some(){small{"Keep this folder mounted."}}@if path==&l.root{small{"Scanning will stop."}}}span{(count(*n,"file"))}}
            }
            @if l.root.starts_with('/') {
                @if !folders.iter().any(|(path,_)|path==&l.root){div.line{span{strong{(l.root)}small{"Scanning will stop."}}}}
            }
            @if shelves>0{div.line{strong{"Delete shared collections"}span{(shelves)}}}
            @if edits{div.line{strong{"Delete author profiles and portraits"}}}
            form method="post" action="/web/libraries"{
                (confirm(key,l,to,rev,"confirm"))
                @if let Some(available)=files{
                    label.line.original-switch{
                        span.grow{strong{"Delete original files"}
                            @if !available{small{"Some files are read-only, missing, changed or used elsewhere."}}
                        }
                        input type="checkbox" role="switch" name="originals" disabled[!available];
                    }
                }
                div.row.actions{
                    button.primary.danger{
                        span.normal{@if to.is_some(){"Move and delete library"}@else{"Delete library"}}
                        span.with-files{"Review deletion"}
                    }
                    a href=(BACK){"Cancel"}
                }
            }
        }
    })
}

fn uploads(c: &Connection, l: &Library) -> Api<Markup> {
    let files=c.query_row("SELECT coalesce(sum(json_array_length(i.tracks)),0) FROM uploaded_books b JOIN items i ON i.id=b.item WHERE i.library=?",[&l.id],|r|r.get::<_,i64>(0))?;
    Ok(
        html! {@if files>0{div.line{strong{"Delete uploaded files"}span{(count(files as usize,"file"))" after 24 hours"}}}},
    )
}

pub(super) fn erase(c: &Connection, key: &str, l: &Library, rev: &str) -> Api<Markup> {
    let folders = originals::folders(c, &l.id).map_err(|_| CONFLICT)?;
    let n = folders.iter().map(|(_, n)| n).sum::<usize>();
    Ok(html! {
       section.panel.library-review{
           h1{"Permanently delete "(count(n,"original file"))"?"}
           @for (path,num) in folders{div.line{strong{(path)}span{(count(num,"file"))}}}
           p{"This deletes "(l.name)" and its original files from disk. Pagehound backups don’t include those files."}
           (uploads(c,l)?)
           form method="post" action="/web/libraries"{
               (confirm(key,l,None,rev,"erase"))
               div.row.actions{button.primary.danger{"Delete library and "(count(n,"file"))}a href=(BACK){"Cancel"}}
           }
       }
    })
}
