//! The interactive part, built to be tested without a terminal: `focusables` maps a form to
//! its interactive rows, `render` draws the whole form as plain lines, and `apply` is the
//! entire key-handling truth — all pure. [`run`] is the only thing that touches a terminal, and
//! it is a dozen lines of loop around them.

use crate::{Choice, Form, Item};
use console::{Key, Term};

/// How a run ended: with the answers meant, or abandoned (whatever was half-filled stays in the
/// form, but the caller should treat it as noise).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Submitted,
    Cancelled,
}

/// A key that cancels a form only when pressed twice in a row.
///
/// Once is too easy to press by mistake. Ctrl+C is a terminal user's reflex for "stop", and Esc a
/// reflex for leaving whatever is open — a search, a field — so one press too many would throw
/// away every answer given. The first press puts a line under the form saying what a second would
/// do. Any other key, or two seconds without one, takes it back.
///
/// A [`crate::Menu`] asks twice for Ctrl+C alone: a menu is one question, and an Esc there throws
/// away no answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelKey {
    CtrlC,
    Esc,
}

impl CancelKey {
    /// The line drawn in place of the keys line while this key waits for its second press.
    pub(crate) const fn again(self) -> &'static str {
        match self {
            Self::CtrlC => "press ctrl+c again to cancel",
            Self::Esc => "press esc again to cancel",
        }
    }
}

/// How long a cancel key's first press waits for the second — see [`CancelKey`].
///
/// Long enough to read the five words that say what the first press did and press the key again.
/// At an adult's average silent-reading pace, about four words a second, reading takes about one
/// and a quarter seconds. Short enough that a press much later counts as a new first press.
pub(crate) const CANCEL_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// When the first press `armed` stops waiting for its second: [`CANCEL_WINDOW`] from now, or
/// never, when nothing is armed. What both run loops hand [`_await_input`] after each key.
pub(crate) fn _armed_until(armed: Option<CancelKey>) -> Option<std::time::Instant> {
    armed.map(|_| std::time::Instant::now() + CANCEL_WINDOW)
}

/// One interactive row — what the focus can rest on. Comments have no representation here,
/// which IS the "not selectable" guarantee: the focus list simply never contains them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    /// Option `option` of the choice group at `item` (checkbox or radio alike).
    Option { item: usize, option: usize },
    /// Cell `column` of row `row` of the grid at `item`.
    Cell { item: usize, row: usize, column: usize },
    /// A foldable sub-title of `item`, standing above `slot`. Only ever present while
    /// [`Form::collapsible`] is set.
    ///
    /// `foot` distinguishes the two rows an OPEN section draws: the `v` above its options and the
    /// `^` below them. Both fold it, which is the point — a section long enough to want folding
    /// is long enough that scrolling back to its top to do so is a nuisance. A shut section draws
    /// one row, `>`, and that one is never the foot.
    Section { item: usize, slot: usize, foot: bool },
    /// Tick-box `at` of the filter block — see [`Form::filters`]. Above every item, because it
    /// governs all of them.
    Filter { at: usize },
    /// The search line, while it is open — see [`Form::search`]. Above everything, the filter block
    /// included: it is where `/` takes the cursor, and the top is where a reader looks for it.
    Search,
    /// The text field at `item`.
    Text { item: usize },
    /// The stepper at `item`. Only one with a value to step to has a row: a stepper of a single
    /// value is drawn, but is no more a stop than a locked option is.
    Stepper { item: usize },
    /// Row `row` of the rows item at `item` — see [`Item::Rows`]. An item with no rows has row 0
    /// all the same: the blank it is drawn with.
    Row { item: usize, row: usize },
    /// The final `[ Submit ]` row.
    Submit,
}

/// How every box stood when the form opened — what "you have changed this" is measured against.
///
/// Only a box that arrived TICKED and is now clear gets marked. The other direction is left
/// alone deliberately: a form that opens empty and is filled in would otherwise mark every
/// answer the user gives, which says nothing. Clearing something that arrived ticked is the
/// move worth a second look, because it reads as undoing a fact the form asserted.
///
/// Radios are not tracked. A radio cannot be cleared — picking moves it, and a move away from a
/// pre-chosen option is a choice like any other, not the reversal of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Opened(Vec<Vec<Vec<bool>>>);

impl Opened {
    /// Snapshot `form` as it stands. Taken once, when a run begins.
    ///
    /// Two dimensions throughout, so a grid and a checkbox group are read the same way: a
    /// checkbox group is simply a table one row deep.
    /// A SUGGESTED tick is recorded as clear, which is the whole of what makes a suggestion one.
    /// The form arrived showing it, but it asserts nothing — so declining it is an ordinary
    /// answer, not the undoing of a fact, and nothing here has anything to mark.
    pub(crate) fn of(form: &Form) -> Self {
        Self(
            form.items
                .iter()
                .map(|item| match item {
                    Item::Checkboxes { options, .. } => {
                        vec![options.iter().map(|o| o.checked && !o.suggested).collect()]
                    }
                    Item::Grid { rows, .. } => rows
                        .iter()
                        .map(|row| {
                            row.cells.iter().map(|cell| cell.checked && !cell.suggested).collect()
                        })
                        .collect(),
                    _ => Vec::new(),
                })
                .collect(),
        )
    }

    /// Whether the box at `item`/`row`/`slot` arrived ticked — a fact the caller established,
    /// which is what earns it the [`GIVEN`] glyph while it stands and the red mark when cleared.
    fn ticked(&self, item: usize, row: usize, slot: usize) -> bool {
        self.0.get(item).and_then(|rows| rows.get(row)).and_then(|ticks| ticks.get(slot)) == Some(&true)
    }

    /// Whether the box at `item`/`row`/`slot` arrived ticked and `now` is clear.
    fn cleared(&self, item: usize, row: usize, slot: usize, now: bool) -> bool {
        !now && self.ticked(item, row, slot)
    }
}

/// The fold row, if any, that belongs immediately before slot `slot` of `item` (`foot` false) or
/// immediately after it (`foot` true).
///
/// One function for both ends so the head and the foot can never drift apart: a section draws a
/// `^` exactly when it drew a `v`, at exactly the slot its section runs out. Yields nothing at
/// all unless the form folds, which is what keeps every existing form's focus list identical.
fn _folds(form: &Form, item: usize, slot: usize, foot: bool) -> Option<Focus> {
    if !form.collapsible {
        return None;
    }
    let head = match foot {
        // The `v`/`>` sits above the slot that carries the heading.
        false => form.heading_at(item, slot).is_some().then_some(slot),
        // The `^` sits after the last slot of an OPEN section. A shut one drew no options, so
        // there is nothing for a closing marker to close.
        true => form
            .section_head(item, slot)
            .filter(|head| !form.collapsed.contains(&(item, *head)))
            .filter(|head| form.section_tail(item, *head) == slot),
    }?;
    // A section the filter emptied is not drawn at all — heading, markers and everything. A
    // control that folds nothing away is worse than no control.
    if form.section_emptied(item, head) {
        return None;
    }
    Some(Focus::Section { item, slot: head, foot })
}

/// The fold row at `slot` of `item` the cursor may rest on: the section's TITLE — `>` shut, `v`
/// open — and never its `^` closing line, which is drawn but skipped.
///
/// Both ends used to be stops, and every walk down the form paid two keystrokes per section for
/// rows that only ever did one thing. The closing line lost its stop for good: Tab folds a section
/// from inside it, so the `^` had no job left. The title briefly lost its stop too, and got it
/// back: a section whose every entry is disabled or greyed has nothing inside for the cursor to
/// rest on, and with no title to land on either it could be opened and never folded again. One
/// stop per section is the price of never stranding a block open.
fn _fold_stop(form: &Form, item: usize, slot: usize) -> Option<Focus> {
    _folds(form, item, slot, false)
}

/// The focusable rows of `form`, in display order, always ending with Submit.
pub(crate) fn focusables(form: &Form) -> Vec<Focus> {
    let search = form.search.is_some().then_some(Focus::Search);
    let mut rows: Vec<Focus> =
        search.into_iter().chain((0..form.filter_boxes().count()).map(|at| Focus::Filter { at })).collect();
    for (index, item) in form.items.iter().enumerate() {
        match item {
            Item::Comment(_) => {}
            // A disabled option gets no row, which IS the "not selectable" guarantee — the same
            // way a comment's absence here is what makes comments unreachable. Nothing downstream
            // needs to check: no key can name a row that does not exist. A folded option is
            // absent for the same reason, and the cursor cannot land on what is not drawn.
            Item::Checkboxes { options, .. } | Item::Radio { options, .. } => {
                for (option, entry) in options.iter().enumerate() {
                    rows.extend(_fold_stop(form, index, option));
                    // Greyed by an incompatibility gets no row either, and for the same reason
                    // a disabled one does not: the cursor cannot reach what does not exist here.
                    // A comment row gets no row here either, which is all "unselectable" means.
                    if entry.enabled
                        && !entry.comment
                        && !form.hidden(index, option)
                        && form.ruled_out_at(index, option).is_none()
                    {
                        rows.push(Focus::Option { item: index, option });
                    }
                }
            }
            Item::Text { .. } => rows.push(Focus::Text { item: index }),
            Item::Stepper { options, .. } if options.len() > 1 => {
                rows.push(Focus::Stepper { item: index });
            }
            Item::Stepper { .. } => {}
            Item::Rows { rows: written, .. } => {
                rows.extend((0..written.len().max(1)).map(|row| Focus::Row { item: index, row }));
            }
            // Row-major, so the flat order reads the way the table does — and so stepping one
            // place left or right lands in the neighbouring live column of the same row.
            //
            // Only cells that can be CHANGED get a row. A locked box is skipped: it is drawn so
            // a reader can see the choice exists, not so the cursor has to walk past it — with
            // ten columns and two of them live, stopping on the other eight is eight keystrokes
            // to reach nothing.
            Item::Grid { rows: grid, .. } => {
                for (row, entry) in grid.iter().enumerate() {
                    rows.extend(_fold_stop(form, index, row));
                    if !form.hidden(index, row) && form.ruled_out_at(index, row).is_none() {
                        rows.extend(
                            entry.cells.iter().enumerate().filter(|(_, cell)| cell.enabled).map(
                                |(column, _)| Focus::Cell { item: index, row, column },
                            ),
                        );
                    }
                }
            }
        }
    }
    rows.push(Focus::Submit);
    rows
}

/// What a key did to the form.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// State or focus moved; repaint.
    Redraw,
    /// Nothing changed — and crucially, nothing is repainted. Terminals emit more than
    /// keystrokes (focus events, stray escape replies, mouse-tracking a previous program left
    /// enabled — a stream on every mouse MOVE); repainting per junk event turns an idle form
    /// into a render loop.
    Ignored,
    /// The Submit row was confirmed.
    Submit,
    /// Esc or Ctrl+C — leave everything as it stands and report [`Outcome::Cancelled`].
    Cancel,
}

/// The whole keyboard contract, in one testable place:
/// - ↑/↓ move focus over the interactive rows, wrapping; comments are never visited.
/// - Space toggles a checkbox or picks a radio — except in a text field, where it types.
/// - ←/→ step a stepper's value back and on, round from either end; Space steps it on.
/// - In a text field, the keys a line of text is edited with, before any other meaning they have:
///   printable keys type at the caret — those its [`crate::Accepts`] takes — Backspace and Del
///   erase either side of it, ←/→ move it, Ctrl+←/→ a word at a time, Home and End (Ctrl+A and
///   Ctrl+E) to either end. See [`_edit`].
/// - On a row of a rows item, the same, and the keys that shape the list: Ctrl+N opens a row
///   below, Ctrl+D deletes the row, Alt+↑/↓ move it, Ctrl+Z takes back the latest of those or of
///   a row's typing. See [`_on_row`].
/// - Enter confirms Submit, and elsewhere hops to the next row (fill, Enter, fill, Enter…).
/// - Ctrl+A ticks every checkbox in the form; when all are already ticked, it unticks them
///   all. One key for both directions, because a classic terminal sends the identical byte
///   for Ctrl+A and Ctrl+Shift+A — they cannot be told apart. (`console` maps that byte to
///   `Key::Home`, so the physical Home key does the same, harmlessly.) Radios and text fields
///   are untouched: "all" is only a meaningful answer for choose-many. In a line of text — a
///   text field, a row, the search line — it is Home, and takes the caret to the start.
/// - Ctrl+S submits from anywhere — unless an objection stands, in which case it does nothing,
///   exactly as Enter on a blocked Submit does. Arrives as [`CTRL_S`]: `console` leaves control
///   bytes it has no name for as `Key::Char`, and raw mode has cleared the flow-control meaning
///   the byte would otherwise have.
/// - Tab folds the section the cursor is in, and unfolds a shut one from its `>`. Folding lands
///   the cursor on that `>`; opening lands it on the first entry inside, or on the title when
///   nothing inside can be selected. A section's title is a stop whether open or shut; its `^`
///   closing line is drawn and skipped — with Tab folding from inside, a stop there had no job.
///   Tab does nothing outside a section, or in a form that does not fold. It used to be another
///   ↓; a grid already walks rows with ↓, and folding needed a key that works from INSIDE a block.
/// - Esc or Ctrl+C, pressed twice in a row, cancels — see [`CancelKey`]; on the search line Esc
///   shuts the search instead. The first press is kept in [`Form::cancelling`] until the next key,
///   whatever it is: the same key again cancels, and any other does what it does and takes it back.
pub(crate) fn apply(form: &mut Form, rows: &[Focus], focus: &mut usize, key: Key) -> Action {
    // Before any row's own keys, so no field can swallow one — and taken back by every key, so a
    // second press counts only straight after the first.
    let armed = form.cancelling.take();
    match _cancel_key(rows[*focus], &key) {
        Some(pressed) if armed == Some(pressed) => Action::Cancel,
        Some(pressed) => {
            form.cancelling = Some(pressed);
            Action::Redraw
        }
        None => {
            let from = rows[*focus];
            let action = _act(form, rows, focus, key);
            // The list as the key found it: a key that changed which rows there are has already
            // seen to the caret, and leaves none here to carry.
            if let Some(&to) = rows.get(*focus) {
                _carry_caret(form, from, to);
            }
            match action {
                // A key that changes nothing still ends the wait, and its line has to come off.
                Action::Ignored if armed.is_some() => Action::Redraw,
                action => action,
            }
        }
    }
}

/// The caret of a rows item's row, as the cursor goes from `from` to `to`: on to the row above or
/// below at the same column — as near as that row's length allows, which is no nearer than its
/// end — and forgotten anywhere else. A row keeps no caret once left, unlike a text field: in a
/// list, the row the cursor arrives at is what the caret is about, not where it was in another.
fn _carry_caret(form: &mut Form, from: Focus, to: Focus) {
    let Focus::Row { item, row } = from else { return };
    if to == from {
        return;
    }
    // At its end, the caret has no entry, and lands at the end of the next row too.
    let Some(back) = form.carets.remove(&(item, row)) else { return };
    let Focus::Row { item: next_item, row: next } = to else { return };
    let Item::Rows { rows, .. } = &form.items[item] else { return };
    if next_item != item {
        return;
    }
    let column = rows.get(row).map_or(0, |text| text.chars().count().saturating_sub(back));
    let length = rows.get(next).map_or(0, |text| text.chars().count());
    if length > column {
        form.carets.insert((item, next), length - column);
    }
}

/// Which [`CancelKey`] `key` is, pressed at `at`, if it is one there: Ctrl+C everywhere, and Esc
/// everywhere but the search line, where it takes the search back instead.
fn _cancel_key(at: Focus, key: &Key) -> Option<CancelKey> {
    match key {
        Key::CtrlC => Some(CancelKey::CtrlC),
        Key::Escape if at != Focus::Search => Some(CancelKey::Esc),
        _ => None,
    }
}

/// What `key` does at `focus` — [`apply`], for every key but the cancel keys, which it settles
/// first.
fn _act(form: &mut Form, rows: &[Focus], focus: &mut usize, key: Key) -> Action {
    // First, because ←/→, Home and Space all mean something else everywhere else. A key a line of
    // text has no use for — ↑/↓, Enter, Tab, Ctrl+S — goes on to mean what it means on any row.
    if let Focus::Text { item } = rows[*focus] {
        if let Some(changed) = _edit_field(form, item, &key) {
            return match changed {
                true => Action::Redraw,
                // Refused, or nowhere to go: the field never holds what it can't take, and is
                // not repainted for a key that did nothing.
                false => Action::Ignored,
            };
        }
    }
    if let Focus::Row { item, row } = rows[*focus] {
        if let Some(action) = _on_row(form, focus, item, row, &key) {
            return action;
        }
    }
    if rows[*focus] == Focus::Search {
        if let Some(action) = _on_search_line(form, rows, focus, &key) {
            return action;
        }
    }
    match key {
        // Ctrl+A on a classic terminal (and the Home key). Toggle: all on, unless already all
        // on — then all off. Only checkbox groups; there is no "all" for radios or text.
        Key::Home => {
            // Only the boxes that are the user's to change: "all" cannot mean reaching past a
            // disabled or incompatible one, and neither may decide whether "all" is already
            // true. The two locks are checked together for the same reason `focusables` skips
            // both — a box the cursor cannot reach must not move when every box is asked to.
            //
            // Gathered up front, because the greying is a question ON the form and the second
            // pass needs the form mutably: the borrow rules say look, then touch.
            let yours = |form: &Form| {
                let mut live = Vec::new();
                for (index, item) in form.items.iter().enumerate() {
                    if let Item::Checkboxes { options, .. } = item {
                        for (option, entry) in options.iter().enumerate() {
                            // Reached without the focus list, so the comment skip is repeated
                            // here: a comment has nothing to tick, and "all" cannot mean it.
                            if entry.enabled && !entry.comment && form.ruled_out_at(index, option).is_none() {
                                live.push((index, option, entry.checked));
                            }
                        }
                    }
                }
                live
            };
            let live = yours(form);
            if live.is_empty() {
                return Action::Ignored;
            }
            let everything_on = live.iter().all(|(_, _, checked)| *checked);
            for (index, option, _) in live {
                if let Item::Checkboxes { options, .. } = &mut form.items[index] {
                    options[option].checked = !everything_on;
                }
            }
        }
        // In a grid the arrows mean what they look like: sideways moves along a row, up and
        // down moves between rows keeping as near the same column as that row allows. Outside
        // one, and when a grid has no further row that way, they fall back to walking the flat
        // list — which is how the cursor gets out of a table and down to Submit.
        // On a fold row the arrows do what they do in every tree: left shuts, right opens. They
        // are free to — sideways movement means nothing on a row that is not in a grid — and it
        // spares the one-key ambiguity of space having to guess which way you meant. Opening
        // lands the cursor inside the section (see `_refocus_fold`); shutting leaves it on the
        // `>`. Tab does the same from inside a section, where its title is out of reach.
        Key::ArrowLeft | Key::ArrowRight if matches!(rows[*focus], Focus::Section { .. }) => {
            let Focus::Section { item, slot, .. } = rows[*focus] else { unreachable!() };
            let shut = key == Key::ArrowLeft;
            let changed = match shut {
                true => form.collapsed.insert((item, slot)),
                false => form.collapsed.remove(&(item, slot)),
            };
            if !changed {
                return Action::Ignored; // already that way
            }
            _refocus_fold(form, focus, item, slot, shut);
        }
        // On a stepper the arrows are what it is for: the value, back or on — round from either
        // end, so a value is never more than half a list away and a yes/no is one key either way.
        Key::ArrowLeft | Key::ArrowRight if matches!(rows[*focus], Focus::Stepper { .. }) => {
            let Focus::Stepper { item } = rows[*focus] else { unreachable!() };
            _step(form, item, key == Key::ArrowRight);
        }
        Key::ArrowLeft | Key::ArrowRight => {
            let forward = key == Key::ArrowRight;
            match _along_row(rows, *focus, forward) {
                Some(next) => *focus = next,
                None => return Action::Ignored,
            }
        }
        Key::ArrowDown => {
            *focus = _across_rows(rows, *focus, true)
                .unwrap_or_else(|| (*focus + 1) % rows.len());
        }
        Key::Tab => {
            if !form.collapsible {
                return Action::Ignored;
            }
            let (item, slot) = match rows[*focus] {
                Focus::Section { item, slot, .. } => (item, slot),
                Focus::Option { item, option: slot } | Focus::Cell { item, row: slot, .. } => {
                    match form.section_head(item, slot) {
                        Some(head) => (item, head),
                        None => return Action::Ignored, // loose rows above the first heading
                    }
                }
                Focus::Filter { .. }
                | Focus::Search
                | Focus::Text { .. }
                | Focus::Stepper { .. }
                | Focus::Row { .. }
                | Focus::Submit => return Action::Ignored,
            };
            let shut = !form.collapsed.remove(&(item, slot));
            if shut {
                form.collapsed.insert((item, slot));
            }
            _refocus_fold(form, focus, item, slot, shut);
        }
        Key::ArrowUp => {
            *focus = _across_rows(rows, *focus, false)
                .unwrap_or_else(|| (*focus + rows.len() - 1) % rows.len());
        }
        // Before the general `Char` arm below, which would otherwise type this into a text field.
        Key::Char(CTRL_S) => {
            return match form.objections().is_empty() {
                true => Action::Submit,
                false => Action::Ignored,
            };
        }
        Key::Enter => match rows[*focus] {
            // Refused rather than submitted, and NOT silently: the objections are already drawn
            // under the button, so the press that does nothing is the press that points at them.
            Focus::Submit if !form.objections().is_empty() => return Action::Ignored,
            Focus::Submit => return Action::Submit,
            _ => *focus = (*focus + 1) % rows.len(),
        },
        Key::Char(' ') => {
            // A filter box ticks and unticks like any other — what differs is that it changes
            // which OTHER rows exist, so the cursor is re-found afterwards by identity.
            if let Focus::Filter { at } = rows[*focus] {
                let Some(rule) = form.filter_boxes().nth(at) else { return Action::Ignored };
                let label = rule.label.clone();
                if !form.excluded.remove(&label) {
                    form.excluded.insert(label);
                }
                let here = Focus::Filter { at };
                if let Some(now) = focusables(form).iter().position(|row| *row == here) {
                    *focus = now;
                }
                return Action::Redraw;
            }
            // A stepper has nothing to tick either: space steps it on, as → does.
            if let Focus::Stepper { item } = rows[*focus] {
                _step(form, item, true);
                return Action::Redraw;
            }
            // A fold row has nothing to tick, so space means the only thing it could: flip it.
            if let Focus::Section { item, slot, .. } = rows[*focus] {
                let shut = form.collapsed.insert((item, slot));
                if !shut {
                    form.collapsed.remove(&(item, slot));
                }
                _refocus_fold(form, focus, item, slot, shut);
                return Action::Redraw;
            }
            if let Focus::Cell { item, row, column } = rows[*focus] {
                if let Item::Grid { rows: grid, .. } = &mut form.items[item] {
                    let cell = &mut grid[row].cells[column];
                    // The cursor may rest here; changing it is another matter.
                    if !cell.enabled {
                        return Action::Ignored;
                    }
                    cell.checked = !cell.checked;
                }
                return Action::Redraw;
            }
            if let Focus::Option { item, option } = rows[*focus] {
                let mut mirror: Option<(String, bool)> = None;
                match &mut form.items[item] {
                    Item::Checkboxes { options, .. } => {
                        options[option].checked = !options[option].checked;
                        if form.mirror_duplicates {
                            mirror = Some((options[option].name.clone(), options[option].checked));
                        }
                    }
                    // A radio picks; it does not un-pick — that's what makes it a radio.
                    Item::Radio { chosen, .. } => *chosen = Some(option),
                    _ => {}
                }
                // The same wording elsewhere IS the same entry: its boxes follow this one, in
                // every group at once — a thing cannot be both doomed and spared.
                if let Some((name, state)) = mirror {
                    // A twin the user cannot touch is not moved by touching its sibling either —
                    // "not yours to change" holds from every angle, and a rule-greyed twin is as
                    // locked as a disabled one. (Which CAN leave twins disagreeing, exactly as
                    // disabled twins always could: the locked one keeps reporting what it was told,
                    // the live one the answer. The contradiction to avoid was two ANSWERS.)
                    let locked: Vec<(usize, usize)> = form
                        .items
                        .iter()
                        .enumerate()
                        .flat_map(|(index, item)| match item {
                            Item::Checkboxes { options, .. } => (0..options.len())
                                .filter(|option| form.ruled_out_at(index, *option).is_some())
                                .map(|option| (index, option))
                                .collect(),
                            _ => Vec::new(),
                        })
                        .collect();
                    for (index, item) in form.items.iter_mut().enumerate() {
                        if let Item::Checkboxes { options, .. } = item {
                            for (option, twin) in options.iter_mut().enumerate() {
                                let free = twin.enabled && !locked.contains(&(index, option));
                                if twin.name == name && free {
                                    twin.checked = state;
                                }
                            }
                        }
                    }
                }
                // Last, so that a mirrored twin is already in place when its own group settles.
                // (Only the toggled group settles: a twin moved in ANOTHER group does not
                // re-derive the box covering it, exactly as a mirrored twin already leaves
                // `requires` and rule-greying to the next draw rather than propagating further.)
                _settle_subs(form, item, option);
            }
        }
        // The search line's key, on a form that has one. Reached only where a letter means
        // nothing else: a text field and the line itself have already typed it.
        Key::Char('/') if form.searchable => {
            form.search.get_or_insert_with(String::new);
            *focus = 0; // the line is the first row, once open — see `focusables`
        }
        // Typing reaches a text field before this match does; anywhere else it is nothing.
        Key::Char(_) => return Action::Ignored, // a letter over a checkbox means nothing
        // Everything else a terminal can emit — unknown escape sequences, focus events, keys
        // this form has no meaning for. Changing nothing must also REPAINT nothing.
        _ => return Action::Ignored,
    }
    Action::Redraw
}

/// One key's edit of the text field at `item` — see [`_edit`] — its caret kept in
/// [`Form::carets`], with an entry only while it stands anywhere but the end: a field only ever
/// typed into at its end leaves no trace there.
fn _edit_field(form: &mut Form, item: usize, key: &Key) -> Option<bool> {
    let Item::Text { value, accepts, .. } = &mut form.items[item] else { return None };
    let mut back = form.carets.get(&(item, 0)).copied().unwrap_or(0);
    let edited = _edit(value, &mut back, accepts, key);
    match back {
        0 => form.carets.remove(&(item, 0)),
        _ => form.carets.insert((item, 0), back),
    };
    edited
}

/// A key on row `row` of the rows item at `item`: what a line of text does with it (see
/// [`_edit`]), and the keys that shape the list. Ctrl+N opens a blank row below and moves to it;
/// Ctrl+D deletes the row, the cursor staying where it was — on the row that took its place; Alt+↑
/// and Alt+↓ move the row past its neighbour, the cursor going with it; Ctrl+Z takes back the
/// latest step in this item (see [`_undo`]). `None` for a key that means nothing here, which goes
/// on to mean what it means on any row: ↑/↓ move between rows as between any two.
///
/// Every step is recorded in [`Form::undo`] as the rows before it. Typing in a row joins the step
/// already open for that row, so a row's edit is one step however many keys it took. Alt+↑/↓ take
/// the caret along with the row; any other step that changes the rows puts it back at the end.
fn _on_row(form: &mut Form, focus: &mut usize, item: usize, row: usize, key: &Key) -> Option<Action> {
    if matches!(key, Key::Char(CTRL_Z)) {
        return Some(_undo(form, focus, item));
    }
    let Item::Rows { rows, .. } = &mut form.items[item] else { return None };
    if rows.is_empty() {
        rows.push(String::new()); // the blank it is drawn with, made real
    }
    let before = rows.clone();
    let land = match key {
        Key::Char(CTRL_N) => {
            rows.insert(row + 1, String::new());
            row + 1
        }
        Key::Char(CTRL_D) => {
            rows.remove(row);
            if rows.is_empty() {
                rows.push(String::new());
            }
            row.min(rows.len() - 1)
        }
        Key::UnknownEscSeq(seq) if ALT_UP.iter().any(|sent| _is(seq, sent)) => match row {
            0 => return Some(Action::Ignored),
            _ => {
                rows.swap(row, row - 1);
                row - 1
            }
        },
        Key::UnknownEscSeq(seq) if ALT_DOWN.iter().any(|sent| _is(seq, sent)) => {
            match row + 1 < rows.len() {
                false => return Some(Action::Ignored),
                true => {
                    rows.swap(row, row + 1);
                    row + 1
                }
            }
        }
        _ => {
            let mut back = form.carets.get(&(item, row)).copied().unwrap_or(0);
            let changed = _edit(&mut rows[row], &mut back, &crate::Accepts::Anything, key)?;
            match back {
                0 => form.carets.remove(&(item, row)),
                _ => form.carets.insert((item, row), back),
            };
            let open = form
                .undo
                .last()
                .is_some_and(|last| last.item == item && last.typing && last.row == row);
            if rows[row] != before[row] && !open {
                form.undo.push(crate::Undo { item, rows: before, row, typing: true });
            }
            return Some(if changed { Action::Redraw } else { Action::Ignored });
        }
    };
    form.undo.push(crate::Undo { item, rows: before, row, typing: false });
    // The row a caret stood in is the one Alt+↑/↓ moved, and only it: the caret goes with it.
    let moved = match key {
        Key::UnknownEscSeq(_) => form.carets.remove(&(item, row)),
        _ => None,
    };
    form.carets.retain(|&(at, _), _| at != item);
    if let Some(back) = moved {
        form.carets.insert((item, land), back);
    }
    *focus = _found(form, Focus::Row { item, row: land }, *focus);
    Some(Action::Redraw)
}

/// Ctrl+Z in the rows item at `item`: its latest step taken back — the rows as they stood before
/// it, every caret back at its row's end, the cursor on the row the step was taken on. Steps in
/// other items stay, to be taken back from there. Nothing to take back, nothing done.
fn _undo(form: &mut Form, focus: &mut usize, item: usize) -> Action {
    let Some(latest) = form.undo.iter().rposition(|step| step.item == item) else {
        return Action::Ignored;
    };
    let step = form.undo.remove(latest);
    let Item::Rows { rows, .. } = &mut form.items[item] else { return Action::Ignored };
    let land = step.row.min(step.rows.len().saturating_sub(1));
    *rows = step.rows;
    form.carets.retain(|&(at, _), _| at != item);
    *focus = _found(form, Focus::Row { item, row: land }, *focus);
    Action::Redraw
}

/// Where `row` is among the rows `form` has now, re-found by identity after a change that added or
/// took rows away — or `otherwise`, should it be gone.
fn _found(form: &Form, row: Focus, otherwise: usize) -> usize {
    focusables(form).iter().position(|at| *at == row).unwrap_or(otherwise)
}

/// A key on the search line: what a line of text does with it (see [`_edit`]), and three keys of
/// its own. Esc shuts the line, and takes its words with it — the one row where Esc does not
/// cancel the form, since what a reader on the search line wants gone is the search. ↓ and Enter
/// go on to the list, and ↑ round to Submit; a line left blank shuts behind the cursor, having
/// nothing to stay open for. `None` for any other key, which goes on to mean what it means on any
/// row: Ctrl+S submits from here as from anywhere.
fn _on_search_line(form: &mut Form, rows: &[Focus], focus: &mut usize, key: &Key) -> Option<Action> {
    let shut = |form: &mut Form| {
        form.search = None;
        form.carets.remove(&Form::SEARCH_LINE);
    };
    match key {
        Key::Escape => {
            shut(form);
            *focus = 0;
            Some(Action::Redraw)
        }
        Key::ArrowDown | Key::ArrowUp | Key::Enter => {
            let step = if *key == Key::ArrowUp { rows.len() - 1 } else { 1 };
            let next = rows[(*focus + step) % rows.len()];
            if form.search_words().is_empty() {
                shut(form);
            }
            // Re-found by identity: shutting the line took a row from the top of the list.
            *focus = focusables(form).iter().position(|row| *row == next).unwrap_or(0);
            Some(Action::Redraw)
        }
        _ => {
            let words = form.search.get_or_insert_with(String::new);
            let mut back = form.carets.get(&Form::SEARCH_LINE).copied().unwrap_or(0);
            let edited = _edit(words, &mut back, &crate::Accepts::Anything, key)?;
            match back {
                0 => form.carets.remove(&Form::SEARCH_LINE),
                _ => form.carets.insert(Form::SEARCH_LINE, back),
            };
            Some(if edited { Action::Redraw } else { Action::Ignored })
        }
    }
}

/// One key's edit of a line of text with a caret in it — what every line a form lets you type in
/// does with a key: `None` for a key that is not one a line takes, and otherwise whether anything
/// changed.
///
/// `back` is the caret, counted back from the end (see [`Form::carets`]). Printable keys type at
/// the caret — what `accepts` takes, as it puts it — and Backspace and Del erase either side of
/// it; ←/→ move it a character, Ctrl+←/→ a word, Home and End to either end. `console` reads
/// Ctrl+A as Home and Ctrl+E as End, which is what a shell's line editor binds them to anyway.
///
/// An edit that would leave the line holding what it could not have been typed into is refused
/// whole — but only one that BREAKS it: a line handed over already outside the field's rules is
/// the caller's, and stays editable back inside them.
fn _edit(line: &mut String, back: &mut usize, accepts: &crate::Accepts, key: &Key) -> Option<bool> {
    let mut chars: Vec<char> = line.chars().collect();
    let at = chars.len() - (*back).min(chars.len());
    let caret = match key {
        Key::ArrowLeft => at.saturating_sub(1),
        Key::ArrowRight => (at + 1).min(chars.len()),
        Key::Home => 0,
        Key::End => chars.len(),
        // A secret's words are not drawn, and a caret stopping at each one's edge would draw
        // where they break; Ctrl+←/→ go to its ends instead.
        Key::UnknownEscSeq(seq) if _is(seq, CTRL_LEFT) => match accepts {
            crate::Accepts::Secret => 0,
            _ => _word(&chars, at, false),
        },
        Key::UnknownEscSeq(seq) if _is(seq, CTRL_RIGHT) => match accepts {
            crate::Accepts::Secret => chars.len(),
            _ => _word(&chars, at, true),
        },
        // A control character is a key with no name of its own, and may mean something to the
        // form (Ctrl+S). `typed` refuses them all, so taking one here would only swallow it.
        Key::Char(typed) if !typed.is_control() => {
            let before: String = chars[..at].iter().collect();
            let Some(typed) = accepts.typed(&before, *typed) else { return Some(false) };
            chars.insert(at, typed);
            at + 1
        }
        Key::Backspace if at > 0 => {
            chars.remove(at - 1);
            at - 1
        }
        Key::Del if at < chars.len() => {
            chars.remove(at);
            at
        }
        Key::Backspace | Key::Del => return Some(false), // nothing on that side to erase
        _ => return None,
    };
    let edited: String = chars.iter().collect();
    if edited != *line && accepts.holds(line) && !accepts.holds(&edited) {
        return Some(false);
    }
    let changed = edited != *line || caret != at;
    *back = chars.len() - caret;
    *line = edited;
    Some(changed)
}

/// Where Ctrl+← (`forward` false) or Ctrl+→ takes the caret from `at`: over any gap between words,
/// then over a word — to the start of the word it was in or after, or the end of the one it was in
/// or before, as a shell's line editor does. A word is a run of letters and digits.
fn _word(chars: &[char], at: usize, forward: bool) -> usize {
    let word = |c: &&char| c.is_alphanumeric();
    match forward {
        true => {
            let gap = chars[at..].iter().take_while(|c| !word(c)).count();
            at + gap + chars[at + gap..].iter().take_while(word).count()
        }
        false => {
            let gap = chars[..at].iter().rev().take_while(|c| !word(c)).count();
            at - gap - chars[..at - gap].iter().rev().take_while(word).count()
        }
    }
}

/// `line` split at a caret `back` characters from its end — at its start when `back` is more
/// than there is.
fn _at_caret(line: &str, back: usize) -> (&str, &str) {
    let count = line.chars().count();
    let at = line.char_indices().nth(count - back.min(count)).map_or(line.len(), |(at, _)| at);
    line.split_at(at)
}

/// Step the stepper at `item` to its next value — or, not `on`, its previous — round from either
/// end.
fn _step(form: &mut Form, item: usize, on: bool) {
    if let Item::Stepper { options, chosen, .. } = &mut form.items[item] {
        let count = options.len().max(1);
        *chosen = match on {
            true => (*chosen + 1) % count,
            false => (*chosen + count - 1) % count,
        };
    }
}

/// Whether a keystroke is ALREADY waiting to be read — asked, not waited on.
///
/// The same `poll` as [`_await_input`] with a zero timeout, which is the whole difference: that
/// one blocks until there is news, this one reports whether there is any right now.
fn _input_pending(fd: std::os::fd::RawFd) -> bool {
    let mut watch = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: as `_await_input` — `poll` touches only the pollfd on this stack frame. A zero
    // timeout cannot block.
    unsafe { libc::poll(&mut watch, 1, 0) > 0 && watch.revents & libc::POLLIN != 0 }
}

/// How many keystrokes may be folded into one frame before painting anyway.
///
/// Insurance rather than tuning. The drain ends on its own the moment the terminal has nothing
/// waiting, and reading a key is microseconds against milliseconds to paint — so a human, even
/// leaning on an arrow key, can never outrun it. What this bounds is the pathological case: a
/// paste, or a terminal replaying a long escape burst, where input arrives faster than any
/// reader. Without it, such a stream could hold the screen still indefinitely.
const COALESCE: usize = 128;

/// Whether to swallow the repaint this key earned, because more input is already waiting.
///
/// Pure, so the one rule that must never bend can be tested: SUBMIT AND CANCEL ARE NEVER
/// SWALLOWED. They end the run, and a run that ended is not waiting for a tidier moment.
fn _coalesce(action: &Action, pending: bool, drained: usize) -> bool {
    matches!(action, Action::Redraw) && pending && drained < COALESCE
}

/// What the run loop does with `action`, the latest key's in a burst: `None` reads on, `Some` ends
/// the burst with that action. `deferred` says whether a key before it in the burst put its
/// repaint off, and is kept up to date here; `pending` and `drained` are as for [`_coalesce`].
///
/// A key that changed nothing never painted anything anyway; a key that did, with more input
/// already queued behind it, paints once for the whole burst. This is what stops a held arrow key
/// from queueing a full render each — and a wheel spin, which sends one report per notch.
///
/// But a key that changed nothing still owes the repaint a key before it put off. Reading on past
/// it, as this loop once did, waited for the next key with that repaint unpaid: a paste into a
/// file-name field that ended on a refused character showed none of what it typed.
fn _ends_burst(action: Action, deferred: &mut bool, pending: bool, drained: usize) -> Option<Action> {
    let action = match action {
        Action::Ignored if *deferred => Action::Redraw,
        action => action,
    };
    match action {
        Action::Ignored => None,
        action if _coalesce(&action, pending, drained) => {
            *deferred = true;
            None
        }
        action => Some(action),
    }
}

/// Style `val` for the stream the form actually draws on.
///
/// USE THIS RATHER THAN `console::style`, everywhere, including in tests that build an expected
/// line — the two must agree or the comparison is between differently-gated strings.
///
/// `console` emits an escape only when it believes the destination is a terminal, and the stream
/// a bare style asks about is STDOUT. This form draws on stderr precisely so that stdout stays
/// free for the answers — which means that under the composition the README documents,
/// `terminal_choice … > answers.toml`, a default-built style consults the redirected file,
/// concludes there is no terminal, and emits nothing at all.
///
/// It is not only colour. `console` writes attributes inside the same gate as foreground and
/// background, so the bold title and every dimmed line go with them. What survives is the focus
/// bar, because that one is assembled from raw `\x1b[7m` by hand and never passes through
/// `console` — so the form does not degrade to a clean no-colour mode, it keeps exactly one cue
/// and loses the rest, which reads as broken rather than as colour-disabled.
///
/// Invisible to `cargo test`: under a test harness NEITHER stream is a terminal, so both gates
/// answer false and the two spellings are indistinguishable. Only a real redirect tells them
/// apart, which is why the test below drives the gates directly.
pub(crate) fn _style<D>(val: D) -> console::StyledObject<D> {
    console::style(val).for_stderr()
}

/// `text` in the colour `rgb`, for a caller building a [`crate::Choice::note`] — or any text a
/// form will draw.
///
/// The one public door to colour, and it exists because of the gate above: a caller reaching for
/// `console::style` itself would consult stdout, and its colour would vanish under the redirect
/// this crate's forms are meant to survive. True colour rather than the 256-cube, because the
/// callers that need this are reproducing a colour from somewhere else — a source's own palette
/// — and the nearest cube entry would be a different colour with the same name.
#[must_use]
pub fn tint(text: impl std::fmt::Display, (r, g, b): (u8, u8, u8)) -> String {
    _style(text).true_color(r, g, b).to_string()
}

/// Paint `lines` over the frame already on screen, which was `previous` lines tall.
///
/// One write, and no blank state in between. Both matter, and for different reasons.
///
/// ONE WRITE, because `Term::stderr()` is unbuffered: every `write_line`, every `clear_line`,
/// every cursor move is its own `write(2)`. The obvious repaint — clear the old block, print the
/// new one — costs `3n + 2` of them, which is 122 syscalls for a 40-line form and 242 for an
/// 80-line one. A terminal renders as those arrive, so the user watches the block blank line by
/// line and fill line by line. That is the flicker. A buffered [`Term`] plus one flush makes the
/// whole frame a single write, and the terminal has nothing to show halfway through.
///
/// NO BLANK STATE, because "erase n lines, then draw n lines" describes an empty screen even
/// when it arrives in one piece. Each line is instead overwritten where it stands and followed
/// by `\x1b[K`, which clears only whatever the old line left to the right of it. Nothing is ever
/// blank, so nothing can be caught blank.
///
/// The cursor starts and finishes immediately after the block, which is what lets the next call
/// find it by moving up `previous` lines.
pub(crate) fn _paint(term: &Term, lines: &[String], previous: usize) -> std::io::Result<()> {
    term.write_str(&_frame(lines, previous))?;
    term.flush()
}

/// The bytes one repaint sends, as a single string — pure, so the escape arithmetic can be
/// tested without a terminal like everything else that decides what appears.
///
/// Built whole before anything is written, which makes the single write a property of this
/// function rather than a hope about the buffer underneath it.
///
/// The cursor ends `lines.len()` rows below where the old block began — that is, immediately
/// after the new one — which is the invariant the next call depends on. An empty frame therefore
/// leaves it exactly where the block started, having erased the lot.
fn _frame(lines: &[String], previous: usize) -> String {
    let mut out = String::new();
    if previous > 0 {
        out.push_str(&format!("\x1b[{previous}A"));
    }
    for line in lines {
        out.push_str(line);
        // Erase only what the old line left to the RIGHT of this one. Nothing is ever blanked
        // first, so no repaint can be caught halfway.
        out.push_str("\x1b[K\n");
    }
    // A frame that SHRANK — a section folded, a warning stopped applying — leaves rows of the
    // old one below it. Wipe those, then come back to sit just under the new frame.
    let surplus = previous.saturating_sub(lines.len());
    for _ in 0..surplus {
        out.push_str("\x1b[K\n");
    }
    if surplus > 0 {
        out.push_str(&format!("\x1b[{surplus}A"));
    }
    out
}

/// Put the cursor somewhere sensible after a section was just folded or unfolded.
///
/// Folding removes rows and unfolding adds them, so the index the cursor held is about to name a
/// different row. It is re-found by IDENTITY rather than arithmetic, in the list as it now
/// stands: a section just SHUT leaves the cursor on its `>`, and one just OPENED puts it on the
/// first entry inside — or on its `v` when nothing inside can be selected, so that it can always
/// be folded again.
fn _refocus_fold(form: &Form, focus: &mut usize, item: usize, slot: usize, shut: bool) {
    let rows = focusables(form);
    let landing = match shut {
        // Shut: the `>` that now stands for the whole section — the one fold row that is a stop.
        true => rows.iter().position(|row| *row == Focus::Section { item, slot, foot: false }),
        // Opened: the first entry inside, because the point of opening a section is to get at
        // what it holds, and landing on its name would be one more key before anything could be
        // done. A section with nothing selectable inside falls back to its title — the one row
        // that is always there, and the one that can fold it again.
        false => {
            let tail = form.section_tail(item, slot);
            let title = Focus::Section { item, slot, foot: false };
            rows.iter()
                .position(|row| match row {
                    Focus::Option { item: i, option: s } | Focus::Cell { item: i, row: s, .. } => {
                        *i == item && (slot..=tail).contains(s)
                    }
                    _ => false,
                })
                .or_else(|| rows.iter().position(|row| *row == title))
        }
    };
    if let Some(at) = landing {
        *focus = at;
    }
}

/// The next focusable cell along the SAME grid row, in the given direction — `None` when the
/// cursor is not in a grid, or has run out of row.
///
/// Sideways movement never leaves the row it started in. Wrapping to the next row would make a
/// grid behave like a flat list that happens to be drawn in a table, which is the one thing a
/// table is not.
fn _along_row(rows: &[Focus], focus: usize, forward: bool) -> Option<usize> {
    let Focus::Cell { item, row, .. } = rows[focus] else { return None };
    _walk(rows, focus, forward)
        .take_while(|at| matches!(rows[*at], Focus::Cell { item: i, row: r, .. } if i == item && r == row))
        .next()
}

/// The focus indices from `focus` outward, in one direction, not including `focus` itself.
fn _walk(rows: &[Focus], focus: usize, forward: bool) -> Box<dyn Iterator<Item = usize>> {
    match forward {
        true => Box::new(focus + 1..rows.len()),
        false => Box::new((0..focus).rev()),
    }
}

/// The focusable cell nearest the current column, one grid row up or down — `None` when the
/// cursor is not in a grid, or the grid has no further row that way.
///
/// Rows with nothing live are stepped over rather than stopping the cursor, and the landing
/// column is the nearest CHANGEABLE cell to where the cursor already was: a table that threw the
/// cursor back to column one on every vertical move would be unusable with ten columns.
fn _across_rows(rows: &[Focus], focus: usize, down: bool) -> Option<usize> {
    let Focus::Cell { item, row, column } = rows[focus] else { return None };
    // Walked over the FOCUS LIST, not over the grid's rows. The list already leaves out what is
    // folded, filtered or greyed, so nothing here has to ask twice — and it contains the fold
    // rows, which a walk over grid rows never saw. That was the bug: `v` and `^` sat between two
    // rows of cells and the cursor stepped straight over them, so nothing in a grid could fold.
    for at in _walk(rows, focus, down) {
        match rows[at] {
            // Still the row we left: its other cells, on the way past.
            Focus::Cell { item: i, row: r, .. } if i == item && r == row => continue,
            // A fold row of this grid is a stop in its own right.
            Focus::Section { item: i, .. } if i == item => return Some(at),
            // The first cell of another row of this grid: land in THAT row, in the column nearest
            // the one we came from, so a column read down stays a column.
            Focus::Cell { item: i, row: r, .. } if i == item => {
                return rows
                    .iter()
                    .enumerate()
                    .filter_map(|(at, here)| match here {
                        Focus::Cell { item: ii, row: rr, column: c } if *ii == i && *rr == r => {
                            Some((at, *c))
                        }
                        _ => None,
                    })
                    .min_by_key(|(_, c)| (c.abs_diff(column), *c))
                    .map(|(at, _)| at);
            }
            // Out of the grid — another item, a filter box, Submit: the flat list takes over.
            _ => return None,
        }
    }
    None
}

/// The input the form reads: stdin when it's a terminal, `/dev/tty` otherwise — the same
/// choice `console` makes internally, so the fd we wait on and configure is the fd it reads.
/// The `File` half keeps a non-stdin tty open for as long as the handle lives.
pub(crate) fn _input_fd() -> std::io::Result<(std::os::fd::RawFd, Option<std::fs::File>)> {
    use std::io::IsTerminal;
    use std::os::fd::AsRawFd;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        Ok((stdin.as_raw_fd(), None))
    } else {
        let tty = std::fs::File::open("/dev/tty")?;
        Ok((tty.as_raw_fd(), Some(tty)))
    }
}

/// Raw terminal mode for the WHOLE run, restored on drop.
///
/// `console` only enters raw mode inside each `read_key` call — correct for a one-off prompt,
/// but between this loop's keys the terminal would sit in cooked mode with echo on: every
/// arrow press would PRINT (`^[[B`) instead of acting, and canonical buffering would hold the
/// bytes back until Enter, so the form would seem deaf. (Exactly that shipped once — scripted
/// ptys masked it, because their input arrives pre-buffered with newlines in it.) Holding raw
/// for the run's lifetime gives byte-at-a-time reads with no echo; the output flags keep their
/// original state so `\n` still starts a fresh line.
pub(crate) struct RawMode {
    fd: std::os::fd::RawFd,
    original: libc::termios,
}

impl RawMode {
    pub(crate) fn engage(fd: std::os::fd::RawFd) -> std::io::Result<Self> {
        // SAFETY: tcgetattr/tcsetattr write only the termios handed to them; the fd is the
        // terminal this form runs on.
        unsafe {
            let mut original: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut original) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut raw = original;
            libc::cfmakeraw(&mut raw);
            raw.c_oflag = original.c_oflag; // keep output post-processing: `\n` stays a newline
            if libc::tcsetattr(fd, libc::TCSADRAIN, &raw) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self { fd, original })
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // SAFETY: restoring the very state tcgetattr produced, on the same fd.
        unsafe {
            let _ = libc::tcsetattr(self.fd, libc::TCSADRAIN, &self.original);
        }
    }
}

/// Mouse reporting for the run: button events only, in the SGR encoding.
///
/// **Needed for the wheel to work at all, not decorative.** The form repaints in place — no
/// alternate screen — by moving the cursor back over the lines it drew. A terminal left to handle
/// the wheel itself scrolls that region out from under the arithmetic, and the next repaint lands
/// on the wrong lines. Claiming the mouse keeps the terminal still; the events it then sends are
/// the form's to act on. `?1000h` reports presses, releases and wheel turns and NOT pointer
/// motion — motion arrives as a stream at every twitch, which is the junk `apply` already refuses
/// — and `?1006h` picks the SGR encoding, whose reports are plain digits ending in `M`/`m` and so
/// survive any terminal size.
///
/// Written through the same stderr `Term` the form draws on, and undone on every path out of the
/// run by the drop: a form that panicked or was cancelled must not leave the shell's mouse
/// stolen.
pub(crate) struct MouseCapture {
    term: Term,
}

impl MouseCapture {
    const ON: &'static str = "\x1b[?1000h\x1b[?1006h";
    const OFF: &'static str = "\x1b[?1006l\x1b[?1000l";

    pub(crate) fn engage(term: &Term) -> std::io::Result<Self> {
        term.write_str(Self::ON)?;
        term.flush()?;
        Ok(Self { term: term.clone() })
    }
}

impl Drop for MouseCapture {
    fn drop(&mut self) {
        let _ = self.term.write_str(Self::OFF);
        let _ = self.term.flush();
    }
}

/// Rows the cursor moves per wheel notch.
///
/// Three, because that is what a terminal itself scrolls its buffer by per notch on the platforms
/// this runs on, so the form's wheel feels like every other wheel. Moving the CURSOR rather than
/// the viewport keeps every invariant the keys already hold — the row under the cursor is always
/// on screen, and Space acts on what is highlighted — at the cost that a wheel cannot look at the
/// top of a long form while the cursor stays at the bottom. That is the keyboard's rule too.
pub(crate) const WHEEL_STEP: usize = 3;

/// The cursor's row after a wheel notch: three rows on, stopping at the ends rather than wrapping.
///
/// The arrows wrap because a key held down should come round; a wheel that jumped from the last
/// row to the first would look like the form losing its place.
fn _wheel_target(rows: usize, focus: usize, down: bool) -> usize {
    match (rows, down) {
        (0, _) => 0,
        (_, true) => (focus + WHEEL_STEP).min(rows - 1),
        (_, false) => focus.saturating_sub(WHEEL_STEP),
    }
}

/// Whether an unknown escape is the start of an SGR mouse report: `ESC [ <` and then digits.
fn _is_mouse_report(seq: &[char]) -> bool {
    seq.len() >= 2 && seq[0] == '[' && seq[1] == '<'
}

/// An escape sequence `console` read only the start of, made whole: the rest of it drained from
/// the terminal and appended to the part it did read.
///
/// `console` names the keys it knows and reads at most three characters after an escape it does
/// not recognise, so the tail of a longer sequence is still in the terminal's buffer, one
/// character per byte, and would arrive as ordinary keystrokes: junk over a checkbox, TYPED into
/// a text field — a mouse report its numbers, Alt+↑ (`ESC [1;3A`) `3A`, F1 (`ESC OP`) `P`. Drained
/// here up to where [`_escape_ended`] says the sequence ends, so a key the form has no use for is
/// ignored whole, and one it has — a wheel turn, Ctrl+← — is read whole.
///
/// Without blocking: a sequence's bytes arrive together, so what is not already waiting is no part
/// of it, and a sequence cut short by a slow terminal is dropped rather than waited for.
pub(crate) fn _finish_escape(fd: std::os::fd::RawFd, mut seq: Vec<char>) -> Vec<char> {
    // Longer than any sequence a key sends, and than any mouse report: `[<`, three numbers of at
    // most five digits, two separators and a letter.
    while seq.len() < 32 && !_escape_ended(&seq) && _input_pending(fd) {
        let mut byte = 0u8;
        // SAFETY: reads one byte into a local the call cannot outlive, from the terminal this
        // form already polls and reads through `console`.
        let got = unsafe { libc::read(fd, std::ptr::from_mut(&mut byte).cast(), 1) };
        if got != 1 {
            break;
        }
        seq.push(char::from(byte));
    }
    seq
}

/// Whether `seq` — what followed an escape — is a whole sequence yet:
/// - `[` opens a control sequence, which ends at its first character from `@` to `~` — the
///   digits, `;` and `<` before it are its parameters;
/// - `O` opens a function key's, which is one character more;
/// - an escape opens a sequence after it: Alt with an arrow, on terminals that send it so;
/// - anything else after an escape is a whole key already: Alt with a letter.
fn _escape_ended(seq: &[char]) -> bool {
    match seq {
        ['[', rest @ ..] => rest.last().is_some_and(|last| ('@'..='~').contains(last)),
        ['O'] => false,
        ['\u{1b}', rest @ ..] => !rest.is_empty() && _escape_ended(rest),
        _ => true,
    }
}

/// Which way a wheel report turned — `Some(true)` down, `Some(false)` up — or `None` for a report
/// that is not a wheel turn at all: a click, a release, a report cut short. Asked of a whole escape
/// sequence (see [`_finish_escape`]), so anything that is not a mouse report is `None` too.
///
/// The button code is the first number: 64 up and 65 down in every terminal that speaks SGR.
pub(crate) fn _wheel_direction(seq: &[char]) -> Option<bool> {
    if !_is_mouse_report(seq) {
        return None;
    }
    let report: String = seq[2..].iter().collect();
    if !report.ends_with(['M', 'm']) {
        return None;
    }
    match report.split(';').next()?.parse::<u32>().ok()? {
        64 => Some(false),
        65 => Some(true),
        _ => None,
    }
}

/// What [`_await_input`] woke for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Woke {
    /// A key is waiting, and `Term::read_key_raw` will return without ever reaching its
    /// zero-timeout polling.
    Key,
    /// Hangup: the terminal went away, which a caller should read as cancellation rather than
    /// spin on (a hung-up fd stays "ready" forever without ever having input).
    Gone,
    /// The deadline passed with no key.
    Deadline,
}

/// Sleep until the terminal has input, is gone, or `until` passes — `None` for no deadline.
///
/// This is THE idle state of a running form, so it is a plain blocking `poll` owned here —
/// whether an idle form costs 0% CPU should not depend on a dependency's key-reading internals.
/// It only works because [`RawMode`] holds the terminal non-canonical: cooked mode releases
/// bytes to `poll` a full line at a time.
pub(crate) fn _await_input(
    fd: std::os::fd::RawFd,
    until: Option<std::time::Instant>,
) -> std::io::Result<Woke> {
    let mut watch = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    loop {
        // Measured afresh on every pass, so a signal that woke the wait early does not stretch
        // it. Rounded UP to whole milliseconds: rounded down, the last fraction of one would poll
        // for nothing, over and over, until it ran out.
        let timeout = match until {
            None => -1,
            Some(until) => {
                let left = until.saturating_duration_since(std::time::Instant::now());
                i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
            }
        };
        // SAFETY: `poll` reads and writes only the pollfd handed to it, which lives on this
        // stack frame; a negative timeout blocks until the fd has news.
        let ready = unsafe { libc::poll(&mut watch, 1, timeout) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue; // a signal woke us early; the wait itself is still on
            }
            return Err(err);
        }
        if ready == 0 {
            return Ok(Woke::Deadline);
        }
        if watch.revents & libc::POLLIN != 0 {
            return Ok(Woke::Key);
        }
        if watch.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            return Ok(Woke::Gone);
        }
    }
}

/// The full form as displayable lines, the focused row inverted, everything clipped to `width`
/// so no line can wrap (a wrapped line would break the redraw arithmetic — the loop clears
/// exactly as many lines as it printed).
/// [`compose`]'s lines alone — what the drawing tests read, since none of them cares where the
/// footer starts. The run loop uses [`compose`] itself.
#[cfg(test)]
pub(crate) fn render(
    form: &Form,
    rows: &[Focus],
    focus: usize,
    width: usize,
    warnings: &[String],
    opened: &Opened,
) -> Vec<String> {
    compose(form, rows, focus, width, warnings, &[], opened).lines
}

/// A drawn form, with the two facts a viewport needs that the lines alone do not say.
pub(crate) struct Frame {
    pub lines: Vec<String>,
    /// The line the cursor is on — the one carrying [`FOCUS_ON`].
    pub focused: usize,
    /// Where the footer begins: the blank above Submit, then Submit, the preview, the objections,
    /// the cautions and the key hints. Everything from here down is about the WHOLE answer or
    /// about the row under the cursor, and stays on screen however far the body scrolls.
    pub foot: usize,
}

/// The reverse-video that marks the focused row — the one escape every emitter of focus uses,
/// and the one thing [`compose`] looks for to know which line the cursor is on. Raw rather than a
/// `console` style, so it is present under `NO_COLOR` too: the cursor is not decoration.
const FOCUS_ON: &str = "\x1b[7m";

/// The whole form as displayable lines, the focused row inverted, everything clipped to `width`
/// so no line can wrap (a wrapped line would break the redraw arithmetic — the loop clears
/// exactly as many lines as it printed) — together with where the cursor and the footer are, so
/// a viewport can choose which of the lines to show. See [`Frame`].
///
/// `warnings` are every caution this repaint shows; `raised`, the objections this run's caller
/// adds to the form's own — see [`run_with_objections`].
pub(crate) fn compose(
    form: &Form,
    rows: &[Focus],
    focus: usize,
    width: usize,
    warnings: &[String],
    raised: &[String],
    opened: &Opened,
) -> Frame {
    // What is demanded and unsupplied, asked ONCE — `wanted_among` per row against this, where
    // `wanted_at` per row would recompute the whole walk and turn the repaint quadratic.
    let unmet = form.unmet();
    let mut lines = Vec::new();
    if let Some(title) = &form.title {
        lines.push(_style(title).bold().to_string());
        lines.push(String::new());
    }
    // Content may carry its own colours (a caller highlighting matches). Scrubbed here when
    // asked; otherwise kept — which obliges the focus style below to survive them: an embedded
    // reset (`\x1b[0m`) would end the reverse-video mid-row, so every reset re-arms it.
    let clean = |text: String| match form.scrub_colors {
        true => console::strip_ansi_codes(&text).into_owned(),
        false => text,
    };
    let mark = |line: String, here: Focus| match rows[focus] == here {
        true => format!("{FOCUS_ON}▸ {}\x1b[0m", line.replace("\x1b[0m", "\x1b[0m\x1b[7m")),
        false => format!("  {line}"),
    };
    // The search line, while it is open: the words, the caret where it stands, and how many
    // entries they find — counted folded or not, since a find inside a shut section shows on
    // screen only as that section's title.
    if let Some(words) = &form.search {
        let back = match rows.get(focus) == Some(&Focus::Search) {
            true => form.carets.get(&Form::SEARCH_LINE).copied().unwrap_or(0),
            false => 0,
        };
        let (before, after) = _at_caret(words, back);
        let found = match form.search_words().is_empty() {
            true => String::new(),
            false => match form.found() {
                0 => format!("  {}", _style("nothing found").dim()),
                found => format!("  {}", _style(format!("{found} found")).dim()),
            },
        };
        lines.push(mark(format!("/ {before}▏{after}{found}"), Focus::Search));
        lines.push(String::new());
    }
    // The filter block, above everything it governs. Drawn here rather than as an `Item` on
    // purpose: it is not an answer, and an item would put it in `answers_toml` alongside the
    // things the user was actually asked.
    if form.filter_boxes().next().is_some() {
        let violet = |text: String| _style(text).color256(FILTER_VIOLET).to_string();
        if !form.filter_label.is_empty() {
            lines.push(violet(format!("{}:", form.filter_label)));
        }
        // Each box says how many entries it governs, and the counts stand in a column of their
        // own: labels padded to the widest, counts right-aligned to the widest. A ragged column
        // of numbers is harder to compare than no numbers.
        let boxes: Vec<_> = form.filter_boxes().map(|rule| (rule, form.governed(rule))).collect();
        let label_width =
            boxes.iter().map(|(rule, _)| console::measure_text_width(&rule.label)).max().unwrap_or(0);
        let count_width = boxes.iter().map(|(_, count)| count.to_string().len()).max().unwrap_or(1);
        for (at, (rule, count)) in boxes.iter().enumerate() {
            let box_mark = if form.excluded.contains(&rule.label) { "[ ]" } else { "[x]" };
            let pad = " ".repeat(label_width - console::measure_text_width(&rule.label));
            // Coloured BEFORE the focus mark, so the re-arming below carries the violet's own
            // reset through the reverse video instead of being cut short by it — the same order
            // the cleared-box red is applied in.
            let row = violet(format!("{box_mark} {}{pad} ({count:>count_width$})", rule.label));
            lines.push(match rows.get(focus) == Some(&Focus::Filter { at }) {
                true => format!("\x1b[7m▸ {}\x1b[0m", row.replace("\x1b[0m", "\x1b[0m\x1b[7m")),
                false => format!("  {row}"),
            });
        }
        lines.push(String::new());
    }
    // Aligned forms interleave comments with options into one table, so a comment gets the
    // same lead-in an option's `[x] ` occupies and the columns hold.
    let comment_indent = if form.aligned { "      " } else { "  " };
    let field_widths = _field_widths(form);
    let label_pad = |index: usize, label: &str| {
        " ".repeat(field_widths[index].saturating_sub(console::measure_text_width(label)))
    };
    for (index, item) in form.items.iter().enumerate() {
        match item {
            Item::Comment(text) => {
                for comment_line in text.lines() {
                    lines.push(
                        _style(format!("{comment_indent}{}", clean(comment_line.to_string())))
                            .dim()
                            .to_string(),
                    );
                }
            }
            Item::Checkboxes { label, options } => {
                // An anonymous group draws no heading — it exists to sit flush inside
                // surrounding comments (a tree of rows, some of them tickable).
                if !label.is_empty() {
                    lines.push(format!("{label}:"));
                }
                let widths = _aligned_widths(form, index, &_name_widths(options, &clean));
                for (option, entry) in options.iter().enumerate() {
                    match form.collapsible {
                        true => lines.extend(_fold_lines(form, index, option, false, rows, focus, &clean)),
                        // A heading over a section a filter or a search emptied is a heading over
                        // nothing, and is left out as a folding form's title is — see
                        // `section_emptied`. Asked only where a heading stands, so the walk stays
                        // linear.
                        false if entry.heading.is_some() && form.section_emptied(index, option) => {}
                        false => lines.extend(subtitle(&entry.heading, comment_indent, &clean)),
                    }
                    if form.hidden(index, option) {
                        lines.extend(_fold_lines(form, index, option, true, rows, focus, &clean));
                        continue;
                    }
                    if entry.comment {
                        lines.extend(_comment_rows(&entry.name, comment_indent, &clean));
                        lines.extend(_fold_lines(form, index, option, true, rows, focus, &clean));
                        continue;
                    }
                    let box_mark = _box(entry.checked, opened.ticked(index, 0, option));
                    let name = clean(entry.name.clone());
                    let lead = _sub_lead(form, index, option);
                    // Measured with the lead, drawn with the lead: see `_aligned_widths`.
                    let tail = _note_tail(entry, &format!("{lead}{name}"), widths[option], &clean);
                    let row = format!("{lead}{box_mark} {name}");
                    // Colour BEFORE the focus mark, so that `mark`'s re-arming carries its reset
                    // through the reverse video rather than being cut short by it.
                    //
                    // The two can never both apply: red means a tick was cleared, blue means one
                    // is still standing, and `Opened` records a suggestion as clear so a cleared
                    // suggestion is not red either.
                    let hinted = entry.checked && entry.suggested;
                    let row = match (
                        opened.cleared(index, 0, option, entry.checked),
                        hinted,
                        form.wanted_among(&unmet, index, option),
                    ) {
                        (true, _, _) => _style(row).red().to_string(),
                        (_, true, _) => _style(row).color256(SUGGESTED_BLUE).to_string(),
                        // Green last of the three: red and blue are about THIS entry's own tick,
                        // and green is about a hole somewhere else that this entry could fill.
                        // An entry that is both is better described by its own state.
                        (_, _, true) => _style(row).color256(WANTED_GREEN).to_string(),
                        _ => row,
                    };
                    // The note rides OUTSIDE every styling above: the form paints the box and the
                    // name, and what the caller wrote after them stays exactly as written.
                    lines.push(match entry.enabled && form.ruled_out_at(index, option).is_none() {
                        // Dim, and never marked: the focus list has no row for it, so `mark`
                        // could not report it focused anyway — this only says so visibly.
                        false => format!("{}{tail}", _style(format!("  {row}")).dim()),
                        true => mark(format!("{row}{tail}"), Focus::Option { item: index, option }),
                    });
                    lines.extend(_fold_lines(form, index, option, true, rows, focus, &clean));
                }
            }
            Item::Radio { label, options, chosen } => {
                if !label.is_empty() {
                    lines.push(format!("{label}:"));
                }
                let widths = _aligned_widths(form, index, &_name_widths(options, &clean));
                for (option, entry) in options.iter().enumerate() {
                    match form.collapsible {
                        true => lines.extend(_fold_lines(form, index, option, false, rows, focus, &clean)),
                        false if entry.heading.is_some() && form.section_emptied(index, option) => {}
                        false => lines.extend(subtitle(&entry.heading, comment_indent, &clean)),
                    }
                    if form.hidden(index, option) {
                        lines.extend(_fold_lines(form, index, option, true, rows, focus, &clean));
                        continue;
                    }
                    if entry.comment {
                        lines.extend(_comment_rows(&entry.name, comment_indent, &clean));
                        lines.extend(_fold_lines(form, index, option, true, rows, focus, &clean));
                        continue;
                    }
                    let dot = if *chosen == Some(option) { "(•)" } else { "( )" };
                    let name = clean(entry.name.clone());
                    let tail = _note_tail(entry, &name, widths[option], &clean);
                    let row = format!("{dot} {name}");
                    let row = match form.wanted_among(&unmet, index, option) {
                        true => _style(row).color256(WANTED_GREEN).to_string(),
                        false => row,
                    };
                    lines.push(match entry.enabled && form.ruled_out_at(index, option).is_none() {
                        false => format!("{}{tail}", _style(format!("  {row}")).dim()),
                        true => mark(format!("{row}{tail}"), Focus::Option { item: index, option }),
                    });
                    lines.extend(_fold_lines(form, index, option, true, rows, focus, &clean));
                }
            }
            Item::Text { label, value, accepts } => {
                let name = _field_name(label, accepts);
                let lead = _field_lead(&name, &label_pad(index, &name));
                // The caret where it stands while the cursor is on the field, and otherwise at the
                // end, where it always used to be drawn — and where typing would add.
                let here = Focus::Text { item: index };
                let back = match rows[focus] == here {
                    true => form.carets.get(&(index, 0)).copied().unwrap_or(0),
                    false => 0,
                };
                // A secret as what it is made of, one `•` a character, and never as what it says —
                // the caret standing among them as it would among the letters.
                let shown = match accepts {
                    crate::Accepts::Secret => "•".repeat(value.chars().count()),
                    _ => value.clone(),
                };
                let (before, after) = _at_caret(&shown, back);
                // Red while the field objects to what it holds: the line under Submit says what
                // is wrong, and this says where.
                let typed = match accepts.objection(value) {
                    Some(_) => _style(format!("{before}▏{after}")).red().to_string(),
                    None => format!("{before}▏{after}"),
                };
                lines.push(mark(format!("{lead}{typed}"), here));
            }
            Item::Stepper { label, options, chosen } => {
                let lead = _field_lead(label, &label_pad(index, label));
                let value = clean(options.get(*chosen).cloned().unwrap_or_default());
                lines.push(match options.len() > 1 {
                    true => mark(format!("{lead}◂ {value} ▸"), Focus::Stepper { item: index }),
                    // Nothing to step to: drawn as what it is, a value that stands.
                    false => _style(format!("  {lead}  {value}")).dim().to_string(),
                });
            }
            Item::Rows { label, rows: written } => {
                if !label.is_empty() {
                    lines.push(format!("{label}:"));
                }
                let blank = [String::new()];
                let shown = if written.is_empty() { &blank[..] } else { &written[..] };
                for (row, text) in shown.iter().enumerate() {
                    // The caret as a text field draws it: where it stands while the cursor is
                    // on the row, at the end on every other — which is also what makes a blank
                    // row visible at all.
                    let here = Focus::Row { item: index, row };
                    let back = match rows[focus] == here {
                        true => form.carets.get(&(index, row)).copied().unwrap_or(0),
                        false => 0,
                    };
                    let (before, after) = _at_caret(text, back);
                    lines.push(mark(format!("{before}▏{after}"), here));
                }
            }
            Item::Grid { label, columns, rows: grid } => {
                if !label.is_empty() {
                    lines.push(format!("{label}:"));
                }
                // Each column as wide as ITS OWN heading needs, never as wide as the widest:
                // one `nix-env` would otherwise push every other column three spaces apart. No
                // abbreviating either — the heading is the only place a column says which it is,
                // and `nix` cut to three characters is a different manager from `nix-env`.
                //
                // Aligned by hand rather than by `table_formatter`, a crate that exists for
                // exactly this. Measured before deciding: it would take this crate from 15
                // dependencies to 45 — clap, rayon, regex, syn — to replace the six lines below,
                // and `console` is already here and already counts display width with ANSI and
                // wide glyphs handled, which is the only hard part.
                //
                // The shapes also fit worse than they look. That crate aligns text it splits on
                // two-space runs; a grid has fixed-width boxes and varying headings, so cells
                // would have to be serialised into a delimited string, re-measured, and parsed
                // back — with the focus reverse-video and the red deviation marks riding inside
                // them. Two of its defaults would need turning off besides (`reasonable-spacing`
                // must never drop a grid row, and the trailing pad is deliberate so the `#`
                // notes line up).
                //
                // Revisit if this crate ever gains `table_formatter` for another reason: the
                // objection is the dependency, not the idea.
                let pad = |text: &str, width: usize| {
                    " ".repeat(width.saturating_sub(console::measure_text_width(text)))
                };
                let slots: Vec<usize> = columns
                    .iter()
                    .map(|column| console::measure_text_width(column).max(BOX) + GAP)
                    .collect();
                // A grid's rows carry no row-level focus marker — the reverse video goes on the
                // cell — so they normally start flush. A folding grid has fold rows among them
                // that DO need that two-column marker slot, so the whole table steps right to
                // meet them, header included. Uniform, and the columns stay square.
                //
                // Deliberately a step and not a NEST: the mockup indents a section's contents
                // under its title, which a grid cannot do without moving its boxes out from
                // under its column headings. The `v`/`^` pair is what delimits a section here,
                // which is the job that pair was invented for.
                let lead = if form.collapsible { "  " } else { "" };
                let heads: String = columns
                    .iter()
                    .zip(&slots)
                    .map(|(column, slot)| format!("{column}{}", pad(column, *slot)))
                    .collect();
                let header = _style(format!("{lead}{heads}")).dim().to_string();
                // A folding grid repeats the header under every open title (below), so its own
                // copy at the top would head nothing but the first title — dropped, unless loose
                // rows come before that title and have no copy to read from. A grid that does not
                // fold gets no copies, and keeps the one header it always had.
                let titled_from_the_top =
                    form.collapsible && grid.first().is_some_and(|row| row.heading.is_some());
                if !titled_from_the_top {
                    lines.push(header.clone());
                }

                // Labels align into a column, so the notes after them do too — a ragged right
                // edge of `#` remarks is harder to read past than no remarks at all.
                let labels: Vec<usize> =
                    grid.iter().map(|row| console::measure_text_width(&row.label)).collect();
                let widths = _aligned_widths(form, index, &labels);
                for (row, entry) in grid.iter().enumerate() {
                    let title = match form.collapsible {
                        true => _fold_lines(form, index, row, false, rows, focus, &clean),
                        false if entry.heading.is_some() && form.section_emptied(index, row) => Vec::new(),
                        false => subtitle(&entry.heading, "", &clean),
                    };
                    // In a folding grid every open block repeats the column headers under its
                    // title. A table long enough to scroll is one where the headers at the top left
                    // the screen rows ago, and a box in the fourth column then says nothing about
                    // WHICH way of having the thing it is. A shut block has no boxes to head. The
                    // copy is the same dim line, and no more selectable than the original. Plain
                    // grids get none: their one header at the top stays, and nothing repeats it.
                    let opens_a_block = form.collapsible
                        && !title.is_empty()
                        && !form.collapsed.contains(&(index, row));
                    lines.extend(title);
                    if opens_a_block {
                        lines.push(header.clone());
                    }
                    if form.hidden(index, row) {
                        lines.extend(_fold_lines(form, index, row, true, rows, focus, &clean));
                        continue;
                    }
                    // One question per row rather than per cell: an entry the caller ruled out cannot
                    // run is out of reach through EVERY manager, so the whole row locks together.
                    let greyed = form.ruled_out_at(index, row).is_some();
                    let boxes: String = entry
                        .cells
                        .iter()
                        .enumerate()
                        // A row may carry fewer cells than there are columns — that is documented,
                        // and the rest draw blank. It may also carry MORE, which nothing forbids
                        // and which used to index `slots` off the end and panic mid-render.
                        // There is no column to draw them in, so they are dropped, exactly as
                        // `answers_toml` already drops them.
                        .take(columns.len())
                        .map(|(column, cell)| {
                            let drawn = _box(cell.checked, opened.ticked(index, row, column));
                            // Padding is added AFTER any styling, so an escape never counts
                            // towards the width and the columns stay straight.
                            let inked = match (cell.boxed, cell.enabled && !greyed) {
                                // Nothing this column could ever do for this row.
                                (false, _) => _style(" · ").dim().to_string(),
                                // A choice that exists but is out of reach — shown as the box it
                                // is, so a reader can see what setting something up would unlock,
                                // and dark enough that nobody mistakes it for one they can pick.
                                (true, false) => {
                                    _style(drawn).color256(LOCKED_GREY).to_string()
                                }
                                (true, true) => {
                                    match (
                                        opened.cleared(index, row, column, cell.checked),
                                        cell.checked && cell.suggested,
                                    ) {
                                        (true, _) => _style(drawn).red().to_string(),
                                        (_, true) => {
                                            _style(drawn).color256(SUGGESTED_BLUE).to_string()
                                        }
                                        _ => drawn.to_string(),
                                    }
                                }
                            };
                            let inked = match rows[focus] == (Focus::Cell { item: index, row, column }) {
                                true => format!("\x1b[7m{}\x1b[0m", inked.replace("\x1b[0m", "\x1b[0m\x1b[7m")),
                                false => inked,
                            };
                            format!("{inked}{}", pad(drawn, slots[column]))
                        })
                        .collect();
                    let named = clean(entry.label.clone());
                    let plain = named.clone();
                    let named = match (greyed, form.wanted_among(&unmet, index, row)) {
                        (true, _) => _style(named).dim().to_string(),
                        (_, true) => _style(named).color256(WANTED_GREEN).to_string(),
                        _ => named,
                    };
                    let note = entry.note.as_ref().map_or(String::new(), |note| {
                        // Measured against the UNSTYLED label: an escape sequence has no width
                        // on screen, and counting one would push every note after it out of line.
                        let gap = pad(&plain, widths[row]);
                        _style(format!("{gap}  # {}", clean(note.clone()))).dim().to_string()
                    });
                    lines.push(format!("{lead}{boxes}{named}{note}"));
                    lines.extend(_fold_lines(form, index, row, true, rows, focus, &clean));
                }
            }
        }
    }
    let foot = lines.len();
    lines.push(String::new());
    // A blocked Submit is still focusable and still drawn as a button — pressing it is how a
    // user asks what is wrong, and the objections are already on screen under it. Hiding the
    // button would leave them no way to find out and nothing to aim at.
    let objections: Vec<String> = form.objections().into_iter().chain(raised.iter().cloned()).collect();
    lines.push(match objections.is_empty() {
        true => mark("[ Submit ]".to_string(), Focus::Submit),
        false => mark(_style("[ Submit ]").dim().to_string(), Focus::Submit),
    });
    // What the cell under the cursor would do, if it says. Above the cautions because it is
    // about the one thing being looked at, while they are about the whole answer.
    if let Some(said) = _preview(form, rows.get(focus)) {
        for line in _wrap(&clean(said), width.saturating_sub(4)) {
            lines.push(format!("  → {line}"));
        }
    }
    // Cautions sit between Submit and the key hints: under the thing they are a caution ABOUT,
    // where the eye already is before pressing it, and above the hints so that several of them
    // push the hints down the screen rather than scrolling themselves off it.
    // Objections before cautions, because they are the stronger claim: a caution says "look at
    // this before you go", an objection says "you cannot go". A different glyph for the same
    // reason — two red lines that read alike would blur into one severity.
    for objection in &objections {
        for (line, text) in _wrap(&clean(objection.clone()), width.saturating_sub(4)).iter().enumerate()
        {
            let lead = if line == 0 { "  \u{2717} " } else { "    " };
            lines.push(_style(format!("{lead}{text}")).red().bold().to_string());
        }
    }
    for warning in warnings {
        for (line, text) in _wrap(&clean(warning.clone()), width.saturating_sub(4)).iter().enumerate()
        {
            // Continuations hang under the first line's text, not under its marker.
            let lead = if line == 0 { "  ⚠ " } else { "    " };
            lines.push(_style(format!("{lead}{text}")).red().to_string());
        }
    }
    // Wrapped rather than cut: the keys at the end of the line are the ones that end the form, and
    // a narrow terminal used to truncate exactly those away. Broken between two keys, never inside
    // one, so each line still reads as a list.
    //
    // While a cancel key waits for its second press, what that press would do stands in their
    // place: where the eye goes to find out what a key does, and bold among the dim lines.
    match form.cancelling {
        Some(pressed) => lines.push(_style(pressed.again()).bold().to_string()),
        None => {
            for keys in _wrap_at(_hints(form, rows.get(focus) == Some(&Focus::Search)), " · ", width) {
                lines.push(_style(keys).dim().to_string());
            }
        }
    }
    // Found by its own marker rather than tracked through every push, because three places emit
    // focus (a row, a fold title, a grid cell) and one search cannot disagree with itself. It is
    // this crate's escape it is looking for, not a reading of arbitrary text: content is cleaned
    // of colour when `scrub_colors` is on, and a caller who paints reverse video into an option
    // has chosen to look like the cursor.
    let focused = lines.iter().position(|line| line.contains(FOCUS_ON)).unwrap_or(0);
    let lines = lines.into_iter().map(|line| console::truncate_str(&line, width, "…").into_owned()).collect();
    Frame { lines, focused, foot }
}

/// The part of `frame` that fits in `height` lines, with the focused line among them.
///
/// The footer is PINNED — Submit, the preview of what the cell under the cursor would run, the
/// objections, the cautions, the key hints — and the body above it scrolls. The preview is the
/// reason: it is about the row the cursor is on, and a form tall enough to scroll is exactly the
/// one where that row is nowhere near the bottom. Pinning it is what keeps "what would this do"
/// answerable from row 40 of 600.
///
/// `scroll` is the body's first visible line as it was, and comes back adjusted: moved only as far
/// as it must to bring the focused line into view, so the picture stays still while the cursor
/// moves within it and slides one row at a time when the cursor reaches an edge. Focus in the
/// footer leaves the body where it was.
///
/// A terminal too short to hold the footer and three lines of body gives up pinning and scrolls
/// the whole frame as one — a footer that ate the screen would leave no room for the question.
pub(crate) fn viewport(frame: &Frame, height: usize, scroll: usize) -> (Vec<String>, usize) {
    let total = frame.lines.len();
    if total <= height {
        return (frame.lines.clone(), 0);
    }
    let foot_len = total - frame.foot;
    let body_height = height.saturating_sub(foot_len);
    let (window, cut) = match body_height >= MIN_BODY {
        true => (body_height, frame.foot),
        false => (height, total),
    };
    let scroll = scroll.min(cut.saturating_sub(window));
    let scroll = match frame.focused {
        at if at >= cut => scroll,
        at if at < scroll => at,
        at if at >= scroll + window => at + 1 - window,
        _ => scroll,
    };
    let mut shown: Vec<String> = frame.lines[scroll..(scroll + window).min(cut)].to_vec();
    if cut == frame.foot {
        shown.extend_from_slice(&frame.lines[frame.foot..]);
    }
    (shown, scroll)
}

/// The fewest body lines worth pinning a footer over. Below this the footer is the screen, and
/// the question it is a footer TO would be invisible.
const MIN_BODY: usize = 3;

/// The width each one-line field's label pads to — the widest label among the run of one-line
/// fields (text fields, steppers) it stands in, so their values line up in a column as a list of
/// settings reads; 0 for every other item. Anything else between two fields ends the run.
///
/// A field alone pads to its own width, so a lone text field draws exactly as it always has.
fn _field_widths(form: &Form) -> Vec<usize> {
    let width = |item: &Item| match item {
        Item::Text { label, accepts, .. } => Some(console::measure_text_width(&_field_name(label, accepts))),
        Item::Stepper { label, .. } => Some(console::measure_text_width(label)),
        _ => None,
    };
    let mut widths = vec![0; form.items.len()];
    let mut start = 0;
    while start < form.items.len() {
        let run = form.items[start..].iter().take_while(|item| width(item).is_some()).count();
        let widest = form.items[start..start + run].iter().filter_map(width).max().unwrap_or(0);
        widths[start..start + run].fill(widest);
        start += run.max(1);
    }
    widths
}

/// What a text field's line calls it: its label — and for a date, the format it is written in,
/// `Due (DD/MM/YY)`, which nothing else on the screen would say before the field objects.
fn _field_name(label: &str, accepts: &crate::Accepts) -> String {
    match accepts {
        crate::Accepts::Date { format } if label.is_empty() => format!("({format})"),
        crate::Accepts::Date { format } => format!("{label} ({format})"),
        _ => label.to_string(),
    }
}

/// What a one-line field's line opens with: its name, a colon, and the padding that lines its value
/// up with its neighbours' — or nothing, for a field with no name, which stands flush, as a group
/// or a rows item without a label does.
fn _field_lead(name: &str, pad: &str) -> String {
    match name {
        "" => String::new(),
        name => format!("{name}:{pad} "),
    }
}

/// Each choice's name width as drawn — the raw material [`_aligned_widths`] turns into columns.
fn _name_widths(options: &[crate::Choice], clean: &impl Fn(String) -> String) -> Vec<usize> {
    // A comment row has no box and no column to align: its text is as wide as it is, and
    // counting it would push every note in the section past the end of the longest sentence.
    options
        .iter()
        .map(|entry| match entry.comment {
            true => 0,
            false => console::measure_text_width(&clean(entry.name.clone())),
        })
        .collect()
}

/// A comment row inside a group, as rendered lines: dim, indented like an [`Item::Comment`], one
/// line per line of text — the same drawing, in an option's slot.
fn _comment_rows(text: &str, indent: &str, clean: &impl Fn(String) -> String) -> Vec<String> {
    text.lines()
        .map(|line| _style(format!("{indent}{}", clean(line.to_string()))).dim().to_string())
        .collect()
}

/// The column width each slot of item `index` aligns its trailing text to: the widest of its OWN
/// section, not of the whole item.
///
/// Sections are the unit because a form long enough to have them is long enough for one outlier
/// to spoil the rest: a single forty-character name in one section would otherwise push every
/// note and remark in every other section forty characters to the right, past where anyone is
/// looking. Slots before the first heading form a group of their own — they belong to no section,
/// and their neighbours are each other.
fn _aligned_widths(form: &Form, index: usize, widths: &[usize]) -> Vec<usize> {
    // A sub-choice's indent counts toward its name, because the box and the space after it are the
    // same width on every row: aligning the ends of indent-plus-name is what puts a nested note in
    // the same column as its neighbours'. Every other item has no indent and is unaffected.
    let widths: Vec<usize> =
        (0..widths.len()).map(|s| widths[s] + _sub_lead(form, index, s).len()).collect();
    let mut aligned = vec![0; widths.len()];
    let mut start = 0;
    while start < widths.len() {
        let section = form.section_head(index, start);
        let end = (start..widths.len())
            .find(|slot| form.section_head(index, *slot) != section)
            .unwrap_or(widths.len());
        let widest = widths[start..end].iter().copied().max().unwrap_or(0);
        aligned[start..end].fill(widest);
        start = end;
    }
    aligned
}

/// What follows a choice's name: nothing, or the padding that brings the group's notes into one
/// column and then the note as the caller wrote it (cleaned only when the form scrubs colour).
fn _note_tail(entry: &crate::Choice, name: &str, widest: usize, clean: &impl Fn(String) -> String) -> String {
    match &entry.note {
        None => String::new(),
        Some(note) => {
            let pad = " ".repeat(widest.saturating_sub(console::measure_text_width(name)));
            format!("{pad}  {}", clean(note.clone()))
        }
    }
}

/// The marker a foldable section draws: `>` shut, `v` open, `^` closing an open one.
///
/// Arrows rather than a box, because these are not answers — a reader glancing down a form should
/// never have to work out whether `[+]` is something they ticked.
const SHUT: char = '>';
const OPEN: char = 'v';
const CLOSE: char = '^';

/// What stands between a FOOT's `^` and its title — `^ --- web` rather than `^ web` — so a line
/// that closes a section cannot be read as one that opens the next. The foot already takes a darker
/// violet than the head beneath it, and that was not enough on its own: colour is the first thing a
/// terminal without it, or a reader not looking for it, loses. A rule is visible in plain text.
/// Only the foot carries it; a head is a control the cursor lands on and keeps the plain `v `.
const FOOT_RULE: &str = " --- ";

/// The fold row before or after slot `slot`, drawn — or nothing, which is the usual answer.
///
/// Mirrors [`_folds`] exactly, and must: a marker drawn where no focus row exists could never be
/// pressed, and a focus row with no marker would be an invisible stop for the cursor. The two are
/// kept in step by asking the same question, so there is one definition of where a fold is.
///
/// Not dim, unlike an ordinary sub-title. A dim row that the cursor lands on reads as a mistake,
/// and these are the only headings that are also controls.
#[allow(clippy::too_many_arguments)]
fn _fold_lines(
    form: &Form,
    item: usize,
    slot: usize,
    foot: bool,
    rows: &[Focus],
    focus: usize,
    clean: &impl Fn(String) -> String,
) -> Vec<String> {
    let Some(here @ Focus::Section { slot: head, .. }) = _folds(form, item, slot, foot) else {
        return Vec::new();
    };
    let Some(text) = form.heading_at(item, head) else { return Vec::new() };
    let shut = form.collapsed.contains(&(item, head));
    let arrow = match (foot, shut) {
        (true, _) => CLOSE,
        (false, true) => SHUT,
        (false, false) => OPEN,
    };
    // A multi-line heading marks only its first line; the rest are continuation, and four arrows
    // down the left of one title would read as four sections.
    //
    // The FOOT takes that first line and nothing else. It exists to say which section just ended,
    // and a two-line title restated under its own options is noise where a name would do.
    let said = clean(text.to_string());
    let body: Vec<&str> = match foot {
        true => said.lines().take(1).collect(),
        false => said.lines().collect(),
    };
    body.into_iter()
        .enumerate()
        .map(|(line, said)| {
            let lead = match (line, foot) {
                (0, true) => format!("{arrow}{FOOT_RULE}"),
                (0, false) => format!("{arrow} "),
                _ => "  ".to_string(),
            };
            // The filter block's violet, because a fold title does the filter block's job: both
            // decide what is on screen and neither is an answer. One colour for one kind of
            // control, and a reader learns it once. The FOOT takes a darker shade of it: a `^`
            // in the same violet as the `v` beneath it read as the next section beginning.
            let shade = if foot { FOLD_FOOT_VIOLET } else { FILTER_VIOLET };
            // And every colour the CALLER put in the heading is darkened with it, so a title
            // carrying a price, a deadline or a phrase worth seeing echoes in its own colours
            // rather than in one flat shade — see `_darkened`.
            let said = if foot { _darkened(said) } else { said.to_string() };
            // The shade is re-applied after every reset the caller closed a colour with, or the
            // rest of the line falls back to the terminal's DEFAULT instead — which would leave
            // the head and the foot identical over exactly the stretch the shade is there to tell
            // apart. Done by styling each stretch between those resets rather than by writing an
            // escape in: the styling is gated on whether stderr takes colour at all, and a raw
            // escape here would paint a terminal that asked for none.
            let armed: String = said
                .split_inclusive("\x1b[0m")
                .map(|stretch| _style(stretch).color256(shade).to_string())
                .collect();
            let text = format!("{}{armed}", _style(&lead).color256(shade));
            match rows.get(focus) == Some(&here) && line == 0 {
                true => format!("{FOCUS_ON}▸ {}\x1b[0m", text.replace("\x1b[0m", "\x1b[0m\x1b[7m")),
                false => format!("  {text}"),
            }
        })
        .collect()
}

/// A sub-title standing above option `slot`, as rendered lines — dim, like a comment, because
/// that is what it is: the file's own words about the options beneath it. Empty when the option
/// carries none, which is most of them.
fn subtitle(
    heading: &Option<String>,
    indent: &str,
    clean: &impl Fn(String) -> String,
) -> Vec<String> {
    let Some(said) = heading else {
        return Vec::new();
    };
    said.lines()
        .map(|line| _style(format!("{indent}{}", clean(line.to_string()))).dim().to_string())
        .collect()
}

/// The cautions one repaint shows, from both doors: what the definition declared, in its own
/// order, then whatever this run's caller adds on top. Split out from the loop so the composition
/// is testable without a terminal, like everything else that decides what appears.
fn _notes(form: &mut Form, warn: &mut impl FnMut(&mut Form) -> Vec<String>) -> Vec<String> {
    // The hook runs FIRST: it may restyle rows, and a declared warning read before that would
    // describe a form that is about to change on screen.
    let supplied = warn(form);
    let mut notes: Vec<String> = form.active_warnings().into_iter().map(String::from).collect();
    notes.extend(supplied);
    notes
}

/// `action`, unless it submits a form this run's caller objects to — then a repaint, and the form
/// stays. The caller is asked only then: every other action passes untouched, and `object` is no
/// cost per key.
///
/// A repaint, where Enter on a Submit the form's own objections block is nothing, because this
/// objection may be news. The form's own are drawn from the form, which the frame on screen
/// shows. The caller's are asked about the world as it is now, which can have changed since that
/// frame was drawn: the press that is refused must also show why.
fn _vetted(action: Action, form: &Form, object: &mut impl FnMut(&Form) -> Vec<String>) -> Action {
    match action {
        Action::Submit if !object(form).is_empty() => Action::Redraw,
        action => action,
    }
}

/// How wide a grid box is drawn.
const BOX: usize = 3;

/// What separates one grid column from the next. Two spaces, the same gap a table uses — one
/// leaves `guix nix-env` reading as a single word.
const GAP: usize = 2;

/// The grey a locked box is drawn in — 256-colour, deliberately darker than `dim`.
///
/// `dim` is whatever a terminal decides it is, and on a dark theme it lands close enough to the
/// live boxes that a whole column of them still reads as pickable. A fixed dark grey says
/// switched-off at a glance, which is the entire job: these are drawn so a reader can see the
/// choice exists, and confusing them for live ones defeats that.
const LOCKED_GREY: u8 = 240;

/// The violet the filter block is drawn in — 256-colour, like [`LOCKED_GREY`] and for the same
/// reason: a fixed colour rather than whatever a theme decides an attribute means.
///
/// It earns a colour of its own because it is the one block on screen that is NOT part of the
/// answers. Everything else a user ticks is a reply to a question; these boxes only decide what
/// they can see. Red is spoken for twice over (cautions, and a box the form arrived with that
/// has been cleared) and grey already means switched-off, so violet is what was left unclaimed.
const FILTER_VIOLET: u8 = 141;

/// The `^` closing an open section: [`FILTER_VIOLET`] darkened, so the line that ENDS a section
/// is not mistaken for the one that begins the next. Darker rather than `dim`, because terminals
/// disagree about what faint does to a 256-colour foreground and agree about what colour 97 is.
///
/// Derived rather than written down. It was the hand-picked 97 for a long time, and `_darker_256`
/// turns 141 into exactly that — so the general rule and the chosen constant were the same number
/// twice, which is one place for them to drift apart.
const FOLD_FOOT_VIOLET: u8 = _darker_256(FILTER_VIOLET);

/// How much darker an echoed colour is drawn: two thirds of each component.
///
/// Not a taste. It is the ratio this file already contained: the filter block's violet is 141 and
/// the `^` beneath it was hand-picked as 97, which on the 256-colour cube is (3,2,5) against
/// (2,1,3) — every component two-thirds of the original, rounded down. Applying that generally
/// reproduces the hand-picked value, which is what makes it the rule rather than a guess.
const DARKER: (u32, u32) = (2, 3);

/// One component of a colour, darkened — a cube step, a greyscale step, or a true-colour channel.
///
/// One function for all three because the rule is the same in each: they differ only in how many
/// steps the scale has, and a proportion does not care.
const fn _darker_part(value: u8) -> u8 {
    (value as u32 * DARKER.0 / DARKER.1) as u8
}

/// One step darker on the 256-colour palette, staying inside the family the colour came from.
///
/// Staying in the family is the point: a cube colour darkened into the greyscale ramp would lose
/// its hue, and the whole job here is to be recognisably the same colour.
const fn _darker_256(colour: u8) -> u8 {
    match colour {
        // The 6x6x6 cube: darken each component, which keeps the hue and drops the light.
        16..=231 => {
            let at = colour - 16;
            let (r, g, b) = (at / 36, (at / 6) % 6, at % 6);
            16 + 36 * _darker_part(r) + 6 * _darker_part(g) + _darker_part(b)
        }
        // The greyscale ramp is 24 steps, and darker is simply earlier along it.
        232..=255 => 232 + _darker_part(colour - 232),
        // The first sixteen: each bright colour has a normal twin eight below it, and the normal
        // half is already as dark as a named colour goes.
        8..=15 => colour - 8,
        _ => colour,
    }
}

/// Every colour in `text`, one step darker.
///
/// **A single darker shade wrapped around the line cannot do this.** A heading carries the
/// CALLER's colours — a price, a deadline, a phrase worth seeing — and those override whatever the
/// form wrapped around them, so the head and the foot come out identical wherever the caller
/// painted anything. Darkening each colour where it stands keeps the heading recognisable, same
/// hues and same emphasis, while saying plainly that this line is the echo and not the lead.
///
/// Foreground only, and each colour stays in the space it arrived in: a 256-colour form is still
/// 256-colour afterwards, for a terminal that has no more. A background is the one thing on a line
/// whose contrast a reader cannot recover if it goes wrong, and nothing here sets one.
fn _darkened(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("\x1b[") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        // Only SGR carries colour. Anything else — a clear-line, a cursor move — is passed
        // through untouched rather than guessed at.
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';').len();
        if !after[digits..].starts_with('m') {
            out.push_str("\x1b[");
            rest = after;
            continue;
        }
        out.push_str(&format!("\x1b[{}m", _darker_params(&after[..digits])));
        rest = &after[digits + 1..];
    }
    out.push_str(rest);
    out
}

/// The parameters of one SGR sequence, with any foreground colour among them darkened.
///
/// Walked rather than split-and-mapped because the extended forms are several fields long:
/// `38;5;n` and `38;2;r;g;b` each carry their colour in the fields AFTER the 38, and treating
/// those as codes in their own right would darken a number that is not a colour.
fn _darker_params(params: &str) -> String {
    let fields: Vec<&str> = params.split(';').collect();
    let mut out: Vec<String> = Vec::with_capacity(fields.len());
    let mut at = 0;
    while at < fields.len() {
        let darken = |field: Option<&&str>| field.and_then(|f| f.parse::<u8>().ok());
        match (fields[at].parse::<u8>().ok(), fields.get(at + 1).copied()) {
            (Some(38), Some("5")) if fields.len() > at + 2 => {
                let colour = darken(fields.get(at + 2)).map_or(0, _darker_256);
                out.push(format!("38;5;{colour}"));
                at += 3;
            }
            (Some(38), Some("2")) if fields.len() > at + 4 => {
                let channel = |n: usize| darken(fields.get(at + n)).map_or(0, _darker_part);
                out.push(format!("38;2;{};{};{}", channel(2), channel(3), channel(4)));
                at += 5;
            }
            // A bright named foreground has a normal twin sixty codes below it.
            (Some(code @ 90..=97), _) => {
                out.push((code - 60).to_string());
                at += 1;
            }
            _ => {
                out.push(fields[at].to_owned());
                at += 1;
            }
        }
    }
    out.join(";")
}

/// The blue a suggested tick is drawn in — 256-colour, as above.
///
/// Blue says "the form put this here", where an uncoloured tick says "this is already so" and a
/// red one says "you have undone something". Three states, three colours, and the middle one is
/// the only one that is a recommendation rather than a report.
const SUGGESTED_BLUE: u8 = 39;

/// A box that arrived ALREADY TICKED — so of the world when the form opened, whatever the caller
/// checked to know it. A filled square, and the point is that it is not an `x`: the user did not
/// put it there, so a reader can tell what they were told from what they chose at a glance. Clearing it undoes a fact and is marked red;
/// ticking it again brings the square back rather than an `x`, because what the square says is
/// "as it was when we started", and that is true again.
///
/// The glyph took four tries, and the reasons are worth keeping. The full block `█` IS the
/// cursor's glyph, and under the reverse-video focus it inverted into a solid dark cell — the one
/// box that most needed to read as ticked looked like a hole. The vertical rectangle `▮` stood the
/// brackets' full height and read as a bar, not a mark. The medium square `◼` LOOKED best — most
/// fonts draw it a little smaller and centred higher, between the brackets' ends — and lost anyway,
/// on safety: Unicode lists it as emoji-capable, and a terminal that forces an emoji font on it
/// draws it two cells wide and breaks every column. `■` has no emoji property at all, so it is one
/// cell in every terminal that agrees with itself about width. It sits low in most monospace fonts,
/// level with the brackets' feet, and that is the price of the guarantee.
///
/// Where a glyph falls is the font's decision, not Unicode's: `printf '[■] [◼] [▪]\n'` in the
/// terminal the form will be read in is the whole test, should the trade ever be revisited. Width
/// is ambiguous — one cell outside CJK locales, like the `▸` cursor marker — and the test below
/// holds it at one.
const GIVEN: &str = "[■]";
/// A box the user ticked — or one the form suggested, which is a tick that asserts nothing and is
/// told apart by its colour rather than its glyph.
const TICKED: &str = "[x]";
const CLEAR: &str = "[ ]";

/// Keeps a box and the sub-choices under it agreeing, after slot `at` of item `index` was toggled.
///
/// The box over a run of sub-choices reads "all of these", and that one sentence settles all four
/// directions: ticking it ticks them, clearing it clears them, and either way the box ends up
/// saying whether all of them are ticked — so clearing any one of them clears the box, and ticking
/// the last clear one ticks it.
///
/// A sub-choice that is not the user's to change is neither moved nor counted (see [`Choice::sub`]),
/// which is also why a box whose sub-choices are ALL locked is left alone: it has nothing to
/// summarise, and `all()` over none of them would otherwise force it on.
fn _settle_subs(form: &mut Form, index: usize, at: usize) {
    let Some(head) = form.covering(index, at) else { return };
    let subs = form.subs_of(index, head);
    // Read before the mutable borrow, the way the mirror above reads its rule-greyed slots.
    let greyed: Vec<bool> = subs.clone().map(|s| form.ruled_out_at(index, s).is_some()).collect();
    let Item::Checkboxes { options, .. } = &mut form.items[index] else { return };
    let mine = |s: &usize, grey: &&bool| !**grey && options[*s].enabled && !options[*s].comment;
    let ours: Vec<usize> = subs.zip(&greyed).filter(|(s, g)| mine(s, g)).map(|(s, _)| s).collect();
    if ours.is_empty() {
        return;
    }
    if at == head {
        let state = options[head].checked;
        for slot in &ours {
            options[*slot].checked = state;
        }
    }
    options[head].checked = ours.iter().all(|slot| options[*slot].checked);
}

/// What a sub-choice's row starts with: the indent that puts its box under its parent's name.
///
/// Two spaces, the same step the focus mark and a heading use — one indent in this form means one
/// indent everywhere in it.
fn _sub_lead(form: &Form, index: usize, slot: usize) -> &'static str {
    match form.sub_at(index, slot) {
        true => "  ",
        false => "",
    }
}

/// The glyph for a box, from whether it is ticked now and whether it arrived that way.
const fn _box(checked: bool, given: bool) -> &'static str {
    match (checked, given) {
        (true, true) => GIVEN,
        (true, false) => TICKED,
        (false, _) => CLEAR,
    }
}

/// What ctrl+s arrives as. `console` names the control bytes it recognises (ctrl+a is
/// `Key::Home`) and passes the rest through as the character they are; 0x13 is one of the rest.
/// It reaches the program at all only because raw mode (`cfmakeraw`) clears `IXON` — in a cooked
/// terminal the same byte is XOFF and freezes output instead.
const CTRL_S: char = '\u{13}';

/// What Ctrl+← and Ctrl+→ arrive as, after their escape: the arrow's own sequence with a modifier
/// in it, `5` being Ctrl — `console` names neither, so they come whole from [`_finish_escape`].
/// The form every terminal speaking xterm's dialect sends, which is near every terminal there is.
const CTRL_LEFT: &str = "[1;5D";
const CTRL_RIGHT: &str = "[1;5C";

/// What Alt+↑ and Alt+↓ arrive as, after their escape: the arrow's sequence with the modifier
/// for Alt (3), or — on terminals that send Alt as an escape of its own — the plain arrow's after
/// a second escape.
const ALT_UP: [&str; 2] = ["[1;3A", "\u{1b}[A"];
const ALT_DOWN: [&str; 2] = ["[1;3B", "\u{1b}[B"];

/// The rows item's keys that `console` has no name for, and leaves as the control characters a
/// terminal sends: Ctrl+N, Ctrl+D and Ctrl+Z. Raw mode has taken away what a terminal would make
/// of Ctrl+D (end of input) and Ctrl+Z (suspend), so they reach the form as keys.
const CTRL_N: char = '\u{e}';
const CTRL_D: char = '\u{4}';
const CTRL_Z: char = '\u{1a}';

/// Whether `seq`, a whole escape sequence as [`_finish_escape`] returns one, is `sent`.
fn _is(seq: &[char], sent: &str) -> bool {
    seq.iter().copied().eq(sent.chars())
}

/// The colour of an entry that would ANSWER something currently demanded — see [`Form::unmet`].
///
/// Green for the same reason suggestions are blue: it is the form pointing, not a state the user
/// set. Blue says "we think you want this"; green says "you must pick one of these". Both stop
/// as soon as the user has acted, and neither counts as a deviation from what the form opened
/// with, because neither is a claim the caller made about the world.
const WANTED_GREEN: u8 = 42;

/// What the focused cell would do: the line that fills it while it is empty, the line that
/// empties it while it is full. Which way round matters — over a ticked box the interesting
/// command is the one that would undo it, not the one that already ran.
fn _preview(form: &Form, focus: Option<&Focus>) -> Option<String> {
    let Focus::Cell { item, row, column } = focus? else { return None };
    let Item::Grid { columns, rows, .. } = form.items.get(*item)? else { return None };
    let cell = rows.get(*row)?.cells.get(*column)?;
    let said = match cell.checked {
        true => cell.on_clear.as_ref(),
        false => cell.on_set.as_ref(),
    }?;
    // The heading is truncated in the table, so name the column in full here — this line is
    // where a reader finds out which of ten columns the cursor is actually in.
    let named = columns.get(*column).map_or(String::new(), |column| format!("{column}: "));
    Some(format!("{named}{said}"))
}

/// The keys `form` answers to, each as the keys line names it.
///
/// Only the keys this form answers to: a fold key on a form with nothing to fold would be a
/// promise the form cannot keep. ←/→ move only along a grid's row or over a fold. Space picks only
/// where there is a box, a radio or a cell to pick, and Ctrl+A only where there are boxes for
/// "all" to mean.
///
/// Asked of the form's shape, never of what is on screen right now: Ctrl+A reaches into a folded
/// section as readily as an open one, so a line that dropped it whenever every section was shut
/// would be wrong about the form, and a line that changed under every fold would be noise.
///
/// With one exception, `on_search`, the cursor on the search line: there Esc takes the search
/// back instead of the whole form, and a line still saying "esc cancels" would make the safe key
/// look like the dangerous one.
fn _hints(form: &Form, on_search: bool) -> Vec<&'static str> {
    let live = |options: &[Choice]| options.iter().any(|entry| entry.enabled && !entry.comment);
    let boxes =
        form.items.iter().any(|item| matches!(item, Item::Checkboxes { options, .. } if live(options)));
    let picks = boxes
        || form.filter_boxes().next().is_some()
        || form.items.iter().any(|item| match item {
            Item::Radio { options, .. } => live(options),
            Item::Grid { rows, .. } => rows.iter().any(|row| row.cells.iter().any(|cell| cell.enabled)),
            _ => false,
        });
    let grid = form.items.iter().any(|item| matches!(item, Item::Grid { .. }));
    let steps =
        form.items.iter().any(|item| matches!(item, Item::Stepper { options, .. } if options.len() > 1));
    let lists = form.items.iter().any(|item| matches!(item, Item::Rows { .. }));
    [
        (true, if grid || form.collapsible { "↑/↓/←/→ move" } else { "↑/↓ move" }),
        (picks, "space picks"),
        (steps, "←/→ step ◂ ▸"),
        (boxes, "ctrl+a all/none"),
        (lists, "ctrl+n new row"),
        (lists, "ctrl+d delete row"),
        (lists, "alt+↑/↓ move row"),
        (lists, "ctrl+z undo"),
        (form.searchable, "/ search"),
        (true, "ctrl+s submit"),
        (form.collapsible, "tab fold/unfold"),
        (true, "enter next/submit"),
        (true, if on_search { "esc clears the search" } else { "esc cancels" }),
    ]
    .into_iter()
    .filter_map(|(applies, hint)| applies.then_some(hint))
    .collect()
}

/// `text` broken at spaces into lines of at most `width` display cells. Warnings are prose, and
/// prose that runs off the edge is a warning nobody reads — every other row here is a label or an
/// option, short by nature, and truncation serves those fine.
///
/// A word wider than the budget still gets its own line rather than being split mid-glyph; the
/// caller's final truncation pass trims it. Empty lines never survive, so a blank warning renders
/// as nothing at all instead of a red gap.
fn _wrap(text: &str, width: usize) -> Vec<String> {
    _wrap_at(text.split_whitespace(), " ", width)
}

/// `pieces` joined by `glue` into lines of at most `width` display cells, broken only BETWEEN two
/// pieces: the glue at a break is dropped, so no line starts or ends with it. What [`_wrap`] does
/// with words and spaces, for any list — the keys line's keys and its ` · `.
fn _wrap_at<'a>(pieces: impl IntoIterator<Item = &'a str>, glue: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = vec![String::new()];
    for piece in pieces {
        let line = lines.last_mut().expect("seeded with one line");
        let grown = console::measure_text_width(line)
            + console::measure_text_width(glue)
            + console::measure_text_width(piece);
        if !line.is_empty() && grown > width {
            lines.push(piece.to_string());
        } else {
            if !line.is_empty() {
                line.push_str(glue);
            }
            line.push_str(piece);
        }
    }
    lines.retain(|line| !line.is_empty());
    lines
}

/// Run `form` interactively on the terminal; the form's own state carries the answers.
///
/// Drawn on stderr, so a scripted caller can pipe stdout (where a binary prints the answers)
/// while the form still appears. Not a terminal → an error naming the problem, not a hang.
pub fn run(form: &mut Form) -> std::io::Result<Outcome> {
    run_with_warnings(form, |_| Vec::new())
}

/// [`run`], plus a line of red under the form for each string `warn` returns — on top of the
/// form's own declared warnings, which [`run`] shows too.
///
/// `warn` is the per-repaint hook: called fresh every time the form is drawn, with the form as it
/// stands. What it says is entirely the caller's business, and nothing here constrains it — it
/// may consult the environment, the filesystem, its own tables. That is the point of a closure over
/// the file vocabulary in [`crate::Condition`]: "this path already exists", "that needs a reboot"
/// are not things a form library can be taught, and any program should warn for its own reasons.
///
/// It takes the form by `&mut` so it can also change how the form LOOKS before that repaint —
/// option text carries ANSI, so a caller marks the rows it wants noticed by rewriting them. Do
/// not change ANSWERS from here: ticking a box the user did not tick moves the form under their
/// hands, and they have no way to know it happened.
///
/// Warnings never gate anything. Submitting is still allowed while every one of them shows —
/// they exist to say "this is unusual" before the user commits to it, not to refuse.
///
/// The closure is passed to the RUN rather than stored on the [`Form`], which is what lets a
/// form stay `Clone`, `PartialEq` and loadable from TOML: a boxed function is none of those.
///
/// ```no_run
/// # use terminal_choice::{Form, run_with_warnings};
/// let mut form = Form::new().checkboxes("packages", &["mullvad", "wireguard", "zed"]);
/// let vpns = ["mullvad", "wireguard"];
/// run_with_warnings(&mut form, |form| {
///     let picked = form.checked("packages");
///     match picked.iter().filter(|name| vpns.contains(name)).count() >= 2 {
///         true => vec!["More than one VPN client — unusual, but allowed.".to_string()],
///         false => Vec::new(),
///     }
/// })?;
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn run_with_warnings(
    form: &mut Form,
    warn: impl FnMut(&mut Form) -> Vec<String>,
) -> std::io::Result<Outcome> {
    run_with_objections(form, warn, |_| Vec::new())
}

/// [`run_with_warnings`], plus a line under Submit for each string `object` returns — and while
/// there is one, the form will not go: Submit is drawn dim, and Enter on it and Ctrl+S do
/// nothing, exactly as for the form's own [`Form::objections`], which are shown with them.
///
/// For the check only the caller can make — "a topic by that name already exists" — where a
/// warning would let the answer through, and asking again would lose everything else typed.
/// Like `warn`, it is asked fresh every repaint with the form as it stands, so an objection shows
/// the moment its cause does and goes the moment it is put right — from the first frame, if the
/// form opens wrong. And asked once more at the press that would submit, since the keys folded
/// into one repaint may have changed the answers after it was drawn.
///
/// It takes the form by `&`, where `warn` takes it by `&mut`: an objection judges the answers,
/// and has no row to restyle. Mark rows from `warn`, which runs first.
///
/// ```no_run
/// # use terminal_choice::{Form, run_with_objections};
/// let taken = ["groceries", "work"];
/// let mut form = Form::new().file_name("Topic", "");
/// run_with_objections(&mut form, |_| Vec::new(), |form| {
///     match form.text_value("Topic").unwrap_or_default() {
///         "" => vec!["a topic needs a name".to_string()],
///         name if taken.contains(&name) => vec![format!("{name} already exists")],
///         _ => Vec::new(),
///     }
/// })?;
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn run_with_objections(
    form: &mut Form,
    mut warn: impl FnMut(&mut Form) -> Vec<String>,
    mut object: impl FnMut(&Form) -> Vec<String>,
) -> std::io::Result<Outcome> {
    // BUFFERED, and the difference is the whole of the flicker: see `_paint`. Same target and
    // same tty-ness as `Term::stderr()` — only the writes are pooled, until an explicit flush.
    let term = Term::buffered_stderr();
    if !term.is_term() {
        return Err(std::io::Error::other(
            "interactive forms need a terminal (stderr is not one)",
        ));
    }
    // Taken once, before a key is pressed: the whole point is to compare against what the CALLER
    // handed over, not against whatever the last repaint happened to see.
    let opened = Opened::of(form);
    let mut focus = 0;
    let mut on_screen = 0;
    let mut scroll = 0;
    let (fd, _tty_handle) = _input_fd()?;
    // Raw for the whole run (drops — and restores — on every path out of this function).
    let _raw = RawMode::engage(fd)?;
    // Declared after the raw guard so it drops FIRST: the mouse is released while the terminal is
    // still in the state it was claimed in.
    let _mouse = MouseCapture::engage(&term)?;
    term.hide_cursor()?;
    term.flush()?;
    // When a cancel key's first press stops waiting for its second — see `CancelKey`.
    let mut deadline = _armed_until(form.cancelling);
    let outcome = loop {
        // Recomputed per repaint rather than once, because folding a section adds and removes
        // rows: a list taken before the first keypress would go stale the moment one shut.
        let rows = focusables(form);
        // …and a shorter list must not be indexed at the old cursor. `_refocus_fold` already
        // moves the cursor somewhere sensible; this is the belt to its braces.
        focus = focus.min(rows.len().saturating_sub(1));
        let (rows_tall, width) = term.size();
        let mut drained = 0;
        // Whether a key of this burst earned a repaint that was put off for the keys behind it.
        let mut deferred = false;
        // Asked again every repaint, so the cautions — and any emphasis the caller paints on
        // the rows — track the answers as they change.
        let notes = _notes(form, &mut warn);
        // After `warn`, which may restyle rows; an objection judges answers, which it can't touch.
        let raised = object(form);
        let frame = compose(form, &rows, focus, (width as usize).max(20), &notes, &raised, &opened);
        // One line fewer than the terminal has: a frame that fills it exactly ends with a newline
        // on the last row, which scrolls the screen, and the next repaint's climb back up would
        // land one row low and draw over the wrong lines from then on. Asked every repaint, so a
        // resized terminal is honoured on the next key.
        let height = (rows_tall as usize).saturating_sub(1).max(MIN_BODY + 2);
        let (shown, at) = viewport(&frame, height, scroll);
        scroll = at;
        // Repaint only when something changed — the inner loop below eats the junk events a
        // terminal produces (focus reports, stray escapes) without a single write.
        _paint(&term, &shown, on_screen)?;
        on_screen = shown.len();
        let action = loop {
            let key = match _await_input(fd, deadline) {
                // Raw, so Ctrl+C is a key like any other — pressed twice, it cancels. `read_key`
                // raises SIGINT for it instead, which ends the process before the guards above
                // can put the terminal back.
                Ok(Woke::Key) => match term.read_key_raw() {
                    // The terminal went away mid-question (hangup, ctrl-d): treat as walking off.
                    Err(_) => break Action::Cancel,
                    // Made whole before anything else reads the rest of it as keystrokes.
                    Ok(Key::UnknownEscSeq(seq)) => Key::UnknownEscSeq(_finish_escape(fd, seq)),
                    Ok(key) => key,
                },
                // A cancel key's first press went unanswered: the line it put up comes off.
                Ok(Woke::Deadline) => {
                    form.cancelling = None;
                    deadline = None;
                    break Action::Redraw;
                }
                // Hangup, or an unreadable terminal: nobody is there to answer.
                Ok(Woke::Gone) | Err(_) => break Action::Cancel,
            };
            let action = match key {
                // A mouse report, before `apply` sees it as junk: a wheel turn moves the cursor,
                // anything else (a click, a release) is dropped.
                Key::UnknownEscSeq(ref seq) if _is_mouse_report(seq) => match _wheel_direction(seq) {
                    None => Action::Ignored,
                    Some(down) => {
                        let live = focusables(form);
                        let from = focus.min(live.len().saturating_sub(1));
                        focus = _wheel_target(live.len(), from, down);
                        _carry_caret(form, live[from], live[focus]);
                        Action::Redraw
                    }
                },
                key => {
                    // Taken fresh per KEY, not per frame: while several keys are being folded
                    // into one repaint, any of them may fold a section and change what rows
                    // exist. The list the next key is applied against has to know.
                    let live = focusables(form);
                    focus = focus.min(live.len().saturating_sub(1));
                    let action = _vetted(apply(form, &live, &mut focus, key), form, &mut object);
                    // `apply` leaves a cancel key armed only at its first press and takes it back
                    // at the next key, so the wait starts here and ends here.
                    deadline = _armed_until(form.cancelling);
                    action
                }
            };
            drained += 1;
            if let Some(action) = _ends_burst(action, &mut deferred, _input_pending(fd), drained) {
                break action;
            }
        };
        match action {
            Action::Submit => break Outcome::Submitted,
            Action::Cancel => break Outcome::Cancelled,
            _ => {}
        }
    };
    // The form comes off the screen on the way out, as it always did — but through the same one
    // write, so the last thing a user sees is not a block erasing itself a line at a time.
    //
    // A frame of NO lines against a block of `on_screen` is exactly what `clear_last_lines` did:
    // every row wiped, cursor left where the form began. Calling both would erase that many
    // lines again, above the form, taking whatever the caller had printed before it.
    _paint(&term, &[], on_screen)?;
    term.show_cursor()?;
    term.flush()?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Choice, Condition, GridCell, GridRow, Rule};

    fn form() -> Form {
        Form::new()
            .comment("can't touch this")
            .checkboxes("Tops", &["a", "b"])
            .radio("Size", &["S", "M"])
            .text("Name", "")
    }

    /// A group whose middle row is a comment: what a bundle's URL line looks like from the crate's
    /// side, with a tickable option on either side of it.
    fn commented() -> Form {
        let mut form = Form::new().checkboxes("Games", &["first", "third"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options.insert(1, Choice::comment("# https://example.test/bundle"));
        form
    }

    /// Unselectable means exactly what it means for a disabled row: no row in the focus list, so
    /// no key can ever name it.
    #[test]
    fn a_comment_row_is_never_a_stop_for_the_cursor() {
        let form = commented();
        let rows = focusables(&form);
        assert_eq!(
            rows,
            vec![Focus::Option { item: 0, option: 0 }, Focus::Option { item: 0, option: 2 }, Focus::Submit],
            "the comment at slot 1 has no row: {rows:?}"
        );
    }

    /// Drawn as a comment is drawn — dim, indented, no box — in the slot it occupies.
    #[test]
    fn a_comment_row_draws_dim_and_boxless_between_its_neighbours() {
        let form = commented();
        let rows = focusables(&form);
        let frame = compose(&form, &rows, 0, 80, &[], &[], &Opened::of(&form));
        let at = frame.lines.iter().position(|l| l.contains("example.test")).expect("the comment is drawn");
        assert!(!frame.lines[at].contains("[ ]") && !frame.lines[at].contains("[x]"), "{:?}", frame.lines[at]);
        assert!(frame.lines[at - 1].contains("first"), "it sits after the first option: {:?}", frame.lines);
        assert!(frame.lines[at + 1].contains("third"), "and before the last: {:?}", frame.lines);
    }

    /// Never an answer: it cannot be ticked by the user (no row), by a parent (not a sub), or
    /// by select-all — and the answers it is not part of are exactly the options around it.
    #[test]
    fn a_comment_row_is_never_an_answer() {
        let mut form = commented();
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = true;
        options[2].checked = true;
        assert_eq!(form.checked("Games"), vec!["first", "third"]);
        assert!(!form.comment_at(0, 0) && form.comment_at(0, 1) && !form.comment_at(0, 2));
    }

    /// A comment standing above a run of sub-choices is not their parent: it has no box to
    /// summarise them into, so the run behaves as ordinary choices, exactly as a run with nothing
    /// above it does.
    #[test]
    fn a_comment_row_cannot_be_the_parent_of_sub_choices() {
        let mut form = Form::new().checkboxes("Pack", &["a", "b"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options.insert(0, Choice::comment("about the pack"));
        options[1].sub = true;
        options[2].sub = true;
        assert_eq!(form.covering(0, 1), None, "no parent above the run but a comment");
        assert_eq!(form.covering(0, 2), None);
    }

    /// Folded away with its section: the whole point of a comment INSIDE a group is that it is
    /// about that section, and shows and hides with it.
    #[test]
    fn a_comment_row_is_folded_away_with_its_section() {
        let mut form = Form::new().checkboxes("Games", &["first", "third"]).collapsible();
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options.insert(0, Choice::comment("# https://example.test/bundle"));
        options[0].heading = Some("A bundle".into());
        let open = compose(&form, &focusables(&form), 0, 80, &[], &[], &Opened::of(&form));
        assert!(open.lines.iter().any(|l| l.contains("example.test")), "shown while open: {:?}", open.lines);
        let form = form.all_folded();
        let shut = compose(&form, &focusables(&form), 0, 80, &[], &[], &Opened::of(&form));
        assert!(!shut.lines.iter().any(|l| l.contains("example.test")), "hidden when shut: {:?}", shut.lines);
        assert!(shut.lines.iter().any(|l| l.contains("A bundle")), "the title still stands: {:?}", shut.lines);
    }

    /// The column that notes align to ignores a comment's width, or one long sentence would push
    /// every note in the section off to the right of it.
    #[test]
    fn a_comment_rows_width_does_not_set_the_note_column() {
        let widths = _name_widths(
            &[Choice::named("ab"), Choice::comment("a much longer line of commentary"), Choice::named("cd")],
            &|s| s,
        );
        assert_eq!(widths, vec![2, 0, 2]);
    }

    /// Select-all reaches boxes without the focus list, so it is the one key that could tick a
    /// comment row; it must not.
    #[test]
    fn select_all_ticks_around_a_comment_row() {
        let mut form = commented();
        let rows = focusables(&form);
        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::Home);
        assert_eq!(form.checked("Games"), vec!["first", "third"]);
        let Item::Checkboxes { options, .. } = &form.items[0] else { panic!() };
        assert!(!options[1].checked, "the comment row stays clear: {options:?}");
    }

    /// A wheel report is read off its button code, and only a whole report counts.
    #[test]
    fn a_wheel_report_is_read_off_its_button() {
        let wheel = |seq: &str| _wheel_direction(&seq.chars().collect::<Vec<_>>());
        assert_eq!(wheel("[<65;12;7M"), Some(true), "button 65 is wheel-down");
        assert_eq!(wheel("[<64;1;1M"), Some(false), "button 64 is wheel-up");
        assert_eq!(wheel("[<0;5;5M"), None, "a press is not a wheel turn");
        assert_eq!(wheel("[<0;5;5m"), None, "nor a release");
        assert_eq!(wheel("[<65;12"), None, "a report cut short is dropped");
        assert_eq!(wheel("[<"), None);
        assert_eq!(wheel("[1;5D"), None, "nor is a key's sequence a report");
        assert!(_is_mouse_report(&['[', '<', '6']) && !_is_mouse_report(&['[', 'Z']));
    }

    /// Three rows a notch, stopping at either end rather than wrapping.
    #[test]
    fn the_wheel_moves_three_rows_and_stops_at_the_ends() {
        assert_eq!(_wheel_target(10, 0, true), 3);
        assert_eq!(_wheel_target(10, 8, true), 9, "clamped to the last row");
        assert_eq!(_wheel_target(10, 9, true), 9, "and stays there");
        assert_eq!(_wheel_target(10, 4, false), 1);
        assert_eq!(_wheel_target(10, 1, false), 0, "clamped to the first");
        assert_eq!(_wheel_target(0, 0, true), 0, "a form with no rows has nowhere to go");
    }

    /// The two doors compose: what a definition declared, then what this run's caller adds. A
    /// program is never made to choose between them, and neither can silence the other.
    #[test]
    fn declared_and_supplied_warnings_both_show() {
        let mut form = Form::new().checkboxes("Tops", &["a", "b"]).warning(
            "declared: both ticked",
            Condition::Checked { label: "Tops".into(), options: vec!["a".into(), "b".into()] },
        );
        let supplied = |form: &mut Form| match form.checked("Tops").is_empty() {
            true => vec!["supplied: nothing chosen".to_string()],
            false => Vec::new(),
        };
        let none = |_: &mut Form| Vec::new();

        // Only the closure's, at first — the declared rule needs both boxes.
        assert_eq!(_notes(&mut form, &mut supplied.clone()), ["supplied: nothing chosen"]);
        assert!(
            _notes(&mut form, &mut none.clone()).is_empty(),
            "a plain run shows only what was declared"
        );

        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = true;
        options[1].checked = true;
        // Now only the declared one — and it shows even with an empty closure, which is what
        // `run` passes, so a TOML-defined form warns without any code at all.
        assert_eq!(_notes(&mut form, &mut supplied.clone()), ["declared: both ticked"]);
        assert_eq!(_notes(&mut form, &mut none.clone()), ["declared: both ticked"]);

        // Both at once, declared first.
        let mut always = |_: &mut Form| vec!["supplied: always".to_string()];
        assert_eq!(_notes(&mut form, &mut always), ["declared: both ticked", "supplied: always"]);
    }

    /// Warnings are the CALLER's judgement, drawn here and nowhere decided here: `render` takes
    /// finished text. They land between Submit and the key hints, in red, and prose too wide for
    /// the terminal wraps rather than being cut — a warning nobody can read is not one.
    #[test]
    fn warnings_draw_in_red_between_submit_and_the_hints() {
        let form = form();
        let rows = focusables(&form);
        let plain = |lines: &[String]| -> Vec<String> {
            lines.iter().map(|l| console::strip_ansi_codes(l).into_owned()).collect()
        };

        // Nothing supplied, nothing drawn: the block costs a form that wants none of it nothing.
        let quiet = plain(&render(&form, &rows, 0, 40, &[], &Opened::of(&form)));
        assert!(!quiet.iter().any(|line| line.contains('\u{26a0}')), "{quiet:?}");

        let said = "Two VPN clients at once is unusual, but you are allowed to do it anyway.";
        let loud = render(&form, &rows, 0, 40, &[said.to_string()], &Opened::of(&form));
        let flat = plain(&loud);

        let first = flat.iter().position(|line| line.contains('\u{26a0}')).expect("a warning shows");
        let submit = flat.iter().position(|line| line.contains("[ Submit ]")).expect("submit");
        let hints = flat.iter().position(|line| line.contains("\u{2191}/\u{2193}")).expect("hints");
        assert!(submit < first && first < hints, "warning sits between them: {flat:?}");
        // Red — asserted against the same styling call, so this holds whether or not colours are
        // enabled here. Under NO_COLOR (or a pipe) the marker still carries the meaning alone.
        assert_eq!(
            loud[first],
            _style("  \u{26a0} Two VPN clients at once is unusual,").red().to_string(),
            "the warning line is the red-styled first wrap"
        );

        // Wrapped, not truncated, and the sentence survives whole across the lines.
        let block: Vec<&String> = flat[first..hints].iter().collect();
        assert!(block.len() > 1, "40 columns cannot hold that sentence: {block:?}");
        assert!(block.iter().all(|line| !line.contains('\u{2026}')), "wrapped: {block:?}");
        assert!(block[1].starts_with("    ") && !block[1].contains('\u{26a0}'), "hangs: {:?}", block[1]);
        let rejoined: String = block.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" ");
        assert_eq!(rejoined, format!("\u{26a0} {said}"));
    }

    /// What `run` does every repaint, without a terminal: ask the caller again. The point of a
    /// closure over a stored rule is that the answer may depend on anything at all — here, on
    /// the form's own state, which is the case a fixed condition vocabulary would have covered
    /// and the many that it would not.
    #[test]
    fn the_caller_is_asked_again_on_every_repaint() {
        let mut form = form();
        let rows = focusables(&form);
        let vpns = ["a", "b"];
        let warn = |form: &Form| -> Vec<String> {
            let picked = form.checked("Tops");
            match picked.iter().filter(|name| vpns.contains(name)).count() >= 2 {
                true => vec!["Two at once.".to_string()],
                false => Vec::new(),
            }
        };
        let showing = |form: &Form| {
            render(form, &rows, 0, 60, &warn(form), &Opened::of(form))
                .iter()
                .any(|line| console::strip_ansi_codes(line).contains("Two at once."))
        };

        assert!(!showing(&form), "nothing ticked yet");
        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::Char(' ')); // tick "a"
        assert!(!showing(&form), "one is a normal answer");
        focus = 1;
        apply(&mut form, &rows, &mut focus, Key::Char(' ')); // tick "b"
        assert!(showing(&form), "the second tick brings it out");
        apply(&mut form, &rows, &mut focus, Key::Char(' ')); // untick "b"
        assert!(!showing(&form), "and unticking takes it away again");
    }

    /// "Not selectable" is enforced by absence, not by a check: a disabled option has no focus
    /// row, so no key can name it. Ctrl+A and duplicate-mirroring reach boxes WITHOUT the focus
    /// list, though, so each is verified separately — those are the two ways past the guarantee.
    #[test]
    fn a_disabled_option_cannot_be_reached_by_any_key() {
        let mut form = Form::new().checkboxes("Tops", &["a", "b", "c"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[1].enabled = false;
        options[1].checked = true; // it arrives ticked, and must stay ticked

        let rows = focusables(&form);
        assert_eq!(
            rows,
            [
                Focus::Option { item: 0, option: 0 },
                Focus::Option { item: 0, option: 2 },
                Focus::Submit
            ],
            "the disabled option has no row at all"
        );

        // Space, everywhere it can land: never reaches option 1.
        let mut focus = 0;
        for _ in 0..rows.len() * 2 {
            apply(&mut form, &rows, &mut focus, Key::Char(' '));
            apply(&mut form, &rows, &mut focus, Key::ArrowDown);
        }
        let Item::Checkboxes { options, .. } = &form.items[0] else { panic!() };
        assert!(options[1].checked, "a fixed box keeps its state through every keystroke");

        // Ctrl+A: flips what is the user's, leaves what is not.
        let mut form = Form::new().checkboxes("Tops", &["a", "b", "c"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[1].enabled = false;
        let rows = focusables(&form);
        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::Home);
        let Item::Checkboxes { options, .. } = &form.items[0] else { panic!() };
        let ticks = |options: &[Choice]| options.iter().map(|o| o.checked).collect::<Vec<_>>();
        assert_eq!(ticks(options), [true, false, true], "all-on skips the fixed box");
        apply(&mut form, &rows, &mut focus, Key::Home);
        let Item::Checkboxes { options, .. } = &form.items[0] else { panic!() };
        assert_eq!(
            ticks(options),
            [false, false, false],
            "every box it may touch was on, so the second press clears those and only those"
        );
    }

    /// Mirroring reaches boxes by NAME, in every group at once — so a disabled twin is the one
    /// place a locked box could be moved by touching something else. It is not.
    #[test]
    fn mirroring_does_not_move_a_locked_twin() {
        let mut form =
            Form::new().checkboxes("Left", &["shared"]).checkboxes("Right", &["shared"]);
        form.mirror_duplicates = true;
        let Item::Checkboxes { options, .. } = &mut form.items[1] else { panic!() };
        options[0].enabled = false;

        let rows = focusables(&form);
        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::Char(' '));

        let Item::Checkboxes { options, .. } = &form.items[0] else { panic!() };
        assert!(options[0].checked, "the one that was ticked");
        let Item::Checkboxes { options, .. } = &form.items[1] else { panic!() };
        assert!(!options[0].checked, "its locked twin stayed put");
    }

    /// A box over three sub-choices, then an ordinary choice — so the tests can show both what
    /// the box covers and where its reach stops.
    fn nested() -> Form {
        let held = ["one", "two", "three"].map(|n| Choice::named(n).sub());
        let mut options = vec![Choice::named("a pack")];
        options.extend(held);
        options.push(Choice::named("loose"));
        Form::new().choices("Bundles", options)
    }

    fn ticks(form: &Form) -> Vec<bool> {
        let Item::Checkboxes { options, .. } = &form.items[0] else { panic!() };
        options.iter().map(|option| option.checked).collect()
    }

    /// Space on the `at`th row the cursor can REACH — not the `at`th option, once something is
    /// disabled, and the locked-sub-choice test depends on the difference.
    fn press(form: &mut Form, at: usize) {
        let rows = focusables(form);
        let mut focus = at;
        apply(form, &rows, &mut focus, Key::Char(' '));
    }

    /// The box over a run of sub-choices reads "all of these", so ticking it ticks them and
    /// clearing it clears them — and the choice after the run is not one of them.
    #[test]
    fn a_box_ticks_and_clears_everything_under_it() {
        let mut form = nested();

        press(&mut form, 0);
        let covered = [true, true, true, true, false];
        assert_eq!(ticks(&form), covered, "the loose choice below the run is not covered");

        press(&mut form, 0);
        assert_eq!(ticks(&form), [false; 5]);
    }

    /// The same sentence read the other way: the box says WHETHER all of them are ticked, so the
    /// last clear one brings it on and any cleared one takes it off. No second rule is needed.
    #[test]
    fn the_box_follows_what_it_covers() {
        let mut form = nested();

        press(&mut form, 1);
        let one_only = [false, true, false, false, false];
        assert_eq!(ticks(&form), one_only, "a sub-choice covers nothing: nesting is one level");

        press(&mut form, 2);
        assert_eq!(ticks(&form), [false, true, true, false, false], "two of three is not all");

        press(&mut form, 3);
        let all = [true, true, true, true, false];
        assert_eq!(ticks(&form), all, "the last clear one brings the box with it");

        press(&mut form, 2);
        let cleared = [false, true, false, true, false];
        assert_eq!(ticks(&form), cleared, "and clearing one takes the box off again");
    }

    /// "Not yours to change" holds from every angle, as it does for a mirrored twin: a locked
    /// sub-choice is not moved by the box above it, and is not part of what that box summarises
    /// either — otherwise one locked box would make the parent impossible to tick.
    #[test]
    fn a_locked_sub_choice_is_neither_moved_nor_counted() {
        let mut form = nested();
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[2].enabled = false;

        press(&mut form, 0);
        let without_it = [true, true, false, true, false];
        assert_eq!(ticks(&form), without_it, "it stayed put, and the box is ticked without it");

        press(&mut form, 1); // "one" — the cursor never lands on the locked "two"
        let box_off = [false, false, false, true, false];
        assert_eq!(ticks(&form), box_off, "clearing a live one clears the box, not its siblings");
    }

    /// A box whose sub-choices are ALL locked has nothing it can move and nothing to summarise, so
    /// it is an ordinary box. Worth pinning on its own: "all of none are ticked" is true, and would
    /// otherwise force the box back on the moment it was cleared.
    #[test]
    fn a_box_with_nothing_it_can_move_is_just_a_box() {
        let held = vec![Choice::named("a pack"), Choice::named("only one").sub()];
        let mut form = Form::new().choices("Bundles", held);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[1].enabled = false;

        press(&mut form, 0);
        assert_eq!(ticks(&form), [true, false]);
        press(&mut form, 0);
        assert_eq!(ticks(&form), [false, false], "and off again, not stuck on");
    }

    /// A caller can write a sub-choice with nothing above it to belong to. That is not an error
    /// worth refusing — it is simply a choice, and behaves as one.
    #[test]
    fn a_sub_choice_with_nothing_above_it_is_an_ordinary_choice() {
        let loose = vec![Choice::named("orphan").sub(), Choice::named("another").sub()];
        let mut form = Form::new().choices("Bundles", loose);

        press(&mut form, 0);
        assert_eq!(ticks(&form), [true, false]);
    }

    /// Ctrl+A reaches boxes without the focus list, so it is the one key that could leave a nest
    /// disagreeing with itself. It cannot: it sets every box it may touch to the SAME state.
    #[test]
    fn ticking_every_box_leaves_a_nest_agreeing() {
        let mut form = nested();
        let rows = focusables(&form);
        let mut focus = 0;

        apply(&mut form, &rows, &mut focus, Key::Home);
        assert_eq!(ticks(&form), [true; 5]);
        apply(&mut form, &rows, &mut focus, Key::Home);
        assert_eq!(ticks(&form), [false; 5]);
    }

    /// The indent is what says a choice belongs to the one above it, so the box moves right with
    /// the name — a row whose `[ ]` is flush with its neighbours' does not read as nested.
    #[test]
    fn a_sub_choice_is_drawn_indented_under_the_box_that_covers_it() {
        let lines = drawn(&nested());
        let boxes: Vec<&str> =
            lines.iter().filter(|l| l.contains("[ ]")).map(String::as_str).collect();

        let shape = ["  [ ] a pack", "    [ ] one", "    [ ] two", "    [ ] three", "  [ ] loose"];
        assert_eq!(boxes, shape);
    }

    /// Indenting a row moves its note two columns right along with it, which would break the one
    /// column the notes share. The width a row is measured at includes its indent for that reason.
    #[test]
    fn a_nested_note_holds_the_column_its_neighbours_are_in() {
        let rows = vec![
            Choice::named("a pack").note("parent"),
            Choice::named("one").sub().note("nested"),
            Choice::named("a much longer nested name").sub().note("widest"),
        ];
        let lines = drawn(&Form::new().choices("Bundles", rows));
        let column = |note: &str| {
            lines.iter().find_map(|l| l.find(note)).unwrap_or_else(|| panic!("{lines:?}"))
        };

        assert_eq!(column("nested"), column("parent"));
        assert_eq!(column("widest"), column("parent"));
    }

    /// Sub-titles draw dim above the option they belong to, and a disabled option draws dim
    /// itself — the two ways this form says "read, do not touch".
    #[test]
    fn sub_titles_and_locked_options_are_drawn_dim() {
        let mut form = Form::new().checkboxes("Packages", &["zed", "helix", "apt"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].heading = Some("dev-tools".into());
        options[2].heading = Some("system\n(not yours)".into());
        options[2].enabled = false;

        let rows = focusables(&form);
        let drawn = render(&form, &rows, 0, 100, &[], &Opened::of(&form));
        let flat: Vec<String> =
            drawn.iter().map(|l| console::strip_ansi_codes(l).trim_end().to_string()).collect();

        assert_eq!(
            flat,
            [
                "Packages:",
                "  dev-tools",
                "▸ [ ] zed",
                "  [ ] helix",
                "  system",
                "  (not yours)",
                "  [ ] apt",
                "",
                "  [ Submit ]",
                "↑/↓ move · space picks · ctrl+a all/none · ctrl+s submit · enter next/submit · esc cancels",
            ],
            "{flat:#?}"
        );
        // The locked row is styled like a comment, not like a focusable one.
        let locked = drawn.iter().find(|l| l.contains("apt")).expect("drawn");
        assert_eq!(locked, &_style("  [ ] apt").dim().to_string());
    }

    /// A box the form opened with, and the user has since cleared, is drawn red — clearing a tick
    /// the form asserted reads as undoing a fact, and is worth a second look before submitting.
    /// The other direction is deliberately silent: a form that opens empty and gets filled in
    /// would otherwise mark every answer the user gives, which says nothing at all.
    #[test]
    fn clearing_a_box_the_form_arrived_with_marks_it_red() {
        let mut form = Form::new().checkboxes("Settings", &["on", "off"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = true;

        let opened = Opened::of(&form); // taken once, as a run does
        let rows = focusables(&form);
        let row = |form: &Form, want: &str| {
            render(form, &rows, rows.len() - 1, 60, &[], &opened)
                .into_iter()
                .find(|line| console::strip_ansi_codes(line).contains(want))
                .expect("drawn")
        };

        // Focus parks on Submit throughout, so nothing here is the focus highlight's doing.
        assert_eq!(row(&form, "on"), "  [■] on", "unchanged, unmarked");
        assert_eq!(row(&form, "off"), "  [ ] off");

        // Clear the one that arrived ticked.
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = false;
        assert_eq!(row(&form, "on"), format!("  {}", _style("[ ] on").red()));

        // Tick the one that arrived clear: a plain answer, not a reversal.
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[1].checked = true;
        assert_eq!(row(&form, "off"), "  [x] off", "filling something in is not undoing it");

        // Put it back: the mark comes off as cleanly as it went on.
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = true;
        assert_eq!(row(&form, "on"), "  [■] on");
    }

    /// Three managers, three packages, one unavailable everywhere but the middle — the shape the
    /// whole feature exists for. Boxes first so the columns read straight down, name after.
    // ——— folding sections ————————————————————————————————————————————————
    //
    // A form with sub-titles and nothing else, so the tests below can each turn ONE thing on.
    // `dev` covers slots 0–1, `web` covers 2–3, and slot 0 also opens the first section, which
    // is what makes "before any heading" a case worth having: there is no such slot here, and
    // `loose_options_never_fold` builds one that does.
    fn sectioned() -> Form {
        let mut form = Form::new().checkboxes("packages", &["git", "jq", "brave", "firefox"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].heading = Some("dev".into());
        options[2].heading = Some("web".into());
        options[1].checked = true; // something ticked inside a section, for the answers test
        form
    }

    fn drawn(form: &Form) -> Vec<String> {
        drawn_on(form, focusables(form).len() - 1)
    }

    /// The lines `form` draws with the cursor on row `focus`, colour aside.
    fn drawn_on(form: &Form, focus: usize) -> Vec<String> {
        let rows = focusables(form);
        render(form, &rows, focus, 200, &[], &Opened::of(form))
            .iter()
            .map(|line| console::strip_ansi_codes(line).trim_end().to_string())
            .collect()
    }

    /// The opt-in, which is the whole contract: a form that does not ask for folding is drawn and
    /// walked exactly as it was before the feature existed.
    #[test]
    fn sub_titles_do_not_fold_unless_the_form_asks() {
        let plain = sectioned();
        let folding = sectioned().collapsible();

        let flat = drawn(&plain);
        assert!(flat.iter().any(|line| line.trim() == "dev"), "the sub-title still shows: {flat:#?}");
        assert!(
            !flat.iter().any(|line| line.contains('>') || line.trim_start().starts_with('v')),
            "and carries no marker: {flat:#?}"
        );
        assert_eq!(focusables(&plain).len(), 5, "four options and Submit — no section rows");
        assert_eq!(focusables(&folding).len(), 7, "…plus a `v` for each of two sections; no `^` is a stop");
        assert_eq!(
            focusables(&folding.clone().folded(0, 0)).len(),
            5,
            "shut, `dev` keeps its title as `>` and loses its two options"
        );
        // Nothing but the flag differs, so any render change is the flag's doing.
        assert_eq!(plain.items, folding.items, "folding never rewrites the items");
    }

    /// What an open section looks like: `v` above its options, `^` after the last of them.
    #[test]
    fn an_open_section_is_marked_at_both_ends() {
        let lines = drawn(&sectioned().collapsible());
        let at = |want: &str| lines.iter().position(|line| line.trim() == want);
        assert_eq!(
            (at("v dev"), at("[ ] git"), at("[■] jq"), at("^ --- dev")),
            (Some(1), Some(2), Some(3), Some(4)),
            "{lines:#?}"
        );
        assert_eq!((at("v web"), at("^ --- web")), (Some(5), Some(8)), "{lines:#?}");
    }

    /// The rule and the hand-picked constant were the same number twice, and this is the pairing
    /// that let it be written once. 141 on the cube is (3,2,5); two-thirds of each component,
    /// rounded down, is (2,1,3), which is 97 — the value `FOLD_FOOT_VIOLET` was for a long time.
    #[test]
    fn the_foot_shade_is_the_head_shade_darkened_and_lands_where_it_was_chosen_by_hand() {
        assert_eq!(FILTER_VIOLET, 141);
        assert_eq!(FOLD_FOOT_VIOLET, 97);
        assert_eq!(_darker_256(FILTER_VIOLET), FOLD_FOOT_VIOLET);
    }

    /// Each family of the 256-colour palette darkens within itself. A cube colour that fell into
    /// the greyscale ramp would lose the hue, and being recognisably the same colour is the job.
    #[test]
    fn a_palette_colour_darkens_without_leaving_its_own_family() {
        // The cube: 16 is (0,0,0) and already the darkest; 231 is (5,5,5) and becomes (3,3,3).
        assert_eq!(_darker_256(16), 16);
        assert_eq!(_darker_256(231), 16 + 36 * 3 + 6 * 3 + 3);
        assert!((16..=231).contains(&_darker_256(200)), "still on the cube");
        // The greyscale ramp stays on the ramp, and the darkest step stays put.
        assert_eq!(_darker_256(255), 232 + 15);
        assert_eq!(_darker_256(232), 232);
        // The first sixteen: a bright colour has a normal twin eight below, and normal is the end.
        assert_eq!(_darker_256(9), 1);
        assert_eq!(_darker_256(1), 1);
    }

    /// The whole reason a single darker shade was not enough: a heading carries the CALLER's
    /// colours, and those override anything wrapped around them.
    #[test]
    fn every_colour_in_a_line_is_darkened_where_it_stands() {
        // True colour, 256-colour and a bright named colour, with plain text between them.
        let painted = format!(
            "{}green{} plain {}violet{} {}bright{}",
            "\x1b[38;2;76;166;76m", "\x1b[0m", "\x1b[38;5;141m", "\x1b[0m", "\x1b[93m", "\x1b[0m"
        );
        let darker = _darkened(&painted);

        assert!(darker.contains("\x1b[38;2;50;110;50m"), "{darker:?}");
        assert!(darker.contains("\x1b[38;5;97m"), "{darker:?}");
        assert!(darker.contains("\x1b[33m"), "{darker:?}");
        // The words are untouched, and so is everything that was not a colour.
        assert_eq!(console::strip_ansi_codes(&darker), console::strip_ansi_codes(&painted));
        assert!(darker.contains("\x1b[0m"), "the resets survive: {darker:?}");
    }

    /// Foreground only, and only SGR. A background is the one thing on a line whose contrast a
    /// reader cannot get back, and a cursor move is not a colour to be reinterpreted.
    #[test]
    fn a_background_and_a_non_colour_sequence_are_left_exactly_as_they_were() {
        let untouched = "\x1b[48;2;10;20;30mbackground\x1b[0m\x1b[Ktail\x1b[7mreversed";
        assert_eq!(_darkened(untouched), untouched);
    }

    /// End to end, which is what the reader actually sees: the `^` line repeats the heading in
    /// darker versions of its own colours rather than in one flat shade.
    #[test]
    fn a_foot_echoes_a_coloured_heading_one_shade_darker() {
        let painted = format!("{}Bundle{} then plain", "\x1b[38;2;76;166;76m", "\x1b[0m");
        let mut form = Form::new().checkboxes("x", &["a"]).collapsible();
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].heading = Some(painted);

        let rows = focusables(&form);
        let frame = render(&form, &rows, rows.len() - 1, 200, &[], &Opened::of(&form));
        let line = |mark: char| {
            frame.iter().find(|line| console::strip_ansi_codes(line).trim_start().starts_with(mark))
        };
        let head = line(OPEN).expect("an open marker").clone();
        let foot = line(CLOSE).expect("a closing marker").clone();

        // The caller's own green, darkened in the foot and not in the head. Asserted on the
        // CALLER's colours because those are in the heading string itself and reach the frame
        // whatever the terminal takes; the form's own shade is gated on stderr accepting colour,
        // which `styling_follows_stderr_and_not_a_redirected_stdout` is the test for.
        assert!(head.contains("\x1b[38;2;76;166;76m"), "{head:?}");
        assert!(!head.contains("\x1b[38;2;50;110;50m"), "{head:?}");
        assert!(foot.contains("\x1b[38;2;50;110;50m"), "{foot:?}");
        assert!(!foot.contains("\x1b[38;2;76;166;76m"), "{foot:?}");
        // The same TITLE on both — the foot restates which section just ended — but no longer the
        // same line: the foot's title sits behind the rule, so a closing line cannot be read as the
        // next one opening. Compared after each one's own lead.
        let said = |line: &str| console::strip_ansi_codes(line).trim().to_string();
        let (head, foot) = (said(&head), said(&foot));
        assert_eq!(
            foot.strip_prefix(&format!("{CLOSE}{FOOT_RULE}")),
            head.strip_prefix(&format!("{OPEN} ")),
            "{head:?} / {foot:?}"
        );
    }

    /// And a shut one: `>`, nothing beneath it, and no `^` — there is nothing to close.
    #[test]
    fn a_shut_section_hides_its_options_and_drops_its_foot() {
        let form = sectioned().collapsible().folded(0, 0);
        let lines = drawn(&form);
        assert!(lines.iter().any(|line| line.trim() == "> dev"), "{lines:#?}");
        assert!(!lines.iter().any(|line| line.contains("git")), "folded away: {lines:#?}");
        assert!(!lines.iter().any(|line| line.contains("jq")), "folded away: {lines:#?}");
        assert!(!lines.iter().any(|line| line.trim() == "^ --- dev"), "nothing to close: {lines:#?}");
        // The other section is untouched — folding is per-section, not per-form.
        assert!(lines.iter().any(|line| line.trim() == "v web"), "{lines:#?}");
        assert!(lines.iter().any(|line| line.contains("brave")), "{lines:#?}");
    }

    /// The guarantee that makes folding safe: it hides a question, it does not withdraw it.
    #[test]
    fn folding_hides_options_without_touching_the_answers() {
        let open = sectioned().collapsible();
        let shut = sectioned().collapsible().folded(0, 0);
        assert_eq!(open.checked("packages"), ["jq"]);
        assert_eq!(shut.checked("packages"), ["jq"], "still ticked, merely out of sight");
        assert_eq!(open.answers_toml(), shut.answers_toml(), "and identical on the way out");
    }

    /// A folded option is unreachable by the same rule as a comment or a disabled box: the focus
    /// list has no row for it, so no key can name one.
    #[test]
    fn the_cursor_cannot_reach_inside_a_folded_section() {
        let form = sectioned().collapsible().folded(0, 0);
        let rows = focusables(&form);
        assert!(
            !rows.iter().any(|row| matches!(row, Focus::Option { option: 0 | 1, .. })),
            "{rows:#?}"
        );
        assert!(rows.contains(&Focus::Section { item: 0, slot: 0, foot: false }), "{rows:#?}");
        assert!(
            !rows.contains(&Focus::Section { item: 0, slot: 0, foot: true }),
            "a shut section has no foot"
        );
        // Walking the whole form with ↓ must never land on a hidden option, and must terminate.
        let mut focus = 0;
        let mut form = form;
        for _ in 0..rows.len() * 2 {
            let rows = focusables(&form);
            assert!(!matches!(rows[focus], Focus::Option { option: 0 | 1, .. }));
            apply(&mut form, &rows, &mut focus, Key::ArrowDown);
        }
    }

    /// Space or → on a shut section's `>` opens it, and the cursor lands on the first entry inside
    /// rather than staying on the title. ← on a shut title has nothing left to do.
    #[test]
    fn opening_a_shut_section_lands_the_cursor_on_its_first_entry() {
        let mut form = sectioned().collapsible().folded(0, 0);
        let mut focus = 0; // the `> dev` row is first
        let rows = focusables(&form);
        assert_eq!(rows[focus], Focus::Section { item: 0, slot: 0, foot: false });
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::ArrowLeft), Action::Ignored);
        assert!(form.collapsed.contains(&(0, 0)), "already shut — nothing to repaint");

        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(' ')), Action::Redraw);
        assert!(!form.collapsed.contains(&(0, 0)), "space opened it");
        let rows = focusables(&form);
        assert_eq!(rows[focus], Focus::Option { item: 0, option: 0 }, "and the cursor is inside");

        // Fold it again from inside, and → reopens it from the `>` the same way.
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Tab), Action::Redraw);
        let rows = focusables(&form);
        assert_eq!(rows[focus], Focus::Section { item: 0, slot: 0, foot: false }, "back on the `>`");
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::ArrowRight), Action::Redraw);
        let rows = focusables(&form);
        assert_eq!(rows[focus], Focus::Option { item: 0, option: 0 }, "right opens, and lands inside");
    }

    /// A section's title is a stop, open or shut; its `^` closing line is drawn and skipped. So ↓
    /// from the last entry of one open section lands on the next section's title, and ↓ again on
    /// its first entry — the closing line is never in between.
    #[test]
    fn titles_are_stops_and_closing_markers_are_drawn_but_never_stops() {
        let mut form = sectioned().collapsible();
        let rows = focusables(&form);
        assert!(
            !rows.iter().any(|row| matches!(row, Focus::Section { foot: true, .. })),
            "no closing line is a stop: {rows:#?}"
        );
        assert_eq!(
            rows.iter().filter(|row| matches!(row, Focus::Section { foot: false, .. })).count(),
            2,
            "both open titles are"
        );
        let shown: Vec<String> = render(&form, &rows, 0, 80, &[], &Opened::of(&form))
            .iter()
            .map(|line| console::strip_ansi_codes(line).trim().to_string())
            .collect();
        assert!(shown.iter().any(|line| line.starts_with("v ")), "the title is drawn: {shown:#?}");
        assert!(shown.iter().any(|line| line.starts_with("^ --- ")), "and so is the closing line");

        let mut focus = rows.iter().position(|row| *row == Focus::Option { item: 0, option: 1 }).unwrap();
        apply(&mut form, &rows, &mut focus, Key::ArrowDown);
        assert_eq!(rows[focus], Focus::Section { item: 0, slot: 2, foot: false }, "over the `^`, onto `v web`");
        apply(&mut form, &rows, &mut focus, Key::ArrowDown);
        assert_eq!(rows[focus], Focus::Option { item: 0, option: 2 }, "then into it");
    }

    /// The case that put the title back: a section with nothing selectable inside. Opening it has
    /// nowhere inside to land, so the cursor takes the title — which is the row that can fold it
    /// again. Without that, a block could be opened once and never shut.
    #[test]
    fn opening_a_section_with_nothing_selectable_inside_lands_on_its_title() {
        let mut form = Form::new()
            .collapsible()
            .grid(
                "",
                &["apt"],
                vec![
                    GridRow::named("locked").heading("out of reach").cells(vec![GridCell::locked(false)]),
                    GridRow::named("live").heading("live").cells(vec![GridCell::open(None)]),
                ],
            )
            .folded(0, 0);
        let rows = focusables(&form);
        let mut focus = 0; // the `> out of reach` row
        assert_eq!(rows[focus], Focus::Section { item: 0, slot: 0, foot: false });
        apply(&mut form, &rows, &mut focus, Key::ArrowRight);
        assert!(!form.collapsed.contains(&(0, 0)), "opened");
        let rows = focusables(&form);
        assert_eq!(rows[focus], Focus::Section { item: 0, slot: 0, foot: false }, "nothing inside: the title");
        apply(&mut form, &rows, &mut focus, Key::Tab);
        assert!(form.collapsed.contains(&(0, 0)), "and it folds again from there");
    }

    /// Options standing before the first sub-title belong to no section, and nothing can fold
    /// them away — otherwise a form could hide rows with no marker left to bring them back.
    #[test]
    fn loose_options_never_fold() {
        let mut form = Form::new().checkboxes("packages", &["loose", "git"]).collapsible();
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[1].heading = Some("dev".into());
        let form = form.folded(0, 1);

        let lines = drawn(&form);
        assert!(lines.iter().any(|line| line.contains("loose")), "outside any section: {lines:#?}");
        assert!(!lines.iter().any(|line| line.contains("git")), "inside a shut one: {lines:#?}");
        assert!(!form.hidden(0, 0), "no heading governs slot 0");
        assert!(form.hidden(0, 1));
    }

    /// Grids fold on their row headings, the same way and by the same code.
    #[test]
    fn a_grid_folds_on_its_row_headings() {
        let form = grid_form().collapsible();
        let lines = drawn(&form);
        assert!(lines.iter().any(|line| line.trim() == "v # tools"), "{lines:#?}");
        assert!(lines.iter().any(|line| line.trim() == "^ --- # tools"), "{lines:#?}");

        let form = grid_form().collapsible().folded(0, 1); // "# browsers", covering rows 1 and 2
        let lines = drawn(&form);
        assert!(lines.iter().any(|line| line.contains("git")), "other section still open");
        assert!(!lines.iter().any(|line| line.contains("brave")), "{lines:#?}");
        assert!(!lines.iter().any(|line| line.contains("firefox")), "a section is not one row");
        let rows = focusables(&form);
        assert!(!rows.iter().any(|row| matches!(row, Focus::Cell { row: 1 | 2, .. })), "{rows:#?}");
        assert_eq!(form.answers_toml(), grid_form().answers_toml(), "answers unchanged");
    }

    /// A multi-line sub-title gets one marker, on its first line. Four arrows down the left of
    /// one title would read as four sections.
    #[test]
    fn only_the_first_line_of_a_heading_is_marked() {
        let mut form = Form::new().checkboxes("p", &["a"]).collapsible();
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].heading = Some("first\nsecond".into());

        let lines = drawn(&form);
        assert_eq!(
            lines.iter().map(|line| line.trim()).take(5).collect::<Vec<_>>(),
            ["p:", "v first", "second", "[ ] a", "^ --- first"],
            "the head carries both lines and one arrow; the foot names the section and stops"
        );
        let marked = |arrow: char| {
            lines.iter().filter(|line| line.trim_start().starts_with(arrow)).count()
        };
        assert_eq!((marked('v'), marked('^')), (1, 1), "one section, one of each: {lines:#?}");
    }

    /// The whole shape, in one place — a folded section and an open one, drawn together. The
    /// other tests check pieces; this one is what a reader actually sees, and is the test that
    /// fails if the arrangement drifts.
    #[test]
    fn a_folding_grid_draws_as_the_shape_it_was_asked_for() {
        let cell = || GridCell::open(None);
        let row = |label: &str, heading: Option<&str>| {
            let row = GridRow::named(label).cells(vec![cell(), cell()]);
            heading.map_or_else(|| row.clone(), |said| row.clone().heading(said))
        };
        let form = Form::new()
            .collapsible()
            .grid(
                "",
                &["apt", "flatpak"],
                vec![
                    row("firefox", Some("Browsers")),
                    row("brave", None),
                    row("nautilus", Some("File managers")),
                ],
            )
            .folded(0, 0);

        assert_eq!(
            drawn(&form),
            [
                // Leading spaces kept, not trimmed: the columns ARE the assertion. Every row of
                // a folding grid — header, fold markers, boxes — starts at the same place.
                "  > Browsers",
                "  v File managers",
                "  apt  flatpak",
                "  [ ]  [ ]      nautilus",
                "  ^ --- File managers",
                "",
                "▸ [ Submit ]",
                "↑/↓/←/→ move · space picks · ctrl+s submit · tab fold/unfold · enter next/submit · esc cancels",
            ]
        );
        // …and without the flag, the table sits flush as it always did.
        let plain = drawn(&Form::new().grid("", &["apt", "flatpak"], vec![row("firefox", None)]));
        assert_eq!(plain[0], "apt  flatpak", "no marker column when nothing folds");
    }

    /// A row with more cells than the grid has columns. Nothing forbids it, `answers_toml` has
    /// always dropped the excess, and `render` used to index off the end of the column widths and
    /// take the whole process down mid-paint.
    #[test]
    fn a_row_wider_than_its_grid_draws_instead_of_panicking() {
        let form = Form::new().grid(
            "packages",
            &["apt"],
            vec![GridRow::named("git").cells(vec![GridCell::set(None), GridCell::set(None), GridCell::set(None)])],
        );
        // ["packages:", "apt", the row, …] — the label line, then the headings, then the boxes.
        assert_eq!(drawn(&form)[2], "[■]  git", "one column drawn, the surplus dropped");
        assert!(form.answers_toml().contains("apt"), "and the answers agree: {}", form.answers_toml());
    }

    /// Why `run` recomputes the focus list per repaint, rather than taking it once as it used to.
    ///
    /// Not because folding loses anything — the answers are untouched, which the test above
    /// pins. Because the LIST is not data: it is the set of rows that exist to be landed on, and
    /// a shut section has two fewer of them (its options); its title stays, `>` now where `v` was.
    ///
    /// Held here because `run`'s loop needs a terminal, so the staleness itself cannot be tested
    /// where it lives. This models the loop instead: take a list once, fold, and keep using it.
    #[test]
    fn a_stale_focus_list_would_strand_the_cursor_on_an_invisible_row() {
        let mut form = sectioned().collapsible();
        let stale = focusables(&form); // what a list taken once, before any key, would hold
        let mut focus = 0;
        assert_eq!(stale[focus], Focus::Section { item: 0, slot: 0, foot: false }, "`v dev` is first");
        apply(&mut form, &stale, &mut focus, Key::Tab);
        assert!(form.collapsed.contains(&(0, 0)), "the first section is now shut");

        let fresh = focusables(&form);
        assert_eq!((stale.len(), fresh.len()), (7, 5), "two options stopped existing");

        // Step down against the list as it WAS. It lands on an option inside the shut section…
        let mut adrift = 0;
        apply(&mut form.clone(), &stale, &mut adrift, Key::ArrowDown);
        assert!(matches!(stale[adrift], Focus::Option { option: 0, .. }), "{:?}", stale[adrift]);
        // …and that row is not drawn, so the cursor is nowhere on screen. This is the bug.
        let gone = render(&form, &stale, adrift, 200, &[], &Opened::of(&form));
        assert!(
            !gone.iter().any(|line| line.contains('▸')),
            "no row carries the cursor: {gone:#?}"
        );

        // Step down against a fresh list, and it lands on the next thing actually visible.
        let mut live = 0;
        apply(&mut form.clone(), &fresh, &mut live, Key::ArrowDown);
        assert_eq!(fresh[live], Focus::Section { item: 0, slot: 2, foot: false });
        let shown = render(&form, &fresh, live, 200, &[], &Opened::of(&form));
        assert_eq!(
            shown.iter().filter(|line| line.contains('▸')).count(),
            1,
            "exactly one, and it is on screen: {shown:#?}"
        );
    }

    // ——— suggestions ——————————————————————————————————————————————————————

    /// Three ticks, three meanings: one already true when the form opened, one the form recommends, one
    /// empty. The middle one is the case under test.
    fn suggested_form() -> Form {
        let mut form = Form::new().checkboxes("packages", &["installed", "recommended", "neither"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = true;
        options[1].checked = true;
        options[1].suggested = true;
        form
    }

    /// The whole of what a suggestion is: it arrives ticked, and clearing it is not a deviation.
    /// A tick the form ASSERTED still reddens when cleared — the two directions are the point.
    #[test]
    fn declining_a_suggestion_is_not_marked_but_undoing_a_fact_still_is() {
        let mut form = suggested_form();
        let opened = Opened::of(&form); // taken once, as a run does
        let rows = focusables(&form);
        let row = |form: &Form, want: &str| {
            render(form, &rows, rows.len() - 1, 80, &[], &opened)
                .into_iter()
                .find(|line| console::strip_ansi_codes(line).contains(want))
                .expect("drawn")
        };

        // Clear both ticked boxes.
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = false;
        options[1].checked = false;

        assert_eq!(
            row(&form, "installed"),
            format!("  {}", _style("[ ] installed").red()),
            "a fact undone is worth seeing"
        );
        assert_eq!(
            row(&form, "recommended"),
            "  [ ] recommended",
            "declining a recommendation is an ordinary answer, and unmarked"
        );
    }

    /// While it stands, a suggestion is blue — distinct from the plain tick of something already
    /// installed, which is the distinction the colour exists to draw.
    #[test]
    fn a_standing_suggestion_is_blue_and_a_plain_tick_is_not() {
        let form = suggested_form();
        let rows = focusables(&form);
        let lines = render(&form, &rows, rows.len() - 1, 80, &[], &Opened::of(&form));
        let row = |want: &str| {
            lines.iter().find(|line| console::strip_ansi_codes(line).contains(want)).expect("drawn")
        };

        assert_eq!(row("installed"), "  [■] installed", "already so — no colour");
        assert_eq!(
            row("recommended"),
            &format!("  {}", _style("[x] recommended").color256(SUGGESTED_BLUE)),
            "recommended — blue"
        );
        assert_eq!(row("neither"), "  [ ] neither");
    }

    /// A suggestion is an answer like any other. Blue is about where the tick CAME FROM, not
    /// about whether it counts.
    #[test]
    fn a_suggestion_counts_in_the_answers() {
        let form = suggested_form();
        assert_eq!(form.checked("packages"), ["installed", "recommended"]);
        assert!(form.answers_toml().contains("recommended"), "{}", form.answers_toml());
    }

    /// Grids say it with `GridCell::suggest`, and behave identically — same exemption, same blue.
    #[test]
    fn a_grid_cell_can_be_suggested_too() {
        let row = |label: &str, cell: GridCell| GridRow::named(label).cells(vec![cell]);
        let mut form = Form::new().grid(
            "packages",
            &["apt"],
            vec![row("installed", GridCell::set(None)), row("recommended", GridCell::open(None).suggest())],
        );
        let opened = Opened::of(&form);
        let rows = focusables(&form);
        // By content rather than by index: a grid draws a label line and a header above its rows,
        // and counting past them is how the first version of this test went wrong.
        let row_of = |form: &Form, want: &str| {
            render(form, &rows, rows.len() - 1, 80, &[], &opened)
                .into_iter()
                .find(|line| console::strip_ansi_codes(line).contains(want))
                .expect("drawn")
        };
        let boxed = |mark: &str| format!("{}  {mark}", _style("[x]").color256(SUGGESTED_BLUE));

        assert_eq!(row_of(&form, "recommended"), boxed("recommended"), "suggested — blue");
        assert_eq!(row_of(&form, "installed"), "[■]  installed", "already so — plain");

        // Clear both. Only the one the form ASSERTED reddens.
        let Item::Grid { rows: grid, .. } = &mut form.items[0] else { panic!() };
        grid[0].cells[0].checked = false;
        grid[1].cells[0].checked = false;
        assert_eq!(
            row_of(&form, "installed"),
            format!("{}  installed", _style("[ ]").red()),
            "a fact undone"
        );
        assert_eq!(row_of(&form, "recommended"), "[ ]  recommended", "a suggestion declined");
    }

    /// Re-ticking a suggestion restores the blue: the box is standing again, and where it came
    /// from has not changed. It never becomes red, in either direction.
    #[test]
    fn a_suggestion_toggled_off_and_on_is_blue_again_and_never_red() {
        let mut form = suggested_form();
        let opened = Opened::of(&form);
        let rows = focusables(&form);
        let mut focus = rows.iter().position(|r| *r == Focus::Option { item: 0, option: 1 }).unwrap();
        let line = |form: &Form| {
            render(form, &rows, rows.len() - 1, 80, &[], &opened)
                .into_iter()
                .find(|l| console::strip_ansi_codes(l).contains("recommended"))
                .expect("drawn")
        };

        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert_eq!(line(&form), "  [ ] recommended", "off, and not red");
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert_eq!(
            line(&form),
            format!("  {}", _style("[x] recommended").color256(SUGGESTED_BLUE)),
            "on again, and blue again"
        );
    }

    // ——— filtering by tag ————————————————————————————————————————————————

    /// Three rows across two sections, tagged so that every case has an example: one plain,
    /// one carrying two tags, one carrying none at all.
    fn tagged() -> Form {
        let row = |label: &str, heading: Option<&str>, tags: &[&str]| {
            let row = GridRow::named(label).cells(vec![GridCell::open(None)]).tags(tags);
            heading.map_or_else(|| row.clone(), |said| row.clone().heading(said))
        };
        Form::new()
            .grid(
                "packages",
                &["apt"],
                vec![
                    row("ripgrep", Some("# tools"), &["terminal"]),
                    // Its own section, so filtering it away empties one. Without a heading it
                    // would fall into `# apps` below and keep that section alive — which is
                    // correct, and caught this fixture out when it was written the other way.
                    row("zoom", Some("# apps"), &["gui", "spyware"]),
                    row("mystery", Some("# unknown"), &[]),
                ],
            )
            .filters(
                "Include",
                &[
                    // The negative half is the point: a row carrying BOTH is neither.
                    (&["terminal", "!gui"][..], "terminal-only"),
                    (&["gui", "!terminal"][..], "GUI-only"),
                    (&["spyware"][..], "spyware"),
                ],
            )
    }

    /// The block itself: one row per offered tag, all ticked, above everything it governs — and
    /// it is not an item, so it never reaches the answers.
    #[test]
    fn the_filter_block_draws_above_the_form_and_is_not_an_answer() {
        let form = tagged();
        let lines = drawn(&form);
        assert_eq!(
            lines.iter().map(|l| l.trim()).take(5).collect::<Vec<_>>(),
            // Each box counts what it governs, in a column: labels padded, counts right-aligned.
            ["Include:", "[x] terminal-only (1)", "[x] GUI-only      (1)", "[x] spyware       (1)", ""],
            "{lines:#?}"
        );
        assert!(!form.answers_toml().contains("Include"), "{}", form.answers_toml());
        assert!(!form.answers_toml().contains("terminal-only"), "a filter is not a question");
    }

    /// The filter block is violet, and nothing else is — it is the one block on screen that is
    /// not part of the answers, so it does not look like the things that are. Focus still
    /// reverses it, which means the colour has to survive being re-armed through the reverse
    /// video rather than ending it halfway along the row.
    #[test]
    fn the_filter_block_is_coloured_and_stays_coloured_under_the_cursor() {
        // Expectations built through `console::style` like every other colour test here, because
        // `style` emits nothing when stdout is not a terminal — which under `cargo test` it never
        // is. Comparing styled against styled holds either way, and checks the real thing when a
        // run does have colour.
        let violet = |text: &str| _style(text).color256(FILTER_VIOLET).to_string();
        let form = tagged();
        let rows = focusables(&form);
        let lines = render(&form, &rows, rows.len() - 1, 200, &[], &Opened::of(&form));

        assert_eq!(lines[0], violet("Include:"), "the heading");
        assert_eq!(lines[1], format!("  {}", violet("[x] terminal-only (1)")), "and each box");
        // The rows the filter GOVERNS keep the plain form every other entry has. Asserted as
        // equality rather than "is not violet": with colour off, `violet("")` is the empty
        // string and `contains` of it is true of everything — a check that could never fail.
        let ripgrep = lines.iter().find(|l| l.contains("ripgrep")).expect("drawn");
        assert_eq!(ripgrep, "[ ]  ripgrep", "an entry is styled by nothing here");

        // Focused, the colour is re-armed after its own reset so the reverse video runs the whole
        // row instead of stopping where the violet ends.
        let at = rows.iter().position(|row| *row == Focus::Filter { at: 0 }).unwrap();
        let focused = &render(&form, &rows, at, 200, &[], &Opened::of(&form))[1];
        let styled = violet("[x] terminal-only (1)");
        assert_eq!(
            *focused,
            format!("\x1b[7m▸ {}\x1b[0m", styled.replace("\x1b[0m", "\x1b[0m\x1b[7m"))
        );
    }

    /// The semantics, and the whole reason the choice mattered: an entry is hidden when it
    /// carries ANY cleared tag. Clearing `spyware` removes the spyware even though it is also
    /// tagged `gui` and `gui` is still ticked. A filter that leaked here would be useless for
    /// the thing filters are mostly wanted for.
    #[test]
    fn any_cleared_tag_hides_an_entry_even_when_another_of_its_tags_stays() {
        let mut form = tagged();
        assert!(!form.filtered_out(0, 1), "everything shows to begin with");

        form.excluded.insert("spyware".into());
        assert!(form.filtered_out(0, 1), "zoom carries spyware, so zoom goes");
        assert!(!form.filtered_out(0, 0), "ripgrep carries neither");
        assert!(!form.filtered_out(0, 2), "and an untagged row can never be excluded");

        let lines = drawn(&form);
        assert!(!lines.iter().any(|line| line.contains("zoom")), "{lines:#?}");
        assert!(lines.iter().any(|line| line.contains("ripgrep")), "{lines:#?}");
        assert!(lines.iter().any(|line| line.contains("mystery")), "{lines:#?}");
    }

    /// The case a tag-per-box cannot express, and the reason rules exist.
    ///
    /// Something carrying BOTH `terminal` and `gui` is neither terminal-only nor GUI-only, so
    /// clearing either box must leave it alone. Under the old one-tag scheme it vanished from
    /// both — the wrong answer twice, and invisibly, since the row simply was not there to argue
    /// with.
    #[test]
    fn an_entry_carrying_both_tags_is_governed_by_neither_only_box() {
        let row = |label: &str, tags: &[&str]| GridRow::named(label).cells(vec![GridCell::open(None)]).tags(tags);
        let mut form = Form::new()
            .grid(
                "packages",
                &["apt"],
                vec![
                    row("ripgrep", &["terminal"]),
                    row("firefox", &["gui"]),
                    row("code", &["terminal", "gui"]), // ships both a CLI and a window
                ],
            )
            .filters(
                "Include",
                &[(&["terminal", "!gui"][..], "terminal-only"), (&["gui", "!terminal"][..], "GUI-only")],
            );

        form.excluded.insert("terminal-only".into());
        assert!(form.filtered_out(0, 0), "ripgrep is terminal and not gui");
        assert!(!form.filtered_out(0, 1), "firefox is untouched by the terminal box");
        assert!(!form.filtered_out(0, 2), "and so is the one that is both");

        // Clear BOTH boxes. The pure ones go; the one that is both survives, which is the whole
        // distinction — "only" is a claim about what a thing is NOT.
        form.excluded.insert("GUI-only".into());
        assert!(form.filtered_out(0, 0));
        assert!(form.filtered_out(0, 1));
        assert!(!form.filtered_out(0, 2), "neither box governs it, so nothing hides it");
        let lines = drawn(&form);
        assert!(lines.iter().any(|line| line.contains("code")), "{lines:#?}");
    }

    /// `!` is read once, at construction, and splits the terms into the two lists.
    #[test]
    fn a_rule_reads_its_negations_when_it_is_built() {
        let rule = Rule::of("terminal-only", &["terminal", "!gui", "!legacy"]);
        assert_eq!(rule.all_of, ["terminal"]);
        assert_eq!(rule.none_of, ["gui", "legacy"]);
        assert!(rule.matches(&["terminal".into()]));
        assert!(!rule.matches(&["terminal".into(), "legacy".into()]), "any forbidden tag is enough");
        assert!(!rule.matches(&[]), "a positive term must actually be there");
        // Several positives all have to hold.
        let both = Rule::of("both", &["terminal", "gui"]);
        assert!(both.matches(&["terminal".into(), "gui".into()]));
        assert!(!both.matches(&["terminal".into()]));
    }

    /// Hiding a row is not answering for it: a filtered entry keeps every tick it had, and comes
    /// back with them when the tag is restored.
    #[test]
    fn filtering_never_touches_the_answers() {
        let mut form = tagged();
        let Item::Grid { rows, .. } = &mut form.items[0] else { panic!() };
        rows[1].cells[0].checked = true; // zoom, ticked
        let before = form.answers_toml();
        assert!(before.contains("zoom"), "{before}");

        form.excluded.insert("spyware".into());
        assert!(form.filtered_out(0, 1), "out of sight");
        assert_eq!(form.answers_toml(), before, "…and still in the answers");

        form.excluded.remove("spyware");
        assert!(!form.filtered_out(0, 1), "and back again, unchanged");
        assert_eq!(form.answers_toml(), before);
    }

    /// A filtered row is unreachable, by the same rule as a folded or disabled one.
    #[test]
    fn the_cursor_skips_filtered_rows() {
        let mut form = tagged();
        form.excluded.insert("spyware".into());
        let rows = focusables(&form);
        assert!(!rows.iter().any(|row| matches!(row, Focus::Cell { row: 1, .. })), "{rows:#?}");
        assert!(rows.iter().any(|row| matches!(row, Focus::Cell { row: 0, .. })));
        assert_eq!(rows[0], Focus::Filter { at: 0 }, "the filter leads the list");
    }

    /// Space toggles a filter box, and the cursor stays on it even though the rows below have
    /// just appeared or vanished under it.
    #[test]
    fn space_toggles_a_filter_and_the_cursor_holds_its_place() {
        let mut form = tagged();
        let rows = focusables(&form);
        let mut focus = rows.iter().position(|r| *r == Focus::Filter { at: 2 }).unwrap();

        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(' ')), Action::Redraw);
        assert!(form.excluded.contains("spyware"), "cleared");
        let rows = focusables(&form);
        assert_eq!(rows[focus], Focus::Filter { at: 2 }, "still on the box just pressed");

        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert!(!form.excluded.contains("spyware"), "and back");
    }

    /// A section the filter empties disappears entirely — heading, markers and all. A `v` over
    /// nothing is a control that folds nothing.
    #[test]
    fn a_section_emptied_by_the_filter_is_not_drawn_at_all() {
        let mut form = tagged().collapsible();
        assert!(drawn(&form).iter().any(|line| line.trim() == "v # apps"));

        form.excluded.insert("spyware".into()); // "# apps" holds only zoom
        let lines = drawn(&form);
        assert!(!lines.iter().any(|line| line.contains("# apps")), "{lines:#?}");
        assert!(lines.iter().any(|line| line.contains("# tools")), "the other one stays");
        assert!(form.section_emptied(0, 1));
        assert!(!form.section_emptied(0, 0));
        let rows = focusables(&form);
        assert!(
            !rows.iter().any(|row| matches!(row, Focus::Section { slot: 1, .. })),
            "and its fold rows go with it: {rows:#?}"
        );
    }

    /// Filtering works whether or not the form folds — they are independent flags, and `hidden`
    /// is one predicate over both so nothing downstream has to check for each.
    #[test]
    fn filtering_and_folding_are_independent() {
        let mut plain = tagged();
        let mut folding = tagged().collapsible();
        // Keyed by the BOX's wording now, not by a tag — a rule is not a tag.
        plain.excluded.insert("terminal-only".into());
        folding.excluded.insert("terminal-only".into());
        assert!(!drawn(&plain).iter().any(|line| line.contains("ripgrep")), "filter alone");
        assert!(!drawn(&folding).iter().any(|line| line.contains("ripgrep")), "and with folding");

        // Folded AND filtered: still hidden, and unfolding does not bring back a filtered row.
        let form = tagged().collapsible().folded(0, 1);
        assert!(form.hidden(0, 1), "folded");
        let mut form = form;
        form.excluded.insert("spyware".into());
        form.collapsed.clear();
        assert!(form.hidden(0, 1), "unfolded, but still filtered out");
    }

    // ——— repainting ——————————————————————————————————————————————————————

    /// Net vertical movement of a frame: down for every newline, up for every `\x1b[nA`.
    fn drift(frame: &str) -> isize {
        let downs = frame.matches('\n').count() as isize;
        let ups: isize = frame
            .split("\x1b[")
            .filter_map(|part| part.split_once('A'))
            .filter(|(digits, _)| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
            .filter_map(|(digits, _)| digits.parse::<isize>().ok())
            .sum();
        downs - ups
    }

    /// The whole repaint is ONE string, and it never blanks anything before drawing it. Those two
    /// together are what stopped the flicker: `Term::stderr()` is unbuffered, so the old
    /// clear-then-print cost `3n + 2` separate writes — 122 of them for a 40-line form — and a
    /// terminal renders as they arrive.
    #[test]
    fn a_repaint_is_one_write_that_overwrites_rather_than_clearing() {
        let frame = _frame(&["one".into(), "two".into()], 2);
        assert_eq!(frame, "\x1b[2Aone\x1b[K\ntwo\x1b[K\n");
        assert!(!frame.contains("\x1b[2K"), "nothing is blanked whole: {frame:?}");
        assert!(!frame.contains("\x1b[2J"), "and the screen is never cleared: {frame:?}");
    }

    /// The first paint has nothing above it to step back over.
    #[test]
    fn the_first_frame_does_not_move_the_cursor_up() {
        let frame = _frame(&["only".into()], 0);
        assert_eq!(frame, "only\x1b[K\n");
        assert_eq!(drift(&frame), 1, "one line drawn, cursor one below where it began");
    }

    /// A frame that shrank must wipe what it no longer covers — folding a section is exactly
    /// this, and without it the tail of the old form stays on screen under the new one.
    #[test]
    fn a_shorter_frame_erases_the_rows_it_gave_up() {
        let frame = _frame(&["kept".into()], 4);
        assert_eq!(frame, "\x1b[4Akept\x1b[K\n\x1b[K\n\x1b[K\n\x1b[K\n\x1b[3A");
        assert_eq!(drift(&frame), -3, "four rows became one: three higher than before");
    }

    /// Growing needs no wiping: the new rows land on ground the old frame never held.
    #[test]
    fn a_longer_frame_just_writes_the_extra_rows() {
        let frame = _frame(&["a".into(), "b".into(), "c".into()], 1);
        assert_eq!(frame, "\x1b[1Aa\x1b[K\nb\x1b[K\nc\x1b[K\n");
        assert_eq!(drift(&frame), 2);
    }

    /// The invariant every repaint depends on: afterwards the cursor sits immediately below the
    /// frame just drawn, so the next call finds the block by stepping up its own height. Checked
    /// across every shape, because getting it wrong by one drifts the form down the screen a row
    /// per keystroke — which is the other way a form flickers.
    #[test]
    fn the_cursor_always_lands_just_under_the_new_frame() {
        for previous in 0..6 {
            for height in 0..6 {
                let lines: Vec<String> = (0..height).map(|n| format!("line {n}")).collect();
                let frame = _frame(&lines, previous);
                assert_eq!(
                    drift(&frame),
                    height as isize - previous as isize,
                    "{height} lines over {previous}: {frame:?}"
                );
            }
        }
    }

    /// Teardown is the empty frame: everything erased, cursor back where the form began. It
    /// replaces `clear_last_lines`, and doing BOTH would erase that many rows again — above the
    /// form, taking whatever the caller had printed before it.
    #[test]
    fn an_empty_frame_removes_the_form_and_rewinds() {
        let frame = _frame(&[], 3);
        assert_eq!(frame, "\x1b[3A\x1b[K\n\x1b[K\n\x1b[K\n\x1b[3A");
        assert_eq!(drift(&frame), -3, "back to where the form started");
        assert!(!frame.contains("line"), "and nothing drawn");
    }

    /// Holding an arrow key used to queue one full repaint per keystroke, and a big grid takes
    /// long enough to draw that the backlog showed as the form freezing for seconds. Keys are
    /// now folded into one frame while more are already waiting.
    ///
    /// The rule that must never bend is the last two assertions: ending the run is never
    /// deferred for a tidier moment.
    #[test]
    fn keystrokes_are_folded_into_one_frame_but_never_the_last_one() {
        assert!(_coalesce(&Action::Redraw, true, 0), "more waiting — no need to paint yet");
        assert!(!_coalesce(&Action::Redraw, false, 0), "nothing waiting — paint now");
        assert!(
            !_coalesce(&Action::Redraw, true, COALESCE),
            "a flood cannot hold the screen still for ever"
        );
        assert!(!_coalesce(&Action::Submit, true, 0), "submitting ends the run, queue or no queue");
        assert!(!_coalesce(&Action::Cancel, true, 0), "and so does cancelling");
    }

    /// A burst that put a repaint off pays it, even when its last key changed nothing — a paste
    /// into a file-name field that ended on a refused character once showed none of what it typed.
    /// A burst of keys that changed nothing paints nothing.
    #[test]
    fn a_burst_ending_on_a_key_that_changed_nothing_still_paints() {
        let mut deferred = false;
        assert_eq!(_ends_burst(Action::Ignored, &mut deferred, false, 1), None, "nothing to paint");
        assert_eq!(_ends_burst(Action::Redraw, &mut deferred, true, 2), None, "put off");
        assert!(deferred);
        assert_eq!(_ends_burst(Action::Ignored, &mut deferred, true, 3), None, "more waiting yet");
        assert_eq!(_ends_burst(Action::Ignored, &mut deferred, false, 4), Some(Action::Redraw), "paid");
        assert_eq!(_ends_burst(Action::Submit, &mut false, true, 1), Some(Action::Submit), "never put off");
    }

    /// The wait for a key ends at its deadline when none comes — not before it, and at once for
    /// one gone by — and a key already waiting ends it first, deadline or none.
    #[test]
    fn the_wait_for_a_key_ends_at_its_deadline() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        use std::time::{Duration, Instant};
        // A socket for the terminal: written to, it has the key waiting at once.
        let (mut terminal, form_side) = std::os::unix::net::UnixStream::pair().expect("a pair");
        let fd = form_side.as_raw_fd();
        let soon = Instant::now() + Duration::from_millis(20);
        assert_eq!(_await_input(fd, Some(soon)).expect("waited"), Woke::Deadline);
        assert!(Instant::now() >= soon, "not before it");
        assert_eq!(_await_input(fd, Some(Instant::now())).expect("waited"), Woke::Deadline, "no wait");
        terminal.write_all(b"x").expect("written");
        assert_eq!(_await_input(fd, Some(Instant::now())).expect("waited"), Woke::Key, "the key first");
        assert_eq!(_await_input(fd, None).expect("waited"), Woke::Key);
    }

    /// Ctrl+A means every box, including the ones currently folded away. The alternative — "all
    /// the boxes you can see" — would make the answer depend on which sections happen to be open,
    /// which is a worse surprise than a hidden box changing.
    #[test]
    fn tick_all_reaches_into_folded_sections() {
        let mut form = sectioned().collapsible().folded(0, 0);
        let rows = focusables(&form);
        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::Home);
        assert_eq!(form.checked("packages"), ["git", "jq", "brave", "firefox"], "all four");
    }

    fn grid_form() -> Form {
        let cell = |on: bool, live: bool| match (on, live) {
            (_, false) => GridCell::blank(),
            (true, true) => GridCell::set(Some("remove it".into())),
            (false, true) => GridCell::open(Some("install it".into())),
        };
        Form::new().grid(
            "packages",
            &["apt", "flatpak", "snap"],
            vec![
                GridRow::named("git")
                    .heading("# tools")
                    .note("version control")
                    .cells(vec![cell(true, true), GridCell::blank(), GridCell::blank()]),
                GridRow::named("brave")
                    .heading("# browsers")
                    .cells(vec![GridCell::blank(), cell(true, true), cell(false, true)]),
                GridRow::named("firefox").cells(vec![cell(false, true), cell(false, true), cell(false, true)]),
            ],
        )
    }

    /// The layout: a heading row of column names, a sub-title where one was given, then one line
    /// per row — boxes, then the label. (A FOLDING grid repeats the names under each open title
    /// instead; see `a_folding_grid_heads_each_open_block_instead_of_the_whole`.) Unavailable cells are dim and not boxes at
    /// all, so an eye scanning a column can tell "no" from "not offered".
    #[test]
    fn a_grid_draws_as_a_table_with_the_names_after_the_boxes() {
        let form = grid_form();
        let rows = focusables(&form);
        let drawn: Vec<String> = render(&form, &rows, 0, 60, &[], &Opened::of(&form))
            .iter()
            .map(|line| console::strip_ansi_codes(line).trim_end().to_string())
            .collect();

        assert_eq!(
            &drawn[..7],
            [
                "packages:",
                "apt  flatpak  snap",
                "# tools",
                "[■]   ·        ·    git  # version control",
                "# browsers",
                " ·   [■]      [ ]   brave",
                "[ ]  [ ]      [ ]   firefox",
            ],
            "{drawn:#?}"
        );
        // Every box starts where its heading does — the property that makes a column readable as
        // a column, and the reason the slot is as wide as the longest NAME rather than the boxes
        // being packed and the names cut to fit.
        // Each column is as wide as ITS OWN heading, so `apt` does not get spaced out to
        // `flatpak`'s width — and every box still starts where its heading does.
        let heading = drawn[1].find("flatpak").expect("second heading");
        assert_eq!(drawn[6].find("[ ]  [ ]").map(|at| at + 5), Some(heading), "{drawn:#?}");
    }

    /// Sideways moves stay in their row; up and down move between rows, landing as near the
    /// column the cursor was in as that row allows — and step over a cell nothing offers.
    #[test]
    fn the_arrows_mean_what_they_look_like() {
        let mut form = grid_form();
        let rows = focusables(&form);
        let at = |focus: usize| rows[focus];
        let mut focus = 0;

        // Row 0 has one live cell: sideways does nothing rather than wrapping into row 1.
        assert_eq!(at(focus), Focus::Cell { item: 0, row: 0, column: 0 });
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::ArrowRight), Action::Ignored);
        assert_eq!(at(focus), Focus::Cell { item: 0, row: 0, column: 0 });

        // Down from column 0 of row 0: row 1 has nothing in column 0, so the nearest live one.
        apply(&mut form, &rows, &mut focus, Key::ArrowDown);
        assert_eq!(at(focus), Focus::Cell { item: 0, row: 1, column: 1 });
        apply(&mut form, &rows, &mut focus, Key::ArrowRight);
        assert_eq!(at(focus), Focus::Cell { item: 0, row: 1, column: 2 });

        // Down keeps the column when the next row has it.
        apply(&mut form, &rows, &mut focus, Key::ArrowDown);
        assert_eq!(at(focus), Focus::Cell { item: 0, row: 2, column: 2 });

        // Past the last row, the arrows fall back to the flat list — which is how the cursor
        // reaches Submit at all.
        apply(&mut form, &rows, &mut focus, Key::ArrowDown);
        assert_eq!(at(focus), Focus::Submit);
    }

    /// Neither a gap nor a locked box has a focus row, so no key can reach either — the same
    /// guarantee a disabled option has, by the same mechanism. They are drawn differently (a box
    /// says the choice exists, a gap says it does not) and reached identically: not at all.
    #[test]
    fn a_locked_box_and_a_gap_are_both_unreachable() {
        let mut form = Form::new().grid(
            "",
            &["apt", "snap", "flatpak"],
            vec![GridRow::named("neovim").cells(vec![
                    GridCell::open(Some("install".into())),
                    GridCell::locked(false),
                    GridCell::blank(),
                ])],
        );
        let rows = focusables(&form);
        assert_eq!(
            rows,
            [Focus::Cell { item: 0, row: 0, column: 0 }, Focus::Submit],
            "only the live cell, so sideways has nowhere to wander: {rows:?}"
        );

        let mut focus = 0;
        for _ in 0..12 {
            apply(&mut form, &rows, &mut focus, Key::Char(' '));
            apply(&mut form, &rows, &mut focus, Key::ArrowRight);
        }
        let Item::Grid { rows: grid, .. } = &form.items[0] else { panic!() };
        assert!(!grid[0].cells[1].checked, "a locked box stayed put through every keystroke");
        assert!(!grid[0].cells[2].checked, "and so did the gap");
    }

    /// A cell nothing offers has no focus row, so no key can reach it — the same guarantee a
    /// disabled option has, by the same mechanism.
    #[test]
    fn an_unavailable_cell_cannot_be_reached_or_changed() {
        let mut form = grid_form();
        let rows = focusables(&form);
        assert!(
            !rows.contains(&Focus::Cell { item: 0, row: 0, column: 1 }),
            "row 0 offers only apt: {rows:?}"
        );
        assert_eq!(rows.len(), 7, "one live cell, two, three, and Submit: {rows:?}");

        let mut focus = 0;
        for _ in 0..24 {
            apply(&mut form, &rows, &mut focus, Key::Char(' '));
            apply(&mut form, &rows, &mut focus, Key::ArrowDown);
            apply(&mut form, &rows, &mut focus, Key::ArrowRight);
        }
        let Item::Grid { rows: grid, .. } = &form.items[0] else { panic!() };
        assert!(!grid[0].cells[1].checked, "a shut cell stayed shut through every keystroke");
        assert!(!grid[0].cells[2].checked);
    }

    /// The preview names the column in full — the heading above is three characters — and says
    /// what the box would DO next, which flips with the box: over a ticked one the interesting
    /// line is the one that would undo it.
    #[test]
    fn the_preview_says_what_this_cell_would_do_next() {
        let mut form = grid_form();
        let rows = focusables(&form);
        let shown = |form: &Form, focus: usize| {
            render(form, &rows, focus, 60, &[], &Opened::of(form))
                .iter()
                .map(|line| console::strip_ansi_codes(line).trim_end().to_string())
                .find(|line| line.starts_with("  →"))
        };

        // Cursor on git/apt, which is ticked: the line that would clear it.
        assert_eq!(shown(&form, 0).as_deref(), Some("  → apt: remove it"));
        // brave/snap is clear: the line that would fill it.
        let snap = rows.iter().position(|at| *at == Focus::Cell { item: 0, row: 1, column: 2 });
        assert_eq!(shown(&form, snap.unwrap()).as_deref(), Some("  → snap: install it"));

        // Ticking it flips which line is interesting.
        let mut focus = snap.unwrap();
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert_eq!(shown(&form, focus), None, "an open cell was given no clearing line");

        // Off the grid entirely, there is nothing to preview.
        assert_eq!(shown(&form, rows.len() - 1), None, "the cursor is on Submit");
    }

    /// A cell that arrived ticked and has been cleared goes red, exactly as a checkbox does —
    /// which is what lets "I no longer want this" be seen while it is being said.
    #[test]
    fn clearing_a_cell_the_grid_arrived_with_marks_it_red() {
        let mut form = grid_form();
        let rows = focusables(&form);
        let opened = Opened::of(&form);
        let git_row = |form: &Form| {
            render(form, &rows, rows.len() - 1, 60, &[], &opened)
                .into_iter()
                .find(|line| console::strip_ansi_codes(line).contains("git"))
                .expect("drawn")
        };
        let plain = |row: String| console::strip_ansi_codes(&row).into_owned();
        assert_eq!(plain(git_row(&form)), "[■]   ·        ·    git  # version control");
        assert!(git_row(&form).starts_with("[■]"), "unchanged, unmarked");

        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::Char(' ')); // clear git/apt
        assert_eq!(plain(git_row(&form)), "[ ]   ·        ·    git  # version control");
        // Asserted against the same styling call, so this holds whether or not colours are
        // enabled here — under NO_COLOR the box is plain and the row is otherwise identical.
        // The row's content is compared plain, above: its dots and note are dim either way.
        assert!(
            git_row(&form).starts_with(&_style("[ ]").red().to_string()),
            "a cell that arrived ticked and was cleared is marked"
        );
    }

    /// The answers come back two-dimensional, because the question was: which rows, through
    /// which columns. A row nothing was ticked in is left out rather than written empty.
    #[test]
    fn a_grid_answers_in_rows_and_columns() {
        let form = grid_form();
        let answers = form.answers_toml();
        assert!(answers.contains("[packages]"), "{answers}");
        assert!(answers.contains(r#"git = ["apt"]"#), "{answers}");
        assert!(answers.contains(r#"brave = ["flatpak"]"#), "{answers}");
        assert!(!answers.contains("firefox"), "nothing ticked, nothing said: {answers}");
    }

    #[test]
    fn comments_are_unreachable_and_submit_is_always_last() {
        let form = form();
        let rows = focusables(&form);
        // 2 checkbox options + 2 radio options + 1 text + submit — and nothing for the comment.
        assert_eq!(rows.len(), 6);
        assert_eq!(rows.last(), Some(&Focus::Submit));
        assert!(rows.iter().all(|row| !matches!(row, Focus::Option { item: 0, .. })));
    }

    #[test]
    fn navigation_wraps_and_enter_walks_the_form() {
        let mut form = form();
        let rows = focusables(&form);
        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::ArrowUp);
        assert_eq!(rows[focus], Focus::Submit, "up from the top wraps to the end");
        apply(&mut form, &rows, &mut focus, Key::ArrowDown);
        assert_eq!(focus, 0, "and back around");
        apply(&mut form, &rows, &mut focus, Key::Enter);
        assert_eq!(focus, 1, "enter off Submit is 'next', for fill-enter-fill-enter flow");
    }

    #[test]
    fn space_toggles_checkboxes_and_radios_stay_exclusive() {
        let mut form = form();
        let rows = focusables(&form);
        let mut focus = 0; // first checkbox option
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert_eq!(form.checked("Tops"), ["a"]);
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert!(form.checked("Tops").is_empty(), "a second space un-checks");

        focus = 2; // first radio option
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert_eq!(form.chosen("Size"), Some("S"));
        focus = 3;
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert_eq!(form.chosen("Size"), Some("M"), "picking M un-picks S — exclusivity");
    }

    #[test]
    fn typing_lands_in_the_text_field_spaces_included() {
        let mut form = form();
        let rows = focusables(&form);
        let mut focus = 4; // the text field
        for ch in "Ada L".chars() {
            apply(&mut form, &rows, &mut focus, Key::Char(ch));
        }
        assert_eq!(form.text_value("Name"), Some("Ada L"), "space TYPES here, never toggles");
        apply(&mut form, &rows, &mut focus, Key::Backspace);
        apply(&mut form, &rows, &mut focus, Key::Char('é'));
        assert_eq!(form.text_value("Name"), Some("Ada é"), "unicode in, unicode out");
    }

    /// `keys` pressed in turn on the first text field of `form`, as a run would deliver them.
    fn edit(form: &mut Form, keys: impl IntoIterator<Item = Key>) {
        let rows = focusables(form);
        let mut focus = rows.iter().position(|row| matches!(row, Focus::Text { .. })).expect("a field");
        for key in keys {
            apply(form, &rows, &mut focus, key);
        }
    }

    /// The keys of `text`, typed.
    fn typing(text: &str) -> Vec<Key> {
        text.chars().map(Key::Char).collect()
    }

    /// A whole escape sequence, as [`_finish_escape`] hands one on: what followed the escape.
    fn sent(seq: &str) -> Key {
        Key::UnknownEscSeq(seq.chars().collect())
    }

    /// A text field is edited at its caret: ←/→ move it a character, Ctrl+←/→ a word, Home and End
    /// to either end; typing goes in where it stands, Backspace erases before it and Del after it.
    #[test]
    fn a_text_field_is_edited_at_its_caret() {
        let mut form = Form::new().text("Name", "hello world");
        let name = |form: &Form| form.text_value("Name").map(str::to_owned);

        edit(&mut form, [sent(CTRL_LEFT)].into_iter().chain(typing("big ")));
        assert_eq!(name(&form).as_deref(), Some("hello big world"), "typed where the caret stood");
        edit(&mut form, [Key::Home, Key::Char('>'), Key::End, Key::Backspace]);
        assert_eq!(name(&form).as_deref(), Some(">hello big worl"), "Home types first, End erases last");
        edit(&mut form, [sent(CTRL_LEFT), sent(CTRL_LEFT), Key::Del]);
        assert_eq!(name(&form).as_deref(), Some(">hello ig worl"), "two words back, Del after the caret");
        edit(&mut form, [sent(CTRL_RIGHT), Key::ArrowLeft, Key::Char('x')]);
        assert_eq!(name(&form).as_deref(), Some(">hello ixg worl"), "to the word's end, one back");
        edit(&mut form, [Key::ArrowRight, Key::ArrowRight, Key::Backspace]);
        assert_eq!(name(&form).as_deref(), Some(">hello ixgworl"), "one char at a time");
    }

    /// Ctrl+←/→ go over the gap between words first, then over a word — to its start going back,
    /// its end going on — and stop at either end of the line. A word is letters and digits, so
    /// punctuation is gap.
    #[test]
    fn a_word_jump_crosses_the_gap_then_the_word() {
        let line: Vec<char> = "  foo--bar2  ".chars().collect();
        let on = |at| _word(&line, at, true);
        let back = |at| _word(&line, at, false);
        assert_eq!((on(0), on(5), on(11), on(13)), (5, 11, 13, 13), "to each word's end, then the line's");
        assert_eq!((back(13), back(7), back(2), back(0)), (7, 2, 0, 0), "to each word's start, then the line's");
        assert_eq!((on(3), back(4)), (5, 2), "from inside a word, to its own ends");
        assert_eq!((_word(&[], 0, true), _word(&[], 0, false)), (0, 0), "an empty line has nowhere to go");
    }

    /// The caret is drawn where it stands on the field under the cursor, and at the end on every
    /// other field. Each field keeps its own: a field left and come back to has it where it was
    /// left, and moving it in one field moves it in no other.
    #[test]
    fn each_field_keeps_its_own_caret_and_shows_it_while_focused() {
        let mut form = Form::new().text("First", "abc").text("Second", "xyz");
        let rows = focusables(&form);
        let mut focus = 0;
        let drawn_at = |form: &Form, focus: usize| -> Vec<String> {
            let lines = render(form, &rows, focus, 200, &[], &Opened::of(form));
            lines.iter().take(2).map(|line| console::strip_ansi_codes(line).into_owned()).collect()
        };
        for key in [Key::ArrowLeft, Key::ArrowLeft, Key::ArrowDown, Key::Char('!')] {
            apply(&mut form, &rows, &mut focus, key);
        }
        assert_eq!(form.text_value("Second"), Some("xyz!"), "Second's caret was at its own end");
        assert_eq!(drawn_at(&form, focus), ["  First:  abc▏", "▸ Second: xyz!▏"]);
        apply(&mut form, &rows, &mut focus, Key::ArrowUp);
        assert_eq!(drawn_at(&form, focus)[0], "▸ First:  a▏bc", "where it was left");
        apply(&mut form, &rows, &mut focus, Key::Char('-'));
        assert_eq!(form.text_value("First"), Some("a-bc"));
    }

    /// A caret moved to the end again leaves no trace on the form: [`Form::carets`] holds only
    /// carets standing somewhere else, so a field only ever typed into at its end changes nothing
    /// but its text — and a form compares equal to one that was never moved in.
    #[test]
    fn a_caret_back_at_the_end_leaves_no_trace() {
        let mut form = Form::new().text("Name", "abc");
        edit(&mut form, [Key::Home]);
        assert_eq!(form.carets.get(&(0, 0)), Some(&3), "three characters back from the end");
        edit(&mut form, [Key::End]);
        assert!(form.carets.is_empty(), "{:?}", form.carets);
        assert_eq!(form, Form::new().text("Name", "abc"));
    }

    /// A key that sends a control character — one with no name of its own, Ctrl+N or Ctrl+Z — types
    /// nothing into a field, and a key a line has no use for passes through it: Ctrl+S submits
    /// from a field as from anywhere. A whole sequence a field has no use for (Alt+↑, F1) is
    /// ignored whole.
    #[test]
    fn a_field_types_only_text() {
        let mut form = Form::new().text("Name", "Ada");
        let rows = focusables(&form);
        let mut focus = 0;
        for key in ['\u{e}', '\u{4}', '\u{1a}', '\u{0}', '\u{7}'].map(Key::Char).into_iter().chain([sent("[1;3A"), sent("OP")]) {
            assert_eq!(apply(&mut form, &rows, &mut focus, key.clone()), Action::Ignored, "{key:?}");
        }
        assert_eq!(form.text_value("Name"), Some("Ada"));
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(CTRL_S)), Action::Submit);
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Enter), Action::Redraw, "Enter: next row");
    }

    /// Erasing in the middle keeps a file-name field's promise, as typing does: erasing the `a` of
    /// `a.toml` would leave a hidden file's name, so it is refused. A name handed over already
    /// breaking the rule is the caller's, and stays editable.
    #[test]
    fn erasing_cannot_make_a_file_name_what_it_could_not_be_typed() {
        let mut form = Form::new().file_name("Name", "a.toml");
        let rows = focusables(&form);
        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::Home);
        apply(&mut form, &rows, &mut focus, Key::ArrowRight);
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Backspace), Action::Ignored);
        assert_eq!(form.text_value("Name"), Some("a.toml"), "the dot would lead");
        apply(&mut form, &rows, &mut focus, Key::Del);
        apply(&mut form, &rows, &mut focus, Key::Backspace);
        assert_eq!(form.text_value("Name"), Some("toml"), "with the dot gone first, it may go");
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char('-')), Action::Ignored, "nor typed first");

        let mut handed = Form::new().file_name("Name", ".hidden");
        edit(&mut handed, typing("x").into_iter().chain([Key::Home, Key::Del]));
        assert_eq!(handed.text_value("Name"), Some("hiddenx"), "edited back inside the rules");
    }

    /// A number field refuses the keys no number is typed with, and objects to a whole that is no
    /// number in its range: the value is drawn red, the objection names the field under the dim
    /// Submit, and neither Enter on it nor Ctrl+S goes — until the value is put right.
    #[test]
    fn a_number_out_of_its_range_is_drawn_red_and_blocks_submit() {
        let mut form = Form::new().number("Month", "", 1..=12);
        edit(&mut form, typing("1a-3"));
        assert_eq!(form.text_value("Month"), Some("13"), "the letter and the minus refused");
        let rows = focusables(&form);
        let mut focus = rows.len() - 1;
        // Unstripped, and built as the drawing builds it, so it asserts under colour on or off.
        let submit = focus;
        let field = |form: &Form| render(form, &rows, submit, 200, &[], &Opened::of(form))[0].clone();
        assert_eq!(field(&form), format!("  Month: {}", _style("13▏").red()));
        let lines = drawn(&form);
        assert_eq!(lines[3], "  ✗ Month takes a whole number from 1 to 12", "{lines:#?}");
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Enter), Action::Ignored);
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(CTRL_S)), Action::Ignored);

        edit(&mut form, [Key::Backspace, Key::Char('2')]);
        assert_eq!(field(&form), "  Month: 12▏", "no longer red");
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(CTRL_S)), Action::Submit);
    }

    /// A date is typed over the way any text is — erase a digit, type its replacement — though
    /// the field in between is no date: the shape is the objection's to judge, not the keys'. A
    /// separator types as the one the format writes there, and as nothing past its end.
    #[test]
    fn a_date_is_typed_over_through_a_value_that_is_no_date() {
        let mut form = Form::new().date("Due", "2025-12-04", "YYYY-MM-DD");
        edit(&mut form, [Key::Home, Key::ArrowRight, Key::ArrowRight, Key::ArrowRight, Key::ArrowRight]);
        edit(&mut form, [Key::Backspace]);
        assert_eq!(form.text_value("Due"), Some("202-12-04"), "erased, though no date");
        assert_eq!(form.objections(), ["Due takes a date written YYYY-MM-DD"]);
        edit(&mut form, [Key::Char('6')]);
        assert_eq!((form.text_value("Due"), form.objections().len()), (Some("2026-12-04"), 0));
        edit(&mut form, [Key::End, Key::Char('/')]);
        assert_eq!(form.text_value("Due"), Some("2026-12-04"), "nothing past the format's end");

        let mut form = Form::new().date("Due", "", "DD/MM/YY");
        edit(&mut form, typing("04-12.26"));
        assert_eq!(form.text_value("Due"), Some("04/12/26"), "each separator as the format's");
    }

    /// A date field's header says the format its date is written in, and the fields it stands
    /// with line their values up under the whole header.
    #[test]
    fn a_date_field_s_header_shows_its_format() {
        let form = Form::new().date("Due", "", "DD/MM/YY").text("Name", "");
        assert_eq!(drawn(&form)[..2], ["  Due (DD/MM/YY): ▏", "  Name:           ▏"]);
    }

    /// A field without a label stands flush, as a group or a rows item without one does: no colon
    /// where a name would be, and no padding to a neighbour's. A date's still says its format.
    #[test]
    fn a_field_without_a_label_stands_flush() {
        let form = Form::new()
            .text("", "Main St 1")
            .stepper("", &["S", "M"], "M")
            .stepper("", &["only"], "only")
            .date("", "", "DD/MM/YY");
        assert_eq!(drawn(&form)[..4], ["  Main St 1▏", "  ◂ M ▸", "    only", "  (DD/MM/YY): ▏"]);
    }

    /// A secret is drawn as one `•` per character, the caret among them where it stands, and
    /// answers the text itself. Its words are not drawn, so Ctrl+←/→ do not stop at them — they go
    /// to the ends, where in a plain field they would stop at `cd`.
    #[test]
    fn a_secret_is_drawn_as_dots_and_answers_its_text() {
        let mut form = Form::new().secret("Key", "");
        edit(&mut form, typing("ab cd"));
        assert_eq!(drawn(&form)[0], "  Key: •••••▏");
        edit(&mut form, [Key::ArrowLeft, Key::ArrowLeft]);
        assert_eq!(drawn_on(&form, 0)[0], "▸ Key: •••▏••", "the caret among the dots");
        assert_eq!(form.answers_toml(), "Key = \"ab cd\"\n");

        edit(&mut form, [sent(CTRL_LEFT), Key::Char('<'), sent(CTRL_RIGHT), Key::Char('>')]);
        assert_eq!(form.text_value("Key"), Some("<ab cd>"), "to either end, past the space");
        let mut plain = Form::new().text("Key", "ab cd");
        edit(&mut plain, [sent(CTRL_LEFT), Key::Char('<')]);
        assert_eq!(plain.text_value("Key"), Some("ab <cd"), "where a plain field stops");
    }

    /// The caller's objections are drawn with the form's own, after them, and dim Submit as they
    /// do; a repaint without any draws the button live.
    #[test]
    fn a_caller_s_objections_are_drawn_with_the_form_s_own() {
        let form = Form::new().number("Month", "13", 1..=12).text("Topic", "");
        let rows = focusables(&form);
        let shown = |raised: &[String]| -> Vec<String> {
            let frame = compose(&form, &rows, 0, 80, &[], raised, &Opened::of(&form));
            frame.lines.iter().map(|line| console::strip_ansi_codes(line).trim_end().to_string()).collect()
        };
        let lines = shown(&["a topic needs a name".to_string()]);
        let at = lines.iter().position(|line| line.contains('✗')).expect("objections");
        assert_eq!(
            lines[at..at + 2],
            ["  ✗ Month takes a whole number from 1 to 12", "  ✗ a topic needs a name"]
        );
        let frame = compose(&form, &rows, 0, 80, &[], &["a topic needs a name".into()], &Opened::of(&form));
        assert!(frame.lines.contains(&format!("  {}", _style("[ Submit ]").dim())), "dim");
    }

    /// A Submit the caller objects to does not submit, as one the form objects to does not — but it
    /// repaints, so the objection it was refused for is on screen even if it is news since the last
    /// frame. Every other action passes untouched, without asking the caller at all.
    #[test]
    fn a_caller_s_objection_turns_submit_into_a_repaint() {
        let form = Form::new().text("Topic", "");
        let mut asked = 0;
        let mut object = |_: &Form| {
            asked += 1;
            vec!["a topic needs a name".to_string()]
        };
        assert_eq!(_vetted(Action::Submit, &form, &mut object), Action::Redraw);
        assert_eq!(_vetted(Action::Redraw, &form, &mut object), Action::Redraw);
        assert_eq!(_vetted(Action::Ignored, &form, &mut object), Action::Ignored);
        assert_eq!(_vetted(Action::Cancel, &form, &mut object), Action::Cancel);
        assert_eq!(asked, 1, "asked at the submit alone");
        assert_eq!(_vetted(Action::Submit, &form, &mut |_| Vec::new()), Action::Submit);
    }

    /// A rows item fixture: two errands, and a field after them to leave the list for.
    fn errands() -> Form {
        Form::new().rows("Errands", ["post office", "bank"]).text("Note", "")
    }

    /// `keys` pressed in turn from row `row` of the first rows item, each against the rows as they
    /// stand — rows come and go under these keys, as they would in a run — and where the cursor
    /// ended.
    fn on_row(form: &mut Form, row: usize, keys: impl IntoIterator<Item = Key>) -> Focus {
        let start = Focus::Row { item: 0, row };
        let mut focus = focusables(form).iter().position(|at| *at == start).expect("the row");
        for key in keys {
            let rows = focusables(form);
            apply(form, &rows, &mut focus, key);
        }
        focusables(form)[focus]
    }

    /// A rows item is lines of text under its label, each a stop for the cursor and edited as a
    /// text field is, its caret drawn as a field's is. The answers are the rows as they stand.
    #[test]
    fn rows_are_lines_of_text_edited_in_place() {
        let mut form = errands();
        assert_eq!(
            drawn(&form)[..5],
            ["Errands:", "  post office▏", "  bank▏", "  Note: ▏", ""],
            "{:#?}",
            drawn(&form)
        );
        let at = on_row(&mut form, 1, [Key::Home, Key::Char('>'), Key::Char(' '), Key::ArrowDown]);
        assert_eq!(at, Focus::Text { item: 1 }, "↓ leaves the last row as any row");
        assert_eq!(form.row_values("Errands"), ["post office", "> bank"], "space types, Home is the start");
        assert_eq!(form.answers_toml(), "Errands = [\"post office\", \"> bank\"]\nNote = \"\"\n");
    }

    /// Ctrl+N opens a blank row below the cursor's and moves to it; Ctrl+D deletes the cursor's
    /// row, the cursor staying put — on the row that took its place. The last row left is blanked
    /// rather than deleted: there is always a row to type in.
    #[test]
    fn ctrl_n_opens_a_row_below_and_ctrl_d_deletes_one() {
        let mut form = errands();
        let at = on_row(&mut form, 0, [Key::Char(CTRL_N)].into_iter().chain(typing("gym")));
        assert_eq!(at, Focus::Row { item: 0, row: 1 }, "on the row it opened");
        assert_eq!(form.row_values("Errands"), ["post office", "gym", "bank"]);
        let at = on_row(&mut form, 1, [Key::Char(CTRL_D)]);
        assert_eq!(at, Focus::Row { item: 0, row: 1 }, "on the row that took its place");
        assert_eq!(form.row_values("Errands"), ["post office", "bank"]);
        let at = on_row(&mut form, 1, [Key::Char(CTRL_D), Key::Char(CTRL_D), Key::Char(CTRL_D)]);
        assert_eq!(at, Focus::Row { item: 0, row: 0 }, "the last one deleted, the cursor on the one before");
        let Item::Rows { rows, .. } = &form.items[0] else { panic!("rows") };
        assert_eq!(rows, &[String::new()], "one blank row left, which answers nothing");
        assert_eq!(drawn(&form)[1], "  ▏");
    }

    /// Alt+↑ and Alt+↓ move the cursor's row past its neighbour, and the cursor goes with it —
    /// whichever way the terminal sends Alt. At the end it would move past, nothing happens.
    #[test]
    fn alt_arrows_move_a_row_and_the_cursor_goes_with_it() {
        let mut form = Form::new().rows("Errands", ["post office", "bank", "gym"]);
        let at = on_row(&mut form, 0, [sent("[1;3B"), sent("[1;3B")]);
        assert_eq!(at, Focus::Row { item: 0, row: 2 }, "with the row it moved");
        assert_eq!(form.row_values("Errands"), ["bank", "gym", "post office"]);
        let rows = focusables(&form);
        let mut focus = 2;
        assert_eq!(apply(&mut form, &rows, &mut focus, sent("[1;3B")), Action::Ignored, "already last");
        let at = on_row(&mut form, 2, [sent("\u{1b}[A")]);
        assert_eq!(at, Focus::Row { item: 0, row: 1 }, "Alt sent as an escape of its own");
        assert_eq!(form.row_values("Errands"), ["bank", "post office", "gym"]);
        let (rows, mut focus) = (focusables(&form), 0);
        assert_eq!(apply(&mut form, &rows, &mut focus, sent("\u{1b}[A")), Action::Ignored, "already first");
    }

    /// Ctrl+Z takes back the latest step in the item, one per press: a row opened, deleted or
    /// moved, or a row's typing — which is one step however many keys it took, even with the caret
    /// moved in between. The cursor goes back to the row the step was taken on. With nothing left
    /// to take back, nothing happens.
    #[test]
    fn ctrl_z_takes_back_one_step_and_a_row_s_typing_is_one() {
        let mut form = errands();
        on_row(&mut form, 1, typing("s").into_iter().chain([Key::Home]).chain(typing("big ")));
        on_row(&mut form, 0, [Key::Char(CTRL_N)].into_iter().chain(typing("gym")));
        on_row(&mut form, 0, [sent("[1;3B")]);
        assert_eq!(form.row_values("Errands"), ["gym", "post office", "big banks"]);

        let undone = |form: &mut Form| {
            let at = on_row(form, 0, [Key::Char(CTRL_Z)]);
            (at, form.row_values("Errands").join(" | "))
        };
        let row = |row| Focus::Row { item: 0, row };
        assert_eq!(undone(&mut form), (row(0), "post office | gym | big banks".into()), "the move");
        assert_eq!(undone(&mut form), (row(1), "post office | big banks".into()), "the typing in the new row");
        assert_eq!(undone(&mut form), (row(0), "post office | big banks".into()), "the new row itself");
        let Item::Rows { rows, .. } = &form.items[0] else { panic!("rows") };
        assert_eq!(rows.len(), 2, "gone, not blank");
        assert_eq!(undone(&mut form), (row(1), "post office | bank".into()), "both edits of a row, as one");
        assert!(form.undo.is_empty());
        let rows = focusables(&form);
        let mut focus = 0;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(CTRL_Z)), Action::Ignored, "nothing left");
    }

    /// Each rows item takes back its own steps: Ctrl+Z in one leaves the other's alone, however
    /// they were taken in between.
    #[test]
    fn each_rows_item_takes_back_its_own_steps() {
        let mut form = Form::new().rows("Errands", ["bank"]).rows("Calls", ["mum"]);
        let rows = focusables(&form);
        let (mut errands, mut calls) = (0, 1);
        apply(&mut form, &rows, &mut errands, Key::Char('!'));
        apply(&mut form, &rows, &mut calls, Key::Char('?'));
        apply(&mut form, &rows, &mut errands, Key::Char(CTRL_Z));
        assert_eq!((form.row_values("Errands"), form.row_values("Calls")), (vec!["bank"], vec!["mum?"]));
    }

    /// The caret goes with the cursor from row to row, keeping its column as near as the next
    /// row's length allows; a row keeps none once left. Alt+↑/↓ take it along with the row, and any
    /// other step that changes the rows puts it back at the end.
    #[test]
    fn a_row_s_caret_goes_with_the_cursor_to_the_next_row() {
        let mut form = errands().rows("More", ["x"]);
        on_row(&mut form, 0, [Key::Home, Key::ArrowRight, Key::ArrowRight]);
        let row = |form: &Form, at: usize| drawn_on(form, at)[at + 1].clone();
        assert_eq!(row(&form, 0), "▸ po▏st office");
        on_row(&mut form, 0, [Key::ArrowDown]);
        assert_eq!(row(&form, 1), "▸ ba▏nk", "the same column");
        assert_eq!(row(&form, 0), "▸ post office▏", "and none kept where it was");
        on_row(&mut form, 1, [Key::End, Key::ArrowLeft, Key::ArrowUp]);
        assert_eq!(row(&form, 0), "▸ pos▏t office");
        on_row(&mut form, 0, [Key::End, Key::ArrowLeft, Key::ArrowDown]);
        assert_eq!(row(&form, 1), "▸ bank▏", "no further than the row's end");
        on_row(&mut form, 1, [Key::Home, Key::ArrowDown, Key::ArrowUp]);
        assert_eq!(row(&form, 1), "▸ bank▏", "and none kept once the cursor leaves the list");

        on_row(&mut form, 1, [Key::Home, Key::ArrowRight, sent("[1;3A")]);
        assert_eq!((form.row_values("Errands"), row(&form, 0)), (vec!["bank", "post office"], "▸ b▏ank".into()));
        on_row(&mut form, 0, [Key::Char(CTRL_N), Key::ArrowUp]);
        assert_eq!(row(&form, 0), "▸ bank▏", "a new row: back at the end");
    }

    /// A rows item answers its written rows, present even when there are none — "none" is an
    /// answer, as for a checkbox group. A blank row is where a row was opened and never written:
    /// no answer, spaces or not. An item opened with no rows at all is drawn with one blank.
    #[test]
    fn a_blank_row_is_no_answer() {
        let form = Form::new()
            .rows("Errands", ["post office", "", "   ", "bank"])
            .rows("Calls", Vec::<String>::new());
        assert_eq!(form.row_values("Errands"), ["post office", "bank"]);
        assert_eq!(form.answers_toml(), "Calls = []\nErrands = [\"post office\", \"bank\"]\n");
        assert_eq!(drawn(&form)[5..7], ["Calls:", "  ▏"], "{:#?}", drawn(&form));
        assert!(form.row_values("Nowhere").is_empty());
    }

    /// The keys that shape a list are listed on a form with rows, and on no other.
    #[test]
    fn the_rows_keys_are_listed_only_where_there_are_rows() {
        let keys = |form: &Form| drawn(form).last().cloned().unwrap_or_default();
        let rows = keys(&errands());
        for hint in ["ctrl+n new row", "ctrl+d delete row", "alt+↑/↓ move row", "ctrl+z undo"] {
            assert!(rows.contains(hint), "{hint:?} in {rows:?}");
        }
        assert!(!keys(&Form::new().text("Note", "")).contains("row"));
    }

    /// An escape sequence `console` read only the start of is drained to its end — and no further.
    /// Alt+↑'s `3A` would otherwise type into a text field, F1's `P` too, and a mouse report its
    /// numbers. A key typed after one stays where it is, for the next read; a sequence cut short is
    /// not waited for.
    #[test]
    fn an_escape_sequence_is_read_whole_and_no_further() {
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        // A socket for the terminal: what decides is what is waiting, and a socket has it waiting
        // the moment it is written — a pty's other side gets it a moment later.
        let finish = |read: &str, waiting: &str| -> (String, String) {
            let (mut terminal, mut form_side) = std::os::unix::net::UnixStream::pair().expect("a pair");
            terminal.write_all(waiting.as_bytes()).expect("written");
            let whole = _finish_escape(form_side.as_raw_fd(), read.chars().collect());
            drop(terminal);
            let mut left = String::new();
            form_side.read_to_string(&mut left).expect("the rest");
            (whole.into_iter().collect(), left)
        };
        let pair = |whole: &str, left: &str| (whole.to_owned(), left.to_owned());
        assert_eq!(finish("[1;", "3Ax"), pair("[1;3A", "x"), "Alt+↑, then x typed");
        assert_eq!(finish("[1;", "5Dx"), pair(CTRL_LEFT, "x"), "Ctrl+←");
        assert_eq!(finish("[15", "~x"), pair("[15~", "x"), "F5");
        assert_eq!(finish("O", "Px"), pair("OP", "x"), "F1: a function key's, one more");
        assert_eq!(finish("[<6", "5;12;7Mx"), pair("[<65;12;7M", "x"), "a wheel turn");
        assert_eq!(finish("\u{1b}", "[Ax"), pair("\u{1b}[A", "x"), "Alt+↑ sent as two escapes");
        assert_eq!(finish("x", "y"), pair("x", "y"), "Alt+x is whole already");
        assert_eq!(finish("[1;", ""), pair("[1;", ""), "cut short: dropped, not waited for");
    }

    /// The raw-mode regression, pinned at the OS level with a real pty pair. The bug: the form
    /// idled OUTSIDE `console`'s per-read raw window, so between keys the terminal sat cooked —
    /// arrows echoed as `^[[B` instead of acting, and canonical buffering held every byte back
    /// until Enter, leaving the form deaf. Scripted-input tests missed it because their bytes
    /// arrive pre-buffered with newlines. This asserts the mechanism directly: [`RawMode`] must
    /// clear ECHO and ICANON (and restore them on drop), and a newline-less byte must become
    /// pollable — which cooked mode refuses.
    #[test]
    fn raw_mode_disables_echo_and_line_buffering_and_restores_on_drop() {
        let (master, follower) = pty_pair();
        // SAFETY: reading termios state of a fd this test owns.
        let cooked = unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(follower, &mut t), 0, "the pty must answer tcgetattr");
            t
        };
        assert!(cooked.c_lflag & libc::ECHO != 0, "a fresh pty echoes — that IS the hazard");
        assert!(cooked.c_lflag & libc::ICANON != 0, "and buffers lines — the other half of it");

        {
            let _raw = RawMode::engage(follower).expect("engaging raw mode");
            // SAFETY: as above.
            let raw = unsafe {
                let mut t: libc::termios = std::mem::zeroed();
                libc::tcgetattr(follower, &mut t);
                t
            };
            assert_eq!(raw.c_lflag & libc::ECHO, 0, "no echo while the form runs");
            assert_eq!(raw.c_lflag & libc::ICANON, 0, "no line buffering while the form runs");

            // The deafness half: a byte with NO newline must wake a poll under raw mode.
            // SAFETY: writing one byte to the master side this test owns.
            unsafe {
                assert_eq!(libc::write(master, b" ".as_ptr().cast(), 1), 1);
            }
            let mut watch = libc::pollfd { fd: follower, events: libc::POLLIN, revents: 0 };
            // SAFETY: polling a fd this test owns, bounded timeout.
            let ready = unsafe { libc::poll(&mut watch, 1, 500) };
            assert_eq!(ready, 1, "a lone keypress must be readable immediately under raw mode");
            assert!(watch.revents & libc::POLLIN != 0);
            // Drain it so the restore below starts clean.
            let mut sink = [0u8; 8];
            // SAFETY: reading from a fd this test owns into a stack buffer.
            unsafe { libc::read(follower, sink.as_mut_ptr().cast(), sink.len()) };
        }

        // SAFETY: as above.
        let restored = unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(follower, &mut t);
            t
        };
        assert!(restored.c_lflag & libc::ECHO != 0, "dropping the guard must restore echo");
        assert!(restored.c_lflag & libc::ICANON != 0, "and line buffering");
        // SAFETY: closing fds this test opened.
        unsafe {
            libc::close(master);
            libc::close(follower);
        }
    }

    /// A pty pair for the raw-mode tests — the follower side is a genuine terminal, which is the
    /// whole point: these behaviours don't exist on pipes.
    fn pty_pair() -> (std::os::fd::RawFd, std::os::fd::RawFd) {
        let (mut master, mut follower) = (0, 0);
        // SAFETY: openpty writes the two fds it creates; null window-size/termios take defaults.
        let ok = unsafe {
            libc::openpty(
                &mut master,
                &mut follower,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(ok, 0, "openpty must succeed for these tests to mean anything");
        (master, follower)
    }

    /// Ctrl+A (which a classic terminal delivers as the same byte console maps to Home) ticks
    /// every checkbox; when everything is already ticked, it unticks everything. Radios and
    /// text stay untouched, and a form with no checkboxes ignores it entirely. In a text field it
    /// is Home, and takes the caret to the start instead.
    #[test]
    fn ctrl_a_toggles_all_checkboxes_and_only_checkboxes() {
        let mut form = form();
        let rows = focusables(&form);
        let mut focus = 4; // a TEXT field, where Ctrl+A is Home: no box moves
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Home), Action::Ignored, "empty: nowhere to go");
        assert!(form.checked("Tops").is_empty(), "the caret's key, not the form's");
        let mut focus = 2; // from a radio, the toggle is form-wide
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Home), Action::Redraw);
        assert_eq!(form.checked("Tops"), ["a", "b"], "everything ticked at once");
        assert_eq!(form.chosen("Size"), None, "radios are not an 'all' kind of question");
        apply(&mut form, &rows, &mut focus, Key::Home);
        assert!(form.checked("Tops").is_empty(), "all-on toggles to all-off");
        // Partially ticked → Ctrl+A completes the set rather than clearing it.
        let Item::Checkboxes { options, .. } = &mut form.items[1] else { panic!() };
        options[0].checked = true;
        apply(&mut form, &rows, &mut focus, Key::Home);
        assert_eq!(form.checked("Tops"), ["a", "b"], "partial → filled, not cleared");

        let mut no_boxes = Form::new().text("Name", "");
        let rows = focusables(&no_boxes);
        let mut focus = 0;
        assert_eq!(apply(&mut no_boxes, &rows, &mut focus, Key::Home), Action::Ignored);
    }

    /// `console`'s stdout colour switch, put back on the way out.
    ///
    /// It is a process-wide static shared by every test in this binary, so a test that sets it and
    /// walks away has set it for everything after. Restoring on `Drop` rather than at the end of
    /// the test keeps that true when an assertion fails.
    struct StdoutGate(bool);

    impl StdoutGate {
        fn set(on: bool) -> Self {
            let restore = Self(console::colors_enabled());
            console::set_colors_enabled(on);
            restore
        }
    }

    impl Drop for StdoutGate {
        fn drop(&mut self) {
            console::set_colors_enabled(self.0);
        }
    }

    /// The form draws on stderr, so its styling has to follow stderr — not stdout, which is the
    /// stream `console` asks about by default and the one the README's `… > answers.toml`
    /// redirects to a file. Getting this wrong renders the form with no styling at all under its
    /// own documented usage, and not only no colour: attributes share that gate, so the bold title
    /// and every dimmed line go with it.
    ///
    /// ONLY THE STDOUT GATE IS TOUCHED, and that is what keeps this test honest beside the others.
    /// Both gates are process-wide and the suite runs threaded, so flipping the STDERR one would
    /// change what every concurrently-running drawing test sees between building its frame and
    /// building its expectation — which is a real race, observed as roughly two runs in three
    /// failing before this was written this way. Since every style in the crate now goes through
    /// [`_style`] and is therefore stderr-bound, nothing else reads the stdout gate at all.
    ///
    /// The first assertion is the whole claim, and it is phrased against whatever the stderr gate
    /// happens to say rather than against `true`, so it holds under `CLICOLOR_FORCE=1` as well.
    /// The second is the control: it shows a bare style really does answer to the stdout gate, so
    /// the first is not passing for want of anything to compare.
    #[test]
    fn styling_follows_stderr_and_not_a_redirected_stdout() {
        let _stdout = StdoutGate::set(true);

        let ours = _style("x").bold().to_string();
        assert_eq!(
            ours.contains('\x1b'),
            console::colors_enabled_stderr(),
            "the form's styling must track the STDERR gate, and it drew {ours:?}"
        );
        assert!(
            console::style("x").bold().to_string().contains('\x1b'),
            "control: a bare style answers to the stdout gate, which is on"
        );
    }

    /// Coloured option text survives by default — including THROUGH the focus highlight, which
    /// must re-arm its reverse-video after every embedded reset instead of dying at the first
    /// one. `scrub_colors` is the opt-out.
    #[test]
    fn coloured_options_survive_focus_and_scrub_on_request() {
        let glow = "kill \x1b[30;41mfirefox\x1b[0m now";
        let coloured = Form::new().checkboxes("Pick", &[glow]);
        let rows = focusables(&coloured);
        let lines = render(&coloured, &rows, 0, 200, &[], &Opened::of(&coloured));
        let focused = lines.iter().find(|l| l.contains("firefox")).unwrap();
        assert!(focused.contains("\x1b[30;41m"), "the caller's colours are kept: {focused:?}");
        assert!(
            focused.contains("\x1b[0m\x1b[7m"),
            "every embedded reset re-arms the focus reverse: {focused:?}"
        );
        let scrubbed = Form::new().checkboxes("Pick", &[glow]).scrub_colors();
        let rows = focusables(&scrubbed);
        let lines = render(&scrubbed, &rows, 0, 200, &[], &Opened::of(&scrubbed));
        let row = lines.iter().find(|l| l.contains("firefox")).unwrap();
        assert!(!row.contains("30;41"), "scrubbed means gone: {row:?}");
    }

    /// The same guarantee as above, on the OTHER path that draws a focus bar.
    ///
    /// A section heading renders through [`_fold_lines`], not through the row closure the test
    /// above exercises — and for a while that site did not re-arm, so a coloured heading's
    /// highlight died at the first embedded reset while the option path was fully covered. The
    /// invariant was tested only on the path that already satisfied it, which is why nothing
    /// caught it. Both paths now, so neither can drift alone.
    #[test]
    fn a_coloured_section_heading_survives_focus_too() {
        let glow = "\x1b[30;41mdev\x1b[0m tools";
        let mut form = Form::new().checkboxes("packages", &["git", "jq"]).collapsible();
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].heading = Some(glow.into());

        let rows = focusables(&form);
        let at = rows
            .iter()
            .position(|row| matches!(row, Focus::Section { .. }))
            .expect("a collapsible form has a section row");
        let lines = render(&form, &rows, at, 200, &[], &Opened::of(&form));
        let focused = lines.iter().find(|l| l.contains("tools")).expect("the heading is drawn");

        assert!(focused.contains("\x1b[7m"), "the heading carries the focus bar: {focused:?}");
        assert!(
            focused.contains("\x1b[0m\x1b[7m"),
            "every embedded reset re-arms the focus reverse: {focused:?}"
        );
    }

    /// Junk input — unknown escapes, letters over checkboxes — must change nothing AND paint
    /// nothing. A terminal with mouse-tracking left on streams events at every pointer move;
    /// repainting per event is how a form ends up burning CPU like a game.
    #[test]
    fn junk_input_is_ignored_not_repainted() {
        let mut form = form();
        let rows = focusables(&form);
        let mut focus = 0; // a checkbox row
        let before = form.clone();
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char('q')), Action::Ignored);
        assert_eq!(
            apply(&mut form, &rows, &mut focus, Key::UnknownEscSeq(vec!['<', '3', '5'])),
            Action::Ignored,
            "mouse-tracking noise"
        );
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Backspace), Action::Ignored);
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::PageUp), Action::Ignored);
        assert_eq!(form, before, "ignored means untouched");
        assert_eq!(focus, 0, "and unmoved");
        // The same keys over a text field are real input, not junk.
        focus = 4;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char('q')), Action::Redraw);
    }

    /// With `mirror_duplicates`, one entry shown under two headings is ONE entry: ticking it
    /// anywhere ticks it everywhere, and unticking likewise — a thing cannot be both doomed
    /// and spared. Without the flag, same-worded options stay independent.
    #[test]
    fn mirrored_duplicates_tick_and_untick_together() {
        let mut form = Form::new()
            .checkboxes("Top CPU", &["proc-a", "proc-b"])
            .checkboxes("Top memory", &["proc-b", "proc-c"])
            .mirror_duplicates();
        let rows = focusables(&form);
        let mut focus = 1; // "proc-b" in the CPU group
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert_eq!(form.checked("Top CPU"), ["proc-b"]);
        assert_eq!(form.checked("Top memory"), ["proc-b"], "its twin followed");
        focus = 2; // "proc-b" in the memory group
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert!(form.checked("Top CPU").is_empty(), "unticking from the OTHER side works too");
        assert!(form.checked("Top memory").is_empty());

        let mut plain = Form::new()
            .checkboxes("A", &["same"])
            .checkboxes("B", &["same"]);
        let rows = focusables(&plain);
        let mut focus = 0;
        apply(&mut plain, &rows, &mut focus, Key::Char(' '));
        assert!(plain.checked("B").is_empty(), "without the flag, no linkage");
    }

    /// Aligned mode: comments interleaved between options share the options' column start —
    /// the comment gains the width of the `[x] ` lead-in, so a tree drawn across both row
    /// kinds keeps its columns.
    #[test]
    fn aligned_comments_share_the_options_column() {
        let anonymous_tree = |aligned: bool| {
            let mut form = Form::new()
                .comment("1  root — context")
                .checkboxes("", &["2  child — pick me"]);
            if aligned {
                form = form.aligned();
            }
            let rows = focusables(&form);
            render(&form, &rows, rows.len() - 1, 120, &[], &Opened::of(&form))
                .iter()
                .map(|l| console::strip_ansi_codes(l).into_owned())
                .collect::<Vec<_>>()
        };
        let aligned = anonymous_tree(true);
        let comment = aligned.iter().find(|l| l.contains("root")).unwrap();
        let option = aligned.iter().find(|l| l.contains("child")).unwrap();
        assert_eq!(
            comment.find('1').unwrap(),
            option.find('2').unwrap(),
            "columns line up: {comment:?} vs {option:?}"
        );
        assert!(!aligned.iter().any(|l| l.trim_end().ends_with(':')), "anonymous group: no heading line");
        let plain = anonymous_tree(false);
        let comment = plain.iter().find(|l| l.contains("root")).unwrap();
        let option = plain.iter().find(|l| l.contains("child")).unwrap();
        assert_ne!(comment.find('1'), option.find('2'), "unaligned keeps the old compact look");
    }

    #[test]
    fn enter_submits_only_on_the_submit_row_and_esc_cancels_anywhere() {
        let mut form = form();
        let rows = focusables(&form);
        let mut focus = 0;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Escape), Action::Redraw, "asks first");
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Escape), Action::Cancel);
        focus = rows.len() - 1;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Enter), Action::Submit);
    }

    #[test]
    fn the_render_shows_state_and_marks_exactly_one_focused_row() {
        let mut form = form().title("T");
        let Item::Checkboxes { options, .. } = &mut form.items[1] else { panic!() };
        options[1].checked = true;
        let Item::Radio { chosen, .. } = &mut form.items[2] else { panic!() };
        *chosen = Some(0);
        let rows = focusables(&form);
        let lines = render(&form, &rows, 0, 120, &[], &Opened::of(&form));
        let plain: Vec<String> =
            lines.iter().map(|l| console::strip_ansi_codes(l).into_owned()).collect();
        let all = plain.join("\n");
        // `b` was ticked before the snapshot was taken, so it is a fact and draws as the given glyph.
        assert!(all.contains("[■] b") && all.contains("[ ] a"), "{all}");
        assert!(all.contains("(•) S") && all.contains("( ) M"), "{all}");
        assert!(all.contains("can't touch this"), "comments render, dimmed: {all}");
        assert!(all.contains("[ Submit ]"), "{all}");
        assert_eq!(
            plain.iter().filter(|line| line.starts_with("▸")).count(),
            1,
            "one focus marker: {all}"
        );
        // No line may exceed the width it was clipped for — wrapping breaks the redraw.
        let narrow = render(&form, &rows, 0, 24, &[], &Opened::of(&form));
        for line in &narrow {
            let visible = console::measure_text_width(line);
            assert!(visible <= 24, "line of visible width {visible} would wrap: {line:?}");
        }
    }

    // ——— greying, green, and a Submit that refuses ————————————————————————

    /// Two rows, one of them ruled out by the caller.
    fn sessions(picked: bool) -> Form {
        let row = |label: &str, tag: &str, on: bool| {
            GridRow::named(label)
                .note(format!("a {tag} thing"))
                .cells(vec![if on { GridCell::set(None) } else { GridCell::open(None) }])
                .tags(&[tag])
        };
        Form::new()
            .grid("", &["apt"], vec![row("hyprland", "wayland-only", picked), row("i3", "x11-only", false)])
            .ruled_out(&[(&["wayland-only"], "this session is X11")])
    }

    /// Greyed is not hidden, and that is the whole point: the row still draws, so a reader can
    /// see the choice exists and that something outside the form puts it out of reach. What it
    /// loses is the cursor — there is no focus row for it, which IS the "not yours to change".
    #[test]
    fn an_incompatible_row_still_draws_but_no_key_can_reach_it() {
        let form = sessions(false);
        let rows = focusables(&form);
        assert!(
            !rows.contains(&Focus::Cell { item: 0, row: 0, column: 0 }),
            "the wayland row has no cell to land on: {rows:?}"
        );
        assert!(rows.contains(&Focus::Cell { item: 0, row: 1, column: 0 }), "the X11 one does");

        let drawn = render(&form, &rows, 0, 100, &[], &Opened::of(&form));
        let flat = drawn.join("\n");
        assert!(flat.contains("hyprland"), "still on screen, greyed rather than gone");
        assert!(flat.contains("i3"));
    }

    /// An incompatibility earns a filter box, and it is a different offer from every other box
    /// in the block: not "do you want these" but "shall I stop showing you these". Safe to offer
    /// precisely because it can only ever hide rows that were already out of reach.
    ///
    /// It also explains the greying. A dim row with no reason is a puzzle; a dim row plus a box
    /// naming what is wrong with it is a sentence, which is why the rule carries one label and
    /// not two.
    #[test]
    fn an_incompatibility_gets_a_box_that_hides_only_what_was_already_locked() {
        let mut form = sessions(false);
        assert_eq!(
            form.filter_boxes().map(|rule| rule.label.as_str()).collect::<Vec<_>>(),
            ["this session is X11"],
            "no filters were offered, so the block is the incompatibility alone"
        );

        let shown = |form: &Form| {
            let rows = focusables(form);
            let flat = render(form, &rows, 0, 100, &[], &Opened::of(form)).join("\n");
            (flat.contains("hyprland"), flat.contains("i3"))
        };
        assert_eq!(shown(&form), (true, true), "both draw, one of them greyed");

        // Clear the box, the way a user would: find its row and press space.
        let rows = focusables(&form);
        let at = rows.iter().position(|row| matches!(row, Focus::Filter { .. })).expect("a box");
        let mut focus = at;
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert!(form.excluded.contains("this session is X11"));
        assert_eq!(shown(&form), (false, true), "the unrunnable row is gone; the other is not");

        // And back — nothing was withdrawn, only put away.
        let rows = focusables(&form);
        apply(&mut form, &rows, &mut focus, Key::Char(' '));
        assert_eq!(shown(&form), (true, true));
    }

    /// The requirement machinery through a CHECKBOX group — everything else exercises grids, and
    /// an untested second path is where the two quietly diverge. Same contract end to end: the
    /// demand appears when the dependent is ticked, the supplier goes green, Submit refuses, and
    /// picking the supplier settles all three.
    #[test]
    fn a_checkbox_requirement_points_blocks_and_settles_like_a_grid_one() {
        let mut form = Form::new().checkboxes("players", &["ncmpcpp", "mpd", "mpv"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!("boxes") };
        options[0].requires = vec!["audio-backend".into()];
        options[1].tags = vec!["audio-backend".into()];

        assert!(form.objections().is_empty(), "nothing ticked, nothing owed");
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!("boxes") };
        options[0].checked = true;
        assert_eq!(form.unmet(), ["audio-backend"]);
        assert!(form.wanted_at(0, 1) && !form.wanted_at(0, 2), "mpd would answer; mpv would not");

        // The pointing is drawn: the supplier's row takes the green, its neighbours do not.
        let rows = focusables(&form);
        let drawn = render(&form, &rows, 0, 100, &[], &Opened::of(&form));
        let row = |want: &str| {
            drawn
                .iter()
                .find(|line| console::strip_ansi_codes(line).contains(want))
                .expect("drawn")
                .clone()
        };
        assert_eq!(
            row("mpd"),
            format!("  {}", _style("[ ] mpd").color256(WANTED_GREEN)),
            "the supplier, green"
        );
        assert_eq!(row("mpv"), "  [ ] mpv", "a bystander, plain");

        // Refused at the button, settled by the pick, exactly as the grid path is.
        let submit = rows.iter().position(|row| *row == Focus::Submit).expect("a submit row");
        let mut focus = submit;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Enter), Action::Ignored);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!("boxes") };
        options[1].checked = true;
        assert!(form.objections().is_empty());
        assert!(!form.wanted_at(0, 1), "picked, so the form stops pointing");
        let mut focus = submit;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Enter), Action::Submit);
    }

    /// Select-all reaches exactly the boxes the cursor could: a rule-greyed option is skipped in
    /// BOTH directions — it neither gains a tick nor decides whether "all on" is already true.
    /// Before this held, Ctrl+A could tick a box no key could reach to untick.
    #[test]
    fn select_all_cannot_touch_what_the_machine_ruled_out() {
        let mut form = Form::new()
            .checkboxes("apps", &["i3", "hyprland"])
            .ruled_out(&[(&["wayland-only"], "this session is X11")]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!("boxes") };
        options[1].tags = vec!["wayland-only".into()];

        let rows = focusables(&form);
        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::Home);
        let Item::Checkboxes { options, .. } = &form.items[0] else { panic!("boxes") };
        assert!(options[0].checked, "select-all ticked what it could");
        assert!(!options[1].checked, "and left the ruled-out box exactly as it stood");

        // The greyed box must not count towards "everything is on", or the second press would
        // read one un-tickable hold-out as "not all on yet" and refuse to ever toggle off.
        apply(&mut form, &rows, &mut focus, Key::Home);
        let Item::Checkboxes { options, .. } = &form.items[0] else { panic!("boxes") };
        assert!(!options[0].checked, "the second press toggles all OFF, greyed box or no");
    }

    /// Mirroring moves twins the user could have moved themselves, and nothing else: a
    /// rule-greyed twin is as locked as a disabled one always was.
    #[test]
    fn mirroring_skips_a_twin_the_machine_ruled_out() {
        let mut form = Form::new()
            .checkboxes("by cpu", &["wayvnc"])
            .checkboxes("by memory", &["wayvnc"])
            .mirror_duplicates()
            .ruled_out(&[(&["wayland-only"], "this session is X11")]);
        let Item::Checkboxes { options, .. } = &mut form.items[1] else { panic!("boxes") };
        options[0].tags = vec!["wayland-only".into()];

        // Tick the live twin, the way a user would: find its row and press space.
        let rows = focusables(&form);
        let here = Focus::Option { item: 0, option: 0 };
        let mut focus = rows.iter().position(|row| *row == here).expect("a live row");
        apply(&mut form, &rows, &mut focus, Key::Char(' '));

        let Item::Checkboxes { options, .. } = &form.items[0] else { panic!("boxes") };
        assert!(options[0].checked, "the row that was pressed");
        let Item::Checkboxes { options, .. } = &form.items[1] else { panic!("boxes") };
        assert!(!options[0].checked, "its ruled-out twin stays put — not yours from any angle");
    }

    /// A ticked incompatible row keeps its tick. Someone who installed a Wayland thing and then
    /// logged into X11 has it installed, and a form that quietly cleared the box would be
    /// reporting a removal nobody asked for.
    #[test]
    fn greying_a_row_does_not_touch_what_it_already_says() {
        let form = sessions(true);
        assert!(form.chosen_at(0, 0), "the tick is a fact the caller established, not an offer");
        assert!(form.objections().is_empty(), "and greying alone blocks nothing");
    }

    /// Enter on Submit does nothing while an objection stands, and the objections are already
    /// drawn under the button — so the press that refuses is the press that points at why.
    #[test]
    fn submit_refuses_while_an_objection_stands_and_goes_once_it_is_answered() {
        let mut form = Form::new().grid(
            "",
            &["apt"],
            vec![
                GridRow::named("ncmpcpp").cells(vec![GridCell::set(None)]).requires(&["audio-backend"]),
                GridRow::named("mpd").cells(vec![GridCell::open(None)]).tags(&["audio-backend"]),
            ],
        );
        let rows = focusables(&form);
        let submit = rows.iter().position(|row| *row == Focus::Submit).expect("a submit row");

        let mut focus = submit;
        assert_eq!(
            apply(&mut form, &rows, &mut focus, Key::Enter),
            Action::Ignored,
            "the requirement is unmet, so the button does not go"
        );

        let drawn = render(&form, &rows, submit, 100, &["mind the gap".into()], &Opened::of(&form));
        let flat: Vec<&str> = drawn.iter().map(String::as_str).collect();
        let objection = flat.iter().position(|line| line.contains('\u{2717}')).expect("an objection");
        let caution = flat.iter().position(|line| line.contains('\u{26a0}')).expect("a caution");
        assert!(
            flat[objection].contains("nothing chosen is `audio-backend`"),
            "it says what is missing: {:?}",
            flat[objection]
        );
        assert!(objection < caution, "the stronger claim comes first: {flat:?}");

        // Tick the backend and the same key goes through — nothing else changed.
        let Item::Grid { rows: grid, .. } = &mut form.items[0] else { panic!("a grid") };
        grid[1].cells[0].checked = true;
        assert!(form.objections().is_empty());
        let rows = focusables(&form);
        let mut focus = rows.iter().position(|row| *row == Focus::Submit).expect("a submit row");
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Enter), Action::Submit);
    }

    /// Green marks the rows that would ANSWER what is missing, and stops the moment one is
    /// taken. It is the form pointing, exactly as blue is — see `WANTED_GREEN`.
    ///
    /// Asserted against a `console::style` expectation rather than by hunting for an escape
    /// sequence, because colour is suppressed when stdout is not a tty and a test looking for
    /// the code would simply never fire. Built the same way the drawing builds it, so the two
    /// agree under either setting — and the LABEL in each expectation is what makes it a real
    /// assertion when colour is off.
    #[test]
    fn the_rows_that_would_answer_a_requirement_are_drawn_green() {
        let build = |backend_on: bool| {
            Form::new().grid(
                "",
                &["apt"],
                vec![
                    GridRow::named("ncmpcpp").cells(vec![GridCell::set(None)]).requires(&["audio-backend"]),
                    GridRow::named("mpd")
                        .cells(vec![if backend_on {
                            GridCell::set(None)
                        } else {
                            GridCell::open(None)
                        }])
                        .tags(&["audio-backend"]),
                ],
            )
        };
        let row = |form: &Form, want: &str| {
            let rows = focusables(form);
            render(form, &rows, 0, 100, &[], &Opened::of(form))
                .into_iter()
                .find(|line| console::strip_ansi_codes(line).contains(want))
                .expect("drawn")
        };

        let pointing = build(false);
        assert!(pointing.wanted_at(0, 1) && !pointing.wanted_at(0, 0));
        assert!(
            row(&pointing, "mpd").contains(&_style("mpd").color256(WANTED_GREEN).to_string()),
            "the row that would answer it: {:?}",
            row(&pointing, "mpd")
        );

        let answered = build(true);
        assert!(!answered.wanted_at(0, 1), "answered, so the form stops pointing");
        assert!(
            !row(&answered, "mpd").contains(&format!("\u{1b}[38;5;{WANTED_GREEN}m")),
            "and the colour goes with it"
        );
    }

    // ——— fold rows are stops, and the screen follows the cursor ————————————

    /// The bug as it was met: in a folding grid, ↑/↓ stepped from cell to cell and straight over
    /// the fold rows between them, so no key could reach one and nothing in a grid could be
    /// folded. A title is a stop now, shut or open; opening lands inside, and the `^` is skipped.
    #[test]
    fn arrows_in_a_folding_grid_stop_on_titles_and_skip_closing_lines() {
        let mut form = Form::new()
            .collapsible()
            .grid(
                "",
                &["apt"],
                vec![
                    GridRow::named("a1").heading("one").cells(vec![GridCell::open(None)]),
                    GridRow::named("a2").cells(vec![GridCell::open(None)]),
                    GridRow::named("b1").heading("two").cells(vec![GridCell::open(None)]),
                ],
            )
            .folded(0, 2);
        let rows = focusables(&form);
        let mut focus = rows.iter().position(|row| *row == Focus::Cell { item: 0, row: 1, column: 0 }).unwrap();

        apply(&mut form, &rows, &mut focus, Key::ArrowDown);
        assert_eq!(rows[focus], Focus::Section { item: 0, slot: 2, foot: false }, "the `>` of shut `two`");
        apply(&mut form, &rows, &mut focus, Key::ArrowRight);
        assert!(!form.collapsed.contains(&(0, 2)), "right opens it");
        let rows = focusables(&form);
        assert_eq!(rows[focus], Focus::Cell { item: 0, row: 2, column: 0 }, "and lands on b1, not the title");
        apply(&mut form, &rows, &mut focus, Key::ArrowUp);
        assert_eq!(rows[focus], Focus::Section { item: 0, slot: 2, foot: false }, "back onto the open title");
        apply(&mut form, &rows, &mut focus, Key::ArrowUp);
        assert_eq!(rows[focus], Focus::Cell { item: 0, row: 1, column: 0 }, "over `one`'s `^`, onto a2");
        assert!(!rows.iter().any(|row| matches!(row, Focus::Section { foot: true, .. })), "no `^` is a stop");
    }

    /// Moving between rows still lands in the nearest live column — the walk changed, the
    /// landing rule did not.
    #[test]
    fn moving_between_grid_rows_still_keeps_the_column() {
        let form = grid_form();
        let rows = focusables(&form);
        // brave's live cells are flatpak and snap; from firefox/snap, up should land on brave/snap.
        let from = rows
            .iter()
            .position(|row| *row == Focus::Cell { item: 0, row: 2, column: 2 })
            .expect("firefox via snap");
        let landed = _across_rows(&rows, from, false).expect("a row above");
        assert_eq!(rows[landed], Focus::Cell { item: 0, row: 1, column: 2 }, "same column, row above");
        // From brave/flatpak up to git, whose only live cell is apt: nearest wins.
        let from = rows
            .iter()
            .position(|row| *row == Focus::Cell { item: 0, row: 1, column: 1 })
            .expect("brave via flatpak");
        let landed = _across_rows(&rows, from, false).expect("a row above");
        assert_eq!(rows[landed], Focus::Cell { item: 0, row: 0, column: 0 });
    }

    /// A frame of thirty lines with a four-line footer, on a twelve-line screen: what shows.
    fn tall(focused: usize) -> Frame {
        Frame { lines: (0..30).map(|at| format!("line {at}")).collect(), focused, foot: 26 }
    }

    /// The footer is pinned and the body scrolls only as far as it must — still while the cursor
    /// moves inside the window, one row when it reaches an edge, and not at all while the cursor
    /// is in the footer. Never more lines than the screen has.
    #[test]
    fn the_viewport_follows_the_cursor_and_pins_the_footer() {
        let footer: Vec<String> = tall(0).lines[26..].to_vec();

        let (shown, scroll) = viewport(&tall(0), 12, 0);
        assert_eq!(shown.len(), 12);
        assert_eq!(shown[..8], tall(0).lines[..8], "the top of the body");
        assert_eq!(shown[8..], footer, "and the footer, whatever else shows");
        assert_eq!(scroll, 0);

        let (shown, scroll) = viewport(&tall(9), 12, 0);
        assert_eq!(scroll, 2, "one past the window: slid just far enough");
        assert!(shown.contains(&"line 9".to_string()) && shown[8..] == footer);

        let (_, scroll) = viewport(&tall(5), 12, 2);
        assert_eq!(scroll, 2, "inside the window: the picture holds still");
        let (_, scroll) = viewport(&tall(1), 12, 2);
        assert_eq!(scroll, 1, "above the window: slid back up");

        let (shown, scroll) = viewport(&tall(27), 12, 5);
        assert_eq!(scroll, 5, "the cursor is on Submit, and the body stays where it was");
        assert!(shown.contains(&"line 27".to_string()), "Submit is pinned, so it is on screen");

        // A remembered scroll deeper than the body allows is pulled back so no blank rows show.
        let (shown, scroll) = viewport(&tall(27), 12, 25);
        assert_eq!(scroll, 18);
        assert_eq!(shown[..8], tall(0).lines[18..26]);
    }

    /// Short terminals give up pinning rather than give up the body: below three lines of room the
    /// whole frame scrolls as one and the cursor is still on screen. A frame that fits at all is
    /// shown whole, wherever the cursor is.
    #[test]
    fn a_short_terminal_scrolls_the_whole_frame_and_a_fitting_one_never_scrolls() {
        let (shown, scroll) = viewport(&tall(15), 6, 0);
        assert_eq!(shown.len(), 6);
        assert_eq!(scroll, 10, "15 is the last line of a six-line window starting at 10");
        assert_eq!(shown, tall(0).lines[10..16], "no footer pinned: it would have been the screen");

        let (shown, scroll) = viewport(&tall(29), 40, 7);
        assert_eq!(shown, tall(0).lines, "it fits, so all of it");
        assert_eq!(scroll, 0, "and any old scroll is forgotten");
    }

    /// The two facts a frame reports beyond its lines, checked against a real drawing: the focused
    /// line is the one wearing the cursor, and the footer begins at the blank above Submit.
    #[test]
    fn a_frame_knows_its_focused_line_and_where_its_footer_starts() {
        let form = grid_form();
        let rows = focusables(&form);
        let opened = Opened::of(&form);

        let on_first = compose(&form, &rows, 0, 80, &[], &[], &opened);
        let focused = console::strip_ansi_codes(&on_first.lines[on_first.focused]).to_string();
        assert!(on_first.lines[on_first.focused].contains(FOCUS_ON));
        assert!(focused.contains("git"), "the first live cell is git's: {focused:?}");
        assert_eq!(on_first.lines[on_first.foot], "", "the footer opens with the blank");
        assert!(on_first.lines[on_first.foot + 1].contains("[ Submit ]"));
        assert!(on_first.focused < on_first.foot, "a cell is in the body");

        let on_submit = compose(&form, &rows, rows.len() - 1, 80, &[], &[], &opened);
        assert_eq!(on_submit.focused, on_submit.foot + 1, "Submit is the footer's second line");
    }

    // ——— fold titles look like filter boxes, and filter boxes count ————————

    /// A fold title is drawn in the filter block's violet, because it does the filter block's
    /// job: both decide what is on screen, and neither is an answer. Styled expectations, as
    /// every colour test here — see `the_filter_block_is_coloured_and_stays_coloured_under_the_cursor`.
    #[test]
    fn fold_titles_wear_the_filter_blocks_colour() {
        let violet = |text: &str| _style(text).color256(FILTER_VIOLET).to_string();
        let darker = |text: &str| _style(text).color256(FOLD_FOOT_VIOLET).to_string();
        let form = Form::new()
            .collapsible()
            .grid(
                "",
                &["apt"],
                vec![
                    GridRow::named("a").heading("one").cells(vec![GridCell::open(None)]),
                    GridRow::named("b").heading("two").cells(vec![GridCell::open(None)]),
                ],
            )
            .folded(0, 1);
        let rows = focusables(&form);
        let lines = render(&form, &rows, rows.len() - 1, 80, &[], &Opened::of(&form));
        let line = |want: &str| {
            lines.iter().find(|line| console::strip_ansi_codes(line).trim() == want).expect("drawn").clone()
        };
        // The arrow and the title are coloured apart, each as `_fold_lines` styles them.
        assert_eq!(line("v one"), format!("  {}{}", violet("v "), violet("one")), "an open section's head");
        assert_eq!(
            line("^ --- one"),
            format!("  {}{}", darker("^ --- "), darker("one")),
            "and its foot, behind the rule, a shade darker"
        );
        assert_eq!(line("> two"), format!("  {}{}", violet("> "), violet("two")), "a shut one");
        assert_eq!(line("[ ]  a").trim_start(), "[ ]  a", "the entries themselves stay plain");
    }

    /// The counts stand in a column of their own — labels padded to the widest, counts
    /// right-aligned to the widest — so `(15)` and `( 3)` end on the same character.
    #[test]
    fn filter_counts_line_up_whatever_their_width() {
        let tagged = |name: String, tag: &str| {
            GridRow::named(name).cells(vec![GridCell::open(None)]).tags(&[tag])
        };
        let rows: Vec<GridRow> = (0..15)
            .map(|at| tagged(format!("l{at}"), "legacy"))
            .chain((0..3).map(|at| tagged(format!("s{at}"), "spyware")))
            .collect();
        let form = Form::new()
            .grid("", &["apt"], rows)
            .filters("Include", &[(&["legacy"][..], "legacy"), (&["spyware"][..], "privacy")]);
        let drawn: Vec<String> = drawn(&form)
            .into_iter()
            .filter(|line| line.contains("[x]"))
            .map(|line| line.trim().to_string())
            .collect();
        assert_eq!(drawn, ["[x] legacy  (15)", "[x] privacy ( 3)"]);
    }

    // ——— ctrl+s and tab ———————————————————————————————————————————————————

    /// Ctrl+S is Submit from wherever the cursor is, and obeys the same refusal: an objection
    /// standing means the key does nothing, exactly as Enter on the dimmed button does.
    #[test]
    fn ctrl_s_submits_from_anywhere_unless_an_objection_stands() {
        let mut form = Form::new().grid(
            "",
            &["apt"],
            vec![
                GridRow::named("ncmpcpp").cells(vec![GridCell::set(None)]).requires(&["audio-backend"]),
                GridRow::named("mpd").cells(vec![GridCell::open(None)]).tags(&["audio-backend"]),
            ],
        );
        let rows = focusables(&form);
        let mut focus = 0; // the first cell, nowhere near Submit
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(CTRL_S)), Action::Ignored);
        assert_eq!(focus, 0, "refused, and the cursor did not move: the objections are pinned anyway");

        let Item::Grid { rows: grid, .. } = &mut form.items[0] else { panic!("a grid") };
        grid[1].cells[0].checked = true;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(CTRL_S)), Action::Submit);

        // And in a text field it submits rather than typing a control character into the answer.
        let mut form = Form::new().text("Name", "");
        let rows = focusables(&form);
        let mut focus = 0;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(CTRL_S)), Action::Submit);
        assert_eq!(form.text_value("Name"), Some(""), "nothing was typed");
    }

    /// Tab folds the section the cursor is IN — from a cell deep inside it, not only from its
    /// title — and lands on its `>`; Tab again from there unfolds it and lands on the first entry
    /// inside. Outside any section, or on a form that does not fold, it does nothing at all, and in
    /// particular no longer moves down.
    #[test]
    fn tab_folds_the_current_block_and_unfolds_it_again() {
        let mut form = Form::new().collapsible().grid(
            "",
            &["apt"],
            vec![
                GridRow::named("a1").heading("one").cells(vec![GridCell::open(None)]),
                GridRow::named("a2").cells(vec![GridCell::open(None)]),
                GridRow::named("b1").heading("two").cells(vec![GridCell::open(None)]),
            ],
        );
        let rows = focusables(&form);
        let mut focus = rows.iter().position(|row| *row == Focus::Cell { item: 0, row: 1, column: 0 }).unwrap();

        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Tab), Action::Redraw);
        assert!(form.collapsed.contains(&(0, 0)), "`one` is shut from inside it");
        let rows = focusables(&form);
        assert_eq!(rows[focus], Focus::Section { item: 0, slot: 0, foot: false }, "resting on its head");

        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Tab), Action::Redraw);
        assert!(!form.collapsed.contains(&(0, 0)), "and open again from the `>`");
        let rows = focusables(&form);
        assert_eq!(rows[focus], Focus::Cell { item: 0, row: 0, column: 0 }, "landing on the first entry");

        // Nothing to fold from the button.
        let submit = rows.iter().position(|row| *row == Focus::Submit).unwrap();
        let mut at_submit = submit;
        assert_eq!(apply(&mut form, &rows, &mut at_submit, Key::Tab), Action::Ignored);
        assert_eq!(at_submit, submit, "and the cursor stays: Tab is not ↓ any more");

        // Nor on a form that does not fold — where it used to be ↓, and is now nothing.
        let mut plain = Form::new().checkboxes("Tops", &["a", "b"]);
        let rows = focusables(&plain);
        let mut focus = 0;
        assert_eq!(apply(&mut plain, &rows, &mut focus, Key::Tab), Action::Ignored);
        assert_eq!(focus, 0);
    }

    /// The legend promises only what the form answers to: the fold key appears on a folding form
    /// and nowhere else. Ctrl+S is always there, because Submit always is.
    #[test]
    fn the_legend_offers_tab_only_where_there_is_something_to_fold() {
        let last = |form: &Form| drawn(form).last().cloned().unwrap_or_default();
        let plain = Form::new().checkboxes("Tops", &["a"]);
        assert!(last(&plain).contains("ctrl+s submit") && !last(&plain).contains("tab fold/unfold"));
        let folding = Form::new().collapsible().checkboxes("Tops", &["a"]);
        assert!(last(&folding).contains("ctrl+s submit · tab fold/unfold"), "{}", last(&folding));
    }

    /// Where the column names go in a folding grid: under every open title, and NOT at the top —
    /// a header there would head nothing but the first title. All shut, no names at all; open one,
    /// its copy appears. The one exception is loose rows before the first title, which have no
    /// copy to read from and so keep the top header.
    #[test]
    fn a_folding_grid_heads_each_open_block_instead_of_the_whole() {
        let names = |form: &Form| {
            drawn(form).into_iter().filter(|line| line.trim() == "apt  flatpak").count()
        };
        let cell = || vec![GridCell::open(None), GridCell::open(None)];
        let titled = || {
            vec![
                GridRow::named("a").heading("one").cells(cell()),
                GridRow::named("b").heading("two").cells(cell()),
            ]
        };
        let all_shut = Form::new().collapsible().grid("", &["apt", "flatpak"], titled()).all_folded();
        assert_eq!(names(&all_shut), 0, "nothing open, so nothing to head");
        let one_open = Form::new().collapsible().grid("", &["apt", "flatpak"], titled()).folded(0, 1);
        assert_eq!(names(&one_open), 1, "the open block's copy, and no header above it");
        let both_open = Form::new().collapsible().grid("", &["apt", "flatpak"], titled());
        assert_eq!(names(&both_open), 2);

        // Loose rows first: they have no title to carry a copy, so the top header stays for them.
        let loose = Form::new().collapsible().grid(
            "",
            &["apt", "flatpak"],
            vec![GridRow::named("loose").cells(cell()), GridRow::named("a").heading("one").cells(cell())],
        );
        let lines = drawn(&loose);
        assert_eq!(lines[0].trim(), "apt  flatpak", "the top header, for the loose row: {lines:#?}");
        assert_eq!(names(&loose), 2, "…plus the open block's copy");

        // And a grid that does not fold is exactly as it always was: one header, no copies.
        let plain = Form::new().grid("", &["apt", "flatpak"], titled());
        assert_eq!(names(&plain), 1);
    }

    // ——— the given glyph: ticks the caller supplied against the user's own ————

    /// Three ticks, three glyphs: a box that arrived ticked is `[■]`, a box the user ticks is
    /// `[x]`, and a suggestion is `[x]` too — told apart by colour, since it asserts nothing.
    /// Clearing a fact reddens the empty box; ticking it again brings the given glyph back, not an `x`,
    /// because "as it was when we started" is true again.
    #[test]
    fn a_box_that_arrived_ticked_wears_the_given_glyph_and_keeps_it_when_re_ticked() {
        // Every glyph here is one cell wide, or the columns come apart. Pinned because the given
        // glyph has changed twice and both earlier choices were of ambiguous width.
        for glyph in [GIVEN, TICKED, CLEAR] {
            assert_eq!(console::measure_text_width(glyph), 3, "{glyph:?} is not three cells");
        }
        let mut form = Form::new().checkboxes("packages", &["installed", "wanted", "recommended"]);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = true;
        options[2].checked = true;
        options[2].suggested = true;
        let opened = Opened::of(&form);
        let rows = focusables(&form);
        let row = |form: &Form, want: &str| {
            render(form, &rows, rows.len() - 1, 80, &[], &opened)
                .into_iter()
                .find(|line| console::strip_ansi_codes(line).contains(want))
                .expect("drawn")
        };

        assert_eq!(row(&form, "installed"), "  [■] installed", "a fact: the given glyph");
        assert_eq!(row(&form, "wanted"), "  [ ] wanted");
        assert_eq!(
            row(&form, "recommended"),
            format!("  {}", _style("[x] recommended").color256(SUGGESTED_BLUE)),
            "a suggestion keeps the x — its colour is what tells it apart"
        );

        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[1].checked = true;
        options[0].checked = false;
        assert_eq!(row(&form, "wanted"), "  [x] wanted", "the user's own tick is an x");
        assert_eq!(
            row(&form, "installed"),
            format!("  {}", _style("[ ] installed").red()),
            "a fact undone"
        );

        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = true;
        assert_eq!(row(&form, "installed"), "  [■] installed", "re-ticked: the given glyph, not an x");

        // Grids say it the same way, cell by cell.
        let grid = Form::new().grid(
            "",
            &["apt", "flatpak"],
            vec![GridRow::named("brave").cells(vec![GridCell::set(None), GridCell::open(None).suggest()])],
        );
        let rows = focusables(&grid);
        let line = render(&grid, &rows, 0, 80, &[], &Opened::of(&grid))
            .into_iter()
            .map(|line| console::strip_ansi_codes(&line).into_owned())
            .find(|line| line.contains("brave"))
            .expect("drawn");
        assert!(line.contains("[■]") && line.contains("[x]"), "a fact and a suggestion: {line:?}");
    }

    // ——— notes on choices ———————————————————————————————————————————————————

    /// A note is a column: every note in the group starts where the longest name ends, whatever
    /// the row's own name is — and it is display only, so the answers never see it.
    #[test]
    fn notes_line_up_in_a_column_and_stay_out_of_the_answers() {
        let form = Form::new().choices(
            "packages",
            vec![
                Choice::named("short").ticked().note("del-safe: Yes"),
                Choice::named("a-much-longer-name").note("del-safe: No"),
                Choice::named("bare"),
            ],
        );
        let lines = drawn(&form);
        let column = |want: &str| {
            let line = lines.iter().find(|line| line.contains(want)).expect("drawn");
            console::measure_text_width(&line[..line.find(want).unwrap()])
        };
        assert_eq!(column("del-safe: Yes"), column("del-safe: No"), "one column: {lines:#?}");
        assert!(lines.iter().any(|line| line.trim_end().ends_with("[ ] bare")), "no note, no tail");
        assert_eq!(form.checked("packages"), ["short"]);
        assert!(!form.answers_toml().contains("del-safe"), "{}", form.answers_toml());
    }

    /// The form styles the box and the name and leaves the note as written — so a note the caller
    /// coloured keeps its colour on a row the form has turned red, and scrubbing strips it like
    /// any other colour.
    #[test]
    fn a_note_is_drawn_as_given_outside_the_rows_own_styling() {
        let painted = tint("Yes", (0x6a, 0xa8, 0x4f));
        let mut form =
            Form::new().choices("packages", vec![Choice::named("thing").ticked().note(format!("del-safe: {painted}"))]);
        let opened = Opened::of(&form);
        let Item::Checkboxes { options, .. } = &mut form.items[0] else { panic!() };
        options[0].checked = false; // a fact undone: the row goes red
        let rows = focusables(&form);
        let line = render(&form, &rows, rows.len() - 1, 120, &[], &opened).remove(1);
        let head = _style("[ ] thing").red().to_string();
        assert!(line.starts_with(&format!("  {head}")), "the head is red: {line:?}");
        assert!(line.ends_with(&format!("  del-safe: {painted}")), "and the note follows untouched: {line:?}");

        let scrubbed = drawn(&form.clone().scrub_colors());
        assert!(scrubbed.iter().any(|line| line.ends_with("del-safe: Yes")), "{scrubbed:#?}");
    }

    /// `tint` is the caller's way to colour a note through the same gate the form uses.
    #[test]
    fn tint_paints_through_the_forms_own_gate() {
        assert_eq!(tint("Yes", (1, 2, 3)), _style("Yes").true_color(1, 2, 3).to_string());
        assert!(console::strip_ansi_codes(&tint("Yes", (1, 2, 3))) == "Yes");
    }

    // ——— alignment is per section ————————————————————————————————————————

    /// A remark or a note is aligned to the widest name in its OWN section. One long name in the
    /// first section moves nothing in the second — which is the whole point of doing it per
    /// section, and what makes a six-hundred-row grid readable past its one outlier.
    #[test]
    fn trailing_text_aligns_to_its_own_section_not_the_whole_item() {
        let grid = Form::new().grid(
            "",
            &["apt"],
            vec![
                GridRow::named("an-extraordinarily-long-package-name").heading("one").note("a").cells(vec![GridCell::open(None)]),
                GridRow::named("x").note("b").cells(vec![GridCell::open(None)]),
                GridRow::named("y").heading("two").note("c").cells(vec![GridCell::open(None)]),
                GridRow::named("yy").note("d").cells(vec![GridCell::open(None)]),
            ],
        );
        let lines = drawn(&grid);
        let column = |label: &str, note: &str| {
            let line = lines.iter().find(|line| line.contains(&format!(" {label} ")) || line.contains(&format!("{label}  # {note}"))).expect(label);
            line.find(&format!("# {note}")).expect("the remark")
        };
        assert_eq!(column("an-extraordinarily-long-package-name", "a"), column("x", "b"), "one column within a section");
        assert_eq!(column("y", "c"), column("yy", "d"));
        assert!(column("y", "c") < column("x", "b"), "and the second section is not pushed out by the first: {lines:#?}");

        let choices = Form::new().choices(
            "",
            vec![
                Choice::named("an-extraordinarily-long-option-name").heading("one").note("A"),
                Choice::named("x").note("B"),
                Choice::named("y").heading("two").note("C"),
            ],
        );
        let lines = drawn(&choices);
        let at = |note: &str| lines.iter().find_map(|line| line.find(&format!("  {note}")).filter(|_| line.ends_with(note))).expect(note);
        assert_eq!(at("A"), at("B"));
        assert!(at("C") < at("B"), "{lines:#?}");
    }

    /// The grouping itself, on plain numbers: runs between headings share a width, slots before
    /// the first heading are their own run, and an item with no headings is one run.
    #[test]
    fn aligned_widths_group_by_section_head() {
        let form = Form::new().choices(
            "",
            vec![
                Choice::named("loose"),
                Choice::named("a").heading("one"),
                Choice::named("bb"),
                Choice::named("c").heading("two"),
            ],
        );
        assert_eq!(_aligned_widths(&form, 0, &[5, 1, 2, 1]), [5, 2, 2, 1]);
        let flat = Form::new().checkboxes("", &["a", "bbb", "cc"]);
        assert_eq!(_aligned_widths(&flat, 0, &[1, 3, 2]), [3, 3, 3], "no headings: one run");
        assert!(_aligned_widths(&flat, 0, &[]).is_empty());
    }

    // ——— steppers, and what a text field takes ———————————————————————————

    /// A stepper is one stop; ←/→ step its value back and on, round from either end, Space steps
    /// it on — and none of it moves the cursor. Letters and Tab mean nothing to it.
    #[test]
    fn a_stepper_steps_round_from_either_end() {
        let mut form = Form::new().stepper("Urgency", &["1", "2", "3"], "3");
        let rows = focusables(&form);
        assert_eq!(rows, [Focus::Stepper { item: 0 }, Focus::Submit]);
        let mut focus = 0;
        let mut press = |form: &mut Form, key| apply(form, &rows, &mut focus, key);
        press(&mut form, Key::ArrowRight);
        assert_eq!(form.chosen("Urgency"), Some("1"), "on from the last: round to the first");
        press(&mut form, Key::ArrowLeft);
        assert_eq!(form.chosen("Urgency"), Some("3"), "and back round");
        press(&mut form, Key::ArrowLeft);
        press(&mut form, Key::Char(' '));
        assert_eq!(form.chosen("Urgency"), Some("3"), "space steps on");
        assert_eq!(press(&mut form, Key::Char('x')), Action::Ignored);
        assert_eq!(press(&mut form, Key::Tab), Action::Ignored);
        assert_eq!(form.chosen("Urgency"), Some("3"));
        assert_eq!(focus, 0, "stepping never moves the cursor");
    }

    /// A stepper drawn: its value between the arrows. One with a single value has nothing to step
    /// to: drawn as the value it is, dim, and never a stop — as a locked option isn't.
    #[test]
    fn a_stepper_draws_its_value_and_one_value_is_no_stop() {
        let form = Form::new().stepper("Sticky", &["false", "true"], "true");
        assert!(drawn(&form).contains(&"  Sticky: ◂ true ▸".to_string()), "{:?}", drawn(&form));
        let fixed = Form::new().stepper("Mode", &["only"], "only").text("Name", "");
        assert_eq!(focusables(&fixed), [Focus::Text { item: 1 }, Focus::Submit]);
        assert!(drawn(&fixed).iter().any(|line| line.trim() == "Mode:   only"), "{:?}", drawn(&fixed));
    }

    /// One-line fields standing together line their values up under the widest label, as a list
    /// of settings reads; anything between them starts a new run, and a field alone draws as it
    /// always has.
    #[test]
    fn one_line_fields_together_line_their_values_up() {
        let form = Form::new()
            .file_name("Name", "car")
            .stepper("Recurring", &["false", "true"], "true")
            .stepper("Urgency", &["1", "2", "3"], "3")
            .comment("apart")
            .text("Note", "x");
        let lines = drawn(&form);
        for line in ["Name:      car▏", "Recurring: ◂ true ▸", "Urgency:   ◂ 3 ▸", "Note: x▏"] {
            assert!(lines.iter().any(|drawn| drawn.trim() == line), "{line}: {lines:?}");
        }
    }

    /// A file-name field takes only what a file's name can be: a space types as `-`, nothing may
    /// lead with `-` or `.`, and anything else is refused as it is typed — not repainted, never held.
    #[test]
    fn a_file_name_field_takes_only_what_a_file_name_can_be() {
        let mut form = Form::new().file_name("Name", "");
        let rows = focusables(&form);
        let mut focus = 0;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(' ')), Action::Ignored, "a - first");
        for typed in "-.My car/tax!.toml é".chars() {
            apply(&mut form, &rows, &mut focus, Key::Char(typed));
        }
        assert_eq!(form.text_value("Name"), Some("My-cartax.toml-é"));
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char('/')), Action::Ignored);
        apply(&mut form, &rows, &mut focus, Key::Backspace);
        assert_eq!(form.text_value("Name"), Some("My-cartax.toml-"), "erasing is as ever");
    }

    /// The key hints tell stepping only on a form with a stepper to step — and ←/→ as moves only
    /// where they move: along a grid's row, or over a fold.
    #[test]
    fn the_hints_tell_only_what_the_arrows_do_here() {
        let hints = |form: &Form| drawn(form).last().cloned().unwrap_or_default();
        let stepper = hints(&Form::new().stepper("S", &["a", "b"], "a"));
        assert!(stepper.starts_with("↑/↓ move · ←/→ step ◂ ▸ ·"), "{stepper}");
        assert!(!hints(&Form::new().stepper("S", &["a"], "a")).contains("step"));
        assert!(!hints(&form()).contains("step"));
        assert!(hints(&form()).starts_with("↑/↓ move ·"));
        assert!(hints(&form().collapsible()).starts_with("↑/↓/←/→ move ·"));
        let grid = Form::new().grid("G", &["a"], vec![GridRow::named("r").cells(vec![GridCell::open(None)])]);
        assert!(hints(&grid).starts_with("↑/↓/←/→ move ·"));
    }

    /// Space and Ctrl+A are listed only where they do something: Space where there is a box, a
    /// radio or a cell to pick, Ctrl+A where there are boxes for "all" to mean. A box nobody can
    /// tick — locked, or a comment row in an option's slot — is not one. And it is the form that is
    /// asked, not the screen: a shut section's boxes still count, as Ctrl+A still reaches them.
    #[test]
    fn space_and_ctrl_a_are_listed_only_where_they_do_something() {
        let listed = |form: &Form| {
            let keys = drawn(form).last().cloned().unwrap_or_default();
            (keys.contains("space picks"), keys.contains("ctrl+a all/none"))
        };
        let grid = |cell: GridCell| Form::new().grid("G", &["a"], vec![GridRow::named("r").cells(vec![cell])]);
        assert_eq!(listed(&Form::new().text("Name", "")), (false, false), "a field types its space");
        assert_eq!(listed(&Form::new().stepper("S", &["a", "b"], "a")), (false, false), "←/→ step it");
        assert_eq!(listed(&Form::new().radio("Size", &["S", "M"])), (true, false), "no \"all\" of one");
        assert_eq!(listed(&grid(GridCell::open(None))), (true, false), "Ctrl+A ticks groups' boxes");
        assert_eq!(listed(&Form::new().checkboxes("Tops", &["a"])), (true, true));

        let locked = Form::new().choices("Tops", vec![Choice::named("a").locked(), Choice::comment("# b")]);
        assert_eq!(listed(&locked), (false, false), "nothing there is the user's to tick");
        assert_eq!(listed(&grid(GridCell::locked(true))), (false, false));
        let shut = Form::new().collapsible().choices("Tops", vec![Choice::named("a").heading("A")]).all_folded();
        assert_eq!(listed(&shut), (true, true), "folded away, and still there");
    }

    /// `keys` pressed in turn from the first row of `form`, each against the rows as they stand —
    /// as a run delivers them, since a search changes which rows there are — and where the cursor
    /// ended.
    fn pressed(form: &mut Form, keys: impl IntoIterator<Item = Key>) -> usize {
        let mut focus = 0;
        for key in keys {
            let rows = focusables(form);
            apply(form, &rows, &mut focus, key);
        }
        focus
    }

    /// `/` opens a search line at the top, under the cursor, and what is typed there narrows the
    /// list to the entries that say it — a section left with nothing to show going with them,
    /// heading and all. The line says how many it found. ↓ goes back to the list, and an entry
    /// searched out of sight keeps its answer.
    #[test]
    fn slash_opens_a_search_line_that_narrows_the_list() {
        let mut form = sectioned().searchable();
        let focus = pressed(&mut form, [Key::Char('/')].into_iter().chain(typing("fire")));
        assert_eq!((focusables(&form)[focus], form.search.as_deref()), (Focus::Search, Some("fire")));
        assert_eq!(
            drawn_on(&form, focus),
            [
                "▸ / fire▏  1 found",
                "",
                "packages:",
                "  web",
                "  [ ] firefox",
                "",
                "  [ Submit ]",
                "↑/↓ move · space picks · ctrl+a all/none · / search · ctrl+s submit · enter next/submit · esc clears the search",
            ]
        );
        let focus = pressed(&mut form, [Key::ArrowDown, Key::Char(' ')]); // from the open line
        assert_eq!(focusables(&form)[focus], Focus::Option { item: 0, option: 3 }, "on firefox");
        assert_eq!(form.checked("packages"), ["jq", "firefox"], "jq, searched out, keeps its tick");
        assert_eq!(drawn_on(&form, focus)[0], "  / fire▏  1 found", "the line stays while it has words");
    }

    /// An entry is found when its row holds EVERY word typed — anywhere in its name or its note,
    /// case aside, colour aside. Its tags are not its row: a match nobody can see on screen would
    /// be a row nobody can account for.
    #[test]
    fn a_search_finds_the_rows_that_say_every_word() {
        let mut form = Form::new().searchable().choices(
            "apps",
            vec![
                Choice::named("Firefox").note("a web browser"),
                Choice::named("fire extinguisher"),
                Choice::named("\x1b[31mred\x1b[0m wine"),
                Choice::named("zed").note("an editor").tags(&["browser"]),
            ],
        );
        let found = |form: &mut Form, words: &str| -> Vec<usize> {
            form.search = Some(words.to_string());
            (0..4).filter(|slot| !form.searched_out(0, *slot)).collect()
        };
        assert_eq!(found(&mut form, "fire fox"), [0], "both words, so not the extinguisher");
        assert_eq!(found(&mut form, "FIRE"), [0, 1], "case aside");
        assert_eq!(found(&mut form, "red wine"), [2], "colour aside");
        assert_eq!(found(&mut form, "edit"), [3], "the note is the row's too, and part of a word will do");
        assert_eq!(found(&mut form, "browser"), [0], "zed's tag is not on its row");
        assert_eq!(found(&mut form, "  "), [0, 1, 2, 3], "no words, nothing searched out");
        form.search = None;
        assert!(!form.searched_out(0, 1), "a shut line searches nothing");
    }

    /// Esc on the search line takes the search back and leaves the form open — it is the one row
    /// where Esc does not cancel. Anywhere else it cancels, search or no search: pressed twice, as
    /// on every form.
    #[test]
    fn esc_on_the_search_line_shuts_it_and_the_form_stays() {
        let mut form = sectioned().searchable();
        pressed(&mut form, [Key::Char('/'), Key::Char('g')]);
        let rows = focusables(&form);
        let mut focus = 0;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Escape), Action::Redraw, "not Cancel");
        assert_eq!((form.search.as_deref(), focus), (None, 0));
        assert_eq!(focusables(&form)[0], Focus::Option { item: 0, option: 0 }, "every row back");

        pressed(&mut form, [Key::Char('/'), Key::Char('g'), Key::ArrowDown]);
        let rows = focusables(&form);
        let mut focus = 1; // git, in the list
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Escape), Action::Redraw, "asks again");
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Escape), Action::Cancel, "and goes");
    }

    /// Ctrl+C cancels only when pressed twice in a row. The first press is kept, and what a second
    /// would do is said in bold in place of the keys line; the second cancels. A text field does
    /// not type it.
    #[test]
    fn ctrl_c_cancels_only_when_pressed_twice_in_a_row() {
        let mut form = Form::new().text("Name", "Ada").checkboxes("Toppings", &["olives"]);
        let rows = focusables(&form);
        let mut focus = 0;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::CtrlC), Action::Redraw);
        assert_eq!(form.cancelling, Some(CancelKey::CtrlC));
        assert_eq!(form.text_value("Name"), Some("Ada"), "not typed");
        let lines = drawn_on(&form, focus);
        assert_eq!(lines.last().map(String::as_str), Some("press ctrl+c again to cancel"));
        assert!(!lines.iter().any(|line| line.contains("esc cancels")), "in place of the keys");
        let styled = render(&form, &rows, focus, 200, &[], &Opened::of(&form));
        assert_eq!(styled.last(), Some(&_style("press ctrl+c again to cancel").bold().to_string()));
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::CtrlC), Action::Cancel);
    }

    /// Any key between the two presses takes the first back and does what it does. One that changes
    /// nothing still repaints, to take the line away. Ctrl+C after it is a first press again.
    #[test]
    fn a_key_between_the_presses_takes_the_first_back() {
        let mut form = Form::new().checkboxes("Toppings", &["olives", "onion"]);
        let rows = focusables(&form);
        let mut focus = 0;
        apply(&mut form, &rows, &mut focus, Key::CtrlC);
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::ArrowDown), Action::Redraw);
        assert_eq!((focus, form.cancelling), (1, None), "moved, and taken back");
        assert!(drawn_on(&form, focus).last().is_some_and(|keys| keys.ends_with("esc cancels")));
        apply(&mut form, &rows, &mut focus, Key::CtrlC);
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char('q')), Action::Redraw, "line off");
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char('q')), Action::Ignored, "then nothing");
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::CtrlC), Action::Redraw, "a first press");
    }

    /// Esc asks for a second press as Ctrl+C does, on every form, searchable or not — and each key
    /// counts only its own: Esc after Ctrl+C is a first press.
    #[test]
    fn esc_cancels_only_when_pressed_twice_in_a_row() {
        for mut form in [sectioned(), sectioned().searchable()] {
            let rows = focusables(&form);
            let mut focus = 0;
            apply(&mut form, &rows, &mut focus, Key::CtrlC);
            assert_eq!(apply(&mut form, &rows, &mut focus, Key::Escape), Action::Redraw);
            assert_eq!(form.cancelling, Some(CancelKey::Esc));
            let keys = drawn_on(&form, focus);
            assert_eq!(keys.last().map(String::as_str), Some("press esc again to cancel"));
            assert_eq!(apply(&mut form, &rows, &mut focus, Key::Escape), Action::Cancel);
        }
    }

    /// A search line left blank shuts behind the cursor — it has nothing to stay open for — and the
    /// cursor lands where it was going. `/` from the list goes back to an open line, words intact.
    #[test]
    fn a_search_line_left_blank_shuts_behind_the_cursor() {
        let mut form = sectioned().searchable();
        let focus = pressed(&mut form, [Key::Char('/'), Key::ArrowDown]);
        assert_eq!((form.search.as_deref(), focus), (None, 0), "shut, the cursor on the first row");
        let focus = pressed(&mut form, [Key::Char('/'), Key::ArrowUp]);
        assert_eq!((form.search.as_deref(), focusables(&form)[focus]), (None, Focus::Submit), "↑ wraps");

        let focus = pressed(&mut form, [Key::Char('/'), Key::Char('j'), Key::Enter]);
        assert_eq!(form.search.as_deref(), Some("j"), "words keep it open");
        assert_eq!(focusables(&form)[focus], Focus::Option { item: 0, option: 1 }, "Enter: to jq");
        let mut focus = focus;
        let rows = focusables(&form);
        apply(&mut form, &rows, &mut focus, Key::Char('/'));
        assert_eq!((focus, form.search.as_deref()), (0, Some("j")), "back to the line, words intact");
    }

    /// The search line is a line of text like any field — edited at its caret, Ctrl+A its Home and
    /// not "tick all" — and the keys a line has no use for pass through: Ctrl+S submits from it.
    #[test]
    fn the_search_line_is_edited_as_a_field_is() {
        let mut form = sectioned().searchable();
        pressed(&mut form, [Key::Char('/')].into_iter().chain(typing("rave")).chain([Key::Home, Key::Char('b')]));
        assert_eq!(form.search.as_deref(), Some("brave"));
        assert_eq!(form.checked("packages"), ["jq"], "Ctrl+A moved the caret, ticked nothing");
        let rows = focusables(&form);
        let mut focus = 0;
        assert_eq!(apply(&mut form, &rows, &mut focus, Key::Char(CTRL_S)), Action::Submit);
    }

    /// `/` belongs to the search only where a letter means nothing else: a text field types it, and
    /// a form that never asked for a search ignores it.
    #[test]
    fn slash_types_in_a_field_and_means_nothing_without_a_search() {
        let mut plain = sectioned();
        assert_eq!(pressed(&mut plain, [Key::Char('/')]), 0);
        assert_eq!(plain.search, None, "not searchable: nothing opens");
        assert!(!drawn(&plain).last().is_some_and(|keys| keys.contains("search")), "nor is it offered");

        let mut field = Form::new().searchable().text("Path", "");
        edit(&mut field, typing("/tmp"));
        assert_eq!((field.text_value("Path"), field.search.as_deref()), (Some("/tmp"), None));
    }

    /// A search empties sections as a filter does, and a section it empties is not drawn at all —
    /// no fold title over nothing, no plain heading over nothing. A shut section with a find in it
    /// keeps its title, and the line's count includes the finds folded away.
    #[test]
    fn a_search_hides_the_sections_it_empties_and_counts_the_folded_finds() {
        let mut folding = sectioned().collapsible().searchable().folded(0, 2);
        folding.search = Some("fire".into());
        assert_eq!(
            drawn_on(&folding, 0),
            [
                "▸ / fire▏  1 found",
                "",
                "packages:",
                "  > web",
                "",
                "  [ Submit ]",
                "↑/↓/←/→ move · space picks · ctrl+a all/none · / search · ctrl+s submit · tab fold/unfold · enter next/submit · esc clears the search",
            ],
            "dev, emptied, is gone; web, shut, keeps its title over its find"
        );
        let mut nothing = sectioned().searchable();
        nothing.search = Some("zzz".into());
        let lines = drawn_on(&nothing, 0);
        assert_eq!(lines[..4], ["▸ / zzz▏  nothing found", "", "packages:", ""], "{lines:#?}");
    }

    /// A keys line wider than the terminal wraps — between two keys, never inside one — where it
    /// used to be cut short, taking the keys that end the form with it. Every line fits, none
    /// starts or ends on the ` · `, and the lines read back as the one line a wide terminal shows.
    #[test]
    fn a_keys_line_too_wide_wraps_between_keys() {
        let form = form().collapsible();
        let rows = focusables(&form);
        let keys_at = |width: usize| -> Vec<String> {
            let lines = render(&form, &rows, 0, width, &[], &Opened::of(&form));
            let submit = lines.iter().position(|line| line.contains("[ Submit ]")).expect("submit");
            lines[submit + 1..].iter().map(|line| console::strip_ansi_codes(line).into_owned()).collect()
        };
        let whole = keys_at(400);
        assert_eq!(whole.len(), 1, "a wide terminal holds them on one line: {whole:?}");
        let wrapped = keys_at(40);
        assert!(wrapped.len() > 1, "40 columns cannot: {wrapped:?}");
        for line in &wrapped {
            assert!(console::measure_text_width(line) <= 40 && !line.contains('…'), "fits: {line:?}");
            let glue = |c: char| c == '·' || c == ' ';
            assert!(!line.starts_with(glue) && !line.ends_with(glue), "breaks between keys: {line:?}");
        }
        assert_eq!(wrapped.join(" · "), whole[0], "nothing lost, nothing reordered");
    }
}
