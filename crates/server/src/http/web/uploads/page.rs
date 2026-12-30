use super::*;

fn initial(choices: &[Value], private: bool) -> Option<&Value> {
    if private {
        // A paused or revoked private destination must never silently
        // become the one remaining shared destination.
        return choices.iter().find(|l| l["visibility"] == "private");
    }
    let mut shared = choices.iter().filter(|l| l["visibility"] == "shared");
    match (shared.next(), shared.next()) {
        (Some(l), None) => Some(l),
        (None, None) => choices.first(),
        _ => None,
    }
}

pub(in crate::http::web) fn page(c: &Connection, u: &User, key: &str, scope: &str) -> Api<Markup> {
    compatible(c, u)?;
    let opts = libraries::options(c, u)?;
    // A lost response can be recovered after signing back in to the same
    // account. A different account or a restored catalog has a different key.
    let generation: i64 =
        c.query_row("SELECT generation FROM native_identity", [], |r| r.get(0))?;
    let resume = digest(&format!("upload:{generation}:{}", u.id));
    let libs = opts["destinations"].as_array().ok_or(FORBIDDEN)?;
    if libs.is_empty() {
        return Err(FORBIDDEN);
    }
    let has_private = libs.iter().any(|l| l["visibility"] == "private");
    let named = scope.strip_prefix("library:");
    let prefer_private = scope == "private" || (named.is_none() && opts["defaultPrivate"] == true);
    let selected = if let Some(id) = named {
        // The reader chose this library explicitly. Never substitute another destination.
        Some(
            libs.iter()
                .find(|l| l["visibility"] == "shared" && l["id"] == id)
                .ok_or(FORBIDDEN)?,
        )
    } else {
        initial(libs, prefer_private)
    };
    let choice = selected.and_then(|l| l["id"].as_str()).unwrap_or_default();
    let only = libs.len() == 1 && selected.is_some();
    let default_name = selected
        .and_then(|l| l["name"].as_str())
        .unwrap_or_default();
    let private = selected.is_some_and(|l| l["visibility"] == "private");
    let audience = if private {
        "".to_owned()
    } else if prefer_private && !has_private {
        "Private uploads are unavailable. Choose a library to share this book.".to_owned()
    } else if selected.is_some() {
        format!("Everyone in {default_name} can open this book.")
    } else {
        String::new()
    };
    Ok(html! {
        a.back href=(super::super::view::scoped("/library",scope)){"Library"}
        section.book-upload{
            h1{"Upload book"}
            p.upload-fallback{"Uploads require Pagehound’s web player and a browser with JavaScript and WebAssembly enabled."}
            div #book-upload data-csrf=(key) data-default=(choice) data-resume=(resume){
                div #upload-destination{
                    div #upload-fixed hidden[!only]{"Add to " strong #upload-fixed-name{(default_name)}}
                    label #upload-picker hidden[only]{"Add to"
                        select #upload-library autocomplete="off" aria-describedby="upload-audience"{
                            option value="" disabled selected[choice.is_empty()]{"Choose a library"}
                            @for lib in libs{
                                @let id=lib["id"].as_str().ok_or(FORBIDDEN)?;
                                option value=(id) selected[id==choice] data-visibility=(lib["visibility"].as_str().ok_or(FORBIDDEN)?){
                                    (lib["name"].as_str().ok_or(FORBIDDEN)?)
                                }
                            }
                        }
                    }
                    small #upload-audience{(audience)}
                    @if has_private && opts["quotaBytes"].is_i64(){
                        small #upload-usage hidden[!private]{(settings::policy::usage(c,&u.id)?)" in Private"}
                    }
                }
                div #pick-files{
                    label #book-drop{
                        svg width="40" height="40" viewBox="0 0 32 32" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" fill="none" aria-hidden="true"{path d="M16 21V3m-7 7 7-7 7 7M4 19v7a2 2 0 0 0 2 2h20a2 2 0 0 0 2-2v-7"{}}
                        strong{"Drop a book here"}span{"Choose files"}
                        input #book-files type="file" multiple accept=".epub,.m4b,.m4a,.mp3" aria-label="Choose book files";
                    }
                    p.muted{"EPUB up to 128 MiB. M4B, M4A or MP3 tracks up to 8 GiB."}
                }
                div #upload-review hidden{
                    label{"Title" input #upload-title required;}
                    label{"Author" input #upload-author;}
                }
                p #upload-status role="status" aria-live="polite" {}
                progress #upload-progress hidden max="100" value="0" aria-label="Upload progress"{}
                ol #upload-list aria-label="Files in reading order"{}
                div.row{
                    button.primary #send-book type="button" disabled{"Upload"}
                    button #cancel-book type="button" hidden{"Cancel upload"}
                }
                dialog.sheet #upload-match aria-labelledby="match-heading" aria-describedby="match-title match-author match-summary"{
                    h2 #match-heading{}
                    div.edition{
                        div.jacket #match-jacket{
                            div.lettering aria-hidden="true"{span #match-lettering{}}
                            img #match-image alt="";
                        }
                        div{h3 #match-title{}span.muted #match-author{}}
                    }
                    p #match-summary{}
                    div.row.actions{
                        button.primary #keep-book type="button" autofocus{"Keep private"}
                        button #share-book type="button"{}
                        button #back-book type="button" data-dismiss=""{"Back to review"}
                    }
                }
            }
        }
    })
}
