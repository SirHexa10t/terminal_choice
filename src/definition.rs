//! The two non-code ways a form starts: a TOML document, or CLI-style flags. Both land on the
//! same [`Form`], so everything downstream — the UI, the accessors, the answers — is identical
//! whichever door was used.

use crate::comments::{self, Comments};
use crate::{date_format, Accepts, Choice, Condition, Form, Item, Warning};

/// How a definition's `check_if` / `enabled_if` predicates get answered — or `None` when nobody
/// offered to answer them. The strings are opaque here: what "path:zed" means is the caller's
/// business, the same way what a warning means is.
pub(crate) type Resolver<'a> = Option<&'a dyn Fn(&str) -> bool>;

/// One choice group's options, as a definition spells them.
#[derive(Default)]
struct Choices {
    options: Vec<String>,
    headings: Vec<Option<String>>,
    enabled: Vec<bool>,
    /// What each option's `check_if` resolved to.
    checked: Vec<bool>,
}

impl Choices {
    /// Zip the parallel arrays a definition is naturally read into, out into the per-option
    /// struct the form holds. Parsing produces columns; `Item` wants rows.
    fn rows(&self) -> Vec<Choice> {
        self.options
            .iter()
            .enumerate()
            .map(|(at, name)| Choice {
                name: name.clone(),
                checked: self.checked.get(at).copied().unwrap_or(false),
                heading: self.headings.get(at).cloned().flatten(),
                enabled: self.enabled.get(at).copied().unwrap_or(true),
                tags: Vec::new(),
                suggested: false,
                // A TOML definition states no tags, so it can state no tag requirement either —
                // there would be nothing for one to name. Both arrive from code, as do a note and
                // the sub-choice nesting.
                requires: Vec::new(),
                sub: false,
                note: None,
                comment: false,
            })
            .collect()
    }
}

/// TOML → [`Form`]. The schema is documented on [`Form::from_toml`]; errors name the item they
/// were found in, because "missing field `label`" without a position is a scavenger hunt.
pub(crate) fn from_toml(text: &str, resolve: Resolver) -> Result<Form, String> {
    // A second read of the same text, for the one thing the value parser drops: where the
    // comments were. See `comments` for why it is a parser and not a scan.
    let found = comments::harvest(text);
    let value: toml::Value = toml::from_str(text).map_err(|err| err.to_string())?;
    let table = value.as_table().ok_or("the top level must be a TOML table")?;
    let mut form = Form::new();
    if let Some(title) = table.get("title") {
        form.title =
            Some(title.as_str().ok_or("`title` must be a string")?.to_string());
    }
    let switches = [
        ("aligned", &mut form.aligned),
        ("mirror_duplicates", &mut form.mirror_duplicates),
        ("scrub_colors", &mut form.scrub_colors),
        ("searchable", &mut form.searchable),
    ];
    for (key, field) in switches {
        if let Some(value) = table.get(key) {
            *field = value.as_bool().ok_or_else(|| format!("`{key}` must be a boolean"))?;
        }
    }
    let items = table
        .get("item")
        .and_then(|v| v.as_array())
        .ok_or("no [[item]] entries — a form with nothing in it isn't one")?;
    for (index, entry) in items.iter().enumerate() {
        let at = |msg: &str| format!("item {}: {msg}", index + 1);
        let entry = entry.as_table().ok_or_else(|| at("must be a table"))?;
        let field = |name: &str| -> Result<&str, String> {
            entry
                .get(name)
                .and_then(|v| v.as_str())
                .ok_or_else(|| at(&format!("missing (or non-string) `{name}`")))
        };
        // A comment standing above this item in the file is a line above it on the screen.
        if let Some(said) = found.before_item(index) {
            form.items.push(Item::Comment(said.to_string()));
        }
        match field("kind")? {
            "comment" => form.items.push(Item::Comment(field("text")?.to_string())),
            "checkboxes" => {
                let label = field("label")?.to_string();
                let Choices { options, headings, enabled, mut checked } =
                    _choices(entry, index, &found, resolve, &at)?;
                for pre in entry.get("checked").and_then(|v| v.as_array()).into_iter().flatten() {
                    let name = pre.as_str().ok_or_else(|| at("`checked` must be strings"))?;
                    let slot = options
                        .iter()
                        .position(|option| option == name)
                        .ok_or_else(|| at(&format!("`checked` names {name:?}, not an option")))?;
                    checked[slot] = true;
                }
                let group = Choices { options, headings, enabled, checked };
                form.items.push(Item::Checkboxes { label, options: group.rows() });
            }
            "radio" => {
                let label = field("label")?.to_string();
                let Choices { options, headings, enabled, checked } =
                    _choices(entry, index, &found, resolve, &at)?;
                let chosen = match entry.get("chosen") {
                    // No stated choice: a `check_if` that came back true picks the option. The
                    // first one wins — a radio holds one answer, and the file said so twice.
                    None => checked.iter().position(|on| *on),
                    Some(value) => {
                        let name =
                            value.as_str().ok_or_else(|| at("`chosen` must be a string"))?;
                        Some(options.iter().position(|option| option == name).ok_or_else(
                            || at(&format!("`chosen` names {name:?}, not an option")),
                        )?)
                    }
                };
                let group = Choices { options, headings, enabled, checked };
                form.items.push(Item::Radio { label, chosen, options: group.rows() });
            }
            "text" => form.items.push(Item::Text {
                label: field("label")?.to_string(),
                value: entry
                    .get("value")
                    .map(|v| v.as_str().ok_or_else(|| at("`value` must be a string")))
                    .transpose()?
                    .unwrap_or_default()
                    .to_string(),
                accepts: match entry.get("accepts").map(toml::Value::as_str) {
                    None | Some(Some("anything")) => Accepts::Anything,
                    Some(Some("file-name")) => Accepts::FileName,
                    Some(Some("number")) => {
                        let bound = |key: &str| {
                            let integer = |v: &toml::Value| {
                                v.as_integer().ok_or_else(|| at(&format!("`{key}` must be an integer")))
                            };
                            entry.get(key).map(integer).transpose()
                        };
                        _number(bound("min")?, bound("max")?).map_err(|why| at(&why))?
                    }
                    Some(Some("date")) => {
                        let format = match entry.get("format") {
                            None => date_format::ISO_DATE,
                            Some(v) => v.as_str().ok_or_else(|| at("`format` must be a string"))?,
                        };
                        if let Some(why) = date_format::problem(format) {
                            return Err(at(&format!("`format` {why}")));
                        }
                        Accepts::Date { format: format.to_string() }
                    }
                    Some(Some("secret")) => Accepts::Secret,
                    Some(_) => {
                        return Err(at(
                            "`accepts` is \"anything\" (the default), \"file-name\", \"number\", \"date\" \
                             or \"secret\"",
                        ))
                    }
                },
            }),
            "stepper" => {
                let label = field("label")?.to_string();
                let options = _values(entry, &at)?;
                // A stepper always holds a value: the first, unless the file names another.
                let chosen = match entry.get("chosen") {
                    None => 0,
                    Some(value) => {
                        let name =
                            value.as_str().ok_or_else(|| at("`chosen` must be a string"))?;
                        options.iter().position(|option| option == name).ok_or_else(|| {
                            at(&format!("`chosen` names {name:?}, not an option"))
                        })?
                    }
                };
                form.items.push(Item::Stepper { label, options, chosen });
            }
            "rows" => {
                let label = field("label")?.to_string();
                let listed = match entry.get("rows") {
                    None => Some(Vec::new()),
                    Some(rows) => rows.as_array().and_then(|rows| {
                        rows.iter().map(|row| row.as_str().map(str::to_string)).collect()
                    }),
                };
                let rows = listed.ok_or_else(|| at("`rows` must be an array of strings"))?;
                form.items.push(Item::Rows { label, rows });
            }
            other => {
                return Err(at(&format!(
                    "unknown kind {other:?} — the kinds are comment, checkboxes, radio, stepper, \
                     text, rows"
                )))
            }
        }
    }
    _reject_duplicate_labels(&form)?;
    for (index, entry) in
        table.get("warning").and_then(|v| v.as_array()).into_iter().flatten().enumerate()
    {
        let at = |msg: &str| format!("warning {}: {msg}", index + 1);
        let entry = entry.as_table().ok_or_else(|| at("must be a table"))?;
        let text = entry
            .get("text")
            .and_then(|v| v.as_str())
            .ok_or_else(|| at("missing (or non-string) `text`"))?
            .to_string();
        let when = _condition(entry.get("when").ok_or_else(|| at("missing `when`"))?, &at)?;
        _reject_unknown_targets(&form, &when).map_err(|msg| at(&msg))?;
        form.warnings.push(Warning { text, when });
    }
    Ok(form)
}

/// One `when` table → a [`Condition`], recursing through the combinators. `at` is the caller's
/// position-stamping closure, so a mistake three levels down still says which warning it is in.
fn _condition(value: &toml::Value, at: &dyn Fn(&str) -> String) -> Result<Condition, String> {
    let table = value.as_table().ok_or_else(|| at("a condition must be a table"))?;
    let kind = table
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| at("a condition needs a string `kind`"))?;
    let string = |name: &str| -> Result<String, String> {
        table
            .get(name)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| at(&format!("`{kind}` needs a string `{name}`")))
    };
    let options = || -> Result<Vec<String>, String> {
        let listed: Vec<String> = table
            .get("options")
            .and_then(|v| v.as_array())
            .ok_or_else(|| at(&format!("`{kind}` needs an `options` array")))?
            .iter()
            .map(|v| v.as_str().map(str::to_string))
            .collect::<Option<_>>()
            .ok_or_else(|| at("`options` must all be strings"))?;
        match listed.is_empty() {
            true => Err(at("`options` may not be empty")),
            false => Ok(listed),
        }
    };
    let nested = || -> Result<Vec<Condition>, String> {
        table
            .get("of")
            .and_then(|v| v.as_array())
            .ok_or_else(|| at(&format!("`{kind}` needs an `of` array of conditions")))?
            .iter()
            .map(|one| _condition(one, at))
            .collect()
    };
    Ok(match kind {
        "checked" => Condition::Checked { label: string("label")?, options: options()? },
        "unchecked" => Condition::Unchecked { label: string("label")?, options: options()? },
        "checked_at_least" => Condition::CheckedAtLeast {
            label: string("label")?,
            options: options()?,
            count: table
                .get("count")
                .and_then(toml::Value::as_integer)
                .and_then(|count| usize::try_from(count).ok())
                .ok_or_else(|| at("`checked_at_least` needs a non-negative integer `count`"))?,
        },
        "chosen" => Condition::Chosen { label: string("label")?, option: string("option")? },
        "all" => Condition::All(nested()?),
        "any" => Condition::Any(nested()?),
        "not" => Condition::Not(Box::new(_condition(
            table.get("of").ok_or_else(|| at("`not` needs an `of` condition"))?,
            at,
        )?)),
        other => {
            return Err(at(&format!(
                "unknown condition {other:?} — the kinds are checked, unchecked, \
                 checked_at_least, chosen, all, any, not"
            )))
        }
    })
}

/// A rule aimed at a label or option the form hasn't got can never fire, which makes it INVISIBLE
/// rather than wrong — the worst way for a caution to fail. Refused here, where the typo is, the
/// same way a stale `checked = […]` pre-selection is.
fn _reject_unknown_targets(form: &Form, condition: &Condition) -> Result<(), String> {
    // The option names of the group `label` — a checkbox group's, or the one-of-several kinds',
    // a radio's or a stepper's, which a `chosen` condition names alike.
    let group = |label: &str, radio: bool| -> Result<Vec<&str>, String> {
        fn names(options: &[Choice]) -> Vec<&str> {
            options.iter().map(|o| o.name.as_str()).collect()
        }
        form.items
            .iter()
            .find_map(|item| match item {
                Item::Checkboxes { label: name, options, .. } if !radio && name == label => {
                    Some(names(options))
                }
                Item::Radio { label: name, options, .. } if radio && name == label => {
                    Some(names(options))
                }
                Item::Stepper { label: name, options, .. } if radio && name == label => {
                    Some(options.iter().map(String::as_str).collect())
                }
                _ => None,
            })
            .ok_or_else(|| match radio {
                true => format!("no radio group or stepper is labelled {label:?}"),
                false => format!("no checkbox group is labelled {label:?}"),
            })
    };
    let known = |options: Vec<&str>, wanted: &[String]| -> Result<(), String> {
        match wanted.iter().find(|want| !options.contains(&want.as_str())) {
            Some(stray) => Err(format!("{stray:?} is not one of that group's options")),
            None => Ok(()),
        }
    };
    match condition {
        Condition::Checked { label, options }
        | Condition::Unchecked { label, options }
        | Condition::CheckedAtLeast { label, options, .. } => known(group(label, false)?, options),
        Condition::Chosen { label, option } => {
            known(group(label, true)?, std::slice::from_ref(option))
        }
        Condition::All(of) | Condition::Any(of) => {
            of.iter().try_for_each(|one| _reject_unknown_targets(form, one))
        }
        Condition::Not(one) => _reject_unknown_targets(form, one),
    }
}

/// A stepper's `options`: plain strings, at least one — values, which carry nothing more.
fn _values(entry: &toml::value::Table, at: &impl Fn(&str) -> String) -> Result<Vec<String>, String> {
    let listed = entry
        .get("options")
        .and_then(|v| v.as_array())
        .ok_or_else(|| at("missing `options` array"))?;
    if listed.is_empty() {
        return Err(at("`options` may not be empty"));
    }
    listed
        .iter()
        .map(|value| value.as_str().map(str::to_string))
        .collect::<Option<_>>()
        .ok_or_else(|| at("a stepper's options are strings"))
}

/// One `options` array, read into everything a choice group needs: the texts, the sub-titles the
/// file's comments put above them, and the two per-option predicates already answered.
///
/// An option is a bare string, or a table when it has more to say:
///
/// ```toml
/// options = [
///     "plain",
///     { name = "zed", check_if = "path:zed", enabled_if = "path:curl" },
/// ]
/// ```
fn _choices(
    entry: &toml::value::Table,
    index: usize,
    found: &Comments,
    resolve: Resolver,
    at: &impl Fn(&str) -> String,
) -> Result<Choices, String> {
    let listed = entry
        .get("options")
        .and_then(|v| v.as_array())
        .ok_or_else(|| at("missing `options` array"))?;
    if listed.is_empty() {
        return Err(at("`options` may not be empty"));
    }
    let mut choices = Choices::default();
    for (slot, value) in listed.iter().enumerate() {
        let (name, check_if, enabled_if) = match value {
            toml::Value::String(name) => (name.clone(), None, None),
            toml::Value::Table(table) => {
                let name = table
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| at("an option table needs a string `name`"))?
                    .to_string();
                let spec = |field: &str| -> Result<Option<String>, String> {
                    table
                        .get(field)
                        .map(|v| {
                            v.as_str().map(str::to_string).ok_or_else(|| {
                                at(&format!("{name:?}: `{field}` must be a string"))
                            })
                        })
                        .transpose()
                };
                let (check_if, enabled_if) = (spec("check_if")?, spec("enabled_if")?);
                (name, check_if, enabled_if)
            }
            _ => return Err(at("an option is a string, or a table carrying `name`")),
        };
        choices.options.push(name);
        choices.headings.push(found.before_option(index, slot).map(str::to_string));
        // The two defaults differ on purpose. A `check_if` nobody answered leaves the box clear;
        // an `enabled_if` nobody answered leaves it usable. The other way round, loading a file
        // with `enabled_if` and no resolver would hand back a form frozen solid.
        choices.checked.push(check_if.is_some_and(|spec| resolve.is_some_and(|ask| ask(&spec))));
        choices
            .enabled
            .push(enabled_if.is_none_or(|spec| resolve.is_none_or(|ask| ask(&spec))));
    }
    Ok(choices)
}

/// CLI flags → [`Form`], in the order the flags appear (a form is read top to bottom, so the
/// definition order IS meaning — which is why this is hand-walked rather than fed to an
/// arg-parser that groups repeated flags).
pub(crate) fn from_args(args: impl Iterator<Item = String>) -> Result<Form, String> {
    let mut form = Form::new();
    let mut args = args.peekable();
    while let Some(flag) = args.next() {
        let mut value = |flag: &str| {
            args.next().ok_or_else(|| format!("{flag} needs a value after it"))
        };
        match flag.as_str() {
            "--title" => form.title = Some(value("--title")?),
            "--aligned" => form.aligned = true,
            "--mirror-duplicates" => form.mirror_duplicates = true,
            "--scrub-colors" => form.scrub_colors = true,
            "--searchable" => form.searchable = true,
            "--comment" => form.items.push(Item::Comment(value("--comment")?)),
            "--checkbox" => {
                let (label, options, picked) = _choice_spec(&value("--checkbox")?)?;
                let mut checked = vec![false; options.len()];
                for name in picked {
                    let slot = options
                        .iter()
                        .position(|option| *option == name)
                        .ok_or_else(|| format!("--checkbox {label:?}: {name:?} is not an option"))?;
                    checked[slot] = true;
                }
                let (headings, enabled) = _plain(options.len());
                let group = Choices { options, headings, enabled, checked };
                form.items.push(Item::Checkboxes { label, options: group.rows() });
            }
            "--radio" => {
                let (label, options, picked) = _choice_spec(&value("--radio")?)?;
                let chosen = match picked.as_slice() {
                    [] => None,
                    [one] => Some(options.iter().position(|option| option == one).ok_or_else(
                        || format!("--radio {label:?}: {one:?} is not an option"),
                    )?),
                    _ => return Err(format!("--radio {label:?}: only one option can be chosen")),
                };
                let (headings, enabled) = _plain(options.len());
                // A radio's pre-selection is `chosen`; no per-option ticks come through a flag.
                let checked = vec![false; options.len()];
                let group = Choices { options, headings, enabled, checked };
                form.items.push(Item::Radio { label, chosen, options: group.rows() });
            }
            "--stepper" => {
                let (label, options, picked) = _choice_spec(&value("--stepper")?)?;
                let chosen = match picked.as_slice() {
                    [] => 0,
                    [one] => options.iter().position(|option| option == one).ok_or_else(|| {
                        format!("--stepper {label:?}: {one:?} is not an option")
                    })?,
                    _ => return Err(format!("--stepper {label:?}: it holds one value")),
                };
                form.items.push(Item::Stepper { label, options, chosen });
            }
            flag @ ("--text" | "--file-name" | "--number" | "--date" | "--secret") => {
                let spec = value(flag)?;
                let (label, prefill) = match spec.split_once('=') {
                    Some((label, prefill)) => (label.trim().to_string(), prefill.trim().to_string()),
                    None => (spec.trim().to_string(), String::new()),
                };
                let (label, accepts) = match flag {
                    "--file-name" => (label, Accepts::FileName),
                    // `Label: FORMAT`, the format optional.
                    "--date" => {
                        let (label, format) = match label.split_once(':') {
                            None => (label, date_format::ISO_DATE.to_string()),
                            Some((label, format)) => (label.trim().to_string(), format.trim().to_string()),
                        };
                        if let Some(why) = date_format::problem(&format) {
                            return Err(format!("--date {label:?}: {why}"));
                        }
                        (label, Accepts::Date { format })
                    }
                    "--secret" => (label, Accepts::Secret),
                    // `Label: MIN..MAX`, the range optional and either end of it open.
                    "--number" => match label.split_once(':') {
                        None => (label, Accepts::Number { min: None, max: None }),
                        Some((label, range)) => {
                            let label = label.trim().to_string();
                            match _range(range) {
                                Ok(accepts) => (label, accepts),
                                Err(why) => return Err(format!("--number {label:?}: {why}")),
                            }
                        }
                    },
                    _ => (label, Accepts::Anything),
                };
                form.items.push(Item::Text { label, value: prefill, accepts });
            }
            other => {
                return Err(format!(
                    "unknown flag {other:?} — the flags are --title, --comment, --checkbox, \
                     --radio, --stepper, --text, --file-name, --number, --date, --secret, \
                     --aligned, --mirror-duplicates, --scrub-colors, --searchable"
                ))
            }
        }
    }
    if form.items.is_empty() {
        return Err("no items — a form with nothing in it isn't one".into());
    }
    _reject_duplicate_labels(&form)?;
    Ok(form)
}

/// `1..12` → a number from 1 to 12. Either end may be left open — `0..` is any number from
/// 0 up, `..` any number at all — and both are inclusive, as `1..12` is in a shell's brace
/// expansion: a flag is typed in a shell, and Rust's half-open reading would surprise there.
fn _range(range: &str) -> Result<Accepts, String> {
    let (min, max) = range.trim().split_once("..").ok_or_else(|| {
        format!("{:?} is no range — write MIN..MAX, either end left open", range.trim())
    })?;
    let end = |end: &str| match end.trim() {
        "" => Ok(None),
        end => end.parse::<i64>().map(Some).map_err(|_| format!("{end:?} is not a whole number")),
    };
    _number(end(min)?, end(max)?)
}

/// A number field's [`Accepts`], refused when nothing can be in its range: a definition saying
/// so is a typo, where a builder given an empty range has been told to object to everything.
fn _number(min: Option<i64>, max: Option<i64>) -> Result<Accepts, String> {
    match (min, max) {
        (Some(min), Some(max)) if min > max => Err(format!("no number is from {min} to {max}")),
        _ => Ok(Accepts::Number { min, max }),
    }
}

/// What the flag door gives every group: no sub-titles, everything selectable. Flags describe a
/// quick ad-hoc form, and neither headings nor predicates fit on one.
fn _plain(count: usize) -> (Vec<Option<String>>, Vec<bool>) {
    (vec![None; count], vec![true; count])
}

/// `"Label: a, b, c = b, c"` → the label, the options, the pre-selected names (possibly none).
fn _choice_spec(spec: &str) -> Result<(String, Vec<String>, Vec<String>), String> {
    let (label, rest) = spec
        .split_once(':')
        .ok_or_else(|| format!("{spec:?}: expected \"Label: option, option, …\""))?;
    let (listed, picked) = match rest.split_once('=') {
        Some((listed, picked)) => (listed, _names(picked)),
        None => (rest, Vec::new()),
    };
    let options = _names(listed);
    if options.is_empty() {
        return Err(format!("{spec:?}: no options after the ':'"));
    }
    Ok((label.trim().to_string(), options, picked))
}

/// Comma-separated names, trimmed, empties dropped.
fn _names(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|name| !name.is_empty()).map(str::to_string).collect()
}

/// Answers are keyed by label, so two fields sharing one would silently shadow each other in the
/// output — refused at definition time, where the fix is obvious. So is a label spelled as the
/// place an unlabelled item answers under (`#2`), which would shadow that item's answer the same
/// way: see [`Form::answer_keys`].
fn _reject_duplicate_labels(form: &Form) -> Result<(), String> {
    // Each key so far, and whether a label gave it: two labels alike are one mistake, and a label
    // that is an unlabelled item's place is another.
    let mut seen = std::collections::BTreeMap::new();
    for (item, key) in form.answer_keys() {
        // An empty label is deliberate anonymity (an embedded group whose owner reads `items`
        // directly), so several may coexist — each answers under its own place, never under "".
        let labelled = item.label().is_some_and(|label| !label.is_empty());
        match seen.insert(key.clone(), labelled) {
            None => {}
            Some(true) if labelled => {
                return Err(format!(
                    "two items share the label {key:?} — answers are keyed by label"
                ));
            }
            Some(_) => {
                return Err(format!(
                    "the label {key:?} is also an unlabelled item's place among the questions — \
                     the key its answer goes under"
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
        title = "Order"
        [[item]]
        kind = "comment"
        text = "Read me, can't touch me."
        [[item]]
        kind = "checkboxes"
        label = "Toppings"
        options = ["olives", "onion", "feta"]
        checked = ["onion"]
        [[item]]
        kind = "radio"
        label = "Size"
        options = ["S", "M", "L"]
        chosen = "M"
        [[item]]
        kind = "text"
        label = "Name"
        value = "Ada"
    "#;

    #[test]
    fn the_documented_schema_loads_every_kind() {
        let form = Form::from_toml(GOOD).expect("the doc example must load");
        assert_eq!(form.title.as_deref(), Some("Order"));
        assert_eq!(form.items.len(), 4);
        assert_eq!(form.checked("Toppings"), ["onion"], "pre-selection lands");
        assert_eq!(form.chosen("Size"), Some("M"));
        assert_eq!(form.text_value("Name"), Some("Ada"));
    }

    /// The documented warning schema, both spellings of a condition tree (inline and nested
    /// tables), and the point of the whole thing: each file states its OWN rules and wording.
    #[test]
    fn a_toml_file_states_its_own_warning_rules() {
        let form = Form::from_toml(
            r#"
            [[item]]
            kind = "checkboxes"
            label = "packages"
            options = ["mullvad", "wireguard", "zed"]
            checked = ["mullvad"]
            [[item]]
            kind = "radio"
            label = "Shell"
            options = ["bash", "fish"]
            chosen = "fish"

            [[warning]]
            text = "More than one VPN client."
            when = { kind = "checked_at_least", label = "packages", options = ["mullvad", "wireguard"], count = 2 }

            [[warning]]
            text = "fish without an editor."
            [warning.when]
            kind = "all"
            of = [
                { kind = "chosen", label = "Shell", option = "fish" },
                { kind = "unchecked", label = "packages", options = ["zed"] },
            ]
        "#,
        )
        .expect("the documented schema must load");

        assert_eq!(form.warnings.len(), 2);
        // One VPN checked, so the first is quiet; fish is chosen and zed is not, so the second
        // speaks — which also shows the nested-table spelling parsing to the same thing.
        assert_eq!(form.active_warnings(), ["fish without an editor."]);

        let mut louder = form.clone();
        let Item::Checkboxes { options, .. } = &mut louder.items[0] else { panic!() };
        options[1].checked = true;
        assert_eq!(louder.active_warnings().len(), 2, "both hold once a second VPN is on");
    }

    /// A rule aimed at something the form hasn't got can never fire — invisible, not merely
    /// wrong — so it is refused at load, with the position of the warning that holds it.
    #[test]
    fn warning_mistakes_are_refused_where_the_typo_is() {
        let e = |warning: &str| {
            let text = format!(
                "[[item]]\nkind = \"checkboxes\"\nlabel = \"packages\"\noptions = [\"zed\"]\n\
                 [[item]]\nkind = \"radio\"\nlabel = \"Shell\"\noptions = [\"bash\"]\n{warning}"
            );
            Form::from_toml(&text).unwrap_err()
        };
        let when = |body: &str| format!("[[warning]]\ntext = \"t\"\nwhen = {{ {body} }}");

        assert!(e(&when("kind = \"checked\", label = \"nope\", options = [\"zed\"]"))
            .contains("no checkbox group is labelled \"nope\""));
        assert!(e(&when("kind = \"checked\", label = \"packages\", options = [\"vim\"]"))
            .contains("\"vim\" is not one of that group's options"));
        assert!(
            e(&when("kind = \"chosen\", label = \"packages\", option = \"zed\""))
                .contains("no radio group or stepper is labelled"),
            "a checkbox group is not a radio"
        );
        assert!(e(&when("kind = \"lever\"")).contains("unknown condition \"lever\""));
        assert!(e(&when("kind = \"checked_at_least\", label = \"packages\", options = [\"zed\"]"))
            .contains("non-negative integer `count`"));
        assert!(e(&when("kind = \"checked\", label = \"packages\", options = []"))
            .contains("may not be empty"));
        assert!(e("[[warning]]\ntext = \"t\"").contains("missing `when`"));
        assert!(e("[[warning]]\nwhen = { kind = \"all\", of = [] }").contains("`text`"));
        // Every one carries the position, and a nested mistake reports its warning too.
        assert!(e(&when("kind = \"lever\"")).contains("warning 1"), "errors carry a position");
        let nested = "[[warning]]\ntext = \"t\"\nwhen = { kind = \"not\", of = \
                      { kind = \"checked\", label = \"nope\", options = [\"zed\"] } }";
        assert!(e(nested).contains("warning 1"), "a nested mistake still says which warning");
    }

    /// The file's own comments become part of the form, where they stood: above an item, and
    /// above an option inside a list. That is what lets one long choice group read as sections
    /// while staying ONE group — and so one label, one answer.
    #[test]
    fn comments_become_sub_titles_where_they_stood() {
        let form = Form::from_toml(
            r#"
            # about the packages
            [[item]]
            kind = "checkboxes"
            label = "Packages"
            options = [
                # dev-tools
                "zed",
                "helix",
                # web browsers
                "firefox",
            ]
        "#,
        )
        .expect("loads");

        assert_eq!(form.items[0], Item::Comment("about the packages".into()), "{:?}", form.items[0]);
        let Item::Checkboxes { options, .. } = &form.items[1] else { panic!() };
        let names: Vec<&str> = options.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["zed", "helix", "firefox"], "still one group, three options");
        assert_eq!(options[0].heading.as_deref(), Some("dev-tools"));
        assert_eq!(options[1].heading, None, "a sub-title covers the option under it, not the run");
        assert_eq!(options[2].heading.as_deref(), Some("web browsers"));
        // The sections did NOT become separate groups: one label still answers for all three.
        assert_eq!(form.items.len(), 2, "a comment item and a group: {:?}", form.items);
    }

    /// `check_if` and `enabled_if` are opaque here. Whoever loads the form decides what they
    /// mean — and through the plain door nobody decides, which must leave the form usable.
    #[test]
    fn predicates_are_answered_by_the_caller_or_defaulted_safely() {
        let text = r#"
            [[item]]
            kind = "checkboxes"
            label = "Packages"
            options = [
                "plain",
                { name = "zed", check_if = "yes:zed" },
                { name = "helix", check_if = "no:helix" },
                { name = "apt", enabled_if = "no:apt" },
                { name = "curl", enabled_if = "yes:curl" },
            ]
        "#;
        let answer = |spec: &str| spec.starts_with("yes:");

        let asked = Form::from_toml_with(text, answer).expect("loads");
        let Item::Checkboxes { options, .. } = &asked.items[0] else { panic!() };
        let ticks: Vec<bool> = options.iter().map(|o| o.checked).collect();
        let live: Vec<bool> = options.iter().map(|o| o.enabled).collect();
        assert_eq!(ticks, [false, true, false, false, false], "only the true check_if ticks");
        assert_eq!(live, [true, true, true, false, true], "only the false enabled_if locks");

        // Nobody answering: nothing pre-ticked, everything still usable. The asymmetry is the
        // point — defaulting `enabled_if` the other way would hand back a frozen form.
        let unasked = Form::from_toml(text).expect("loads");
        let Item::Checkboxes { options, .. } = &unasked.items[0] else { panic!() };
        assert!(options.iter().all(|o| !o.checked), "no answer, no tick");
        assert!(options.iter().all(|o| o.enabled), "no answer, nothing frozen");
    }

    /// A `check_if` on a radio picks its option, and the `checked = […]` list still layers on top
    /// of the predicates rather than replacing them.
    #[test]
    fn predicates_and_the_checked_list_combine() {
        let form = Form::from_toml_with(
            r#"
            [[item]]
            kind = "checkboxes"
            label = "Packages"
            options = ["a", { name = "b", check_if = "yes" }]
            checked = ["a"]
            [[item]]
            kind = "radio"
            label = "Shell"
            options = ["bash", { name = "fish", check_if = "yes" }]
        "#,
            |spec| spec == "yes",
        )
        .expect("loads");

        assert_eq!(form.checked("Packages"), ["a", "b"], "the list and the predicate both count");
        assert_eq!(form.chosen("Shell"), Some("fish"), "a radio's check_if picks it");
    }

    #[test]
    fn option_tables_are_checked_like_everything_else() {
        let e = |options: &str| {
            let text = format!(
                "[[item]]\nkind = \"checkboxes\"\nlabel = \"x\"\noptions = {options}"
            );
            Form::from_toml(&text).unwrap_err()
        };
        assert!(e("[{ check_if = \"a\" }]").contains("needs a string `name`"));
        assert!(e("[{ name = \"a\", check_if = 7 }]").contains("`check_if` must be a string"));
        assert!(e("[{ name = \"a\", enabled_if = 7 }]").contains("\"a\""), "named against its option");
        assert!(e("[7]").contains("an option is a string, or a table carrying `name`"));
        assert!(e("[]").contains("may not be empty"));
    }

    #[test]
    fn definition_mistakes_are_named_with_their_position() {
        let e = |text: &str| Form::from_toml(text).unwrap_err();
        assert!(e("").contains("no [[item]]"));
        assert!(e("[[item]]\nkind = \"lever\"").contains("unknown kind \"lever\""));
        assert!(e("[[item]]\nkind = \"radio\"\nlabel = \"x\"\noptions = []").contains("may not be empty"));
        let stale = "[[item]]\nkind = \"radio\"\nlabel = \"x\"\noptions = [\"a\"]\nchosen = \"b\"";
        assert!(e(stale).contains("not an option"));
        let twice = "[[item]]\nkind = \"text\"\nlabel = \"x\"\n[[item]]\nkind = \"text\"\nlabel = \"x\"";
        assert!(e(twice).contains("share the label"));
        assert!(e("[[item]]\nkind = \"comment\"").contains("item 1"), "errors carry a position");
    }

    #[test]
    fn the_form_flags_load_from_both_doors() {
        let toml_form = Form::from_toml(
            "aligned = true\nmirror_duplicates = true\nsearchable = true\n[[item]]\nkind = \"text\"\nlabel = \"x\"",
        )
        .unwrap();
        assert!(toml_form.aligned && toml_form.mirror_duplicates && toml_form.searchable);
        assert!(!toml_form.scrub_colors, "what a file leaves out stays off");
        let args_form =
            Form::from_args(["--aligned", "--mirror-duplicates", "--searchable", "--text", "x"]).unwrap();
        assert!(args_form.aligned && args_form.mirror_duplicates && args_form.searchable);
        assert!(Form::from_toml("aligned = \"yes\"\n[[item]]\nkind = \"text\"\nlabel = \"x\"")
            .unwrap_err()
            .contains("boolean"));
    }

    /// Anonymous (empty-label) groups exist for embedding: several may coexist, and each answers
    /// under its place among the questions — the comment between them takes none.
    #[test]
    fn anonymous_groups_may_repeat_and_answer_under_their_places() {
        let mut form = Form::new()
            .checkboxes("", &["one"])
            .comment("between")
            .checkboxes("", &["two"])
            .text("Name", "Ada");
        assert_eq!(form.items.len(), 4, "two anonymous groups coexist");
        if let crate::Item::Checkboxes { options, .. } = &mut form.items[0] {
            options[0].checked = true;
        }
        let answers: toml::Table = toml::from_str(&form.answers_toml()).expect("valid TOML out");
        let expected: toml::Table = toml::from_str(
            r##"
            "#1" = ["one"]
            "#2" = []
            Name = "Ada"
            "##,
        )
        .unwrap();
        assert_eq!(answers, expected);
    }

    /// A `# note` above an item reaches the screen as a comment, and like every comment takes no
    /// place among the questions: noting a file moves no unlabelled item's key.
    #[test]
    fn a_note_in_a_file_moves_no_unlabelled_item_s_key() {
        let file = |note: &str| {
            format!(
                "[[item]]\nkind = \"comment\"\ntext = \"Shipping\"\n\n[[item]]\nkind = \"text\"\n\
                 label = \"\"\nvalue = \"Main St 1\"\n\n{note}[[item]]\nkind = \"radio\"\n\
                 label = \"\"\noptions = [\"fast\", \"slow\"]\nchosen = \"fast\"\n"
            )
        };
        let noted = Form::from_toml(&file("# pick one\n")).expect("loads");
        assert!(
            matches!(&noted.items[2], crate::Item::Comment(said) if said.contains("pick one")),
            "the note is on the screen: {:?}",
            noted.items
        );
        let answers = |note: &str| -> toml::Table {
            toml::from_str(&Form::from_toml(&file(note)).expect("loads").answers_toml()).unwrap()
        };
        let expected: toml::Table = toml::from_str(
            r##"
            "#1" = "Main St 1"
            "#2" = "fast"
            "##,
        )
        .unwrap();
        assert_eq!(answers(""), expected);
        assert_eq!(answers("# pick one\n"), expected, "and not in the count");
    }

    /// A label spelled as an unlabelled item's place would shadow that item's answer, as two labels
    /// alike shadow each other, and is refused the same way, by either door. A place that no
    /// unlabelled item holds is free to be a label.
    #[test]
    fn a_label_spelled_as_an_unlabelled_item_s_place_is_refused() {
        let file = |third: &str| {
            format!(
                "[[item]]\nkind = \"text\"\nlabel = \"\"\n\
                 [[item]]\nkind = \"text\"\nlabel = \"x\"\n\
                 [[item]]\nkind = \"text\"\nlabel = \"{third}\""
            )
        };
        let refused = Form::from_toml(&file("#1")).unwrap_err();
        assert!(refused.contains("\"#1\" is also an unlabelled item's place"), "{refused}");
        assert!(Form::from_toml(&file("#2")).is_ok(), "the second question has a label of its own");
        let refused = Form::from_args(["--text", "= a", "--text", "#1"]).unwrap_err();
        assert!(refused.contains("\"#1\" is also an unlabelled item's place"), "{refused}");
    }

    #[test]
    fn args_build_the_same_form_in_flag_order() {
        let form = Form::from_args([
            "--title", "Order",
            "--comment", "hello",
            "--checkbox", "Toppings: olives, onion, feta = onion, feta",
            "--radio", "Size: S, M, L = M",
            "--text", "Name = Ada",
        ])
        .expect("the documented grammar must parse");
        assert_eq!(form.checked("Toppings"), ["onion", "feta"]);
        assert_eq!(form.chosen("Size"), Some("M"));
        assert_eq!(form.text_value("Name"), Some("Ada"));
        assert!(matches!(form.items[0], Item::Comment(_)), "order is the flags' order");
    }

    #[test]
    fn arg_mistakes_are_refused_with_the_grammar() {
        let e = |args: &[&str]| Form::from_args(args.iter().copied()).unwrap_err();
        assert!(e(&["--checkbox", "no colon here"]).contains("expected"));
        assert!(e(&["--radio", "Size: S, M = S, M"]).contains("only one"));
        assert!(e(&["--radio", "Size: S, M = L"]).contains("not an option"));
        assert!(e(&["--text"]).contains("needs a value"));
        assert!(e(&["--frobnicate", "x"]).contains("unknown flag"));
        assert!(e(&[]).contains("no items"));
    }

    /// A stepper and a file-name field, from both doors: a stepper opens on the value named, or
    /// its first; `accepts = "file-name"` and `--file-name` make the same field.
    #[test]
    fn steppers_and_file_names_load_from_both_doors() {
        let form = Form::from_toml(
            r#"
            [[item]]
            kind = "stepper"
            label = "Urgency"
            options = ["1", "2", "3"]
            chosen = "2"
            [[item]]
            kind = "stepper"
            label = "Sticky"
            options = ["false", "true"]
            [[item]]
            kind = "text"
            label = "Name"
            accepts = "file-name"
            "#,
        )
        .unwrap();
        assert_eq!(form.chosen("Urgency"), Some("2"));
        assert_eq!(form.chosen("Sticky"), Some("false"), "the first, unless named");
        assert!(matches!(form.items[2], Item::Text { accepts: Accepts::FileName, .. }));
        let args = Form::from_args(["--stepper", "Urgency: 1, 2, 3 = 2", "--file-name", "Name = car"])
            .unwrap();
        assert_eq!(args.chosen("Urgency"), Some("2"));
        assert_eq!(args.text_value("Name"), Some("car"));
        assert!(matches!(args.items[1], Item::Text { accepts: Accepts::FileName, .. }));
        let plain = Form::from_args(["--text", "Name"]).unwrap();
        assert!(matches!(plain.items[0], Item::Text { accepts: Accepts::Anything, .. }));
    }

    /// A stepper's mistakes are refused where they are, as a radio's are; so is an `accepts` that
    /// isn't one.
    #[test]
    fn stepper_and_accepts_mistakes_are_refused() {
        let e = |text: &str| Form::from_toml(text).unwrap_err();
        let stepper = "[[item]]\nkind = \"stepper\"\nlabel = \"x\"\n";
        assert!(e(&format!("{stepper}options = []")).contains("may not be empty"));
        assert!(e(&format!("{stepper}options = [\"a\"]\nchosen = \"b\"")).contains("not an option"));
        assert!(e(&format!("{stepper}options = [1, 2]")).contains("strings"));
        let digits = "[[item]]\nkind = \"text\"\nlabel = \"x\"\naccepts = \"digits\"";
        assert!(e(digits).contains("`accepts` is"));
        let twice = format!("{stepper}options = [\"a\"]\n[[item]]\nkind = \"text\"\nlabel = \"x\"");
        assert!(e(&twice).contains("share the label"));
        let a = |args: &[&str]| Form::from_args(args.iter().copied()).unwrap_err();
        assert!(a(&["--stepper", "U: 1, 2 = 1, 2"]).contains("one value"));
        assert!(a(&["--stepper", "U: 1, 2 = 3"]).contains("not an option"));
    }

    /// Number, date and secret fields load from both doors as file names do: `accepts` with a
    /// number's optional `min` and `max` in a file, `--number "Label: MIN..MAX = value"`, `--date`
    /// and `--secret` on a command line — where the range reads as a shell's brace expansion
    /// does, both ends in.
    #[test]
    fn numbers_dates_and_secrets_load_from_both_doors() {
        let accepts = |form: &Form| -> Vec<Accepts> {
            let field = |item: &Item| match item {
                Item::Text { accepts, .. } => Some(accepts.clone()),
                _ => None,
            };
            form.items.iter().filter_map(field).collect()
        };
        let number = |min, max| Accepts::Number { min, max };
        let file = Form::from_toml(
            r#"
            [[item]]
            kind = "text"
            label = "Month"
            accepts = "number"
            min = 1
            max = 12
            value = "6"
            [[item]]
            kind = "text"
            label = "Count"
            accepts = "number"
            [[item]]
            kind = "text"
            label = "Due"
            accepts = "date"
            [[item]]
            kind = "text"
            label = "Start"
            accepts = "date"
            format = "HH:MM"
            [[item]]
            kind = "text"
            label = "Key"
            accepts = "secret"
            "#,
        )
        .unwrap();
        let date = |format: &str| Accepts::Date { format: format.into() };
        assert_eq!(
            accepts(&file),
            [number(Some(1), Some(12)), number(None, None), date("YYYY-MM-DD"), date("HH:MM"), Accepts::Secret]
        );
        assert_eq!(file.text_value("Month"), Some("6"));
        let flags = Form::from_args([
            "--number", "Month: 1..12 = 6",
            "--number", "Count: 0..",
            "--number", "Below: ..-1",
            "--number", "Any",
            "--date", "Due = 2026-12-04",
            "--date", "Start: HH:MM = 09:30",
            "--secret", "Key = hunter2",
        ])
        .unwrap();
        assert_eq!(
            accepts(&flags),
            [
                number(Some(1), Some(12)),
                number(Some(0), None),
                number(None, Some(-1)),
                number(None, None),
                date("YYYY-MM-DD"),
                date("HH:MM"),
                Accepts::Secret,
            ]
        );
        assert_eq!(
            [flags.text_value("Month"), flags.text_value("Due"), flags.text_value("Start"), flags.text_value("Key")],
            [Some("6"), Some("2026-12-04"), Some("09:30"), Some("hunter2")]
        );
    }

    /// A number's bounds are refused where they are wrong — not whole numbers, no range at all, or
    /// a range nothing is in, which in a definition is a typo.
    #[test]
    fn a_number_s_range_mistakes_are_refused() {
        let e = |keys: &str| {
            Form::from_toml(&format!("[[item]]\nkind = \"text\"\nlabel = \"M\"\naccepts = \"number\"\n{keys}"))
                .unwrap_err()
        };
        assert!(e("min = \"one\"").contains("`min` must be an integer"));
        assert!(e("max = 1.5").contains("`max` must be an integer"));
        assert!(e("min = 5\nmax = 1").contains("no number is from 5 to 1"));
        let a = |spec: &str| Form::from_args(["--number", spec]).unwrap_err();
        assert!(a("M: 1-12").contains("is no range"), "{}", a("M: 1-12"));
        assert!(a("M: one..12").contains("\"one\" is not a whole number"));
        assert!(a("M: 5..1 = 3").contains("no number is from 5 to 1"));
    }

    /// A date's format is refused where it makes no sense — a letter that makes no part, nothing
    /// to type, or not a string — through either door. Each error names the field.
    #[test]
    fn a_date_s_format_mistakes_are_refused() {
        let e = |format: &str| {
            Form::from_toml(&format!("[[item]]\nkind = \"text\"\nlabel = \"Due\"\naccepts = \"date\"\n{format}"))
                .unwrap_err()
        };
        assert_eq!(
            e("format = \"YYYY-M-DD\""),
            "item 1: `format` \"YYYY-M-DD\" has a lone M — write each part as YYYY, YY, MM, DD, HH, MM or SS"
        );
        assert!(e("format = \"--\"").contains("has no part to type"));
        assert!(e("format = 8").contains("`format` must be a string"));
        let a = |spec: &str| Form::from_args(["--date", spec]).unwrap_err();
        assert_eq!(
            a("Due: DD/MM/YYY"),
            "--date \"Due\": \"DD/MM/YYY\" has a lone Y — write each part as YYYY, YY, MM, DD, HH, MM or SS"
        );
    }

    /// A rows item loads from a file with the rows it opens with, or none; its mistakes are
    /// refused where they are, and its label is an answer's key like any other.
    #[test]
    fn rows_load_from_a_file() {
        let item = |rest: &str| format!("[[item]]\nkind = \"rows\"\nlabel = \"Errands\"\n{rest}");
        let form = Form::from_toml(&item("rows = [\"bank\", \"\", \"gym\"]")).unwrap();
        let rows = ["bank", "", "gym"].map(String::from).to_vec();
        assert_eq!(form.items, [Item::Rows { label: "Errands".into(), rows }]);
        let bare = Form::from_toml(&item("")).unwrap();
        assert_eq!(bare.items, [Item::Rows { label: "Errands".into(), rows: Vec::new() }]);
        let e = |text: &str| Form::from_toml(text).unwrap_err();
        assert!(e(&item("rows = \"bank\"")).contains("`rows` must be an array of strings"));
        assert!(e(&item("rows = [1]")).contains("`rows` must be an array of strings"));
        let twice = format!("{}\n{}", item(""), item(""));
        assert!(e(&twice).contains("share the label"));
    }

    /// A `chosen` condition names a stepper's value as it names a radio's: checked when the file
    /// loads, and holding while the stepper stands on it.
    #[test]
    fn a_chosen_condition_names_a_stepper_s_value() {
        let text = |option: &str| {
            format!(
                "[[item]]\nkind = \"stepper\"\nlabel = \"Urgency\"\noptions = [\"1\", \"5\"]\n\
                 [[warning]]\ntext = \"ASAP\"\nwhen = {{ kind = \"chosen\", label = \"Urgency\", option = \"{option}\" }}"
            )
        };
        assert!(Form::from_toml(&text("9")).unwrap_err().contains("not one of that group's options"));
        let mut form = Form::from_toml(&text("5")).unwrap();
        assert!(form.active_warnings().is_empty());
        let Item::Stepper { chosen, .. } = &mut form.items[0] else { panic!() };
        *chosen = 1;
        assert_eq!(form.active_warnings(), ["ASAP"]);
    }
}
