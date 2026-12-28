use super::*;
use js_sys::{Date, Intl::DateTimeFormat};
use serde_json::Value;

fn daylight() -> (bool, String) {
    // Public-domain reference coordinates from IANA zone.tab and its aliases.
    let zones: Value = serde_json::from_str(include_str!("zones.json")).unwrap();
    let options =
        DateTimeFormat::new(&js_sys::Array::new(), &js_sys::Object::new()).resolved_options();
    let zone = js_sys::Reflect::get(&options, &"timeZone".into())
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let now = Date::new_0();
    let minute = now.get_hours() * 60 + now.get_minutes();
    let Some(lat) = zones[&zone][0].as_f64() else {
        return (
            !(360..1080).contains(&minute),
            "Using 6 am and 6 pm in your current time zone.".into(),
        );
    };
    let lng = zones[&zone][1].as_f64().unwrap();
    let y = now.get_full_year();
    let jan = Date::new_with_year_month_day(y, 0, 1);
    let n = ((now.get_time() - jan.get_time()) / 86400000.).floor();
    let a = n * std::f64::consts::TAU
        / if Date::new_with_year_month_day(y, 1, 29).get_month() == 1 {
            366.
        } else {
            365.
        };
    let lat = lat.to_radians();
    let e = 229.18
        * (0.000075 + 0.001868 * a.cos()
            - 0.032077 * a.sin()
            - 0.014615 * (2. * a).cos()
            - 0.040849 * (2. * a).sin());
    let d = 0.006918 - 0.399912 * a.cos() + 0.070257 * a.sin() - 0.006758 * (2. * a).cos()
        + 0.000907 * (2. * a).sin()
        - 0.002697 * (3. * a).cos()
        + 0.00148 * (3. * a).sin();
    let angle = (90.833_f64.to_radians().cos() - lat.sin() * d.sin()) / (lat.cos() * d.cos());
    if angle.abs() >= 1. {
        return (
            angle > 0.,
            format!(
                "{} all day in {zone}.",
                if angle > 0. { "Dark" } else { "Light" }
            ),
        );
    }
    let noon = 720. - 4. * lng - e - now.get_timezone_offset();
    let span = angle.acos().to_degrees() * 4.;
    let wrap = |t: f64| t.round().rem_euclid(1440.) as u32;
    let (rise, set) = (wrap(noon - span), wrap(noon + span));
    let show = |t: u32| {
        format!(
            "{}:{:02} {}",
            (t / 60 + 11) % 12 + 1,
            t % 60,
            if t >= 720 { "pm" } else { "am" }
        )
    };
    (
        if rise < set {
            minute < rise || minute >= set
        } else {
            minute < rise && minute >= set
        },
        format!(
            "Estimated for {} · Sunrise {} · Sunset {}. No location access needed.",
            zone.replace('_', " "),
            show(rise),
            show(set)
        ),
    )
}
fn apply(el: Element, sample: &str) {
    let Some(e) = el.dyn_ref::<web_sys::HtmlElement>() else {
        return;
    };
    let mut colors = sample.split_whitespace();
    for k in ["--custom-bg", "--custom-text", "--custom-accent"] {
        if let Some(color) = colors.next() {
            let _ = e.style().set_property(k, color);
        } else {
            let _ = e.style().remove_property(k);
        }
    }
}
pub(super) fn update() {
    let Some(view) = get("view") else { return };
    let choice = |name: &str, field: &str| {
        if let Some(v) = selected(name) {
            return v;
        }
        get(name)
            .filter(|_| get("mode").is_some())
            .and_then(|el| el.dyn_into::<HtmlSelectElement>().ok())
            .map(|sel| sel.value())
            .unwrap_or_else(|| attr(&view, field))
    };
    let mode = choice("mode", "data-mode");
    let theme = choice("theme", "data-theme-id");
    let night = if selected("theme").is_some() {
        other_theme()
    } else {
        choice("night", "data-night")
    };
    let dark_theme = if night == "same" { &theme } else { &night };
    let dark = match mode.as_str() {
        "light" => false,
        "dark" => true,
        "day" => {
            let (dark, description) = daylight();
            // Only the estimated side of the day crosses a navigation. The
            // time zone and solar calculation remain on this device.
            if let Some(html) = doc().dyn_ref::<web_sys::HtmlDocument>() {
                let value = if dark { "dark" } else { "light" };
                let hint = format!("__Host-pagehound-day={value}");
                if !html
                    .cookie()
                    .unwrap_or_default()
                    .split(';')
                    .any(|s| s.trim() == hint)
                {
                    let _ = html.set_cookie(&format!("{hint}; Path=/; Secure; SameSite=Strict"));
                }
            }
            if let Some(e) = get("sunrise") {
                e.set_text_content(Some(&description))
            }
            if let Some(e) = get("daylight") {
                e.set_text_content(Some(&description))
            }
            dark
        }
        _ => win()
            .match_media("(prefers-color-scheme: dark)")
            .ok()
            .flatten()
            .is_some_and(|m| m.matches()),
    };
    for e in [get("daylight"), get("sunrise")].into_iter().flatten() {
        if mode == "day" {
            clear(&e, "hidden")
        } else {
            set(&e, "hidden", "")
        }
    }
    set(
        &root(),
        "data-theme",
        if mode == "contrast" {
            "contrast"
        } else if dark {
            "dark"
        } else {
            "light"
        },
    );
    if let Ok(palettes) = serde_json::from_str::<Value>(&attr(&view, "data-palettes")) {
        let sample = if mode == "contrast" {
            ""
        } else {
            palettes[if dark { dark_theme } else { &theme }][usize::from(dark)]
                .as_str()
                .unwrap_or("")
        };
        if sample.is_empty() {
            clear(&root(), "data-custom")
        } else {
            set(&root(), "data-custom", "")
        }
        apply(root(), sample);
        // Only release first-paint colors after their live replacements exist.
        if let Some(style) = get("initial-colors") {
            style.remove()
        }
    }
    // A user may have changed the native controls before WASM arrived.
    // Keep the editable fallback and submit all its values in that case.
    if let Some(form) = get("account-settings")
        && !form.has_attribute("data-controls")
    {
        let pending = theme != attr(&view, "data-theme-id")
            || night != attr(&view, "data-night")
            || mode != attr(&view, "data-mode");
        if pending {
            set(&form, "data-controls", "native");
        } else {
            set(&form, "data-controls", "dialogs");
            each("#account-settings input[name=page]", |el| {
                set(&el, "value", "reading")
            });
        }
    }
    if get("theme-name").is_some() {
        let label = |id: &str| {
            get(id)
                .and_then(|e| e.query_selector("option:checked").ok().flatten())
                .and_then(|e| e.text_content())
                .unwrap_or_default()
        };
        let mut title = label("theme");
        if night != "same" {
            title.push_str(&format!(" / {}", label("night")))
        }
        if let Some(el) = get("theme-name") {
            el.set_text_content(Some(&title))
        }
        if let Some(el) = get("style-name") {
            el.set_text_content(Some(&label("mode")))
        }
    }
    each("#theme-picker[open] [data-side]", |el| {
        let side = attr(&el, "data-side");
        let group = if side == "Dark" && night != "same" {
            "night"
        } else {
            "theme"
        };
        if let Ok(Some(input)) =
            doc().query_selector(&format!("#theme-picker input[name={group}]:checked"))
        {
            if let Ok(Some(name)) = el.query_selector(".preview-name") {
                name.set_text_content(Some(&attr(&input, "data-name")))
            }
            if let Ok(Some(note)) = el.query_selector("[data-auto-label]") {
                if attr(&input, "data-auto") == side {
                    clear(&note, "hidden")
                } else {
                    set(&note, "hidden", "")
                }
            }
            if let Some(label) = input.parent_element()
                && let Ok(Some(swatch)) = label.query_selector(&format!("[data-variant={side}]"))
            {
                apply(el, &attr(&swatch, "data-sample"));
            }
        }
    });
    each("[data-sample]:not([data-painted])", |el| {
        set(&el, "data-painted", "");
        apply(el.clone(), &attr(&el, "data-sample"))
    });
}
fn other_theme() -> String {
    if get("split-colors").is_some_and(|e| e.unchecked_ref::<HtmlInputElement>().checked()) {
        selected("night").unwrap_or_else(|| "same".into())
    } else {
        "same".into()
    }
}
pub(super) fn changed(t: &Element) {
    if t.id() == "split-colors"
        && t.unchecked_ref::<HtmlInputElement>().checked()
        && let Some(theme) = selected("theme")
    {
        each("#theme-picker input[name=night]", |el| {
            el.unchecked_ref::<HtmlInputElement>()
                .set_checked(attr(&el, "value") == theme)
        });
    }
    update()
}
fn selected(name: &str) -> Option<String> {
    doc()
        .query_selector(&format!("dialog.look[open] input[name={name}]:checked"))
        .ok()
        .flatten()
        .map(|e| attr(&e, "value"))
}
fn preference(name: &str) -> &'static str {
    match name {
        "theme" => "data-theme-id",
        "night" => "data-night",
        _ => "data-mode",
    }
}

const REVISION: &str = "data-appearance-revision";
const CHECKING: &str = "data-checking-appearance";
fn remember(view: &Element, revision: &str) {
    set(view, REVISION, revision);
    value("#account-settings input[name=appearanceRevision]", revision)
}

fn idle(view: &Element) -> bool {
    view.is_connected() && !doc().hidden() &&
        view.query_selector("dialog.look[open],.personal-look[aria-busy],#account-settings[data-controls=native]").ok().flatten().is_none()
}

fn sync(view: &Element, text: &str) -> Result<(), JsValue> {
    let page =
        web_sys::DomParser::new()?.parse_from_string(text, web_sys::SupportedType::TextHtml)?;
    let look = page
        .get_element_by_id("appearance-sync")
        .ok_or(JsValue::NULL)?;
    let revision = look.get_attribute(REVISION).ok_or(JsValue::NULL)?;
    // Keep the reader, player, unsaved settings and the admin default intact.
    for selector in [
        "#theme-picker",
        "#mode-picker",
        "#account-settings #theme",
        "#account-settings #night",
        "#account-settings #mode",
    ] {
        if let Some(old) = view.query_selector(selector)? {
            let fresh = page.get_element_by_id(&old.id()).ok_or(JsValue::NULL)?;
            old.replace_with_with_node_1(&fresh)?;
        }
    }
    for name in ["data-mode", "data-theme-id", "data-night", "data-palettes"] {
        set(view, name, &attr(&look, name))
    }
    remember(view, &revision);
    update();
    Ok(())
}

pub(super) fn refresh() {
    let Some(view) = get("view") else { return };
    let revision = attr(&view, REVISION);
    let now = Date::now();
    if revision.is_empty() || !idle(&view) || now - num(&view, CHECKING) < 45000. {
        return;
    }
    let stamp = now.to_string();
    set(&view, CHECKING, &stamp);
    let body = format!("csrf={}&revision={revision}", attr(&view, "data-csrf"));
    spawn_local(async move {
        let result = post_to("/web/appearance", &body).await;
        if attr(&view, CHECKING) != stamp {
            return;
        }
        clear(&view, CHECKING);
        if let Ok(text) = result
            && text != "same"
            && idle(&view)
            && attr(&view, REVISION) == revision
        {
            let _ = sync(&view, &text);
        }
    });
}

pub(super) fn closed() {
    update();
    if let Some(view) = get("view")
        && view.has_attribute("data-look-conflict")
    {
        clear(&view, "data-look-conflict");
        refresh()
    }
}
pub(super) fn open(d: &Element) {
    let Some(view) = get("view") else { return };
    if view
        .query_selector(".personal-look[aria-busy]")
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }
    clear(&view, CHECKING);
    if let Ok(Some(error)) = d.query_selector("[role=alert]") {
        set(&error, "hidden", "")
    }
    each(&format!("#{} input", d.id()), |input| {
        let name = attr(&input, "name");
        let night = attr(&view, "data-night");
        if input.id() == "split-colors" {
            input
                .unchecked_ref::<HtmlInputElement>()
                .set_checked(night != "same");
            return;
        }
        let saved = if name == "night" && night == "same" {
            attr(&view, "data-theme-id")
        } else {
            attr(&view, preference(&name))
        };
        input
            .unchecked_ref::<HtmlInputElement>()
            .set_checked(attr(&input, "value") == saved);
    });
    if d.unchecked_ref::<web_sys::HtmlDialogElement>()
        .show_modal()
        .is_ok()
    {
        update();
        if let Ok(Some(input)) = d.query_selector("input[type=radio]:checked") {
            dialogs::focus(&input);
            if let Ok(Some(list)) = input.closest(".theme-lists")
                && let Some(label) = input.parent_element()
            {
                let label = label.unchecked_ref::<web_sys::HtmlElement>();
                list.set_scroll_top((label.offset_top() - list.client_height() / 2).max(0));
            }
        }
    }
}

pub(super) fn save(form: &Element) {
    let name = attr(form, "data-choice");
    let (Some(view), Some(value), Ok(Some(d))) =
        (get("view"), selected(&name), form.closest("dialog.look"))
    else {
        return;
    };
    if form.has_attribute("aria-busy") {
        return;
    }
    set(form, "aria-busy", "true");
    let mut body = format!(
        "page=appearance&csrf={}&{name}={}",
        String::from(js_sys::encode_uri_component(&attr(&view, "data-csrf"))),
        String::from(js_sys::encode_uri_component(&value))
    );
    if let Some(rev) = view.get_attribute(REVISION) {
        body.push_str(&format!("&appearanceRevision={rev}"));
    }
    let night = other_theme();
    if name == "theme" {
        body.push_str(&format!(
            "&night={}",
            String::from(js_sys::encode_uri_component(&night))
        ))
    }
    let form = form.clone();
    spawn_local(async move {
        let result = post_to("/web/settings", &body).await;
        clear(&form, "aria-busy");
        if !view.is_connected() {
            return;
        }
        let reply = result.as_deref().unwrap_or_default();
        if reply == "saved" || reply.starts_with("saved:") {
            if let Some(rev) = reply.strip_prefix("saved:") {
                remember(&view, rev);
            }
            set(&view, preference(&name), &value);
            if name == "theme" {
                set(&view, "data-night", &night);
                if let Some(el) = get("night") {
                    el.unchecked_ref::<HtmlSelectElement>().set_value(&night)
                }
            }
            // Only Account has a personal style selector. Leave the server default alone.
            if get("mode").is_some()
                && let Some(el) = get(&name)
            {
                el.unchecked_ref::<HtmlSelectElement>().set_value(&value)
            }
            d.unchecked_ref::<web_sys::HtmlDialogElement>().close();
            update()
        } else if let Ok(Some(e)) = form.query_selector("[role=alert]") {
            let message = if reply == "conflict" {
                set(&view, "data-look-conflict", "");
                if !d.has_attribute("open") {
                    closed()
                }
                "Your appearance changed elsewhere. Close this window to load the latest choices."
            } else {
                "Couldn’t save your choice. Check your connection and try again."
            };
            e.set_text_content(Some(message));
            clear(&e, "hidden")
        }
    });
}
