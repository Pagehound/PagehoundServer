//! Keep the text controls scoped to the active reader, including read-along.
use super::*;

fn saved(name: &str) -> Option<String> {
    win()
        .local_storage()
        .ok()??
        .get_item(&format!("ph-{name}"))
        .ok()?
}

fn apply(reader: &Element, key: &str, value: &str, persist: bool) {
    if key == "size" {
        let Some(input) = get("size").and_then(|e| e.dyn_into::<HtmlInputElement>().ok()) else {
            return;
        };
        // Previously saved sizes were named presets. Keep their nearest pixel sizes.
        let px = match value {
            "regular" => 22,
            "large" => 25,
            "larger" => 31,
            _ => value.parse::<i32>().unwrap_or(22).clamp(10, 32),
        };
        input.set_value_as_number(px as f64);
        if let Some(el) = reader.dyn_ref::<web_sys::HtmlElement>() {
            let _ = el.style().set_property("--text-size", &format!("{px}px"));
        }
        if let Some(label) = get("size-value") {
            label.set_text_content(Some(&format!("{px} px")));
        }
        each(".pointsize button", |b| {
            if (px == 10 && attr(&b, "data-step") == "-1")
                || (px == 32 && attr(&b, "data-step") == "1")
            {
                set(&b, "disabled", "");
            } else {
                clear(&b, "disabled");
            }
        });
    } else {
        set(reader, &format!("data-{key}"), value);
    }
    if persist && let Ok(Some(s)) = win().local_storage() {
        let _ = s.set_item(&format!("ph-{key}"), value);
    }
}

pub(super) fn restore() {
    let Some(reader) = get("reader") else { return };
    if let Some(el) = reader.dyn_ref::<web_sys::HtmlElement>()
        && let Some(face) = reader.get_attribute("data-publisher")
    {
        let _ = el.style().set_property("--book-face", &face);
    }
    apply(
        &reader,
        "size",
        saved("size").as_deref().unwrap_or("regular"),
        false,
    );
    for key in ["face", "spacing", "measure"] {
        let Some(choice) = saved(key) else { continue };
        each(&format!(".typography input[name={key}]"), |el| {
            let field = el.unchecked_into::<HtmlInputElement>();
            if field.value() == choice {
                field.set_checked(true);
                apply(&reader, key, &choice, false);
            }
        })
    }
}

pub(super) fn change(target: &Element) {
    if let Some(reader) = get("reader")
        && let Some(field) = target.dyn_ref::<HtmlInputElement>()
    {
        if field.id() == "size" {
            apply(&reader, "size", &field.value(), true);
        } else if field.checked() && matches!(field.name().as_str(), "face" | "spacing" | "measure")
        {
            apply(&reader, &field.name(), &field.value(), true);
        }
    }
}

pub(super) fn step(button: &Element) -> bool {
    if !button.has_attribute("data-step") {
        return false;
    }
    if let Some(size) = get("size").and_then(|el| el.dyn_into::<HtmlInputElement>().ok()) {
        size.set_value_as_number(size.value_as_number() + num(button, "data-step"));
        change(&size);
    }
    true
}
