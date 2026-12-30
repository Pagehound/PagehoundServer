//! Keep the staged bytes while editing the destination and details. Nothing
//! in a dialog close, network retry or default submit may choose a larger audience.
use super::*;
use web_sys::HtmlDialogElement;

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn picker() -> HtmlSelectElement {
    get("upload-library").unwrap().unchecked_into()
}
fn input(name: &str) -> HtmlInputElement {
    get(name).unwrap().unchecked_into()
}
fn selected() -> Option<Element> {
    picker().query_selector("option:checked").ok().flatten()
}
fn name() -> String {
    selected()
        .and_then(|n| n.text_content())
        .unwrap_or_default()
}
fn private() -> bool {
    selected().is_some_and(|n| attr(&n, "data-visibility") == "private")
}
fn dialog() -> HtmlDialogElement {
    get("upload-match").unwrap().unchecked_into()
}
fn lock(busy: bool) {
    for id in [
        "send-book",
        "upload-library",
        "upload-title",
        "upload-author",
    ] {
        flag(id, "disabled", busy);
    }
}
pub(super) fn set_library(library: &str) {
    picker().set_value(library);
    show("upload-usage", private());
    let audience = if picker().value().is_empty() {
        show("upload-fixed", false);
        show("upload-picker", true);
        String::new()
    } else if private() {
        String::new()
    } else {
        format!("Everyone in {} can open this book.", name())
    };
    text("upload-audience", &audience);
}

fn options(v: &Value) {
    if let Some(choices) = v["destinations"].as_array() {
        let select = picker();
        each("#upload-library option:not([value=''])", |e| e.remove());
        for choice in choices {
            let option = doc().create_element("option").unwrap();
            set(&option, "value", string(&choice["id"]));
            set(&option, "data-visibility", string(&choice["visibility"]));
            option.set_text_content(choice["name"].as_str());
            let _ = select.append_child(&option);
        }
        // A revoked destination always requires a new explicit choice.
        let fixed = choices.len() == 1 && !v["library"].is_null();
        show("upload-fixed", fixed);
        show("upload-picker", !fixed);
        if fixed {
            text("upload-fixed-name", string(&choices[0]["name"]));
        }
    }
    if v["destination"].is_object() {
        let destination = &v["destination"];
        each("#upload-library option", |option| {
            if attr(&option, "value") == destination["id"] {
                option.set_text_content(destination["name"].as_str());
                set(
                    &option,
                    "data-visibility",
                    string(&destination["visibility"]),
                );
                text("upload-fixed-name", string(&destination["name"]));
            }
        });
    }
    set_library(string(&v["library"]));
}

pub(super) fn display(t: &Transfer, v: Value, focus: bool) {
    options(&v);
    let restoring = v["restoring"] == true;
    let existing = v["existing"].is_object();
    for field in ["title", "author"] {
        let el = input(&format!("upload-{field}"));
        el.set_read_only(restoring);
        el.set_value(string(&v[field]));
    }
    let files = v["files"].as_array().unwrap();
    listing(files.iter().filter_map(|s| s.as_str().map(String::from)));
    show("pick-files", false);
    show("upload-progress", false);
    show("upload-destination", true);
    show("upload-review", !existing);
    show("cancel-book", true);
    text("cancel-book", "Cancel upload");
    lock(false);
    let (action, message) = if picker().value().is_empty() {
        flag("send-book", "disabled", true);
        ("Add book".into(), REVOKED.into())
    } else if existing {
        (
            "Open existing edition".into(),
            format!(
                "{} already has this edition of “{}”.",
                name(),
                string(&v["existing"]["title"])
            ),
        )
    } else if restoring {
        (
            format!("Restore in {}", name()),
            "Your bookmarks and progress stay in place.".into(),
        )
    } else {
        (
            format!("Add to {}", name()),
            if files.len() > 1 {
                "Check the track order.".into()
            } else {
                String::new()
            },
        )
    };
    text("upload-status", &message);
    text("send-book", &action);
    t.decision.replace(v);
    if focus {
        let target = if picker().value().is_empty() {
            "upload-library"
        } else if restoring || existing {
            "send-book"
        } else {
            "upload-title"
        };
        if let Some(node) = get(target) {
            let _ = node.unchecked_ref::<web_sys::HtmlElement>().focus();
        }
    }
}

fn prompt(v: &Value) {
    let matched = &v["match"];
    let name = string(&matched["name"]);
    let audio = matched["kind"] == "audio";
    let duplicate = matched["duplicate"] == true;
    let theirs = if audio { "audiobook" } else { "ebook" };
    let title = string(&matched["title"]);
    let heading = if duplicate {
        format!("{name} already has this {theirs}")
    } else {
        format!("{name} has the {theirs}")
    };
    text("match-heading", &heading);
    text("match-title", title);
    text("match-author", string(&matched["author"]));
    text("match-lettering", title);
    get("match-jacket")
        .unwrap()
        .set_class_name(if audio { "jacket square" } else { "jacket" });
    let image = get("match-image").unwrap();
    clear(&image, "hidden");
    set(
        &image,
        "src",
        &format!("/web/cover/{}", string(&matched["item"])),
    );
    if duplicate {
        text("match-summary", "");
        text("share-book", "Open shared edition");
    } else {
        let yours = if audio { "ebook" } else { "audiobook" };
        let summary = format!("Share your {yours} with everyone in {name}?");
        text("match-summary", &summary);
        text("share-book", &format!("Share with {name}"));
    }
    if dialog().show_modal().is_ok() {
        if match_entry()
            || win()
                .history()
                .and_then(|h| h.push_state_with_url(&"upload-match".into(), "", None))
                .is_ok()
        {
            set(&dialog(), "data-history", "review");
        }
        dialogs::focus(&get("keep-book").unwrap());
    } else {
        text(
            "upload-status",
            "This browser can’t show the sharing choice. Update your browser and try again.",
        );
    }
}

pub(super) fn choose(share: bool) {
    if !dialog().open() {
        return;
    }
    let Some(t) = CURRENT.with_borrow(Clone::clone) else {
        return;
    };
    let decision = t.decision.borrow().clone();
    if !decision["match"].is_object() {
        return;
    }
    let action = if !share {
        "keep_private"
    } else if decision["match"]["duplicate"] == true {
        "open_shared"
    } else {
        "share"
    };
    // Committing is not a dismissal. A late history.back() would
    // race a fast response and take the reader away from the new book.
    if dialog().has_attribute("data-history") {
        set(&dialog(), "data-history", "consumed");
    }
    dialog().close();
    commit(t, &decision, action);
}

pub(super) fn change_destination() {
    set_library(&picker().value());
    if let Some(t) = CURRENT.with_borrow(Clone::clone)
        && t.pending.borrow().is_null()
    {
        review(t, false)
    }
}

pub(super) fn confirm(t: Rc<Transfer>) {
    let pending = t.pending.borrow().clone();
    if !pending.is_null() {
        check_result(t, pending);
        return;
    }
    if t.decision.borrow()["library"] != picker().value() {
        // A failed change cannot leave a stale button authorizing a
        // different destination, even when the connection comes back.
        review(t, false);
        return;
    }
    let existing = t.decision.borrow()["existing"]["item"]
        .as_str()
        .map(str::to_string);
    if let Some(item) = existing {
        release();
        visit(format!("/book/{item}"), true);
        return;
    }
    review(t, true);
}

fn review(t: Rc<Transfer>, submit: bool) {
    let library = picker().value();
    if library.is_empty() {
        text("upload-status", REVOKED);
        return;
    }
    let title = input("upload-title").value();
    if submit && title.trim().is_empty() {
        text("upload-status", "Enter a book title.");
        let _ = input("upload-title").focus();
        return;
    }
    let restoring = input("upload-title").read_only();
    let info = json!({"library":library,"title":title,"author":input("upload-author").value(),"restoring":restoring});
    let origin = doc().active_element();
    lock(true);
    if !submit {
        text("send-book", "Review destination");
    }
    text("upload-status", "Checking…");
    spawn_local(async move {
        let result = t.post("review", info.to_string().into()).await;
        if !t.live() {
            return;
        }
        match result {
            Err(msg) => failure(&t, msg).await,
            Ok(v) => {
                let changed = v["library"] != t.decision.borrow()["library"]
                    || (v["destination"].is_object()
                        && (v["destination"]["name"] != name()
                            || (v["destination"]["visibility"] == "private") != private()))
                    || v["restoring"] != restoring
                    || restoring && (v["title"] != info["title"] || v["author"] != info["author"]);
                if !submit || changed || v["existing"].is_object() {
                    display(&t, v, false);
                } else if v["match"].is_object() {
                    display(&t, v.clone(), false);
                    prompt(&v);
                } else {
                    t.decision.replace(v.clone());
                    commit(
                        t.clone(),
                        &v,
                        if private() { "keep_private" } else { "publish" },
                    );
                }
            }
        }
        if t.live() && !dialog().open() && t.pending.borrow().is_null() {
            restore_focus(origin.as_ref());
        }
    });
}

// A disabled control loses focus. Do not move it back if the reader has
// already moved on to a different enabled control during the request.
fn restore_focus(origin: Option<&Element>) {
    if doc()
        .active_element()
        .is_some_and(|node| node.tag_name() != "BODY")
    {
        return;
    }
    if let Some(node) = origin.filter(|node| {
        matches!(node.id().as_str(), "upload-library" | "send-book")
            && !node.has_attribute("disabled")
    }) {
        dialogs::focus(node);
    }
    if doc()
        .active_element()
        .is_none_or(|node| node.tag_name() == "BODY")
    {
        let next = if picker().value().is_empty() {
            "upload-library"
        } else {
            "send-book"
        };
        if let Some(node) = get(next) {
            dialogs::focus(&node);
        }
    }
}

async fn failure(t: &Transfer, msg: &str) {
    if msg == EXPIRED {
        release();
        reset(msg);
        return;
    }
    if msg == REVOKED {
        let checked = t.post("check", JsValue::NULL).await;
        if !t.live() {
            return;
        }
        if let Ok(mut v) = checked {
            if v["restoring"] == false && !input("upload-title").read_only() {
                v["title"] = json!(input("upload-title").value());
                v["author"] = json!(input("upload-author").value());
            }
            if v["library"] != picker().value() {
                v["library"] = Value::Null;
            }
            display(t, v, false);
        } else {
            release();
            reset("Upload access changed. Reload the page to check your permissions.");
            return;
        }
    } else {
        lock(false);
    }
    show("cancel-book", true);
    text("upload-status", msg);
    if picker().value().is_empty() {
        flag("send-book", "disabled", true);
    }
}

fn commit(t: Rc<Transfer>, v: &Value, action: &str) {
    // The server issues a fresh random decision ID on every review. A
    // separate namespace gives this browser a stable operation key for it.
    let operation = format!("web-{}", string(&v["decisionId"]));
    let f = json!({"title":v["title"],"author":v["author"],"library":v["library"],
        "restoring":v["restoring"],"decisionId":v["decisionId"],"operationId":operation,"action":action});
    lock(true);
    show("cancel-book", false);
    text(
        "upload-status",
        if action == "open_shared" {
            "Opening the shared edition…"
        } else {
            "Adding the book…"
        },
    );
    t.pending.replace(f.clone());
    remember(&t, &f);
    spawn_local(async move {
        let result = t.post("publish", f.to_string().into()).await;
        if !t.live() {
            return;
        }
        match result {
            Ok(v) => finish(&t, &v),
            Err(NETWORK) => uncertain(),
            Err(msg) => {
                forget(&t);
                failure(&t, msg).await;
                if t.live() {
                    restore_focus(None);
                }
            }
        }
    });
}

fn storage_key(t: &Element) -> String {
    format!("pagehound-upload-{}", attr(t, "data-resume"))
}
fn remember(t: &Transfer, f: &Value) {
    if let Ok(Some(storage)) = win().session_storage() {
        // Never save book titles, filenames, credentials or candidate details.
        let pending = json!({"draft":*t.key.borrow(),"operationId":f["operationId"]});
        let _ = storage.set_item(&storage_key(&t.form), &pending.to_string());
    }
}
fn forget(t: &Transfer) {
    t.pending.replace(Value::Null);
    if let Ok(Some(storage)) = win().session_storage() {
        let _ = storage.remove_item(&storage_key(&t.form));
    }
}
fn finish(t: &Transfer, v: &Value) {
    forget(t);
    CURRENT.with_borrow_mut(Option::take);
    let url = format!("/book/{}", string(&v["item"]));
    let replaced = match_entry()
        && win()
            .history()
            .and_then(|h| h.replace_state_with_url(&JsValue::NULL, "", Some(&url)))
            .is_ok();
    visit(url, !replaced);
}
fn uncertain() {
    lock(true);
    flag("send-book", "disabled", false);
    show("cancel-book", false);
    text("send-book", "Check upload");
    restore_focus(None);
    text(
        "upload-status",
        "Connection lost. The book may already be in your library.",
    );
}
fn check_result(t: Rc<Transfer>, pending: Value) {
    lock(true);
    show("cancel-book", false);
    text("upload-status", "Checking the last upload…");
    spawn_local(async move {
        let body = json!({"operationId":pending["operationId"]});
        let result = t.post("result", body.to_string().into()).await;
        if !t.live() {
            return;
        }
        match result {
            Ok(v) => finish(&t, &v),
            Err(NETWORK) => uncertain(),
            Err(EXPIRED)
                if pending["action"] == "keep_private" && pending["decisionId"].is_string() =>
            {
                // An explicit check can finish the same private choice. It
                // cannot change its destination or open a sharing prompt.
                commit(t, &pending, "keep_private");
            }
            Err(msg) => {
                forget(&t);
                if msg == EXPIRED && t.decision.borrow().is_object() {
                    lock(false);
                    show("cancel-book", true);
                    text("cancel-book", "Cancel upload");
                    text("send-book", &format!("Add to {}", name()));
                    text(
                        "upload-status",
                        "No upload was confirmed. Review the book before continuing.",
                    );
                } else {
                    release();
                    reset(if msg == EXPIRED {
                        "This upload was not confirmed. Check your library before uploading again."
                    } else {
                        msg
                    });
                }
            }
        }
    });
}
pub(super) fn resume() {
    if CURRENT.with_borrow(Option::is_some) {
        return;
    }
    let Some(form) = get("book-upload") else {
        return;
    };
    if let Ok(Some(storage)) = win().session_storage()
        && let Ok(Some(saved)) = storage.get_item(&storage_key(&form))
        && let Ok(pending) = serde_json::from_str::<Value>(&saved)
        && let Some(key) = pending["draft"]
            .as_str()
            .filter(|key| key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        let t = Transfer::new(form);
        t.key.replace(key.to_owned());
        t.pending.replace(pending.clone());
        show("pick-files", false);
        show("upload-destination", false);
        check_result(t, pending);
    }
}

pub(super) fn discard() {
    // The only safe next step for a disconnected publication is Check upload.
    if CURRENT.with_borrow(|v| v.as_ref().is_some_and(|t| !t.pending.borrow().is_null())) {
        return;
    }
    leave();
    for id in ["book-files", "upload-title", "upload-author"] {
        input(id).set_value("");
    }
    text("upload-list", "");
    if let Some(form) = get("book-upload") {
        set_library(&attr(&form, "data-default"));
    }
    reset("Upload canceled.");
    text("send-book", "Upload");
    let _ = input("book-files").focus();
}
