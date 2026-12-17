//! Interactive terminal forms: put a form on the terminal, hand back what the user chose.
//!
//! A form is a sequence of [`Item`]s — checkbox groups (choose many), radio groups (choose one),
//! steppers (one value of a list, stepped through in place), text fields, rows of text (a list the
//! user lengthens, shortens and reorders), and comments, which are
//! display-only: the cursor skips them and nothing can change them. Within a choice group, options may carry sub-titles of their own, and may be
//! fixed — shown and counted, but not the user's to change. Build one in code (the builder methods on [`Form`]), from CLI-style args
//! ([`Form::from_args`]), or from a TOML file ([`Form::from_toml`]); then [`run`] it, and read
//! the answers back through the accessors or as one TOML document ([`Form::answers_toml`]).
//!
//! The interactive part is deliberately thin: rendering and key handling are pure functions in
//! [`ui`], tested without any terminal, and [`run`] is the small loop that connects them to a
//! real one.
//!
//! A form can also show [`Warning`]s: a line of red underneath, for as long as some answer is
//! worth remarking on. What counts as worth remarking on is the CALLER's to decide — "two VPN
//! clients at once", "that path already exists" are facts about someone's domain, not about
//! forms — so there are two ways in, and a run shows both:
//!
//! - **A closure**, via [`run_with_warnings`]. Bound by nothing: it may consult the environment,
//!   the network, the caller's own tables. This is the general door.
//! - **The definition itself**, via [`Form::warning`] or a `[[warning]]` block in the TOML. A
//!   file cannot carry a closure, so these are written in the fixed vocabulary of [`Condition`]
//!   — enough for "these were ticked together", which is most of them.
//!
//! Warnings never gate anything: an odd set of answers is still an answer, and every one of them
//! can be submitted while every warning shows. Where an answer must not go through, the caller
//! objects instead, via [`run_with_objections`]: its lines show under Submit with the form's own
//! [`Form::objections`], and the form will not submit while one stands.
//!
//! One thing a run marks on its own, needing nothing from the caller: a checkbox that the form
//! ARRIVED with ticked and the user has since cleared is drawn red. Only that direction — a form
//! that opens empty and gets filled in would otherwise mark every answer it was given — because
//! clearing a tick the form asserted reads as undoing a fact, and is worth seeing before submit.

mod comments;
mod date_format;
mod definition;
pub mod menu;
pub mod prompts;
pub mod ui;

pub use prompts::{prompt_Yn, prompt_yN, prompt_yn}; // capitals mirror the [Y/n]/[y/N] each prints
pub use menu::{run_menu, Chosen, Menu, Pick};
pub use ui::{run, run_with_objections, run_with_warnings, tint, CancelKey, Outcome};

/// One entry of a form, in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// Display-only text: rendered dim, never focusable, never in the answers.
    Comment(String),
    /// Choose any number of `options`. Each carries its own state — see [`Choice`].
    Checkboxes { label: String, options: Vec<Choice> },
    /// Choose exactly one of `options` (or none, if the user never picks).
    ///
    /// The selection is `chosen` rather than a flag on each option, because "exactly one" is a
    /// fact about the GROUP and per-option flags could contradict it. [`Choice::checked`] is
    /// therefore ignored here.
    Radio { label: String, chosen: Option<usize>, options: Vec<Choice> },
    /// Text, editable in place — anything typed, or only what `accepts` takes (see [`Accepts`]).
    Text { label: String, value: String, accepts: Accepts },
    /// One value of `options`, shown in place — `◂ value ▸` — and stepped through with ←/→: for a
    /// setting whose values are few and known, a yes or no, a number in a range, a word of a scale.
    ///
    /// It answers what a [`Item::Radio`] answers, one of its options — read back the same way
    /// ([`Form::chosen`]), and named the same way by a `chosen` [`Condition`]. What differs is the
    /// shape, and only the shape: a radio lists every option on a row of its own, a stepper shows
    /// the one chosen. A radio's options are rows, so they fold, carry sub-titles and fall under
    /// rules; a stepper's are values, so it has none of that, which is why it is an item of its own
    /// rather than a way of drawing a radio. It always holds a value: `chosen` indexes `options`.
    Stepper { label: String, options: Vec<String>, chosen: usize },
    /// A table of checkboxes: one row per thing, one column per way of having it.
    ///
    /// For the choice that is not "which of these" but "which of these, HOW" — a thing to obtain
    /// and the several routes to it, a file and the several places to send it. A row of independent
    /// checkbox groups could hold the same answers, but not the same question: the point is that
    /// the columns line up down the page, so a column can be read as a column.
    Grid {
        label: String,
        /// Column headings, left to right. Drawn truncated to the width of a box, since the
        /// focused cell's own line says which column it is in full.
        columns: Vec<String>,
        rows: Vec<GridRow>,
    },
    /// Lines of text, one per row, as many as the user makes: for a list whose length is theirs
    /// to decide. Each row is edited as a text field is; Ctrl+N opens a row below the cursor,
    /// Ctrl+D deletes the cursor's, Alt+↑/↓ move it past its neighbour, and Ctrl+Z takes back the
    /// latest of those — or the latest row's typing, which is one step however much there was.
    ///
    /// Never without a row to type in: an item with none is drawn with one blank, and deleting
    /// the last row blanks it. A blank row is no answer — see [`Form::row_values`].
    Rows { label: String, rows: Vec<String> },
}

impl Item {
    /// What the item is called — "" when nothing — or `None` for a comment, the one item that is
    /// no question and so takes no answer.
    pub(crate) fn label(&self) -> Option<&str> {
        match self {
            Item::Comment(_) => None,
            Item::Checkboxes { label, .. }
            | Item::Radio { label, .. }
            | Item::Text { label, .. }
            | Item::Stepper { label, .. }
            | Item::Grid { label, .. }
            | Item::Rows { label, .. } => Some(label),
        }
    }
}

/// What a text field takes as it is typed. A character it doesn't take is refused as the key is
/// pressed, so the field never holds what it can't take — no answer to check afterwards.
///
/// Where every key can fit and the whole still not be an answer — `13` for a month — the field
/// also objects to the whole until it is put right: see [`Form::objections`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Accepts {
    /// Anything typed.
    #[default]
    Anything,
    /// What a file's name can be, and a shell's word can be unquoted: letters and digits, `-`, `_`
    /// and `.` — never `-` first, which reads as an option, nor `.`, which hides the file. A space
    /// types as `-`; anything else is refused.
    FileName,
    /// A whole number, from `min` to `max` where either is given. Takes digits, and a `-` first
    /// where the range reaches below zero; anything else is refused. A value out of the range, or
    /// no number at all — a lone `-` — is objected to rather than refused: a field passes through
    /// such values while it is typed over, and refusing the keys that make them would block the
    /// way to one that will do.
    Number { min: Option<i64>, max: Option<i64> },
    /// A date, a time, or both, written in `format`, which the field's header shows: `YYYY-MM-DD`
    /// (what a definition that names none gets), `DD/MM/YY`, `HH:MM`, `YYYY-MM-DD HH:MM`… `YYYY`
    /// or `YY` is a year, `MM` a month, `DD` a day, `HH` an hour, `MM` after `HH` or before `SS`
    /// a minute, and `SS` a second, in either case; anything else is written as it is.
    ///
    /// Takes digits, and a separator: any of ` -/.:`, or a character the format writes, types as
    /// the one the format has where the caret is — whichever a hand is used to. Anything else is
    /// refused. A value not so written, or naming no moment there is — `2026-02-30`, `25:00`, a
    /// `2026-2-3` with its parts not written in full — is objected to.
    Date { format: String },
    /// Anything typed, drawn as one `•` per character — a password, a key — so the screen shows
    /// how much is typed and never what. The answer is the text itself.
    Secret,
}

impl Accepts {
    /// What typing `typed` after `before` — the text ahead of the caret — puts there: `typed`, what
    /// it types as, or — refused — nothing. A control character is never text, whatever the field
    /// takes: a key with no name of its own (Ctrl+N, say) arrives as one, and typed nothing.
    ///
    /// ```
    /// # use terminal_choice::Accepts;
    /// assert_eq!(Accepts::FileName.typed("car", ' '), Some('-'));
    /// assert_eq!(Accepts::FileName.typed("car", '/'), None);
    /// assert_eq!(Accepts::FileName.typed("", '.'), None, "no hidden file");
    /// assert_eq!(Accepts::Anything.typed("", '/'), Some('/'));
    /// assert_eq!(Accepts::Anything.typed("", '\u{e}'), None, "Ctrl+N types nothing");
    /// let month = Accepts::Number { min: Some(1), max: Some(12) };
    /// assert_eq!((month.typed("1", '3'), month.typed("", '-')), (Some('3'), None));
    /// let day = Accepts::Date { format: "DD/MM/YY".into() };
    /// assert_eq!((day.typed("04", '-'), day.typed("04", 'x')), (Some('/'), None));
    /// ```
    #[must_use]
    pub fn typed(&self, before: &str, typed: char) -> Option<char> {
        match self {
            Self::Anything | Self::Secret => (!typed.is_control()).then_some(typed),
            Self::FileName => {
                let typed = if typed == ' ' { '-' } else { typed };
                let fits = typed.is_alphanumeric() || matches!(typed, '-' | '_' | '.');
                let leads = before.is_empty() && matches!(typed, '-' | '.');
                (fits && !leads).then_some(typed)
            }
            Self::Number { min, .. } => match typed {
                '0'..='9' => Some(typed),
                // Anywhere but first, or in a range that stays at zero or above, a `-` can never
                // be part of the answer — the one key a number can refuse for its range.
                '-' if before.is_empty() && min.is_none_or(|min| min < 0) => Some('-'),
                _ => None,
            },
            // A digit anywhere, though a ninth one cannot make a `YYYY-MM-DD` either: typing over
            // a date is erasing a digit and typing its replacement, and the field in between is
            // no date already. A key-by-key rule strict enough to refuse those would refuse the
            // erasing too — so the shape is left to the objection, and only a separator is put
            // where the format writes one.
            Self::Date { format } => match typed {
                '0'..='9' => Some(typed),
                _ => date_format::separator(format, before.chars().count(), typed),
            },
        }
    }

    /// Whether `value` is what a field could come to hold by typing alone: each character just
    /// what [`Accepts::typed`] puts there, after the ones before it.
    ///
    /// What lets an edit in the MIDDLE keep the field's promise. Typing is judged as it happens,
    /// but erasing can break a value too — the `a` of `a.toml` erased leaves a hidden file's name.
    pub(crate) fn holds(&self, value: &str) -> bool {
        value.char_indices().all(|(at, typed)| self.typed(&value[..at], typed) == Some(typed))
    }

    /// What a field taking this says against `value` as its answer, in the words that follow its
    /// label — `takes a whole number from 1 to 12` — or `None` when the value will do.
    ///
    /// The words say what the field takes rather than what is wrong with the value, so one line
    /// is right about every way of being wrong: out of range, a lone `-`, the 30th of February.
    ///
    /// Blank is never objected to: it answers `""`, as any text field left blank does. A caller
    /// that needs a value says so with [`crate::run_with_objections`].
    pub(crate) fn objection(&self, value: &str) -> Option<String> {
        if value.is_empty() {
            return None;
        }
        match self {
            Self::Anything | Self::FileName | Self::Secret => None,
            Self::Number { min, max } => {
                // `holds` first, because `parse` alone would take a `+5` a prefill brought in.
                let fits = self.holds(value)
                    && value.parse::<i64>().is_ok_and(|number| {
                        min.is_none_or(|min| number >= min) && max.is_none_or(|max| number <= max)
                    });
                let range = match (min, max) {
                    (Some(min), Some(max)) => format!(" from {min} to {max}"),
                    (Some(min), None) => format!(" of at least {min}"),
                    (None, Some(max)) => format!(" of at most {max}"),
                    (None, None) => String::new(),
                };
                (!fits).then(|| format!("takes a whole number{range}"))
            }
            Self::Date { format } => (!date_format::fits(format, value))
                .then(|| format!("takes {} written {format}", date_format::kind(format))),
        }
    }
}

/// The rows of an [`Item::Rows`] that are answers: every one but the blank, which is a row opened
/// and never written.
fn _written(rows: &[String]) -> impl Iterator<Item = &str> {
    rows.iter().map(String::as_str).filter(|row| !row.trim().is_empty())
}

/// One box of the filter block: which entries it governs, and the words on it.
///
/// A rule rather than a tag, because the useful filters are not tags. "terminal-only" is not the
/// `terminal` tag — plenty of things carry both `terminal` and `gui` — it is `terminal` AND NOT
/// `gui`. A one-tag filter cannot say that, and a filter that cannot say it hides the wrong rows.
///
/// The shape is a conjunction: every tag in `all_of` must be present and every tag in `none_of`
/// must be absent. That covers what a filter row is actually asked to express, and stops short of
/// a general boolean language nobody would type into a `const`.
///
/// ```
/// # use terminal_choice::Rule;
/// let only = Rule::of("terminal-only", &["terminal", "!gui"]);
/// assert!(only.matches(&["terminal".into()]));
/// assert!(!only.matches(&["terminal".into(), "gui".into()]), "both means neither -only");
/// assert!(!only.matches(&["gui".into()]));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The words on the box. Also its identity in [`Form::excluded`], so keep them distinct.
    pub label: String,
    /// Tags the entry must carry — all of them.
    pub all_of: Vec<String>,
    /// Tags the entry must not carry — any one of them disqualifies it.
    pub none_of: Vec<String>,
}

impl Rule {
    /// A rule from `label` and terms, where a leading `!` negates: `["terminal", "!gui"]`.
    ///
    /// The `!` is read HERE, once, rather than at every match — so the stored rule is already
    /// split into what must hold and what must not, and nothing downstream parses anything.
    #[must_use]
    pub fn of(label: impl Into<String>, terms: &[&str]) -> Self {
        let mut all_of = Vec::new();
        let mut none_of = Vec::new();
        for term in terms {
            match term.strip_prefix('!') {
                Some(tag) => none_of.push(tag.to_string()),
                None => all_of.push((*term).to_string()),
            }
        }
        Self { label: label.into(), all_of, none_of }
    }

    /// Whether an entry carrying `tags` is one this rule governs.
    ///
    /// A rule with no terms at all matches EVERYTHING, and clearing its box would empty the form.
    /// Not guarded against: it is a caller writing a filter that says nothing, and inventing a
    /// silent exception would hide the mistake rather than the rows.
    #[must_use]
    pub fn matches(&self, tags: &[String]) -> bool {
        self.all_of.iter().all(|want| tags.iter().any(|tag| tag == want))
            && !self.none_of.iter().any(|deny| tags.iter().any(|tag| tag == deny))
    }
}

/// One option of a choice group — [`Item::Checkboxes`] or [`Item::Radio`].
///
/// Replaces what were six arrays running alongside each other: `options`, `checked`, `headings`,
/// `enabled`, `tags`, `suggested`. Every one had to stay exactly as long as the rest, and nothing
/// enforced it — a group built with five states for six options was a panic waiting for the right
/// keystroke. One struct per option makes that class of mistake unrepresentable.
///
/// Built fluently, like `software_inventory`'s `Package`, because most options say only their
/// name and the rest is exception:
///
/// ```
/// # use terminal_choice::Choice;
/// let plain = Choice::named("zed");
/// let more = Choice::named("mullvad").ticked().heading("# vpn").tags(&["network"]);
/// assert!(!plain.checked && plain.enabled);
/// assert!(more.checked && more.heading.as_deref() == Some("# vpn"));
/// ```
///
/// **Fluently is the only way, from outside this crate.** The type is `#[non_exhaustive]`, so a
/// program using it cannot write `Choice { .. }` — and therefore cannot be broken by a field
/// appearing here, which is the one change this type is certain to keep seeing: `sub` was the
/// last, and every one before it broke every struct literal in existence. The builders take a
/// field's arrival in their stride, so there is nothing for a caller to update.
///
/// It costs a caller nothing they had. Reading a field is untouched, and so is WRITING one on a
/// value already in hand — `option.checked = true` over a group reached through the form's own
/// `items` keeps working, which is how a caller sets a starting state the builders were not there
/// for. Only conjuring a whole `Choice` out of field names is gone, and [`Choice::named`] is that,
/// with defaults for the fields the caller was going to leave alone anyway.
///
/// The attribute is here rather than pencilled in for later because ADDING it is itself the
/// breaking change. It only ever gets more expensive: today the callers are counted, and none of
/// them writes a literal.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Choice {
    /// What it is called, and what the answers give back.
    pub name: String,
    /// Ticked, for a checkbox group. A radio's selection lives in [`Item::Radio::chosen`] —
    /// exactly one option is picked, which a per-option flag could contradict.
    pub checked: bool,
    /// A sub-title drawn above this option — what a long list needs to read as sections without
    /// becoming several groups and several answers. Multi-line headings draw on several lines.
    pub heading: Option<String>,
    /// Whether this option is the user's to change. A disabled one is drawn dim and the cursor
    /// never lands on it, but it keeps its state and still counts: "already true, not yours".
    pub enabled: bool,
    /// What it IS, for filtering — see [`Form::filters`].
    pub tags: Vec<String>,
    /// Whether `checked` is owed to a suggestion rather than a fact — see [`Choice::suggest`].
    pub suggested: bool,
    /// Tags this option needs a COMPANION to carry — see [`Choice::requires`].
    pub requires: Vec<String>,
    /// Whether this choice belongs to the one above it: drawn indented under it, and ticked and
    /// unticked together with it.
    ///
    /// Positional, like [`Choice::heading`], and for the same reason — a sub-choice FOLLOWS the
    /// choice it belongs to, so nothing has to name a parent and two choices worded alike cannot
    /// be confused for one another. The parent of a sub-choice is the nearest choice above it that
    /// is not one; a run of sub-choices with no choice above them has no parent and behaves as
    /// ordinary choices.
    ///
    /// The two move together in both directions. Ticking a parent ticks its sub-choices; unticking
    /// it unticks them. Unticking any sub-choice unticks the parent, because the parent says "all
    /// of these"; ticking the last clear one ticks the parent, for the same reason.
    ///
    /// A sub-choice that is not the user's to change ([`Choice::locked`]) is left alone by its
    /// parent, and is not counted in what the parent summarises: "not yours to change" holds from
    /// every angle, and a parent that could never be ticked because of one locked child would be a
    /// box that does nothing.
    pub sub: bool,
    /// A line of text standing INSIDE a group, in an option's slot: drawn dim like a comment,
    /// never a stop for the cursor, never an answer, and folded away with the section it sits in.
    ///
    /// What [`Item::Comment`] cannot do, because an item sits between groups: say something about
    /// the options of ONE section, where a reader opening that section will see it and a reader
    /// who folded it will not. The `name` carries the text; `checked` stays false, and every walk
    /// that ticks, counts or aligns options skips it. A caller pairing answers with what it
    /// offered must skip it the same way — it occupies a slot and answers nothing.
    pub comment: bool,
    /// Text drawn after the name, aligned into a column across the group — a status, a verdict,
    /// a remark. Display only: the name stays the answer, and nothing here reaches
    /// [`Form::answers_toml`].
    ///
    /// Drawn AS GIVEN. The form colours a box and its name (red for a fact undone, blue for a
    /// suggestion, green for a wanted companion) and never the note, so a caller may colour the
    /// note itself — through [`tint`], so it obeys the same terminal gate — and know the form will
    /// not paint over it. The grid's `#` remark is the other kind of note: prose, and dimmed.
    pub note: Option<String>,
}

impl Choice {
    /// An option that is clear, live, unheaded and untagged — which most of them are.
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            checked: false,
            heading: None,
            enabled: true,
            tags: Vec::new(),
            suggested: false,
            requires: Vec::new(),
            sub: false,
            note: None,
            comment: false,
        }
    }

    /// Text after the name, in a column of its own — see [`Choice::note`].
    #[must_use]
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// Arrives ticked, as a FACT THE CALLER ESTABLISHED — drawn `[■]` rather than `[x]`, so what
    /// the form was told and what the user chose are told apart at a glance. Clearing it is a deviation, and
    /// marked red; ticking it again brings the `[■]` back.
    #[must_use]
    pub fn ticked(mut self) -> Self {
        self.checked = true;
        self
    }

    /// A sub-title above this option.
    #[must_use]
    pub fn heading(mut self, heading: impl Into<String>) -> Self {
        self.heading = Some(heading.into());
        self
    }

    /// Display-only text inside a group — see [`Choice::comment`].
    #[must_use]
    pub fn comment(text: impl Into<String>) -> Self {
        Self { comment: true, ..Self::named(text) }
    }

    /// Belongs to the choice above it, and is ticked with it — see [`Choice::sub`].
    #[must_use]
    pub fn sub(mut self) -> Self {
        self.sub = true;
        self
    }

    /// Shown and counted, but not the user's to change.
    #[must_use]
    pub fn locked(mut self) -> Self {
        self.enabled = false;
        self
    }

    /// What this option is, for [`Form::filters`].
    #[must_use]
    pub fn tags(mut self, tags: &[&str]) -> Self {
        self.tags = tags.iter().map(|tag| (*tag).to_string()).collect();
        self
    }

    /// Recommend it: tick it, and draw it blue to say the form put the tick there.
    ///
    /// An option that is ALREADY ticked comes back untouched — white, and still a fact. See
    /// [`GridCell::suggest`], which says the same for a grid and explains why.
    #[must_use]
    pub fn suggest(mut self) -> Self {
        if !self.checked {
            self.checked = true;
            self.suggested = true;
        }
        self
    }
}

/// One row of an [`Item::Grid`]: a thing, and one cell per column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridRow {
    /// Named after the boxes rather than before them, so the boxes of every row start in the
    /// same place and the columns read straight down.
    pub label: String,
    /// A sub-title drawn above this row — the "# category" line that breaks a long table into
    /// sections. Multi-line headings draw on several lines.
    pub heading: Option<String>,
    /// A remark drawn after the label, dim, aligned into a column of its own — what the thing IS,
    /// where the name alone does not say. Display only: [`GridRow::label`] stays the answer.
    pub note: Option<String>,
    /// Parallel to the grid's `columns`. A row with fewer cells than there are columns simply
    /// has nothing to say about the rest, which draws as blank.
    pub cells: Vec<GridCell>,
    /// What this row IS, for filtering — see [`Form::filters`].
    ///
    /// Carried by the row rather than registered separately, because whoever builds a row
    /// already knows: `os_ricing` writes `package.tags` here in the same expression that writes
    /// the label. A second pass to attach them would be a second place to forget.
    pub tags: Vec<String>,
    /// Tags this row needs a COMPANION to carry — see [`Form::unmet`]. Empty for almost every
    /// row, which is why it is last.
    pub requires: Vec<String>,
}

impl GridRow {
    /// A row with a name, no cells and nothing else — everything past the label is exception.
    ///
    /// A builder, like [`Choice`] beside it and `software_inventory`'s `Package`, and for a
    /// reason this struct learned the hard way: adding `requires` meant editing thirteen literal
    /// constructions across two crates, twelve of which had nothing to say about it. The fields
    /// stay public, because reading them is most of what happens to a row.
    ///
    /// A row with NO cells draws as a line of gaps, which is the same thing a short row already
    /// does about the columns it does not reach. Nothing forbids it and nothing needs to.
    ///
    /// ```
    /// # use terminal_choice::{GridCell, GridRow};
    /// let row = GridRow::named("git")
    ///     .heading("# tools")
    ///     .note("version control")
    ///     .cells(vec![GridCell::set(None)])
    ///     .tags(&["vcs", "terminal"]);
    /// assert_eq!(row.heading.as_deref(), Some("# tools"));
    /// assert!(GridRow::named("bare").tags.is_empty());
    /// ```
    #[must_use]
    pub fn named(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            heading: None,
            note: None,
            cells: Vec::new(),
            tags: Vec::new(),
            requires: Vec::new(),
        }
    }

    /// The sub-title drawn above this row, breaking a long table into sections.
    #[must_use]
    pub fn heading(mut self, heading: impl Into<String>) -> Self {
        self.heading = Some(heading.into());
        self
    }

    /// The dim remark after the label — what the thing IS, where the name does not say.
    #[must_use]
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// The boxes, one per column.
    #[must_use]
    pub fn cells(mut self, cells: Vec<GridCell>) -> Self {
        self.cells = cells;
        self
    }

    /// What this row IS, for filtering — see [`Form::filters`].
    #[must_use]
    pub fn tags(mut self, tags: &[&str]) -> Self {
        self.tags = tags.iter().map(|tag| (*tag).to_string()).collect();
        self
    }

    /// Tags this row needs a companion to carry — see [`Form::unmet`].
    #[must_use]
    pub fn requires(mut self, tags: &[&str]) -> Self {
        self.requires = tags.iter().map(|tag| (*tag).to_string()).collect();
        self
    }
}

/// One box of an [`Item::Grid`], and what it would do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GridCell {
    pub checked: bool,
    /// Whether this cell is the user's to change. A disabled cell is drawn dim and the cursor
    /// never lands on it.
    pub enabled: bool,
    /// Whether there is a box here at all.
    ///
    /// The distinction a disabled box cannot make on its own, and the one that decides whether a
    /// reader has anything to think about. A dim `[ ]` says "this column COULD serve this row,
    /// but not as things stand" — which is a prompt: make it so, and this becomes available. A
    /// gap says "this column can never serve this row", and asks nothing of anybody.
    ///
    /// Draw a gap only for the second. Drawing one for the first hides an option behind a
    /// character that means "nothing here".
    pub boxed: bool,
    /// What ticking this would do, shown under the form while the cursor is on it and it is
    /// CLEAR. The two are separate because a box's meaning depends on which way it is about to
    /// move: over an empty box the interesting line is the one that fills it.
    pub on_set: Option<String>,
    /// What clearing this would do, shown while the cursor is on it and it is TICKED.
    pub on_clear: Option<String>,
    /// This tick is a SUGGESTION, not a fact the caller established — see [`GridCell::suggest`].
    pub suggested: bool,
}

impl GridCell {
    /// A cell the user may tick, doing `on_set`.
    #[must_use]
    pub fn open(on_set: Option<String>) -> Self {
        Self { checked: false, enabled: true, boxed: true, on_set, on_clear: None, suggested: false }
    }

    /// A cell that arrives ticked, and would do `on_clear` if emptied. Drawn `[■]`, the glyph of a
    /// fact the caller established, where a tick the user adds is `[x]`.
    #[must_use]
    pub fn set(on_clear: Option<String>) -> Self {
        Self { checked: true, enabled: true, boxed: true, on_set: None, on_clear, suggested: false }
    }

    /// Recommend this cell: tick it, and draw it blue to say the form put the tick there.
    ///
    /// Blue is exempt from the red mark. That exemption is the whole point: clearing a tick the
    /// form arrived with reads as undoing a fact, and is worth flagging — but a suggestion
    /// asserts nothing, so declining one is an ordinary answer, and marking it would tell the
    /// user they had broken something by disagreeing.
    ///
    /// A cell that is ALREADY ticked comes back untouched — white, and still a fact. A thing
    /// does not become a recommendation by being recommended: it would have been ticked
    /// regardless, so colouring it blue would credit the form with something that was already
    /// true, and clearing it is still a deviation.
    ///
    /// A suggestion counts in the answers exactly as any other tick. What it changes is what a
    /// deviation is measured against, not what is being asked.
    ///
    /// ```
    /// # use terminal_choice::GridCell;
    /// assert!(GridCell::open(None).suggest().suggested, "an empty box takes the hint");
    /// assert!(!GridCell::set(None).suggest().suggested, "a fact stays a fact");
    /// ```
    #[must_use]
    pub fn suggest(mut self) -> Self {
        if !self.checked {
            self.checked = true;
            self.suggested = true;
        }
        self
    }

    /// A box that is shown but not the user's to change — dark grey, and the cursor skips it.
    ///
    /// Still a BOX rather than a gap, because the two say different things: a box says this
    /// choice exists and something would have to change for it to be takeable, a gap says there
    /// is no choice here at all. It carries no preview lines: nothing can focus it, so nothing
    /// would ever show them.
    #[must_use]
    pub fn locked(checked: bool) -> Self {
        Self { checked, enabled: false, boxed: true, on_set: None, on_clear: None, suggested: false }
    }

    /// No box: this column can never serve this row. Draws as a gap.
    #[must_use]
    pub fn blank() -> Self {
        Self::default()
    }
}

/// One caution a form shows about the answers currently in it: what to say, and the
/// [`Condition`] that makes it worth saying.
///
/// A warning is not validation. It never blocks a submit and never changes an answer — some
/// combinations are merely odd enough to be worth naming before the user commits to them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub text: String,
    pub when: Condition,
}

/// A condition a [`Warning`] can be written in when its definition lives in a FILE.
///
/// This is a SERIALIZATION vocabulary, not the warning mechanism. A TOML document cannot carry a
/// closure, so the conditions a definition file can state have to be a fixed, named set — and a
/// fixed set can only ever cover the cases one author imagined. Anything outside it (a fact from
/// the world the caller lives in, a regex over a text field, a rule consulting something this
/// crate has never heard of) goes in the closure [`run_with_warnings`] takes, which is bound by
/// nothing here. The two
/// compose: a run shows the form's own warnings AND whatever the closure adds.
///
/// Every leaf names its group by label and is FALSE when no such group exists. That asymmetry is
/// deliberate: a rule aimed at a field that was never added stays quiet, instead of `Unchecked`
/// finding nothing checked and firing on every form that lacks the field entirely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// Every one of `options` is checked, in the checkbox group `label`.
    Checked { label: String, options: Vec<String> },
    /// None of `options` is checked, in the checkbox group `label`.
    Unchecked { label: String, options: Vec<String> },
    /// At least `count` of `options` are checked — "two of these at once is probably an
    /// accident", the shape most warnings about a choose-many group turn out to have.
    CheckedAtLeast { label: String, options: Vec<String>, count: usize },
    /// The radio group `label` is sitting on `option`.
    Chosen { label: String, option: String },
    /// All of these hold. Empty holds: nothing contradicts it.
    All(Vec<Condition>),
    /// Any of these holds. Empty does NOT hold: nothing supports it.
    Any(Vec<Condition>),
    /// This one does not hold.
    Not(Box<Condition>),
}

impl Condition {
    /// Whether `form`'s answers, as they stand, satisfy this condition.
    #[must_use]
    pub fn holds(&self, form: &Form) -> bool {
        match self {
            Self::Checked { label, options } => {
                matches!(form._checked_among(label, options), Some(hits) if hits == options.len())
            }
            Self::Unchecked { label, options } => {
                matches!(form._checked_among(label, options), Some(0))
            }
            Self::CheckedAtLeast { label, options, count } => {
                matches!(form._checked_among(label, options), Some(hits) if hits >= *count)
            }
            Self::Chosen { label, option } => form.chosen(label) == Some(option.as_str()),
            Self::All(of) => of.iter().all(|one| one.holds(form)),
            Self::Any(of) => of.iter().any(|one| one.holds(form)),
            Self::Not(one) => !one.holds(form),
        }
    }
}

/// One step Ctrl+Z can take back in an [`Item::Rows`]: the item's rows as they stood before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undo {
    /// The item it was taken in.
    pub item: usize,
    /// That item's rows before it.
    pub rows: Vec<String>,
    /// The row the cursor was on, which it goes back to when the step is undone.
    pub row: usize,
    /// Whether the step is typing in `row`. More typing in that row joins the step rather than
    /// starting another, so a row's edit is taken back whole.
    pub typing: bool,
}

/// A form: an optional title and the items, in the order they show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Form {
    pub title: Option<String>,
    pub items: Vec<Item>,
    /// Cautions about the answers, shown under the form while their conditions hold — the ones a
    /// DEFINITION can state (see [`Condition`]). A caller with richer rules adds them at run
    /// time instead, via [`run_with_warnings`]; both are shown.
    pub warnings: Vec<Warning>,
    /// Pad comment lines by the width of a checkbox prefix, so a comment and an option beneath
    /// each other keep their columns aligned — for forms whose comments and options interleave
    /// into one table (a process tree, say).
    pub aligned: bool,
    /// Strip ANSI colour codes out of everything displayed. Coloured option text is welcome by
    /// default (a caller may highlight matched substrings, `grep`-style) — this is the opt-out
    /// for answers that must come back as clean text.
    pub scrub_colors: bool,
    /// Treat identically-worded checkbox options as THE SAME ENTRY wherever they appear:
    /// ticking one ticks its twins in every other group (and unticking likewise). For forms
    /// that show one thing under several headings — a process in both a "top CPU" and a "top
    /// memory" list — where diverging states would be a contradiction.
    pub mirror_duplicates: bool,
    /// Make the sub-titles interactive: each becomes a row the cursor can rest on, and folds the
    /// options beneath it out of sight.
    ///
    /// Off by default, and deliberately a whole-form choice rather than a per-heading one. A
    /// heading is a heading; whether a form is the KIND that folds is a fact about the form —
    /// four sections of three want reading at a glance, four hundred packages want folding — and
    /// a form with no headings is unaffected either way, since there is nothing to fold.
    pub collapsible: bool,
    /// Which sections are folded shut, as `(item, slot)` — the item they belong to, and the slot
    /// their heading stands above.
    ///
    /// Display state, not an answer. A folded section's boxes keep every tick they had and still
    /// appear in [`Form::answers_toml`]: folding hides a question, it does not withdraw it.
    ///
    /// Addressed by position rather than by heading text because two sections may legitimately be
    /// called the same thing. Meaningless while `collapsible` is false, and ignored then.
    pub collapsed: std::collections::BTreeSet<(usize, usize)>,
    /// Where the caret stands in each line of text it was moved in, as `(item, slot)` → how many
    /// characters it stands back from the line's END. A text field is slot 0 of its item.
    ///
    /// Display state, like `collapsed`: the answer is the text, wherever the caret is. Each line
    /// keeps its own, so a field left and come back to has the caret where it was left — all but a
    /// rows item's, whose caret is the cursor's row's alone: it goes on with the cursor to the row
    /// above or below at the same column, and is forgotten when the cursor leaves the list.
    ///
    /// Counted from the end, because that is where a caret mostly is: a line it was never moved
    /// in — every line, until ← is pressed in it — has no entry and its caret at its end, where
    /// typing adds to what is there. Typing and erasing at the caret leave the count standing.
    pub carets: std::collections::BTreeMap<(usize, usize), usize>,
    /// What Ctrl+Z can take back in the rows items, latest last — see [`Item::Rows`]. Run state,
    /// like `carets`: the answers are the rows as they stand.
    pub undo: Vec<Undo>,
    /// The filter boxes, in display order — see [`Form::filters`]. Empty means no filter block,
    /// which is every form that never asks.
    pub filters: Vec<Rule>,
    /// The heading above that block.
    pub filter_label: String,
    /// Which filter boxes are currently CLEARED, by [`Rule::label`]. Display state, like
    /// `collapsed`: an entry filtered out of sight keeps every answer it had.
    pub excluded: std::collections::BTreeSet<String>,
    /// Whether `/` opens a search line — see [`Form::searchable`]. Off by default, and a
    /// whole-form choice, as folding is.
    pub searchable: bool,
    /// The search line's words while it is open; `None` while it is shut, which is every form
    /// until `/` is pressed. Display state, like `excluded`: an entry searched out of sight keeps
    /// every answer it had. See [`Form::searched_out`].
    pub search: Option<String>,
    /// A cancel key pressed once, while it waits for its second press — see [`CancelKey`]. Run
    /// state, like `undo`: the next key takes it back, and so do two seconds without one.
    pub cancelling: Option<CancelKey>,
    /// Entries the caller has RULED OUT — greyed out, not hidden, and not the user's to change.
    /// Each [`Rule::label`] says WHY, so a caller can explain itself.
    ///
    /// Deliberately not filter boxes, and the difference is who the answer belongs to. A filter is
    /// a PREFERENCE, and a preference is revisable: "I do not much like the long options, but this
    /// one looks worth a go" is a sentence somebody says, so the box has to let them say it. A
    /// ruled-out entry is not a preference at all — something outside the form has already settled
    /// it, and no amount of wanting changes the answer. So it greys the row instead of offering a
    /// box, and greys rather than hides, because a reader should see that the choice exists and
    /// why it is out of reach.
    ///
    /// This crate never asks WHAT settled it. The caller supplies the rules and the reasons; the
    /// form draws them.
    pub ruled_out: Vec<Rule>,
    /// At most ONE chosen entry may match each of these, form-wide. A second is a conflict, and
    /// the form refuses to submit while it stands — see [`Form::objections`].
    ///
    /// Said in tags rather than as pairs of names: "at most one `exclusive-thing`" stays one line
    /// however many such entries the caller grows, where a list of mutually-exclusive PAIRS is
    /// quadratic and needs editing every time one is added.
    pub exclusive: Vec<Rule>,
}

impl Form {
    pub fn new() -> Self {
        Self::default()
    }

    // ——— building in code ———————————————————————————————————————————————

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Display-only text between fields — instructions, section headers, caveats.
    pub fn comment(mut self, text: impl Into<String>) -> Self {
        self.items.push(Item::Comment(text.into()));
        self
    }

    /// A choose-many group: all boxes clear, all selectable, no sub-titles.
    ///
    /// Sub-titles and disabling are per-option and rarer than the group itself, so they are set
    /// on the fields afterwards rather than through a builder that every caller would pass
    /// nothing to — `Item`'s fields are public for exactly this.
    pub fn checkboxes(mut self, label: impl Into<String>, options: &[&str]) -> Self {
        self.items.push(Item::Checkboxes {
            label: label.into(),
            options: options.iter().map(|name| Choice::named(*name)).collect(),
        });
        self
    }

    /// A choose-one group: nothing chosen, all selectable, no sub-titles.
    /// A checkbox group from ready-made [`Choice`]s — for callers with more to say per option than
    /// a name: a heading, a note, tags, a tick that is a fact. [`Form::checkboxes`] is the short
    /// form of this for the plain case.
    pub fn choices(mut self, label: impl Into<String>, options: Vec<Choice>) -> Self {
        self.items.push(Item::Checkboxes { label: label.into(), options });
        self
    }

    pub fn radio(mut self, label: impl Into<String>, options: &[&str]) -> Self {
        self.items.push(Item::Radio {
            label: label.into(),
            chosen: None,
            options: options.iter().map(|name| Choice::named(*name)).collect(),
        });
        self
    }

    /// A table of checkboxes — see [`Item::Grid`]. Rows are built by the caller, since what a
    /// cell offers is entirely the caller's business.
    pub fn grid(mut self, label: impl Into<String>, columns: &[&str], rows: Vec<GridRow>) -> Self {
        self.items.push(Item::Grid {
            label: label.into(),
            columns: columns.iter().map(|column| (*column).to_string()).collect(),
            rows,
        });
        self
    }

    /// A caution to show whenever `when` holds (see [`Warning`]). Order is display order.
    pub fn warning(mut self, text: impl Into<String>, when: Condition) -> Self {
        self.warnings.push(Warning { text: text.into(), when });
        self
    }

    /// A free-text field, optionally pre-filled.
    pub fn text(mut self, label: impl Into<String>, prefill: impl Into<String>) -> Self {
        let (label, value) = (label.into(), prefill.into());
        self.items.push(Item::Text { label, value, accepts: Accepts::Anything });
        self
    }

    /// A text field taking only what a file's name can be — see [`Accepts::FileName`] —
    /// optionally pre-filled.
    pub fn file_name(mut self, label: impl Into<String>, prefill: impl Into<String>) -> Self {
        let (label, value) = (label.into(), prefill.into());
        self.items.push(Item::Text { label, value, accepts: Accepts::FileName });
        self
    }

    /// A text field taking a whole number in `range` — `1..=12`, `0..`, or `..` for any — see
    /// [`Accepts::Number`]; optionally pre-filled. A range with nothing in it objects to every
    /// number.
    pub fn number(
        mut self,
        label: impl Into<String>,
        prefill: impl Into<String>,
        range: impl std::ops::RangeBounds<i64>,
    ) -> Self {
        use std::ops::Bound;
        let min = match range.start_bound() {
            Bound::Included(&min) => Some(min),
            Bound::Excluded(&min) => Some(min.saturating_add(1)),
            Bound::Unbounded => None,
        };
        let max = match range.end_bound() {
            Bound::Included(&max) => Some(max),
            Bound::Excluded(&max) => Some(max.saturating_sub(1)),
            Bound::Unbounded => None,
        };
        let (label, value) = (label.into(), prefill.into());
        self.items.push(Item::Text { label, value, accepts: Accepts::Number { min, max } });
        self
    }

    /// A text field taking a date, a time or both, written in `format` — `"YYYY-MM-DD"`,
    /// `"DD/MM/YY"`, `"HH:MM"`: see [`Accepts::Date`] — optionally pre-filled. Its header shows the
    /// format, `Due (DD/MM/YY):`, since nothing else would say it before the field objects.
    ///
    /// The format is taken as written: a letter that makes no part, like the `M` of `YYYY-M-DD`, is
    /// a character the field types as it is. A definition is refused one instead.
    pub fn date(
        mut self,
        label: impl Into<String>,
        prefill: impl Into<String>,
        format: impl Into<String>,
    ) -> Self {
        let (label, value) = (label.into(), prefill.into());
        self.items.push(Item::Text { label, value, accepts: Accepts::Date { format: format.into() } });
        self
    }

    /// A text field drawn as one `•` per character — see [`Accepts::Secret`] — optionally
    /// pre-filled.
    pub fn secret(mut self, label: impl Into<String>, prefill: impl Into<String>) -> Self {
        let (label, value) = (label.into(), prefill.into());
        self.items.push(Item::Text { label, value, accepts: Accepts::Secret });
        self
    }

    /// Lines of text the user can add to, delete and reorder — see [`Item::Rows`] — opening with
    /// `rows`. Any list of strings, owned or not, where a group's options are `&[&str]`: options
    /// are mostly written into the code, and rows are mostly data read from somewhere.
    pub fn rows(
        mut self,
        label: impl Into<String>,
        rows: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let rows = rows.into_iter().map(Into::into).collect();
        self.items.push(Item::Rows { label: label.into(), rows });
        self
    }

    /// A stepper — see [`Item::Stepper`] — opening on `chosen`, or on the first option when
    /// `chosen` isn't one of them.
    pub fn stepper(mut self, label: impl Into<String>, options: &[&str], chosen: &str) -> Self {
        self.items.push(Item::Stepper {
            label: label.into(),
            options: options.iter().map(|option| (*option).to_string()).collect(),
            chosen: options.iter().position(|option| *option == chosen).unwrap_or(0),
        });
        self
    }

    /// Align interleaved comments with checkbox options (see the `aligned` field).
    pub fn aligned(mut self) -> Self {
        self.aligned = true;
        self
    }

    /// Link identically-worded checkbox options across the form (see `mirror_duplicates`).
    pub fn mirror_duplicates(mut self) -> Self {
        self.mirror_duplicates = true;
        self
    }

    /// Offer a block of tick-boxes, one per tag, that hides entries carrying the tags it clears.
    ///
    /// `label` heads the block; each box is `(terms, wording)`, where the terms are a [`Rule`] in
    /// the `["terminal", "!gui"]` shorthand. Every box starts ticked, so a form opens showing
    /// everything.
    ///
    /// The list is the CALLER's: it decides what is worth filtering on. Entries carry their own
    /// tags already ([`GridRow::tags`]), so nothing has to be registered here twice.
    ///
    /// ## What clearing one does
    ///
    /// An entry is hidden when ANY CLEARED box governs it — that is, when its tags satisfy that
    /// box's rule. Not shown when some other box still does.
    ///
    /// Rules rather than plain tags because the interesting filters are negative. `terminal-only`
    /// is not the `terminal` tag: a thing carrying both `terminal` and `gui` is neither
    /// terminal-only nor GUI-only, and clearing either box must leave it alone. Written as tags
    /// it would vanish from both, which is the wrong answer twice.
    ///
    /// An entry no cleared box governs is never hidden — including an entry with no tags, which
    /// no rule with any positive term can match.
    ///
    /// ```
    /// # use terminal_choice::{Form, GridCell, GridRow};
    /// let row = |label: &str, tags: &[&str]| {
    ///     GridRow::named(label).cells(vec![GridCell::open(None)]).tags(tags)
    /// };
    /// let mut form = Form::new()
    ///     .grid("packages", &["apt"], vec![
    ///         row("ripgrep", &["terminal"]),
    ///         row("zoom", &["gui", "spyware"]),
    ///     ])
    ///     .filters("Include", &[
    ///         (&["terminal", "!gui"][..], "terminal-only"),
    ///         (&["gui", "!terminal"][..], "GUI-only"),
    ///         (&["spyware"][..],           "privacy-infringing"),
    ///     ]);
    ///
    /// assert!(!form.filtered_out(0, 1), "everything shows to begin with");
    ///
    /// // Clearing an exclusion box removes what it governs, other tags notwithstanding.
    /// form.excluded.insert("privacy-infringing".into());
    /// assert!(form.filtered_out(0, 1), "zoom goes, gui tag or not");
    /// assert!(!form.filtered_out(0, 0), "ripgrep is governed by neither");
    ///
    /// // And the negative half: zoom is gui AND terminal-less, so GUI-only governs it too…
    /// form.excluded.clear();
    /// form.excluded.insert("GUI-only".into());
    /// assert!(form.filtered_out(0, 1));
    /// // …while terminal-only does not touch it.
    /// form.excluded.clear();
    /// form.excluded.insert("terminal-only".into());
    /// assert!(!form.filtered_out(0, 1), "zoom is not terminal-only");
    /// assert!(form.filtered_out(0, 0), "ripgrep is");
    /// ```
    pub fn filters(mut self, label: impl Into<String>, boxes: &[(&[&str], &str)]) -> Self {
        self.filter_label = label.into();
        self.filters = boxes.iter().map(|(terms, said)| Rule::of(*said, terms)).collect();
        self
    }

    /// The tags carried by slot `slot` of item `index`.
    #[must_use]
    pub fn tags_at(&self, index: usize, slot: usize) -> &[String] {
        match self.items.get(index) {
            Some(Item::Checkboxes { options, .. } | Item::Radio { options, .. }) => {
                options.get(slot).map_or(&[][..], |o| o.tags.as_slice())
            }
            Some(Item::Grid { rows, .. }) => rows.get(slot).map_or(&[][..], |row| &row.tags),
            _ => &[],
        }
    }

    /// Every box of the filter block, in display order: the ones the caller offered, then one
    /// per ruled-out rule.
    ///
    /// A ruled-out rule gets a box FOR FREE, and that is the whole reason the two lists join
    /// here rather than being drawn separately. A rule that locks entries away has already
    /// decided they cannot be picked; all a box adds is the choice to stop looking at them. It
    /// hides nothing the user could have had — which is what makes it safe to offer, and
    /// different in kind from every other box in the block.
    ///
    /// It also answers the question the greying could not. A dim row with no explanation is a
    /// puzzle; a dim row plus a box carrying the rule's own reason is a sentence. The label does
    /// both jobs, which is why there is one string and not two.
    ///
    /// [`Rule::label`] is the identity in [`Form::excluded`], so a label repeated across the two
    /// lists would make one box work the other's rows. Keep them distinct.
    pub fn filter_boxes(&self) -> impl Iterator<Item = &Rule> {
        self.filters.iter().chain(self.ruled_out.iter())
    }

    /// Whether slot `slot` of item `index` carries a tag the user has cleared.
    #[must_use]
    pub fn filtered_out(&self, index: usize, slot: usize) -> bool {
        if self.excluded.is_empty() {
            return false;
        }
        // A comment row follows its section rather than its own (empty) tags: it is filtered
        // away exactly when everything it was commenting on is, and never on its own account.
        if self.comment_at(index, slot) {
            return self.section_head(index, slot).is_some_and(|head| self.section_emptied(index, head));
        }
        let tags = self.tags_at(index, slot);
        self.filter_boxes()
            .filter(|rule| self.excluded.contains(&rule.label))
            .any(|rule| rule.matches(tags))
    }

    /// Grey out every entry matching one of `rules` — see [`Form::ruled_out`].
    ///
    /// Each pair is the rule's terms and the reason the caller would give a reader:
    /// `(&["needs-network"], "this run is offline")`. Terms take the same `!` negation
    /// [`Rule::of`] reads everywhere else.
    pub fn ruled_out(mut self, rules: &[(&[&str], &str)]) -> Self {
        self.ruled_out = rules.iter().map(|(terms, why)| Rule::of(*why, terms)).collect();
        self
    }

    /// Open with every ruled-out rule's box CLEARED, so the entries nothing can offer are out of
    /// sight until asked for. Call it after [`Form::ruled_out`] is set — it clears the boxes that
    /// exist when it is called.
    ///
    /// The default for a long form, and the reason is what those rows are: noise, not a question.
    /// Greying keeps them visible so a reader knows the choice exists; on a table of hundreds
    /// that visibility is a cost paid on every screen, and the box is the way to pay it only when
    /// wanted. The rows themselves are untouched — hidden, still ticked, still counted.
    pub fn hide_ruled_out(mut self) -> Self {
        for rule in &self.ruled_out {
            self.excluded.insert(rule.label.clone());
        }
        self
    }

    /// Allow at most one chosen entry per rule — see [`Form::exclusive`].
    pub fn exclusive(mut self, rules: &[(&[&str], &str)]) -> Self {
        self.exclusive = rules.iter().map(|(terms, said)| Rule::of(*said, terms)).collect();
        self
    }

    /// Whether slot `slot` of item `index` is one the caller ruled out, and why.
    ///
    /// Evaluated on demand rather than baked into each entry's `enabled` at build time, so that
    /// the answer cannot depend on the order a form was assembled in — the same reason
    /// [`Form::filtered_out`] is a question and not a stored flag.
    #[must_use]
    pub fn ruled_out_at(&self, index: usize, slot: usize) -> Option<&Rule> {
        if self.ruled_out.is_empty() {
            return None;
        }
        let tags = self.tags_at(index, slot);
        self.ruled_out.iter().find(|rule| rule.matches(tags))
    }

    /// Whether slot `slot` of item `index` is CHOSEN — ticked, picked, or, in a grid, ticked in
    /// any column at all.
    ///
    /// A grid row is chosen if any one of its cells is, because the columns are alternative WAYS
    /// of having the one thing the row names — however it was had, it was had.
    #[must_use]
    pub fn chosen_at(&self, index: usize, slot: usize) -> bool {
        match self.items.get(index) {
            Some(Item::Checkboxes { options, .. }) => {
                options.get(slot).is_some_and(|entry| entry.checked)
            }
            Some(Item::Radio { chosen, .. }) => *chosen == Some(slot),
            Some(Item::Grid { rows, .. }) => {
                rows.get(slot).is_some_and(|row| row.cells.iter().any(|cell| cell.checked))
            }
            _ => false,
        }
    }

    /// The tags slot `slot` of item `index` needs a companion to carry.
    #[must_use]
    pub fn requires_at(&self, index: usize, slot: usize) -> &[String] {
        match self.items.get(index) {
            Some(Item::Checkboxes { options, .. } | Item::Radio { options, .. }) => {
                options.get(slot).map_or(&[][..], |entry| entry.requires.as_slice())
            }
            Some(Item::Grid { rows, .. }) => {
                rows.get(slot).map_or(&[][..], |row| row.requires.as_slice())
            }
            _ => &[],
        }
    }

    /// Every tag some chosen entry demands and no chosen entry supplies, in the order first
    /// demanded and without repeats.
    ///
    /// "At least one of EACH", not one of the list: an entry requiring two tags needs a companion
    /// for both, or two requirements would collapse into one that either could answer.
    ///
    /// An entry may satisfy its own requirement, and that is not a loophole worth closing — a
    /// package tagged as the backend it needs really does supply it.
    #[must_use]
    pub fn unmet(&self) -> Vec<String> {
        let chosen: Vec<(usize, usize)> = (0..self.items.len())
            .flat_map(|index| (0..self.slots(index)).map(move |slot| (index, slot)))
            .filter(|(index, slot)| self.chosen_at(*index, *slot))
            .collect();
        let supplied = |want: &String| {
            chosen.iter().any(|(index, slot)| self.tags_at(*index, *slot).contains(want))
        };
        let mut missing: Vec<String> = Vec::new();
        for (index, slot) in &chosen {
            for want in self.requires_at(*index, *slot) {
                if !supplied(want) && !missing.contains(want) {
                    missing.push(want.clone());
                }
            }
        }
        missing
    }

    /// Whether slot `slot` of item `index` would answer something currently demanded — the rows
    /// a form turns green to say "pick one of these".
    #[must_use]
    pub fn wanted_at(&self, index: usize, slot: usize) -> bool {
        self.wanted_among(&self.unmet(), index, slot)
    }

    /// [`Form::wanted_at`], against a [`Form::unmet`] the caller computed once.
    ///
    /// The split exists for the repaint: `unmet` walks every slot, and asking it fresh per row
    /// would make drawing quadratic in the table's length — unnoticeable at sixty rows and a
    /// stutter at the several hundred a long table reaches. One computation per frame, then this
    /// per row.
    #[must_use]
    pub fn wanted_among(&self, unmet: &[String], index: usize, slot: usize) -> bool {
        if unmet.is_empty() || self.chosen_at(index, slot) {
            return false; // already taken; the green is for the ones still to pick from
        }
        let tags = self.tags_at(index, slot);
        unmet.iter().any(|want| tags.contains(want))
    }

    /// The exclusivity rules more than one chosen entry matches — see [`Form::exclusive`].
    #[must_use]
    pub fn conflicts(&self) -> Vec<&Rule> {
        self.exclusive
            .iter()
            .filter(|rule| {
                let hits = (0..self.items.len())
                    .flat_map(|index| (0..self.slots(index)).map(move |slot| (index, slot)))
                    .filter(|(index, slot)| self.chosen_at(*index, *slot))
                    .filter(|(index, slot)| rule.matches(self.tags_at(*index, *slot)))
                    .count();
                hits > 1
            })
            .collect()
    }

    /// Every reason this form refuses to be submitted, as lines to show. Empty means it will go.
    ///
    /// The sources meet HERE and nowhere else. A conflict is a fact about the FORM — one rule
    /// over the whole of it, at most one — and a requirement is a fact about an ENTRY — one rule
    /// per entry, at least one. They are stated in different places for that
    /// reason, and they arrive at the same button, which is why the refusal is one function
    /// rather than competing ones. The third source is a field's value that its [`Accepts`]
    /// objects to — a number out of its range, a date that is no date — named by the field's
    /// label, since the line is drawn under Submit and not beside the field.
    #[must_use]
    pub fn objections(&self) -> Vec<String> {
        let conflicts = self.conflicts().into_iter().map(|rule| rule.label.clone());
        let unmet = self.unmet().into_iter().map(|want| format!("nothing chosen is `{want}`"));
        let values = self.items.iter().filter_map(|item| match item {
            Item::Text { label, value, accepts } => {
                accepts.objection(value).map(|why| format!("{label} {why}"))
            }
            _ => None,
        });
        conflicts.chain(unmet).chain(values).collect()
    }

    /// Make the sub-titles fold (see `collapsible`). Every section opens expanded.
    pub fn collapsible(mut self) -> Self {
        self.collapsible = true;
        self
    }

    /// Let `/` open a search line at the top of the form: the entries shown are then the ones
    /// whose row holds every word typed there — see [`Form::searched_out`]. For the long lists,
    /// where finding the entry is most of the work. Hidden entries keep their answers.
    ///
    /// Called "search" because "filter" is taken: a filter box hides by what an entry IS, its
    /// tags, which the caller chose; a search hides by what an entry SAYS, which the user types.
    pub fn searchable(mut self) -> Self {
        self.searchable = true;
        self
    }

    /// Start with the section above `slot` of item `index` folded shut — for a form that opens
    /// with the long sections out of the way. No effect unless [`Form::collapsible`] is also set,
    /// and none if there is no heading at that slot.
    pub fn folded(mut self, index: usize, slot: usize) -> Self {
        self.collapsed.insert((index, slot));
        self
    }

    /// Open with EVERY section shut — for the long forms, where a screen of section titles is
    /// the overview and each opens on demand. No effect unless [`Form::collapsible`] is also set,
    /// and it must come after the items it folds, since it folds what is there.
    pub fn all_folded(mut self) -> Self {
        for index in 0..self.items.len() {
            for slot in 0..self.slots(index) {
                if self.heading_at(index, slot).is_some() {
                    self.collapsed.insert((index, slot));
                }
            }
        }
        self
    }

    /// How many entries `rule` governs — the number a filter box shows beside its label.
    ///
    /// Counted over EVERY entry, whatever other boxes or folds currently hide. The number is a
    /// fact about the rule, and one that changed as other boxes were cleared would read as the
    /// rule itself changing.
    #[must_use]
    pub fn governed(&self, rule: &Rule) -> usize {
        (0..self.items.len())
            .flat_map(|index| (0..self.slots(index)).map(move |slot| (index, slot)))
            .filter(|(index, slot)| rule.matches(self.tags_at(*index, *slot)))
            .count()
    }

    /// The heading standing above slot `slot` of item `index`, if there is one.
    ///
    /// One place that knows where headings live, so the two shapes that have them — the parallel
    /// `headings` of a choice group, and a grid row's own — are asked the same way.
    #[must_use]
    pub fn heading_at(&self, index: usize, slot: usize) -> Option<&str> {
        match self.items.get(index)? {
            Item::Checkboxes { options, .. } | Item::Radio { options, .. } => {
                options.get(slot)?.heading.as_deref()
            }
            Item::Grid { rows, .. } => rows.get(slot)?.heading.as_deref(),
            _ => None,
        }
    }

    /// How many slots item `index` has — options for a choice group, rows for a grid, none for
    /// anything else.
    pub(crate) fn slots(&self, index: usize) -> usize {
        match self.items.get(index) {
            Some(Item::Checkboxes { options, .. } | Item::Radio { options, .. }) => options.len(),
            Some(Item::Grid { rows, .. }) => rows.len(),
            _ => 0,
        }
    }

    /// The heading that governs slot `slot` — the nearest one at or above it.
    ///
    /// A section runs from its own heading to the next. Slots before the FIRST heading belong to
    /// no section at all and answer `None`: an item may open with a few loose options and only
    /// later break into parts, and those first few can never be folded away.
    pub(crate) fn section_head(&self, index: usize, slot: usize) -> Option<usize> {
        (0..=slot).rev().find(|above| self.heading_at(index, *above).is_some())
    }

    /// The last slot belonging to the section opened at `head` — where its `^` goes.
    pub(crate) fn section_tail(&self, index: usize, head: usize) -> usize {
        (head + 1..self.slots(index))
            .find(|slot| self.heading_at(index, *slot).is_some())
            .unwrap_or_else(|| self.slots(index))
            .saturating_sub(1)
    }

    /// Whether slot `slot` of item `index` is a sub-choice — see [`Choice::sub`].
    ///
    /// Only a checkbox group can nest. A radio picks exactly one of its options, so a box covering
    /// several of them would be picking several; a grid's rows are answers to columns of questions,
    /// not choices that contain each other.
    #[must_use]
    pub fn sub_at(&self, index: usize, slot: usize) -> bool {
        match self.items.get(index) {
            Some(Item::Checkboxes { options, .. }) => options.get(slot).is_some_and(|o| o.sub),
            _ => false,
        }
    }

    /// The slot whose box covers `slot`: itself when it is an ordinary choice, and the choice it
    /// belongs to when it is a sub-choice.
    ///
    /// `None` only for a sub-choice with nothing above it to belong to — a caller can write one,
    /// and it then behaves as an ordinary choice rather than being an error worth refusing.
    /// Whether slot `slot` of item `index` is a comment row — see [`Choice::comment`].
    pub fn comment_at(&self, index: usize, slot: usize) -> bool {
        match self.items.get(index) {
            Some(Item::Checkboxes { options, .. } | Item::Radio { options, .. }) => options.get(slot).is_some_and(|o| o.comment),
            _ => false,
        }
    }

    pub(crate) fn covering(&self, index: usize, slot: usize) -> Option<usize> {
        // A comment cannot be a parent: it has no box for the sub-choices to summarise into.
        (0..=slot).rev().find(|above| !self.sub_at(index, *above) && !self.comment_at(index, *above))
    }

    /// The sub-choices belonging to slot `head` — the unbroken run of them directly below it.
    ///
    /// Empty for a choice with none, and for a sub-choice itself: nesting is ONE level deep. Deeper
    /// would need a tree where the API has a list, and a form deep enough to want one is a form
    /// that wants to be several.
    pub(crate) fn subs_of(&self, index: usize, head: usize) -> std::ops::Range<usize> {
        if self.sub_at(index, head) {
            return head..head;
        }
        let end = (head + 1..self.slots(index))
            .find(|slot| !self.sub_at(index, *slot))
            .unwrap_or_else(|| self.slots(index));
        head + 1..end
    }

    /// Whether slot `slot` of item `index` is out of sight, folded away, filtered away or searched
    /// away.
    ///
    /// One predicate for all, because everything downstream — what draws, what the cursor can
    /// reach — cares only THAT a row is not shown. Two would be two chances to check one and
    /// forget the other.
    pub(crate) fn hidden(&self, index: usize, slot: usize) -> bool {
        let folded = self.collapsible
            && self
                .section_head(index, slot)
                .is_some_and(|head| self.collapsed.contains(&(index, head)));
        folded || self.filtered_out(index, slot) || self.searched_out(index, slot)
    }

    /// Whether every slot of the section opened at `head` has been filtered or searched away.
    ///
    /// A section emptied by a filter is not drawn at all. Leaving its `v`/`^` behind would fill
    /// the screen with headings over nothing, which is the opposite of what a filter is for —
    /// and folding an empty section is a control that does nothing. A search empties one the same
    /// way, and for the same reason.
    pub(crate) fn section_emptied(&self, index: usize, head: usize) -> bool {
        // Comment rows are not counted: a section whose every OPTION is filtered away is empty,
        // whatever it says about itself.
        (self.filter_boxes().next().is_some() || !self.search_words().is_empty())
            && (head..=self.section_tail(index, head))
                .filter(|slot| !self.comment_at(index, *slot))
                .all(|slot| self.filtered_out(index, slot) || self.searched_out(index, slot))
    }

    /// Whether the search leaves slot `slot` of item `index` out: the search line has words, and
    /// the entry's own row — its name and its note, colour aside, case aside — lacks one of them.
    ///
    /// EVERY word, because a word typed is a word more to narrow by: `fire fox` should find
    /// Firefox and not every row that says either. Each is found anywhere in the row, the middle
    /// of a word included, so a few letters of a name find it. Its row only — not its section's
    /// title, nor its tags, which are not drawn: a match the reader cannot see on the row is a row
    /// they cannot account for.
    ///
    /// A comment row follows its section, as it does under a filter: out exactly when everything
    /// it comments on is. Text fields and steppers are no list's entries, and never searched out.
    #[must_use]
    pub fn searched_out(&self, index: usize, slot: usize) -> bool {
        let words = self.search_words();
        if words.is_empty() {
            return false;
        }
        if self.comment_at(index, slot) {
            return self.section_head(index, slot).is_some_and(|head| self.section_emptied(index, head));
        }
        let row = match self.items.get(index) {
            Some(Item::Checkboxes { options, .. } | Item::Radio { options, .. }) => {
                options.get(slot).map(|option| (&option.name, &option.note))
            }
            Some(Item::Grid { rows, .. }) => rows.get(slot).map(|row| (&row.label, &row.note)),
            _ => None,
        };
        let Some((name, note)) = row else { return false };
        let said = format!("{name} {}", note.as_deref().unwrap_or_default());
        let said = console::strip_ansi_codes(&said).to_lowercase();
        !words.iter().all(|word| said.contains(word.as_str()))
    }

    /// How many entries the search finds: every one it leaves in sight, folded away or not, that
    /// no filter box has hidden — the count the search line shows.
    pub(crate) fn found(&self) -> usize {
        (0..self.items.len())
            .flat_map(|index| (0..self.slots(index)).map(move |slot| (index, slot)))
            .filter(|&(index, slot)| {
                !self.comment_at(index, slot)
                    && !self.filtered_out(index, slot)
                    && !self.searched_out(index, slot)
            })
            .count()
    }

    /// The search line's words, lowercased — none while it is shut or blank.
    pub(crate) fn search_words(&self) -> Vec<String> {
        let typed = self.search.as_deref().unwrap_or_default();
        typed.split_whitespace().map(str::to_lowercase).collect()
    }

    /// Where the search line's caret is kept in [`Form::carets`]: past every item's place, as the
    /// line belongs to none of them.
    pub(crate) const SEARCH_LINE: (usize, usize) = (usize::MAX, 0);

    /// Strip colour codes from everything displayed (see `scrub_colors`).
    pub fn scrub_colors(mut self) -> Self {
        self.scrub_colors = true;
        self
    }

    // ——— building from a definition ————————————————————————————————————

    /// Load a form from TOML text. The schema, in full:
    ///
    /// ```toml
    /// title = "Optional title"
    /// searchable = true            # optional: `/` opens a search line — see `Form::searchable`
    /// aligned = true               # optional: comments line up with options — see `Form::aligned`
    /// mirror_duplicates = true     # optional: alike-worded boxes are one — see
    ///                              # `Form::mirror_duplicates`
    /// scrub_colors = true          # optional: no colour codes shown — see `Form::scrub_colors`
    ///
    /// [[item]]
    /// kind = "comment"
    /// text = "Display-only line."
    ///
    /// [[item]]
    /// kind = "checkboxes"
    /// label = "Toppings"           # or "" for none — see `Form::answers_toml`
    /// options = ["olives", "onion"]
    /// checked = ["onion"]          # optional pre-selection
    ///
    /// # A comment on its own line is kept, WHERE IT STANDS: above the item it precedes, or —
    /// # inside an options array — as a sub-title above the option it precedes. Which is how a
    /// # long list reads as sections without becoming several groups and several answers.
    /// [[item]]
    /// kind = "checkboxes"
    /// label = "Packages"
    /// options = [
    ///     # dev-tools
    ///     "zed",
    ///     "helix",
    ///     # security
    ///     # (consecutive lines are one sub-title)
    ///     { name = "mullvad", check_if = "path:mullvad", enabled_if = "path:apt" },
    /// ]
    ///
    /// [[item]]
    /// kind = "radio"
    /// label = "Size"
    /// options = ["S", "M", "L"]
    /// chosen = "M"                 # optional pre-selection
    ///
    /// [[item]]
    /// kind = "text"
    /// label = "Name"
    /// value = "optional prefill"
    /// accepts = "file-name"        # optional: "anything" (the default), "file-name",
    ///                              # "number", "date" or "secret" — see `Accepts`
    ///
    /// [[item]]
    /// kind = "text"
    /// label = "Month"
    /// accepts = "number"
    /// min = 1                      # optional, as is `max`: both ends are in
    /// max = 12
    ///
    /// [[item]]
    /// kind = "text"
    /// label = "Start"
    /// accepts = "date"
    /// format = "DD/MM/YY HH:MM"    # optional: "YYYY-MM-DD" by default — see `Accepts::Date`
    ///
    /// [[item]]
    /// kind = "rows"
    /// label = "Errands"
    /// rows = ["post office", "bank"]  # optional: the rows it opens with
    ///
    /// # Cautions, shown while their condition holds. Optional, any number. Each file states its
    /// # own rules and its own wording — nothing about them is known to this crate in advance.
    /// [[warning]]
    /// text = "Olives and pineapple together — unusual, but allowed."
    /// when = { kind = "checked", label = "Toppings", options = ["olives", "pineapple"] }
    ///
    /// [[warning]]
    /// text = "More than one of these is probably an accident."
    /// when = { kind = "checked_at_least", label = "Toppings", options = ["olives", "onion"], count = 2 }
    /// ```
    ///
    /// The condition kinds are `checked`, `unchecked` and `checked_at_least` (each taking
    /// `label` + `options`, the last also `count`), `chosen` (`label` + `option`, for a radio),
    /// and the combinators `all`, `any` and `not`, which nest under `of`:
    ///
    /// ```toml
    /// [[warning]]
    /// text = "A container runtime was picked, but no CLI to drive it."
    /// when = { kind = "all", of = [
    ///     { kind = "checked",   label = "Runtime", options = ["docker"] },
    ///     { kind = "unchecked", label = "Tools",   options = ["docker-compose"] },
    /// ] }
    /// ```
    ///
    /// A rule naming a label or option the form does not have is refused here rather than
    /// silently never firing. For a rule this vocabulary cannot express, hand a closure to
    /// [`run_with_warnings`] instead — the two are shown together.
    ///
    /// ## Options that say more than their name
    ///
    /// An option is a bare string, or a table when it has more to say:
    ///
    /// - `name` — what it is called, and what the answers give back.
    /// - `check_if` — a predicate; when it holds, the box starts ticked.
    /// - `enabled_if` — a predicate; when it does NOT hold, the box is drawn dim and the cursor
    ///   skips it, so no key can change it. It keeps its state and still counts in the answers.
    ///
    /// The predicates are opaque strings: this crate never interprets `"path:zed"`, it hands it
    /// to whoever loaded the form. Use [`Form::from_toml_with`] to supply that answer; through
    /// this door nobody answers, so no box is pre-ticked and every box stays usable.
    pub fn from_toml(text: &str) -> Result<Self, String> {
        definition::from_toml(text, None)
    }

    /// [`Form::from_toml`], with somebody to answer the file's `check_if` / `enabled_if`
    /// predicates.
    ///
    /// Those are opaque strings here: `"path:zed"` means nothing to this crate, and `resolve`
    /// says whether it is true where the form is running. Same division as warnings — a form
    /// library cannot know what makes a box worth pre-ticking in somebody else's world, so it
    /// carries the question and the caller answers it.
    ///
    /// [`Form::from_toml`] is this with nobody answering, and the two unanswered defaults differ
    /// deliberately: an unanswered `check_if` leaves its box clear, an unanswered `enabled_if`
    /// leaves its box usable. A form nobody can touch would be the worse failure.
    ///
    /// ```
    /// # use terminal_choice::{Form, Item};
    /// let text = r#"
    ///     [[item]]
    ///     kind = "checkboxes"
    ///     label = "Packages"
    ///     options = [
    ///         { name = "zed", check_if = "installed:zed" },
    ///         { name = "apt", enabled_if = "never" },
    ///     ]
    /// "#;
    /// let form = Form::from_toml_with(text, |spec| spec.starts_with("installed:")).unwrap();
    /// let Item::Checkboxes { options, .. } = &form.items[0] else { panic!() };
    /// assert_eq!(options[0].checked, true, "the caller's check said yes");
    /// assert_eq!(options[1].checked, false);
    /// assert_eq!(options[1].enabled, false, "and apt is not this user's to change");
    /// ```
    pub fn from_toml_with(text: &str, resolve: impl Fn(&str) -> bool) -> Result<Self, String> {
        definition::from_toml(text, Some(&resolve))
    }

    /// Build a form from CLI-style flags, in the order given:
    /// `--title T`, `--comment TEXT`, `--checkbox "Label: a, b, c"`, `--radio "Label: a, b, c"`,
    /// `--text "Label"`. A trailing `= …` pre-selects: `--radio "Size: S, M, L = M"`,
    /// `--checkbox "Tops: a, b = a, b"`, `--text "Name = prefill"`.
    pub fn from_args<I>(args: I) -> Result<Self, String>
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        definition::from_args(args.into_iter().map(Into::into))
    }

    // ——— reading the answers ————————————————————————————————————————————

    /// The checked options of the checkbox group called `label`.
    pub fn checked(&self, label: &str) -> Vec<&str> {
        self.items
            .iter()
            .find_map(|item| match item {
                Item::Checkboxes { label: l, options, .. } if l == label => Some(
                    options.iter().filter(|o| o.checked).map(|o| o.name.as_str()).collect(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// How many of `options` are checked in the group `label` — `None` when the form has no such
    /// checkbox group at all, which is the distinction that keeps [`Condition::Unchecked`] from
    /// being trivially true against a field that isn't there.
    fn _checked_among(&self, label: &str, options: &[String]) -> Option<usize> {
        self.items.iter().find_map(|item| match item {
            Item::Checkboxes { label: name, options: all, .. } if name == label => Some(
                all.iter()
                    .filter(|o| o.checked && options.contains(&o.name))
                    .count(),
            ),
            _ => None,
        })
    }

    /// The form's OWN warnings whose conditions hold right now, in definition order. A run also
    /// shows whatever [`run_with_warnings`]' closure adds; this is only the declared half.
    #[must_use]
    pub fn active_warnings(&self) -> Vec<&str> {
        self.warnings
            .iter()
            .filter(|warning| warning.when.holds(self))
            .map(|warning| warning.text.as_str())
            .collect()
    }

    /// The chosen option of the radio group or stepper called `label` — for a radio, if one was
    /// picked; a stepper always has one.
    pub fn chosen(&self, label: &str) -> Option<&str> {
        self.items.iter().find_map(|item| match item {
            Item::Radio { label: l, options, chosen, .. } if l == label => {
                chosen.and_then(|index| options.get(index)).map(|o| o.name.as_str())
            }
            Item::Stepper { label: l, options, chosen } if l == label => {
                options.get(*chosen).map(String::as_str)
            }
            _ => None,
        })
    }

    /// The current value of the text field called `label`.
    pub fn text_value(&self, label: &str) -> Option<&str> {
        self.items.iter().find_map(|item| match item {
            Item::Text { label: l, value, .. } if l == label => Some(value.as_str()),
            _ => None,
        })
    }

    /// The rows of the rows item called `label`, in order, the blank ones left out — none when
    /// there is no such item, as for a checkbox group nobody ticked.
    pub fn row_values(&self, label: &str) -> Vec<&str> {
        let rows = self.items.iter().find_map(|item| match item {
            Item::Rows { label: l, rows } if l == label => Some(rows),
            _ => None,
        });
        rows.map_or_else(Vec::new, |rows| _written(rows).collect())
    }

    /// Each question — every item but a comment — with the key its answer goes under: its label,
    /// or, for one without, its place among the questions, `#1` for the first. A comment takes no
    /// place, so none added anywhere moves a key: not a [`Form::comment`], and not a definition
    /// file's `# note`, which arrives as one.
    pub(crate) fn answer_keys(&self) -> impl Iterator<Item = (&Item, String)> {
        self.items
            .iter()
            .filter_map(|item| item.label().map(|label| (item, label)))
            .enumerate()
            .map(|(at, (item, label))| match label {
                "" => (item, format!("#{}", at + 1)),
                label => (item, label.to_string()),
            })
    }

    /// Every answer as one TOML document, labels as keys: text fields and steppers as strings,
    /// radios as strings (omitted while unchosen), checkbox groups as arrays (present even when
    /// empty — "asked, none apply" is an answer), rows as arrays, grids as tables. Comments
    /// contribute nothing. An item with an EMPTY label answers under its place among the questions
    /// instead — `"#2"` for the second item that is not a comment — since "" as a key would
    /// collide the moment there were two.
    pub fn answers_toml(&self) -> String {
        let mut table = toml::value::Table::new();
        for (item, key) in self.answer_keys() {
            match item {
                // Never among them: a comment is no question.
                Item::Comment(_) => {}
                Item::Checkboxes { options, .. } => {
                    let picked: Vec<toml::Value> = options
                        .iter()
                        .filter(|o| o.checked)
                        .map(|o| toml::Value::String(o.name.clone()))
                        .collect();
                    table.insert(key, toml::Value::Array(picked));
                }
                Item::Radio { options, chosen, .. } => {
                    if let Some(option) = chosen.and_then(|index| options.get(index)) {
                        table.insert(key, toml::Value::String(option.name.clone()));
                    }
                }
                Item::Text { value, .. } => {
                    table.insert(key, toml::Value::String(value.clone()));
                }
                Item::Stepper { options, chosen, .. } => {
                    if let Some(value) = options.get(*chosen) {
                        table.insert(key, toml::Value::String(value.clone()));
                    }
                }
                // Present even when empty, as a checkbox group is: "none" is an answer.
                Item::Rows { rows, .. } => {
                    let written = _written(rows).map(|row| toml::Value::String(row.to_string()));
                    table.insert(key, toml::Value::Array(written.collect()));
                }
                // A grid answers in two dimensions, so it answers as a table of them: each row
                // that has anything ticked maps to the columns it ticked. A row with none is
                // omitted rather than written empty — unlike a checkbox group, where "asked,
                // none apply" is itself the answer, a blank grid row is simply not part of it.
                Item::Grid { columns, rows, .. } => {
                    let mut picked = toml::value::Table::new();
                    for row in rows {
                        let ticked: Vec<toml::Value> = row
                            .cells
                            .iter()
                            .enumerate()
                            .filter(|(_, cell)| cell.checked)
                            .filter_map(|(at, _)| columns.get(at))
                            .map(|column| toml::Value::String(column.clone()))
                            .collect();
                        if !ticked.is_empty() {
                            picked.insert(row.label.clone(), toml::Value::Array(ticked));
                        }
                    }
                    table.insert(key, toml::Value::Table(picked));
                }
            }
        }
        // `to_string` is the DOCUMENT serializer. Display on a bare Value renders the inline
        // form (`{ key = … }`), which is a value, not a document — it doesn't even reparse.
        // A string-keyed string-valued table cannot fail to serialize.
        toml::to_string(&toml::Value::Table(table)).expect("plain tables always serialize")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Form {
        Form::new()
            .title("Order")
            .comment("Pick what you want.")
            .checkboxes("Toppings", &["olives", "onion", "feta"])
            .radio("Size", &["S", "M", "L"])
            .text("Name", "")
    }

    #[test]
    fn accessors_read_back_what_was_set() {
        let mut form = sample();
        let Item::Checkboxes { options, .. } = &mut form.items[1] else { panic!() };
        options[0].checked = true;
        options[2].checked = true;
        let Item::Radio { chosen, .. } = &mut form.items[2] else { panic!() };
        *chosen = Some(1);
        let Item::Text { value, .. } = &mut form.items[3] else { panic!() };
        *value = "Ada".into();

        assert_eq!(form.checked("Toppings"), ["olives", "feta"]);
        assert_eq!(form.chosen("Size"), Some("M"));
        assert_eq!(form.text_value("Name"), Some("Ada"));
        // Asking for something that isn't there answers emptily rather than lying.
        assert!(form.checked("Size").is_empty(), "a radio is not a checkbox group");
        assert_eq!(form.chosen("Nope"), None);
    }

    /// The shape most declared warnings have: several options mean the same KIND of thing, and
    /// picking two of that kind at once is odd enough to say so — without forbidding it.
    #[test]
    fn a_count_threshold_catches_two_of_a_kind() {
        let vpns = ["mullvad", "wireguard", "proton"].map(String::from).to_vec();
        let mut form = Form::new()
            .checkboxes("packages", &["mullvad", "wireguard", "proton", "zed"])
            .warning(
                "More than one VPN client — unusual, but allowed.",
                Condition::CheckedAtLeast { label: "packages".into(), options: vpns, count: 2 },
            );
        let tick = |form: &mut Form, slots: &[usize]| {
            let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
            options.iter_mut().for_each(|option| option.checked = false);
            slots.iter().for_each(|slot| options[*slot].checked = true);
        };

        assert!(form.active_warnings().is_empty(), "nothing picked yet");
        tick(&mut form, &[0]);
        assert!(form.active_warnings().is_empty(), "one VPN is a normal choice");
        tick(&mut form, &[0, 3]);
        assert!(form.active_warnings().is_empty(), "an unlisted package does not count");
        tick(&mut form, &[0, 1]);
        assert_eq!(form.active_warnings().len(), 1, "two VPNs is the case being warned about");
        tick(&mut form, &[0, 1, 2]);
        assert_eq!(form.active_warnings().len(), 1, "three warns once, not three times");
    }

    /// Each leaf, and the rule that separates them: a condition against a group the form does not
    /// have is FALSE, never vacuously true — otherwise `Unchecked` would fire on every form that
    /// simply lacks the field, which is the loudest possible way to be useless.
    #[test]
    fn a_condition_against_a_missing_group_stays_quiet() {
        let mut form = Form::new().checkboxes("Tops", &["a", "b"]).radio("Size", &["S", "M"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = true;
        let Item::Radio { chosen, .. } = &mut form.items[1] else { panic!() };
        *chosen = Some(1);

        let listed = |names: &[&str]| names.iter().map(|n| (*n).to_string()).collect::<Vec<_>>();
        let on = |label: &str, names: &[&str]| Condition::Checked {
            label: label.into(),
            options: listed(names),
        };
        let off = |label: &str, names: &[&str]| Condition::Unchecked {
            label: label.into(),
            options: listed(names),
        };

        assert!(on("Tops", &["a"]).holds(&form));
        assert!(!on("Tops", &["a", "b"]).holds(&form), "`checked` means ALL of them");
        assert!(off("Tops", &["b"]).holds(&form));
        assert!(!off("Tops", &["a", "b"]).holds(&form), "one of them is checked");
        assert!(Condition::Chosen { label: "Size".into(), option: "M".into() }.holds(&form));
        assert!(!Condition::Chosen { label: "Size".into(), option: "S".into() }.holds(&form));

        // The asymmetry that matters: absent group, never true — not even for `unchecked`.
        assert!(!on("Nope", &["a"]).holds(&form));
        assert!(!off("Nope", &["a"]).holds(&form), "absent is not the same as empty");
        assert!(
            !Condition::Chosen { label: "Tops".into(), option: "a".into() }.holds(&form),
            "a checkbox group is not a radio"
        );
    }

    /// The combinators, including what the two empty cases mean — `All` of nothing holds (nothing
    /// contradicts it), `Any` of nothing does not (nothing supports it).
    #[test]
    fn combinators_nest_and_the_empty_cases_differ() {
        let mut form = Form::new().checkboxes("Tops", &["a", "b"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = true;
        let on = Condition::Checked { label: "Tops".into(), options: vec!["a".into()] };
        let off = Condition::Checked { label: "Tops".into(), options: vec!["b".into()] };

        assert!(Condition::All(vec![on.clone()]).holds(&form));
        assert!(!Condition::All(vec![on.clone(), off.clone()]).holds(&form));
        assert!(Condition::Any(vec![on.clone(), off.clone()]).holds(&form));
        assert!(!Condition::Any(vec![off.clone()]).holds(&form));
        assert!(Condition::Not(Box::new(off.clone())).holds(&form));
        assert!(Condition::All(vec![]).holds(&form), "nothing contradicts an empty All");
        assert!(!Condition::Any(vec![]).holds(&form), "nothing supports an empty Any");
        assert!(Condition::All(vec![on, Condition::Not(Box::new(off))]).holds(&form), "nests");
    }

    /// Warnings are commentary on the answers, not part of them.
    #[test]
    fn warnings_never_reach_the_answers() {
        let form =
            Form::new().checkboxes("Tops", &["a"]).warning("noisy", Condition::All(vec![]));
        assert_eq!(form.active_warnings(), ["noisy"], "an empty All always holds");
        assert!(!form.answers_toml().contains("noisy"), "{}", form.answers_toml());
    }

    #[test]
    fn answers_serialize_as_one_toml_document() {
        let mut form = sample();
        let Item::Checkboxes { options, .. } = &mut form.items[1] else { panic!() };
        options[1].checked = true;
        let Item::Text { value, .. } = &mut form.items[3] else { panic!() };
        *value = "Ada".into();

        let answers = form.answers_toml();
        assert!(answers.contains(r#"Toppings = ["onion"]"#), "{answers}");
        assert!(answers.contains(r#"Name = "Ada""#), "{answers}");
        assert!(!answers.contains("Size"), "an unchosen radio is omitted: {answers}");
        assert!(!answers.contains("Pick what"), "comments are not answers: {answers}");
        let stepped = Form::new().stepper("Urgency", &["1", "2"], "2").stepper("", &["x"], "x");
        assert_eq!(
            stepped.answers_toml(),
            "\"#2\" = \"x\"\nUrgency = \"2\"\n",
            "a stepper answers its value — one without a label, under its place"
        );
        // The document must parse back — labels with spaces and quotes included.
        let form2 = Form::new().text("Full name", "O'Brien \"Bob\"");
        let parsed: toml::Value = toml::from_str(&form2.answers_toml()).expect("valid TOML out");
        assert_eq!(
            parsed.get("Full name").and_then(|v| v.as_str()),
            Some("O'Brien \"Bob\""),
            "keys and values survive quoting"
        );
    }

    /// An item without a label answers under its place among the questions — every item but a
    /// comment, labelled or not, counted from 1 — whatever kind it is. A comment takes no place.
    #[test]
    fn an_unlabelled_item_answers_under_its_place_among_the_questions() {
        let mut form = Form::new()
            .comment("About you")
            .text("Name", "Ada")
            .text("", "Main St 1")
            .comment("How")
            .radio("", &["fast", "slow"])
            .checkboxes("", &["olives"])
            .stepper("", &["S", "M"], "M")
            .rows("", ["post office", ""])
            .grid("", &["apt"], vec![GridRow::named("zed").cells(vec![GridCell::set(None)])]);
        let Item::Radio { chosen, .. } = &mut form.items[4] else { panic!() };
        *chosen = Some(0);
        let answers: toml::Table = toml::from_str(&form.answers_toml()).expect("valid TOML out");
        let expected: toml::Table = toml::from_str(
            r##"
            Name = "Ada"
            "#2" = "Main St 1"
            "#3" = "fast"
            "#4" = []
            "#5" = "M"
            "#6" = ["post office"]
            "#7" = { zed = ["apt"] }
            "##,
        )
        .unwrap();
        assert_eq!(answers, expected);
    }

    // ——— requirements, conflicts, and what they do to Submit ———————————————

    /// A grid of packages, each row one tag and one requirement, ticked where `on` says.
    fn table(rows: &[(&str, &[&str], &[&str], bool)]) -> Form {
        Form::new().grid(
            "",
            &["apt"],
            rows.iter()
                .map(|(name, tags, requires, on)| {
                    GridRow::named(*name)
                        .cells(vec![if *on { GridCell::set(None) } else { GridCell::open(None) }])
                        .tags(tags)
                        .requires(requires)
                })
                .collect(),
        )
    }

    /// The dependency is said in TAGS, so any of several packages can answer it — which is the
    /// whole reason it is not said in names. Nothing is demanded until the dependent is chosen.
    #[test]
    fn a_requirement_names_a_kind_of_companion_not_a_particular_one() {
        let nothing_picked =
            table(&[("ncmpcpp", &[], &["audio-backend"], false), ("mpd", &["audio-backend"], &[], false)]);
        assert!(nothing_picked.unmet().is_empty(), "an unchosen entry demands nothing");

        let unmet = table(&[
            ("ncmpcpp", &[], &["audio-backend"], true),
            ("mpd", &["audio-backend"], &[], false),
            ("mpv", &[], &[], false),
        ]);
        assert_eq!(unmet.unmet(), ["audio-backend"]);
        assert!(unmet.wanted_at(0, 1), "mpd would answer it, so it goes green");
        assert!(!unmet.wanted_at(0, 2), "mpv would not");
        assert!(!unmet.wanted_at(0, 0), "nor does the entry that is asking");

        let met = table(&[
            ("ncmpcpp", &[], &["audio-backend"], true),
            ("mpd", &["audio-backend"], &[], true),
        ]);
        assert!(met.unmet().is_empty(), "a chosen supplier settles it");
        assert!(!met.wanted_at(0, 1), "and the green stops the moment it is picked");
    }

    /// "At least one of EACH", not one of the list. Two demands collapsing into one that either
    /// could answer is the mistake this pins down.
    #[test]
    fn two_requirements_need_two_companions() {
        let half = table(&[
            ("thing", &[], &["audio-backend", "session"], true),
            ("mpd", &["audio-backend"], &[], true),
            ("wayland-session", &["session"], &[], false),
        ]);
        assert_eq!(half.unmet(), ["session"], "one answered, one still open");

        // An entry may answer its own demand: a package tagged as the backend it needs really
        // does supply it, and calling that a loophole would forbid a true statement.
        let itself = table(&[("mpd", &["audio-backend"], &["audio-backend"], true)]);
        assert!(itself.unmet().is_empty());
    }

    /// Exclusivity is one rule over the WHOLE form, and it takes two chosen entries to break —
    /// which is the difference between "at most one" and "none".
    #[test]
    fn at_most_one_chosen_entry_may_match_an_exclusive_rule() {
        let one_of_each = |a: bool, b: bool| {
            let mut form = table(&[("gdm", &["display-manager"], &[], a), ("sddm", &["display-manager"], &[], b)]);
            form.exclusive = vec![Rule::of("only one display manager", &["display-manager"])];
            form
        };
        assert!(one_of_each(false, false).conflicts().is_empty(), "none is fine");
        assert!(one_of_each(true, false).conflicts().is_empty(), "one is the point");
        let both = one_of_each(true, true);
        assert_eq!(both.conflicts().len(), 1);
        assert_eq!(both.objections(), ["only one display manager"]);
    }

    /// The two sources meet at the button and only there — a fact about the form and a fact about
    /// an entry in it, arriving as one list of reasons not to go.
    #[test]
    fn objections_gather_both_kinds_and_are_empty_when_the_form_is_sound() {
        let mut form = table(&[
            ("gdm", &["display-manager"], &[], true),
            ("sddm", &["display-manager"], &[], true),
            ("ncmpcpp", &[], &["audio-backend"], true),
        ]);
        form.exclusive = vec![Rule::of("only one display manager", &["display-manager"])];
        assert_eq!(
            form.objections(),
            ["only one display manager", "nothing chosen is `audio-backend`"]
        );

        let sound = table(&[("ncmpcpp", &[], &["audio-backend"], true), ("mpd", &["audio-backend"], &[], true)]);
        assert!(sound.objections().is_empty(), "nothing to say, so it may go");
    }

    /// A field's value is the third source, named by the field's label — the line is drawn under
    /// Submit, away from the field — and listed after the other two. A plain text field takes
    /// anything, so it never objects.
    #[test]
    fn a_value_its_field_will_not_take_is_an_objection_naming_the_field() {
        let mut form = table(&[("ncmpcpp", &[], &["audio-backend"], true)])
            .number("Month", "13", 1..=12)
            .date("Due", "2026-02-30", "YYYY-MM-DD")
            .text("Name", "13");
        assert_eq!(
            form.objections(),
            [
                "nothing chosen is `audio-backend`",
                "Month takes a whole number from 1 to 12",
                "Due takes a date written YYYY-MM-DD",
            ]
        );
        for (index, fixed) in [(1, "12"), (2, "2026-02-28")] {
            let Item::Text { value, .. } = &mut form.items[index] else { panic!("a field") };
            *value = fixed.to_string();
        }
        assert_eq!(form.objections(), ["nothing chosen is `audio-backend`"]);
    }

    /// A number field takes digits, and a `-` only first and only where the range reaches below
    /// zero: the keys a number in its range can be typed with. Every other key is refused.
    #[test]
    fn a_number_field_takes_digits_and_a_minus_where_one_can_lead() {
        let month = Accepts::Number { min: Some(1), max: Some(12) };
        let offset = Accepts::Number { min: Some(-5), max: Some(5) };
        let any = Accepts::Number { min: None, max: None };
        assert_eq!(month.typed("1", '3'), Some('3'), "13 is no month, but a month's keys type it");
        assert_eq!(
            (month.typed("", '-'), offset.typed("", '-'), any.typed("", '-')),
            (None, Some('-'), Some('-')),
            "a minus only where a number below zero is in range"
        );
        assert_eq!(offset.typed("3", '-'), None, "a minus leads or is nothing");
        for refused in ['a', ' ', '.', ',', '+', '\u{e}'] {
            assert_eq!(any.typed("1", refused), None, "{refused:?}");
        }
    }

    /// What a number field says against a value is what it takes, so one line is right about
    /// every way of being wrong. Blank is no number and no objection: it answers `""`.
    #[test]
    fn a_number_field_objects_to_what_is_out_of_range_or_no_number() {
        let says = |min, max, value| Accepts::Number { min, max }.objection(value);
        let month = |value| says(Some(1), Some(12), value);
        assert_eq!((month("1"), month("12"), month("07")), (None, None, None));
        for wrong in ["0", "13", "-", "-1", "+5", "99999999999999999999"] {
            assert_eq!(month(wrong).as_deref(), Some("takes a whole number from 1 to 12"), "{wrong:?}");
        }
        assert_eq!(month(""), None, "blank");
        assert_eq!(says(Some(1), None, "0").as_deref(), Some("takes a whole number of at least 1"));
        assert_eq!(says(None, Some(12), "13").as_deref(), Some("takes a whole number of at most 12"));
        assert_eq!(says(None, None, "-").as_deref(), Some("takes a whole number"));
        assert_eq!(says(None, None, "-9223372036854775808"), None, "the whole of i64");
    }

    /// A date field takes digits, and a separator — whichever one a hand is used to — which types
    /// as the one its format writes at the caret. Every other key is refused.
    #[test]
    fn a_date_field_takes_digits_and_types_any_separator_as_its_format_s() {
        let iso = Accepts::Date { format: "YYYY-MM-DD".into() };
        let keys = [('7', Some('7')), ('-', Some('-')), (' ', Some('-')), ('/', Some('-')), (':', Some('-'))];
        for (key, typed) in keys.into_iter().chain([('a', None), ('\u{e}', None)]) {
            assert_eq!(iso.typed("2026", key), typed, "{key:?}");
        }
        assert_eq!(Accepts::Date { format: "HH:MM".into() }.typed("09", '.'), Some(':'));
    }

    /// A date is a day of the calendar written as its format says: for `YYYY-MM-DD` four digits,
    /// two and two, a month the year has and a day the month has — the 29th of February by the
    /// Gregorian leap-year rule. The objection names the format, and what it asks for.
    #[test]
    fn a_date_field_objects_to_what_is_no_day_of_the_calendar() {
        let iso = Accepts::Date { format: "YYYY-MM-DD".into() };
        for date in ["2026-12-04", "2024-02-29", "2000-02-29", "2026-04-30", "0001-01-01"] {
            assert_eq!(iso.objection(date), None, "{date}");
        }
        let wrong = [
            "2026-02-29", "1900-02-29", "2026-04-31", "2026-13-01", "2026-00-10", "2026-12-00",
            "2026-12-4", "2026-1-04", "26-12-04", "20261204", "2026-12-04-", "2026--12-04", "-",
        ];
        for value in wrong {
            assert_eq!(iso.objection(value).as_deref(), Some("takes a date written YYYY-MM-DD"), "{value}");
        }
        assert_eq!(iso.objection(""), None, "blank");
        let says = |format: &str, value: &str| Accepts::Date { format: format.into() }.objection(value);
        assert_eq!(says("HH:MM", "25:00").as_deref(), Some("takes a time written HH:MM"));
        assert_eq!(
            says("YYYY-MM-DD HH:MM", "2026-12-04 9:30").as_deref(),
            Some("takes a date and time written YYYY-MM-DD HH:MM")
        );
        assert_eq!(says("DD/MM/YY", "04/12/26"), None);
    }

    /// The builder reads a Rust range as Rust reads it — `1..13` stops short of 13 — into the two
    /// bounds a number field keeps, either end open.
    #[test]
    fn a_number_field_s_range_is_read_as_rust_reads_it() {
        let bounds = |form: Form| match form.items[0] {
            Item::Text { accepts: Accepts::Number { min, max }, .. } => (min, max),
            _ => panic!("a number field"),
        };
        assert_eq!(bounds(Form::new().number("n", "", 1..=12)), (Some(1), Some(12)));
        assert_eq!(bounds(Form::new().number("n", "", 1..13)), (Some(1), Some(12)));
        assert_eq!(bounds(Form::new().number("n", "", 0..)), (Some(0), None));
        assert_eq!(bounds(Form::new().number("n", "", ..=5)), (None, Some(5)));
        assert_eq!(bounds(Form::new().number("n", "", ..)), (None, None));
    }

    /// A grid row is chosen if ANY of its columns is: the columns are alternative ways of having
    /// the one thing the row names, and however it was had, it was had.
    #[test]
    fn a_grid_row_counts_as_chosen_through_any_one_column() {
        let form = Form::new().grid(
            "",
            &["apt", "flatpak"],
            vec![GridRow::named("brave").cells(vec![GridCell::open(None), GridCell::set(None)]).tags(&["browser"])],
        );
        assert!(form.chosen_at(0, 0), "ticked in the second column, so it is had");
    }

    /// Greying is a claim from OUTSIDE the form, so it is a rule the caller supplies rather than
    /// state on the entry — and it says why, which is what the label is for.
    #[test]
    fn a_ruled_out_entry_is_named_by_its_tags_and_carries_its_reason() {
        let form = table(&[("hyprland", &["wayland-only"], &[], false), ("i3", &["x11-only"], &[], false)])
            .ruled_out(&[(&["wayland-only"], "this session is X11")]);
        assert_eq!(form.ruled_out_at(0, 0).map(|rule| rule.label.as_str()), Some("this session is X11"));
        assert_eq!(form.ruled_out_at(0, 1), None, "i3 is the one that runs here");

        // No rules at all is the common case and must not cost a tag lookup per row.
        assert_eq!(table(&[("i3", &["x11-only"], &[], false)]).ruled_out_at(0, 0), None);
    }

    /// Opening shut is a whole-form choice, taken after the items exist: every heading slot and
    /// only those, and nothing at all if asked before there is anything to fold.
    #[test]
    fn all_folded_shuts_every_section_that_exists_when_it_is_asked() {
        let rows = || {
            vec![
                GridRow::named("a").heading("one").cells(vec![GridCell::open(None)]),
                GridRow::named("b").cells(vec![GridCell::open(None)]),
                GridRow::named("c").heading("two").cells(vec![GridCell::open(None)]),
            ]
        };
        let shut = Form::new().collapsible().grid("", &["apt"], rows()).all_folded();
        assert_eq!(shut.collapsed, [(0, 0), (0, 2)].into_iter().collect());
        // Everything under a shut section is away, its heading slot's own row included — the fold
        // row drawn by `_folds` stands in for it, and is not a slot.
        assert!(shut.hidden(0, 0) && shut.hidden(0, 1), "`a` and `b` are folded under `one`");
        assert!(shut.hidden(0, 2), "and `c` under `two`");

        let early = Form::new().collapsible().all_folded().grid("", &["apt"], rows());
        assert!(early.collapsed.is_empty(), "asked before the grid existed: nothing to fold");
    }

    /// The count beside a filter box is a fact about the rule, not about the screen: it counts
    /// every entry the rule matches, whatever other boxes or folds are hiding.
    #[test]
    fn a_rule_governs_the_same_count_however_much_is_hidden() {
        let mut form = table(&[
            ("rg", &["terminal"], &[], false),
            ("mpv", &["gui"], &[], false),
            ("cmus", &["terminal"], &[], false),
        ]);
        let terminal_only = Rule::of("terminal-only", &["terminal", "!gui"]);
        assert_eq!(form.governed(&terminal_only), 2);
        assert_eq!(form.governed(&Rule::of("spyware", &["spyware"])), 0, "governing nothing is a count too");

        form.filters = vec![terminal_only.clone()];
        form.excluded.insert("terminal-only".into());
        assert!(form.filtered_out(0, 0), "rg is hidden by the cleared box");
        assert_eq!(form.governed(&terminal_only), 2, "and still counted: the rule did not change");
    }

    /// The incompatibility boxes can open cleared: their rows hide from the first frame and come
    /// back through the box, the ordinary filters are untouched, and a form with no such rules is
    /// unchanged by asking.
    #[test]
    fn hiding_ruled_out_clears_exactly_those_boxes() {
        let mut form = table(&[("hyprland", &["wayland-only"], &[], false), ("i3", &["x11-only"], &[], false)])
            .ruled_out(&[(&["wayland-only"], "this session is X11")]);
        form.filters = vec![Rule::of("terminal-only", &["terminal", "!gui"])];
        assert!(form.excluded.is_empty(), "nothing hidden until asked");
        let form = form.hide_ruled_out();
        assert_eq!(form.excluded.iter().collect::<Vec<_>>(), ["this session is X11"]);
        assert!(form.filtered_out(0, 0), "the wayland row is out of sight");
        assert!(!form.filtered_out(0, 1), "the X11 one is not");
        assert!(table(&[("i3", &["x11-only"], &[], false)]).hide_ruled_out().excluded.is_empty());
    }
}
