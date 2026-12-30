//! Shared policy and byte accounting for the browser and native management forms.
use super::*;

const UNITS: [(&str, i64); 5] = [
    ("TB", 1_000_000_000_000),
    ("GB", 1_000_000_000),
    ("MB", 1_000_000),
    ("KB", 1_000),
    ("B", 1),
];

// Use exact integers for edits. Rounding an existing limit could change it on save.
fn size(bytes: i64) -> String {
    let (unit, scale) = UNITS
        .into_iter()
        .find(|(_, n)| bytes >= *n && bytes % n == 0)
        .unwrap_or(("B", 1));
    format!("{} {unit}", bytes / scale)
}

fn parse_size(input: &str) -> Api<i64> {
    let input = input.trim();
    let (digits, unit) = input.split_at(
        input
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(input.len()),
    );
    let multiplier = match unit.trim() {
        "" => 1,
        unit => {
            UNITS
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(unit))
                .ok_or(BAD)?
                .1
        }
    };
    digits
        .parse::<i64>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .ok_or(BAD)
}

pub(in crate::http::web) fn limit(c: &Connection, user: &str) -> Api<String> {
    Ok(
        match c
            .query_row(
                "SELECT quota FROM library_limits WHERE user=?",
                [user],
                |r| r.get(0),
            )
            .optional()?
        {
            None => String::new(),
            Some(None) => "unlimited".into(),
            Some(Some(bytes)) => size(bytes),
        },
    )
}

pub(in crate::http::web) fn set_limit(c: &Connection, user: &str, input: &str) -> Api<()> {
    let input = input.trim();
    if input.is_empty() {
        c.execute("DELETE FROM library_limits WHERE user=?", [user])?;
    } else {
        let quota = if input.eq_ignore_ascii_case("unlimited") {
            None
        } else {
            Some(parse_size(input)?)
        };
        c.execute(
            "INSERT INTO library_limits(user,quota) VALUES(?,?)
                   ON CONFLICT(user) DO UPDATE SET quota=excluded.quota",
            params![user, quota],
        )?;
    }
    Ok(())
}

pub(in crate::http::web) fn usage(c: &Connection, user: &str) -> Api<String> {
    let (used, quota): (i64, Option<i64>) = c.query_row(
        "SELECT used,quota FROM library_usage WHERE user=?",
        [user],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let amount = match UNITS.into_iter().find(|(_, n)| *n > 1 && used >= *n) {
        Some((unit, scale)) if used % scale != 0 => {
            format!("{:.2} {unit}", used as f64 / scale as f64)
        }
        _ => size(used),
    };
    Ok(match quota {
        Some(max) if used > max => format!("{amount} used, over the {} limit", size(max)),
        Some(max) => format!("{amount} of {} used", size(max)),
        None => format!("{amount} used, no limit"),
    })
}

pub(in crate::http::web) fn private_usage(c: &Connection, u: &User) -> Api<Markup> {
    Ok(html! {
        @if libraries::activated(c)? && libraries::capable(c,u)? {
            div.line {span.grow{strong{"Private storage"}small{(usage(c,&u.id)?)}}}
        }
    })
}

pub(in crate::http::web) const LIMIT_HINT: &str =
    "Enter a size like 5 GB or “unlimited”. Blank uses the server default.";

#[derive(serde::Serialize)]
pub(in crate::http::web) struct Policy {
    enabled: i64,
    default_private: bool,
    pending: bool,
    quota: Option<i64>,
}

impl Policy {
    pub(in crate::http::web) fn load(c: &Connection) -> Api<Self> {
        Ok(c.query_row(
            "SELECT enabled,default_private,quota,EXISTS(SELECT 1 FROM managed_pending) FROM library_policy WHERE id=1",
            [],
            |r| {
                Ok(Self {
                    enabled: r.get(0)?,
                    default_private: r.get(1)?,
                    quota: r.get(2)?,
                    pending: r.get(3)?,
                })
            },
        )?)
    }

    fn states(&self) -> &'static [(&'static str, &'static str)] {
        if self.enabled == 0 && self.pending {
            &[("0", "Off")]
        } else if self.enabled == 0 {
            &[("0", "Off"), ("1", "Enable")]
        } else {
            &[("1", "On"), ("2", "Paused")]
        }
    }

    fn note(&self) -> &'static str {
        if self.enabled == 0 && self.pending {
            "Some uploads could not be verified. Check the server log and available space, restore any missing files and restart before enabling private libraries."
        } else if self.enabled == 0 {
            "Current contributors can upload to Private unless denied. You can pause uploads later but cannot turn off private libraries."
        } else {
            "Pausing blocks new private uploads. Readers keep access to their books."
        }
    }

    fn revision(&self) -> String {
        digest(&json!(self).to_string())
    }

    pub(super) fn form(&self) -> Markup {
        html! {
            (field("policyRevision",&self.revision()))
            label.line{span.grow{strong{"Private uploads"}small{(self.note())}}
                select name="enabled"{
                    @for (value,label) in self.states(){
                        option value=(value) selected[*value==self.enabled.to_string()]{(label)}
                    }
                }
            }
            label.line{span.grow{strong{"Default destination"}}
                (select("destination",if self.default_private{"private"}else{"shared"}))
            }
            label.line{span.grow{strong{"Private storage per account"}small{"For example, 5 GB. Blank means no limit."}}
                input name="quota" value=(self.quota.map(size).unwrap_or_default()) maxlength="32";
            }
            p{"Set individual limits in " a href="/admin?view=users"{"Users"}". Lowering a limit keeps existing books."}
        }
    }

    pub(super) fn action(&self) -> Value {
        let states = self
            .states()
            .iter()
            .map(|(value, label)| json!({"value":value,"label":label}))
            .collect::<Vec<_>>();
        json!({
            "id":"private-libraries", "label":"Save private library settings", "detail":self.note(),
            "values":{"policyRevision":self.revision()},
            "fields":[
                {"key":"enabled","label":"Private uploads","kind":"choice","value":self.enabled.to_string(),"choices":states},
                management::option("destination","Default destination",if self.default_private{"private"}else{"shared"}),
                {"key":"quota","label":"Private storage per account (e.g. 5 GB, blank for no limit)","kind":"text","value":self.quota.map(size).unwrap_or_default()}
            ]
        })
    }

    pub(super) fn save(c: &Connection, f: &Fields) -> Api<()> {
        let current = Self::load(c)?;
        if f.get("policyRevision") != Some(&current.revision()) {
            return Err(CONFLICT);
        }
        let get = |key: &str| f.get(key).map(String::as_str).ok_or(BAD);
        let enabled = get("enabled")?;
        if !current.states().iter().any(|(value, _)| *value == enabled) {
            return Err(BAD);
        }
        let private = pick("destination", get("destination")?)? == "private";
        let quota = get("quota")?.trim();
        let bytes = if quota.is_empty() {
            None
        } else {
            Some(parse_size(quota)?)
        };
        c.execute(
            "UPDATE library_policy SET enabled=?,default_private=?,quota=? WHERE id=1",
            params![enabled, private, bytes],
        )?;
        Ok(())
    }
}
