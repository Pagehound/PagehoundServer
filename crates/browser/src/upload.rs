use super::*;
use serde_json::{Value, json};
use std::{cell::RefCell, rc::Rc};
use web_sys::{AbortController, File, FileList};
const CHUNK: u64 = 8 << 20;
struct Transfer {
    form: Element,
    csrf: String,
    abort: AbortController,
    key: RefCell<String>,
}
thread_local! {
    static FILES:RefCell<Vec<File>>=const {RefCell::new(Vec::new())};
    static CURRENT:RefCell<Option<Rc<Transfer>>>=const{RefCell::new(None)};
}
fn text(id: &str, v: &str) {
    if let Some(node) = get(id) {
        node.set_text_content(Some(v))
    }
}
fn flag(id: &str, name: &str, enabled: bool) {
    if let Some(node) = get(id) {
        if enabled {
            set(&node, name, "")
        } else {
            clear(&node, name)
        }
    }
}
fn show(id: &str, yes: bool) {
    flag(id, "hidden", !yes)
}
fn listing(names: impl Iterator<Item = String>) {
    text("upload-list", "");
    if let Some(list) = get("upload-list") {
        for name in names {
            let li = doc().create_element("li").unwrap();
            li.set_text_content(Some(&name));
            let _ = list.append_child(&li);
        }
    }
}
fn select(list: FileList) {
    if CURRENT.with_borrow(Option::is_some) {
        return;
    }
    let files: Vec<_> = (0..list.length().min(513))
        .filter_map(|n| list.get(n))
        .collect();
    let total = files.iter().map(|f| f.size() as u64).sum::<u64>();
    let error = if files.is_empty() {
        Some("Choose files to upload.")
    } else if files.len() > 512
        || files.iter().any(|f| {
            f.size() == 0.
                || !matches!(
                    f.name().to_lowercase().rsplit('.').next(),
                    Some("mp3" | "m4b" | "m4a" | "epub")
                )
                || files.len() > 1 && !f.name().to_lowercase().ends_with(".mp3")
        })
    {
        Some("Choose one EPUB, M4B or M4A, or one set of up to 512 MP3 tracks.")
    } else if total > 8 << 30
        || (files[0].name().to_lowercase().ends_with(".epub") && total > 128 << 20)
    {
        Some("Choose a smaller book. EPUBs can be up to 128 MiB and audiobooks up to 8 GiB.")
    } else {
        None
    };
    flag("send-book", "disabled", error.is_some());
    listing(files.iter().map(File::name));
    text("send-book", "Upload");
    text(
        "upload-status",
        error.unwrap_or(&format!(
            "{} selected · {:.1} MiB",
            if files.len() == 1 {
                "1 file".into()
            } else {
                format!("{} tracks", files.len())
            },
            total as f64 / 1048576.
        )),
    );
    FILES.with_borrow_mut(|v| *v = files);
}
fn reset(msg: &str) {
    show("pick-files", true);
    show("upload-progress", false);
    show("upload-review", false);
    show("cancel-book", false);
    flag("upload-library", "disabled", false);
    flag("send-book", "disabled", FILES.with_borrow(Vec::is_empty));
    text("send-book", "Try again");
    text("upload-status", msg);
}
fn release() {
    if let Some(t) = CURRENT.with_borrow_mut(Option::take) {
        t.abort.abort();
        cancel(&t);
    }
}
fn cancel(t: &Transfer) {
    let key = t.key.borrow().clone();
    if !key.is_empty() {
        let init = RequestInit::new();
        init.set_method("POST");
        let headers = web_sys::Headers::new().unwrap();
        let _ = headers.set("x-pagehound-csrf", &t.csrf);
        init.set_headers(&headers);
        let _ = js_sys::Reflect::set(&init, &"keepalive".into(), &JsValue::TRUE);
        let promise = win().fetch_with_str_and_init(&format!("/web/uploads/{key}/cancel"), &init);
        spawn_local(async move {
            let _ = JsFuture::from(promise).await;
        })
    }
}
pub(super) fn leave() {
    release();
    FILES.with_borrow_mut(Vec::clear);
}
type Outcome = Result<Value, &'static str>;
const NETWORK: &str = "Connection interrupted. Check your network and try again.";
impl Transfer {
    async fn post(&self, suffix: &str, body: JsValue) -> Outcome {
        let init = RequestInit::new();
        init.set_method("POST");
        let headers = web_sys::Headers::new().unwrap();
        let _ = headers.set("x-pagehound-csrf", &self.csrf);
        let _ = headers.set(
            "Content-Type",
            if body.is_string() {
                "application/json"
            } else {
                "application/octet-stream"
            },
        );
        init.set_headers(&headers);
        // Wait for the allocated ID even if Cancel arrives during creation.
        // Otherwise the server has no way to identify the abandoned draft.
        if !suffix.is_empty() {
            init.set_signal(Some(&self.abort.signal()));
        }
        init.set_body(&body);
        let key = self.key.borrow().clone();
        let path = if key.is_empty() {
            "/web/uploads".into()
        } else {
            format!("/web/uploads/{key}/{suffix}")
        };
        let r: Response = JsFuture::from(win().fetch_with_str_and_init(&path, &init))
            .await
            .map_err(|_| NETWORK)?
            .unchecked_into();
        if !r.ok() {
            return Err(match r.status() {
                401 | 403 => {
                    "Sign in again or ask an administrator for upload access to this library."
                }
                404 => "This upload expired. Select your files and try again.",
                409 => {
                    "This edition is already in your library, or the upload was interrupted. Check the library before trying again."
                }
                422 => {
                    "Pagehound couldn’t open this book. Check the audio format or choose an EPUB with readable text."
                }
                406 => {
                    "The MP3 tracks have different albums or authors. Choose tracks from a single audiobook."
                }
                424 => {
                    "Check the MP3 track numbers. Include every disc and every track, starting at 1."
                }
                429 => {
                    "Another upload is in progress. Finish it or wait for it to expire before trying again."
                }
                507 => "The server needs more free storage before it can accept this book.",
                _ => "Check file sizes and names. Choose one complete book at a time.",
            });
        }
        if r.status() == 204 {
            return Ok(Value::Null);
        }
        let v = JsFuture::from(r.text().map_err(|_| NETWORK)?)
            .await
            .map_err(|_| NETWORK)?;
        serde_json::from_str(&v.as_string().unwrap_or_default()).map_err(|_| NETWORK)
    }
    async fn transfer(&self, files: Vec<File>, library: String) -> Outcome {
        let sizes: Vec<_> = files
            .iter()
            .map(|f| json!({"name":f.name(),"size":f.size() as u64}))
            .collect();
        let total = files.iter().map(|f| f.size() as u64).sum::<u64>();
        let resp = self
            .post(
                "",
                json!({"files":sizes,"library":library}).to_string().into(),
            )
            .await?;
        self.key.replace(resp["id"].as_str().ok_or(NETWORK)?.into());
        if self.abort.signal().aborted() {
            cancel(self);
            return Err(NETWORK);
        }
        let mut sent = 0;
        for file in files {
            let mut pos = 0;
            let size = file.size() as u64;
            while pos < size {
                let end = (pos + CHUNK).min(size);
                let slice = file
                    .slice_with_f64_and_f64(pos as f64, end as f64)
                    .map_err(|_| "Couldn’t read the selected file.")?;
                self.post(&format!("chunk/{sent}"), slice.into()).await?;
                sent += end - pos;
                pos = end;
                if self.abort.signal().aborted() {
                    return Err(NETWORK);
                }
                let percent = sent * 100 / total;
                if let Some(p) = get("upload-progress") {
                    set(&p, "value", &percent.to_string())
                }
                text(
                    "upload-status",
                    &format!(
                        "Uploading · {percent}% · {:.1} of {:.1} MiB",
                        sent as f64 / 1048576.,
                        total as f64 / 1048576.
                    ),
                );
            }
        }
        text("upload-status", "Checking the book and chapter order…");
        self.post("check", JsValue::NULL).await
    }
}
fn action() {
    let Some(form) = get("book-upload") else {
        return;
    };
    if let Some(t) = CURRENT.with_borrow(Clone::clone) {
        let val = |id| {
            get(id)
                .unwrap()
                .unchecked_into::<HtmlInputElement>()
                .value()
        };
        let title = val("upload-title");
        if title.trim().is_empty() {
            text("upload-status", "Enter a book title.");
            return;
        }
        let info = json!({"title":title,"author":val("upload-author"),"restoring":get("upload-title").unwrap().has_attribute("readonly")});
        flag("send-book", "disabled", true);
        show("cancel-book", false);
        text("upload-status", "Adding to your library…");
        spawn_local(async move {
            let result = t.post("publish", info.to_string().into()).await;
            if !t.form.is_connected() || t.abort.signal().aborted() {
                return;
            }
            match result {
                Ok(v) => {
                    CURRENT.with_borrow_mut(Option::take);
                    visit(
                        format!("/book/{}", v["item"].as_str().unwrap_or_default()),
                        true,
                    )
                }
                Err(msg) => {
                    release();
                    reset(msg)
                }
            }
        });
        return;
    }
    let lib = get("upload-library")
        .unwrap()
        .unchecked_into::<HtmlSelectElement>()
        .value();
    if lib.is_empty() {
        text("upload-status", "Choose a library for this book.");
        return;
    }
    let files = FILES.with_borrow(Clone::clone);
    if files.is_empty() {
        return;
    }
    let t = Rc::new(Transfer {
        csrf: attr(&form, "data-csrf"),
        form,
        key: RefCell::new(String::new()),
        abort: AbortController::new().unwrap(),
    });
    CURRENT.with_borrow_mut(|current| *current = Some(t.clone()));
    show("pick-files", false);
    show("cancel-book", true);
    show("upload-progress", true);
    set(&get("upload-progress").unwrap(), "value", "0");
    flag("send-book", "disabled", true);
    flag("upload-library", "disabled", true);
    text("upload-status", "Uploading · 0%");
    spawn_local(async move {
        let result = t.transfer(files, lib).await;
        if !t.form.is_connected() || t.abort.signal().aborted() {
            return;
        }
        match result {
            Err(msg) => {
                release();
                reset(msg)
            }
            Ok(v) => {
                let restoring = v["restoring"] == true;
                for k in ["title", "author"] {
                    flag(&format!("upload-{k}"), "readonly", restoring);
                    get(&format!("upload-{k}"))
                        .unwrap()
                        .unchecked_into::<HtmlInputElement>()
                        .set_value(v[k].as_str().unwrap_or_default())
                }
                let list = v["files"].as_array().unwrap();
                listing(list.iter().filter_map(|s| s.as_str().map(String::from)));
                text(
                    "upload-status",
                    if restoring {
                        "This book was missing. Restoring it keeps the original details, bookmarks and progress."
                    } else if list.len() > 1 {
                        "Check the chapter order before adding this audiobook."
                    } else {
                        "Ready to add to your library."
                    },
                );
                show("upload-progress", false);
                show("upload-review", true);
                flag("send-book", "disabled", false);
                text(
                    "send-book",
                    if restoring {
                        "Restore book"
                    } else {
                        "Add to library"
                    },
                );
            }
        }
    });
}
pub(super) fn bind() {
    on(&doc(), "change", |e| {
        if let Some(t) = target(&e)
            && t.id() == "book-files"
            && let Some(list) = t.unchecked_into::<HtmlInputElement>().files()
        {
            select(list)
        }
    });
    for k in ["dragover", "drop"] {
        on(&doc(), k, move |e| {
            if get("book-upload").is_none() {
                return;
            }
            e.prevent_default();
            if k == "drop"
                && let Ok(ev) = e.dyn_into::<web_sys::DragEvent>()
                && let Some(data) = ev.data_transfer()
                && let Some(list) = data.files()
            {
                select(list)
            }
        })
    }
    on(&doc(), "click", |ev| {
        if let Some(t) = target(&ev) {
            match t.id().as_str() {
                "send-book" => action(),
                "cancel-book" => {
                    release();
                    reset("Upload canceled. Nothing was added.")
                }
                _ => {}
            }
        }
    });
    on(&win(), "pagehide", |_| {
        if get("book-upload").is_some() {
            leave();
            reset("Choose files to start an upload.")
        }
    });
}
