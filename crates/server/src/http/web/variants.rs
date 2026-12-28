//! Build the absent side of an imported color theme from its own three colors.
//! Only the original colors are stored. A later change to the algorithm can
//! therefore improve existing imports without overwriting an author's palette.
use super::themes::rgb;
type Lab = [f64; 3];
fn linear(v: u8) -> f64 {
    let x = f64::from(v) / 255.;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}
fn lab(hex: &str) -> Option<Lab> {
    let (s, _) = rgb(hex)?;
    let [r, g, b] = [1, 3, 5].map(|i| linear(u8::from_str_radix(&s[i..i + 2], 16).unwrap()));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    Some([
        0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    ])
}
fn hex([light, a, b]: Lab) -> String {
    let l = (light + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m = (light - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s = (light - 0.0894841775 * a - 1.291485548 * b).powi(3);
    let encode = |v: f64| {
        let x = if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        };
        (255. * x.clamp(0., 1.)).round() as u8
    };
    let r = encode(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s);
    let g = encode(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s);
    let b = encode(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s);
    format!("#{r:02x}{g:02x}{b:02x}")
}
fn companion([l, a, b]: Lab, dark: bool) -> Lab {
    let value = if dark {
        0.235 + 0.8 * (1. - l).max(0.).powf(0.75)
    } else {
        1. - ((l - 0.235) / 0.8).clamp(0., 1.).powf(4. / 3.)
    };
    [value.clamp(0., 0.97), a, b]
}
fn derive(sample: &str, dark: bool) -> Option<String> {
    let mut colors = sample.split_whitespace();
    let mut canvas = companion(lab(colors.next()?)?, dark);
    canvas[0] = if dark {
        canvas[0].min(0.32)
    } else {
        canvas[0].max(0.93)
    };
    let bg = hex(canvas);
    let (_, lum) = rgb(&bg)?;
    let readable = |[l, a, b]: Lab| {
        let end = if dark { 1. } else { 0. };
        for step in 0..=80 {
            let color = hex([l + (end - l) * f64::from(step) / 80., a, b]);
            let other = rgb(&color)?.1;
            if (lum.max(other) + 0.05) / (lum.min(other) + 0.05) >= 4.5 {
                return Some(color);
            }
        }
        Some(if dark { "#ffffff" } else { "#000000" }.into())
    };
    let fg = readable(companion(lab(colors.next()?)?, dark))?;
    let accent = readable(companion(lab(colors.next()?)?, dark))?;
    Some(format!("{bg} {fg} {accent}"))
}
pub(super) fn pair(light: &str, dark: &str) -> [String; 2] {
    [
        if light.is_empty() {
            derive(dark, false).unwrap_or_default()
        } else {
            light.into()
        },
        if dark.is_empty() {
            derive(light, true).unwrap_or_default()
        } else {
            dark.into()
        },
    ]
}
#[test]
fn native_colors_survive_and_generated_text_and_links_are_legible() {
    for (light, dark) in [
        ("#fffcfa #111826 #5f3199", ""),
        ("", "#091333 #ffffff #33eeff"),
        ("#b6b6b6 #000000 #001177", ""),
        ("", "#525252 #ffffff #ffeeff"),
    ] {
        let result = pair(light, dark);
        let idx = usize::from(dark.is_empty());
        assert_eq!(result[1 - idx], format!("{light}{dark}"));
        let mut colors = result[idx].split_whitespace().map(|s| rgb(s).unwrap().1);
        let bg = colors.next().unwrap();
        assert_eq!(bg < 0.18, idx == 1);
        assert_eq!(colors.clone().count(), 2);
        for v in colors {
            assert!((v.max(bg) + 0.05) / (v.min(bg) + 0.05) >= 4.5)
        }
    }
    assert_eq!(pair("original", "other"), ["original", "other"]);
}
