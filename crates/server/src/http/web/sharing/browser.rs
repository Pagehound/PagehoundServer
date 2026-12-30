use super::*;

pub(in crate::http::web) fn web_routes() -> Router<App> {
    Router::new()
        .route("/sharing", get(open))
        .route("/web/sharing/cover/{item}", get(web_cover))
        .route("/web/sharing/confirm", post(submit))
        .layer(DefaultBodyLimit::max(16 * 1024))
}

fn format_name(ed: &Book) -> &'static str {
    if ed.kind == "epub" {
        "ebook"
    } else {
        "audiobook"
    }
}

// Book pages dispatch on the original URI path, including UUID hyphens.
fn book_link(item: &str) -> String {
    format!("/book/{}", enc(item).replace("%2D", "-"))
}

fn path(action: Action, item: &str) -> String {
    format!("/sharing?action={}&item={}", action.code(), enc(item))
}

pub(in crate::http::web) fn series_action(c: &Connection, u: &User, series: &str) -> Api<Markup> {
    if !series.is_empty()
        && libraries::capable(c, u)?
        && libraries::enabled(c)?
        && rights(c, u)?.upload
        && c.prepare("SELECT 1 FROM grants WHERE user=?")?
            .exists([&u.id])?
        && !review::in_series(c, u, series)?.is_empty()
    {
        return Ok(html! {
            a.upload-link href=(format!("/sharing?action=share&series={}",enc(series))){"Share series"}
        });
    }
    Ok(html! {})
}

pub(in crate::http::web) fn book_actions(
    c: &Connection,
    u: &User,
    choices: &[Book],
) -> Api<Markup> {
    Ok(html! {
        @for ed in choices {
            @if actions(c,u,&ed.id)?.contains(&"share") {
                a.line href=(path(Action::Share,&ed.id)){"Share "(format_name(ed))}
            }
        }
    })
}

pub(in crate::http::web) fn edition_actions(c: &Connection, u: &User, ed: &Book) -> Api<Markup> {
    let allowed = actions(c, u, &ed.id)?;
    Ok(html! {
        @if allowed.contains(&"share"){
            a.line href=(path(Action::Share,&ed.id)){"Share "(format_name(ed))}
        }
        @if allowed.contains(&"move_back"){
            a.line href=(path(Action::MoveBack,&ed.id)){"Move "(format_name(ed))" back to Private"}
        }
        @if allowed.contains(&"withdraw"){
            a.line href=(path(Action::Withdraw,&ed.id)){"Withdraw "(format_name(ed))" from "(review::shared_name(c,u,&ed.library)?)}
        }
        @if allowed.contains(&"delete_private"){
            a.line href=(path(Action::DeletePrivate,&ed.id)){"Delete "(format_name(ed))" from Private"}
        }
    })
}

async fn web_cover(State(s): State<App>, h: HeaderMap, Path(item): Path<String>) -> Api<Response> {
    let _slot = s.image_slot().await?;
    let b = request(&s, cookie(&h).ok_or(DENIED)?, false, move |c, u, _| {
        original(c, u, &item)
    })
    .await?;
    media::render_cover(&s, b).await
}

fn row(ed: &Edition, share: bool, name: &str) -> Markup {
    let audio = ed.kind == "audio";
    html! {
        div.line {
            div.edition aria-hidden="true"{
                @if share {
                    div.jacket.square[audio]{
                        div.lettering{span{(ed.title)}}
                        img src=(format!("/web/sharing/cover/{}",enc(&ed.item))) loading="lazy" alt="";
                    }
                } @else {
                    (view::jacket_art(&ed.item,&ed.title,&ed.author,audio,false))
                }
            }
            div.grow{
                h3{(ed.title)}
                @if !ed.author.is_empty(){span{(ed.author)}}
                small{(if audio{"Audiobook"}else{"Ebook"})}
                @let series=&ed.metadata["series"][0];
                @if let Some(name)=series["name"].as_str(){
                    small{(name) @if let Some(n)=series["sequence"].as_str(){" " (n)}}
                }
                @if let Some(text)=ed.metadata["translator"].as_str(){small{"Translated by "(text)}}
                @if ed.metadata["abridged"]==true {small{"Abridged"}}
                @if ed.status=="duplicate" {
                    small{"Already in "(name)}
                    @if let Some(existing)=&ed.existing{
                        a href=(book_link(existing)){"Open shared edition"}
                    }
                } @else if ed.status=="missing" {
                    small{(name)" has this edition, but its file is missing."}
                }
            }
        }
    }
}

fn review_page(review: &Review, key: &str, back: &str, choose_url: Option<String>) -> Markup {
    let withdrawal = format!("Withdraw from {}?", review.name);
    let (title, button) = match review.action {
        Action::Share => ("Review sharing", format!("Share with {}", review.name)),
        Action::MoveBack => ("Move back to Private?", "Move back to Private".into()),
        Action::Withdraw => (
            withdrawal.as_str(),
            format!("Withdraw from {}", review.name),
        ),
        Action::DeletePrivate => ("Delete from Private?", "Delete from Private".into()),
    };
    html! {
        section.panel.sharing-review{
            h1{(title)}
            @for ready in [true,false] {
                @for ed in review.editions.iter().filter(|e| (e.status == "ready") == ready) {
                    (row(ed,review.action==Action::Share,&review.name))
                }
            }
            @if let Some(url)=choose_url {
                a.destination href=(url){"Change library"}
            }
            @if review.can_confirm {
                p #impact{(review.message)}
                form.row.actions method="post" action="/web/sharing/confirm"{
                    (field("csrf",key))(field("decisionId",&review.decision_id))
                    (field("operationId",&id()))(field("library",&review.library))
                    button.primary type="submit" name="action" value=(review.action.code()) aria-describedby="impact"{(button)}
                    a.primary.secondary href=(back){"Cancel"}
                }
            } @else {
                div.row.actions{a.primary.secondary href=(back){"Close"}}
            }
        }
    }
}

fn picker_url(f: &Selection) -> String {
    if f.series.is_empty() {
        path(Action::Share, &f.item)
    } else {
        format!("/sharing?action=share&series={}", enc(&f.series))
    }
}

fn choose(c: &Connection, u: &User, f: &mut Selection, back: &str) -> Api<Option<Markup>> {
    let options = libraries::destinations(c, u)?;
    let shared = options
        .as_array()
        .ok_or(FORBIDDEN)?
        .iter()
        .filter(|lib| lib["visibility"] == "shared")
        .collect::<Vec<_>>();
    match shared.as_slice() {
        [] => Err(FORBIDDEN),
        [only] => {
            f.library = only["id"].as_str().ok_or(FORBIDDEN)?.into();
            Ok(None)
        }
        _ => {
            let url = picker_url(f);
            Ok(Some(html! {
                section.panel{
                    h1{"Choose a shared library"}
                    @for lib in shared {
                        @let id=lib["id"].as_str().ok_or(FORBIDDEN)?;
                        a.line href=(format!("{url}&library={}",enc(id))){(lib["name"].as_str().ok_or(FORBIDDEN)?)}
                    }
                    p{a href=(back){"Cancel"}}
                }
            }))
        }
    }
}

async fn open(State(s): State<App>, h: HeaderMap, Query(mut f): Query<Selection>) -> Api<Response> {
    // GET may cache a short-lived review. Only an explicit CSRF-checked POST
    // with the matching submit button can modify a book or its visibility.
    let raw = cookie(&h).ok_or(DENIED)?;
    let result = request(&s,raw,true,move |c,u,key|{
        require_scope(c,u)?;
        if !f.items.is_empty() || (f.item.is_empty()==f.series.is_empty()) {
            return Err(BAD);
        }
        let back = if f.series.is_empty() {
            book_link(&f.item)
        } else {
            format!("/library?series={}",enc(&f.series))
        };
        let body = if f.action==Action::Share && f.library.is_empty()
            && let Some(picker)=choose(c,u,&mut f,&back)? {
            picker
        } else {
            match preview(c,u,&f) {
                Ok(review) => {
                    let choose_url = if f.action==Action::Share && libraries::destinations(c,u)?
                        .as_array().ok_or(FORBIDDEN)?.iter().filter(|lib| lib["visibility"]=="shared").nth(1).is_some() {
                        Some(picker_url(&f))
                    } else { None };
                    review_page(&review,key,&back,choose_url)
                },
                Err(Error(code @ (Code::PAYLOAD_TOO_LARGE|Code::CONFLICT|Code::FORBIDDEN)))
                    if f.action==Action::MoveBack && actions(c,u,&f.item)?.contains(&"withdraw") => {
                    let reason = match code {
                        Code::PAYLOAD_TOO_LARGE => "There isn’t enough room in Private. Free up space and try again.",
                        Code::CONFLICT => "A copy of this edition already exists in Private.",
                        _ => "Private uploads aren’t available for your account.",
                    };
                    html!{section.panel{
                        h1{"Can’t move this edition"}
                        p role="alert"{(reason)}
                        @let library=book(c,&u.id,&f.item)?.library;
                        div.row.actions{
                            a.primary.secondary href=(path(Action::Withdraw,&f.item)){"Withdraw from "(review::shared_name(c,u,&library)?)}
                            a.primary.secondary href=(back){"Cancel"}
                        }
                    }}
                }
                Err(e) => return Err(e),
            }
        };
        view::shell(c,u,key,"/sharing",&Options::default(),if f.action==Action::Share{"Review sharing"}else{"Manage editions"},body)
    }).await;
    respond(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Submit {
    csrf: String,
    action: Action,
    library: String,
    decision_id: String,
    operation_id: String,
}

async fn submit(State(s): State<App>, h: HeaderMap, Form(f): Form<Submit>) -> Api<Response> {
    let raw = validate(&s, &h, &f.csrf)?;
    let result = request(&s, raw, true, move |c, u, key| {
        let outcome = confirm(
            c,
            u,
            &Confirmation {
                action: f.action,
                library: f.library,
                decision_id: f.decision_id,
                operation_id: f.operation_id,
            },
        )?;
        let title = match outcome.action {
            Action::Share => "Shared",
            Action::MoveBack => "Moved back to Private",
            Action::Withdraw => "Withdrawn from the shared library",
            Action::DeletePrivate => "Deleted from Private",
        };
        let body = html! {section.panel.sharing-review{
            h1{(title)}
            @if !outcome.action.retires() && let [item]=outcome.items.as_slice() {
                p{a href=(book_link(item)){"Open book"}}
            }
            a href="/library"{"Back to library"}
        }};
        view::shell(c, u, key, "/sharing", &Options::default(), title, body)
    })
    .await;
    respond(result)
}

fn respond(result: Api<Response>) -> Api<Response> {
    let Err(Error(code)) = result else {
        return result;
    };
    let reason = match code {
        Code::GONE => "This review expired. Open the book or series to review it again.",
        Code::CONFLICT => "The selection changed. Review the current editions before trying again.",
        Code::PAYLOAD_TOO_LARGE => {
            "There isn’t enough room in Private. Free up space or review withdrawal instead."
        }
        Code::NOT_FOUND | Code::FORBIDDEN => {
            "This edition or library is no longer available to you."
        }
        _ => return Err(Error(code)),
    };
    Ok((
        code,
        document(
            "Review needed",
            html! {main.message{
                h1{"Review needed"}p role="alert"{(reason)}
                a href="/library"{"Back to library"}
            }},
            false,
        ),
    )
        .into_response())
}
