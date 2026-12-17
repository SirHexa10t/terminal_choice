//! A numbered menu — the simplest thing here: a question, a list, and a number typed in answer.
//!
//! Not a [`Form`](crate::Form). A form is a cursor over rows and every row is an answer; a menu is
//! ONE answer, chosen by its number, and a cursor would be a detour on the way to typing it. So
//! there is no focus list and nothing to walk: digits accumulate, Enter picks, Esc leaves. What it
//! shares with the form is everything underneath — the same raw mode, the same single-write
//! repaint, and the same shape: `render` and `apply` are pure and tested without a terminal, and
//! [`run_menu`] is the few lines that connect them to one.
//!
//! An option can be LOCKED: shown, dimmed, and refused with a reason when its number is typed.
//! That is how a menu says what will be on offer without pretending it already is.
//!
//! A menu longer than the screen scrolls its list between the question and the prompt, which stay
//! where they are: ↑/↓, PgUp/PgDn and the wheel move the list, and a number typed brings its option
//! into view. Still no cursor — scrolling moves what is shown, not what is chosen.

use console::{Key, Term};

use crate::ui::{
    _armed_until, _await_input, _finish_escape, _input_fd, _paint, _style, _wheel_direction,
    CancelKey, MouseCapture, RawMode, Woke, WHEEL_STEP,
};

/// One line of a menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub label: String,
    /// `None` may be picked. `Some(why)` is shown dimmed, and typing its number is refused with
    /// `why` — the option exists, and this is what stands in its way.
    pub locked: Option<String>,
}

/// A question with numbered answers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Menu {
    /// Lines above the question — what was detected, what is on offer.
    pub intro: Vec<String>,
    pub question: String,
    pub picks: Vec<Pick>,
    /// The digits typed so far.
    pub typed: String,
    /// Why the last Enter was refused. Shown until the next key, then gone.
    pub refused: Option<String>,
    /// Ctrl+C pressed once, while it waits for its second press — see [`CancelKey`]. Said in
    /// place of the keys line until the next key, or for two seconds without one.
    pub cancelling: Option<CancelKey>,
    /// Whether the first pick is numbered 0 — see [`Menu::zeroth`].
    pub zeroth: bool,
    /// The first pick in view, while the picks are more than the screen has room for. Display
    /// state, like `typed`: moved by the scrolling keys and the wheel, and by typing a number whose
    /// pick is out of view.
    pub(crate) scroll: usize,
    /// How many lines the menu may take: the terminal's height, as [`run_menu`] found it at the
    /// last repaint — 0, the default, for no limit, which is how a menu draws when nothing has
    /// measured a screen. Kept here rather than handed to `render` and `apply` apiece, because both
    /// need the same page: what to draw, and what PgDn moves by.
    pub(crate) height: usize,
}

/// How a menu ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chosen {
    /// The index into [`Menu::picks`] — not the number typed, which is one higher (unless the menu
    /// has a [`Menu::zeroth`] pick: then each number is its pick's index).
    Picked(usize),
    Cancelled,
}

/// What a key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuAction {
    Redraw,
    Ignored,
    Done(Chosen),
}

impl Menu {
    #[must_use]
    pub fn new(question: impl Into<String>) -> Self {
        Self { question: question.into(), ..Self::default() }
    }

    /// A line above the question. Several calls, several lines.
    #[must_use]
    pub fn intro(mut self, line: impl Into<String>) -> Self {
        self.intro.push(line.into());
        self
    }

    /// An option that may be picked.
    #[must_use]
    pub fn pick(mut self, label: impl Into<String>) -> Self {
        self.picks.push(Pick { label: label.into(), locked: None });
        self
    }

    /// An option that is shown and refused, with the reason — see [`Pick::locked`].
    #[must_use]
    pub fn locked(mut self, label: impl Into<String>, why: impl Into<String>) -> Self {
        self.picks.push(Pick { label: label.into(), locked: Some(why.into()) });
        self
    }

    /// An option numbered 0, shown first, whenever it is added: the one that stands apart from the
    /// list — a new item, beside the existing ones — and so keeps its number however long the list
    /// grows. The rest keep theirs, from 1, and each number is then its pick's index. A second
    /// call replaces the first's.
    #[must_use]
    pub fn zeroth(mut self, label: impl Into<String>) -> Self {
        let pick = Pick { label: label.into(), locked: None };
        if self.zeroth {
            self.picks[0] = pick;
        } else {
            self.picks.insert(0, pick);
            self.zeroth = true;
        }
        self
    }

    /// What Enter would do with what has been typed: the index picked, or why not.
    ///
    /// Numbers are one-based on screen and the answer is zero-based, because the screen is for a
    /// person and the index is for `picks[]` — and a menu that showed `0)` would look broken. A
    /// [`Menu::zeroth`] pick is the exception: set apart from the list, it is numbered 0, and the
    /// numbers are then the indexes.
    pub fn answer(&self) -> Result<usize, String> {
        let Ok(number) = self.typed.parse::<usize>() else {
            return Err("type a number".to_string());
        };
        match self.named().map(|at| (at, &self.picks[at])) {
            None => Err(format!("there is no {number} — pick {} to {}", self.first_number(), self.last_number())),
            Some((_, Pick { locked: Some(why), .. })) => Err(format!("{number} is not on offer yet — {why}")),
            Some((at, _)) => Ok(at),
        }
    }

    /// The index of the pick the number typed so far names, locked or not — if it names one.
    fn named(&self) -> Option<usize> {
        let number = self.typed.parse::<usize>().ok()?;
        number.checked_sub(self.first_number()).filter(|at| *at < self.picks.len())
    }

    /// How many picks are in view at once: every one, unless `height` cuts the list short — then
    /// what the screen has left once the lines above the list and below it are drawn, and never
    /// none. Each of those is one line, so the page depends on the height alone.
    fn window(&self) -> usize {
        // The intro and the question above; the prompt, a refusal, and the keys below.
        let around = self.intro.len() + 1 + 1 + usize::from(self.refused.is_some()) + 1;
        match self.height {
            0 => self.picks.len(),
            height => height.saturating_sub(around).max(1).min(self.picks.len()),
        }
    }

    /// The first pick in view: `scroll`, held back where it would leave the window short of picks
    /// — the screen grew, or a refusal went.
    fn first_shown(&self) -> usize {
        self.scroll.min(self.picks.len() - self.window())
    }

    /// Scroll the list `rows` on — or back, not `down` — stopping at either end. Whether it moved.
    fn scrolled(&mut self, down: bool, rows: usize) -> bool {
        let first = self.first_shown();
        self.scroll = match down {
            true => (first + rows).min(self.picks.len() - self.window()),
            false => first.saturating_sub(rows),
        };
        self.scroll != first
    }

    /// Scroll as little as brings the pick the typed number names into view, if it names one.
    fn reveal_named(&mut self) {
        let (Some(at), first, window) = (self.named(), self.first_shown(), self.window()) else { return };
        self.scroll = match at {
            at if at < first => at,
            at if at >= first + window => at + 1 - window,
            _ => first,
        };
    }

    /// The number the first pick shows: 1 — or 0, for a [`Menu::zeroth`] pick.
    fn first_number(&self) -> usize {
        usize::from(!self.zeroth)
    }

    /// The number the last pick shows.
    fn last_number(&self) -> usize {
        (self.picks.len() + self.first_number()).saturating_sub(1)
    }

    /// How many digits the longest number needs — what aligns the list and caps the typing.
    fn digits(&self) -> usize {
        self.last_number().max(1).to_string().len()
    }
}

/// The menu as displayable lines, clipped to `width` so no line can wrap — the same rule the form
/// lives by, for the same reason: the repaint climbs back over exactly as many lines as it drew.
/// No taller than [`Menu::height`] either, for that reason too: a list too long for it shows the
/// window of it `scroll` says, and the keys line says how much is out of view either way.
pub(crate) fn render(menu: &Menu, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = menu.intro.clone();
    lines.push(menu.question.clone());
    let digits = menu.digits();
    let (first, window) = (menu.first_shown(), menu.window());
    for (at, pick) in menu.picks.iter().enumerate().skip(first).take(window) {
        let number = format!("{:>digits$})", at + menu.first_number());
        lines.push(match &pick.locked {
            // Dim, like a disabled box: shown so the reader knows it exists, and quiet about it.
            Some(why) => _style(format!("  {number} {}  — not yet: {why}", pick.label)).dim().to_string(),
            None => format!("  {number} {}", pick.label),
        });
    }
    // The prompt carries a caret, as the form's text field does, so an empty line still reads
    // as "type here". Nothing is inverted: there is no cursor to mark, only a place to type.
    lines.push(format!("> {}▏", menu.typed));
    if let Some(why) = &menu.refused {
        lines.push(_style(format!("  ✗ {why}")).red().bold().to_string());
    }
    // While the list scrolls: how much of it is out of view each way — which is also what ↑ and ↓
    // would bring into view, so one entry is both where the list stands and the keys that move it.
    let below = menu.picks.len() - first - window;
    let scrolls = [(first > 0, format!("↑ {first} more")), (below > 0, format!("↓ {below} more"))];
    let keys: Vec<String> = scrolls
        .into_iter()
        .filter_map(|(out_of_view, said)| out_of_view.then_some(said))
        .chain(["type a number", "enter picks", "esc cancels"].map(String::from))
        .collect();
    // While Ctrl+C waits for its second press, what that press would do stands in their place,
    // as on a form.
    lines.push(match menu.cancelling {
        Some(pressed) => _style(pressed.again()).bold().to_string(),
        None => _style(keys.join(" · ")).dim().to_string(),
    });
    lines.into_iter().map(|line| console::truncate_str(&line, width, "…").into_owned()).collect()
}

/// The whole keyboard contract:
/// - Digits accumulate, up to as many as the longest number needs — a fifth digit on a four-item
///   menu is dropped rather than queued into an answer that cannot be right.
/// - Backspace erases one.
/// - Enter picks what was typed, or explains the refusal and clears the digits to try again.
///   With nothing typed it does nothing at all.
/// - A list longer than the screen scrolls: ↑/↓ a line, PgUp/PgDn a page, the wheel three lines,
///   stopping at either end. A number typed — or erased back to one — brings its pick into view.
/// - Esc cancels, and so does Ctrl+C pressed twice in a row — see [`CancelKey`]. Anything else is
///   ignored.
pub(crate) fn apply(menu: &mut Menu, key: Key) -> MenuAction {
    // Any key at all withdraws the last refusal: the message answered the Enter that caused it.
    let had_refused = menu.refused.take().is_some();
    // And a first Ctrl+C, so a second counts only straight after it.
    let armed = menu.cancelling.take();
    // What a key that changes nothing earns: a repaint only when it withdrew either, which has to
    // come off the screen.
    let quiet = if had_refused || armed.is_some() { MenuAction::Redraw } else { MenuAction::Ignored };
    let scrolled = |moved: bool| if moved { MenuAction::Redraw } else { quiet };
    match key {
        Key::CtrlC if armed == Some(CancelKey::CtrlC) => MenuAction::Done(Chosen::Cancelled),
        Key::CtrlC => {
            menu.cancelling = Some(CancelKey::CtrlC);
            MenuAction::Redraw
        }
        Key::Escape => MenuAction::Done(Chosen::Cancelled),
        Key::Char(digit) if digit.is_ascii_digit() => {
            if menu.typed.len() >= menu.digits() {
                return quiet;
            }
            menu.typed.push(digit);
            menu.reveal_named();
            MenuAction::Redraw
        }
        Key::Backspace => match menu.typed.pop() {
            Some(_) => {
                menu.reveal_named();
                MenuAction::Redraw
            }
            None => quiet,
        },
        Key::ArrowUp | Key::ArrowDown => scrolled(menu.scrolled(key == Key::ArrowDown, 1)),
        Key::PageUp | Key::PageDown => scrolled(menu.scrolled(key == Key::PageDown, menu.window())),
        Key::UnknownEscSeq(ref seq) => match _wheel_direction(seq) {
            Some(down) => scrolled(menu.scrolled(down, WHEEL_STEP)),
            None => quiet,
        },
        Key::Enter if menu.typed.is_empty() => quiet,
        Key::Enter => match menu.answer() {
            Ok(at) => MenuAction::Done(Chosen::Picked(at)),
            Err(why) => {
                menu.refused = Some(why);
                menu.typed.clear();
                MenuAction::Redraw
            }
        },
        _ => quiet,
    }
}

/// Show `menu` and return what was chosen. Draws on stderr, as the form does, so stdout stays
/// clean for whatever the caller prints about the answer.
pub fn run_menu(menu: &mut Menu) -> std::io::Result<Chosen> {
    let term = Term::buffered_stderr();
    if !term.is_term() {
        return Err(std::io::Error::other("interactive menus need a terminal (stderr is not one)"));
    }
    let (fd, _tty_handle) = _input_fd()?;
    let _raw = RawMode::engage(fd)?;
    // The wheel scrolls the list — and without the claim, the terminal would scroll ITSELF under
    // the repaint, as it would under the form's. Dropped before the raw guard, as there.
    let _mouse = MouseCapture::engage(&term)?;
    term.hide_cursor()?;
    term.flush()?;
    let mut on_screen = 0;
    // When a first Ctrl+C stops waiting for its second — see `CancelKey`.
    let mut deadline = _armed_until(menu.cancelling);
    let chosen = loop {
        let (rows_tall, columns) = term.size();
        // One line fewer than the terminal has, for the form's reason: a frame that fills it
        // exactly scrolls the screen with its last newline. Asked every repaint, so resizes count.
        menu.height = (rows_tall as usize).saturating_sub(1).max(1);
        let lines = render(menu, (columns as usize).max(20));
        _paint(&term, &lines, on_screen)?;
        on_screen = lines.len();
        let action = loop {
            let key = match _await_input(fd, deadline) {
                // Raw, so Ctrl+C is a key, as on a form — see `run_with_objections`.
                Ok(Woke::Key) => match term.read_key_raw() {
                    Err(_) => break MenuAction::Done(Chosen::Cancelled),
                    // Made whole, so the tail of a wheel report or of a key never types a digit.
                    Ok(Key::UnknownEscSeq(seq)) => Key::UnknownEscSeq(_finish_escape(fd, seq)),
                    Ok(key) => key,
                },
                Ok(Woke::Deadline) => {
                    menu.cancelling = None;
                    deadline = None;
                    break MenuAction::Redraw;
                }
                Ok(Woke::Gone) | Err(_) => break MenuAction::Done(Chosen::Cancelled),
            };
            let action = apply(menu, key);
            // Armed only by its first press and taken back at the next key, as on a form.
            deadline = _armed_until(menu.cancelling);
            match action {
                MenuAction::Ignored => continue,
                other => break other,
            }
        };
        if let MenuAction::Done(chosen) = action {
            break chosen;
        }
    };
    // Off the screen the same way the form goes: one write, nothing left behind.
    _paint(&term, &[], on_screen)?;
    term.show_cursor()?;
    term.flush()?;
    Ok(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu() -> Menu {
        Menu::new("Which do you want?")
            .intro("Detected: a machine.")
            .pick("packages")
            .locked("configs", "a config owns a file, and files are not modelled")
            .pick("phone")
    }

    fn plain(menu: &Menu) -> Vec<String> {
        render(menu, 120).iter().map(|line| console::strip_ansi_codes(line).trim_end().to_string()).collect()
    }

    /// The whole picture: intro, question, numbered options with the locked one saying why, a
    /// prompt with a caret, and the legend. Numbers are one-based on screen.
    #[test]
    fn a_menu_draws_its_options_numbered_from_one_with_locked_ones_explained() {
        assert_eq!(
            plain(&menu()),
            [
                "Detected: a machine.",
                "Which do you want?",
                "  1) packages",
                "  2) configs  — not yet: a config owns a file, and files are not modelled",
                "  3) phone",
                "> ▏",
                "type a number · enter picks · esc cancels",
            ]
        );
        // The locked line is dim, as a disabled box is; the others are plain.
        let lines = render(&menu(), 120);
        assert_eq!(
            lines[3],
            _style("  2) configs  — not yet: a config owns a file, and files are not modelled").dim().to_string()
        );
        assert_eq!(lines[2], "  1) packages");
    }

    /// Digits show as they are typed, Enter picks the option that number names — zero-based on
    /// the way out, because the index is for `picks[]` and the number was for the person.
    #[test]
    fn typing_a_number_and_enter_picks_that_option() {
        let mut menu = menu();
        assert_eq!(apply(&mut menu, Key::Char('3')), MenuAction::Redraw);
        assert_eq!(plain(&menu)[5], "> 3▏");
        assert_eq!(apply(&mut menu, Key::Enter), MenuAction::Done(Chosen::Picked(2)));
    }

    /// A locked option and a number that names nothing are both refused, with a reason under the
    /// prompt, and the digits cleared so the next attempt starts fresh. The next key withdraws
    /// the message. Enter with nothing typed does nothing.
    #[test]
    fn refusals_explain_themselves_and_clear_on_the_next_key() {
        let mut menu = menu();
        assert_eq!(apply(&mut menu, Key::Enter), MenuAction::Ignored, "nothing typed, nothing said");

        apply(&mut menu, Key::Char('2'));
        assert_eq!(apply(&mut menu, Key::Enter), MenuAction::Redraw);
        assert_eq!(
            menu.refused.as_deref(),
            Some("2 is not on offer yet — a config owns a file, and files are not modelled")
        );
        assert!(menu.typed.is_empty(), "cleared for another go");
        assert!(plain(&menu).iter().any(|line| line.trim_start().starts_with("✗ 2 is not on offer yet")), "{:#?}", plain(&menu));

        apply(&mut menu, Key::Char('9'));
        assert_eq!(menu.refused, None, "the next key withdraws the message");
        apply(&mut menu, Key::Enter);
        assert_eq!(menu.refused.as_deref(), Some("there is no 9 — pick 1 to 3"));

        // A non-digit while a refusal shows still repaints — the message has to go — and is
        // otherwise ignored, as it always was.
        assert_eq!(apply(&mut menu, Key::Char('x')), MenuAction::Redraw);
        assert_eq!(apply(&mut menu, Key::Char('x')), MenuAction::Ignored);
    }

    /// Backspace edits, Esc leaves, and the digits are capped at what the longest number needs.
    #[test]
    fn backspace_edits_escape_cancels_and_digits_are_capped() {
        let mut menu = menu();
        apply(&mut menu, Key::Char('1'));
        assert_eq!(apply(&mut menu, Key::Char('2')), MenuAction::Ignored, "three options need one digit");
        assert_eq!(menu.typed, "1");
        assert_eq!(apply(&mut menu, Key::Backspace), MenuAction::Redraw);
        assert_eq!(apply(&mut menu, Key::Backspace), MenuAction::Ignored, "nothing left to erase");
        assert_eq!(apply(&mut menu, Key::Escape), MenuAction::Done(Chosen::Cancelled));

        let mut wide = Menu::new("?");
        for at in 0..12 {
            wide = wide.pick(format!("option {at}"));
        }
        apply(&mut wide, Key::Char('1'));
        apply(&mut wide, Key::Char('2'));
        assert_eq!(wide.typed, "12", "twelve options take two digits");
        assert_eq!(apply(&mut wide, Key::Enter), MenuAction::Done(Chosen::Picked(11)));
        assert!(plain(&wide).iter().any(|line| line.starts_with("   1) option 0")), "numbers right-aligned to two digits");
    }

    /// Ctrl+C cancels when pressed twice in a row, as on a form: the first press says, in bold in
    /// place of the keys line, what a second would do. Any other key takes it back — one that
    /// changes nothing still repaints, to take the line away.
    #[test]
    fn ctrl_c_cancels_only_when_pressed_twice_in_a_row() {
        let mut menu = menu();
        assert_eq!(apply(&mut menu, Key::CtrlC), MenuAction::Redraw);
        assert_eq!(plain(&menu).last().map(String::as_str), Some("press ctrl+c again to cancel"));
        assert_eq!(render(&menu, 120).last(), Some(&_style("press ctrl+c again to cancel").bold().to_string()));
        assert_eq!(apply(&mut menu, Key::CtrlC), MenuAction::Done(Chosen::Cancelled));

        let mut menu = self::menu();
        apply(&mut menu, Key::CtrlC);
        assert_eq!(apply(&mut menu, Key::Char('x')), MenuAction::Redraw, "the line comes off");
        assert_eq!(plain(&menu).last().map(String::as_str), Some("type a number · enter picks · esc cancels"));
        assert_eq!(apply(&mut menu, Key::CtrlC), MenuAction::Redraw, "a first press again");
    }

    /// A zeroth option is numbered 0 and drawn first, whenever it was added — the one that stands
    /// apart, a new item beside the list — and the rest keep counting from 1, so each number is its
    /// option's index. 0 is only on offer when it is there.
    #[test]
    fn a_zeroth_option_is_numbered_0_and_the_rest_keep_their_numbers() {
        let files = || Menu::new("Which file?").pick("bills.toml").pick("birthday.toml");
        let mut menu = files().zeroth("[NEW] from template");
        assert_eq!(
            plain(&menu),
            [
                "Which file?",
                "  0) [NEW] from template",
                "  1) bills.toml",
                "  2) birthday.toml",
                "> ▏",
                "type a number · enter picks · esc cancels",
            ]
        );
        let typed = |number: char| {
            let mut menu = files().zeroth("[NEW] from template");
            apply(&mut menu, Key::Char(number));
            (apply(&mut menu, Key::Enter), menu.refused)
        };
        assert_eq!(typed('0').0, MenuAction::Done(Chosen::Picked(0)));
        assert_eq!(typed('2').0, MenuAction::Done(Chosen::Picked(2)));
        assert_eq!(typed('3').1.as_deref(), Some("there is no 3 — pick 0 to 2"));
        apply(&mut menu, Key::Char('0'));
        assert_eq!(apply(&mut menu, Key::Enter), MenuAction::Done(Chosen::Picked(0)));

        let mut plain_menu = files();
        apply(&mut plain_menu, Key::Char('0'));
        apply(&mut plain_menu, Key::Enter);
        assert_eq!(plain_menu.refused.as_deref(), Some("there is no 0 — pick 1 to 2"));

        let again = Menu::new("?").zeroth("first").pick("a").zeroth("second");
        assert_eq!(again.picks.iter().map(|pick| pick.label.as_str()).collect::<Vec<_>>(), ["second", "a"]);
    }

    /// With a zeroth option, the widest number is one less than the count: ten options and a
    /// zeroth still take two digits, for the 10.
    #[test]
    fn a_zeroth_option_counts_toward_the_digits_as_its_number_does() {
        let mut ten = Menu::new("?").zeroth("new");
        for at in 1..=9 {
            ten = ten.pick(format!("option {at}"));
        }
        apply(&mut ten, Key::Char('9'));
        assert_eq!(apply(&mut ten, Key::Char('9')), MenuAction::Ignored, "0 to 9 need one digit");
        let mut eleven = ten.clone().pick("option 10");
        eleven.typed.clear();
        apply(&mut eleven, Key::Char('1'));
        apply(&mut eleven, Key::Char('0'));
        assert_eq!(apply(&mut eleven, Key::Enter), MenuAction::Done(Chosen::Picked(10)));
        assert!(plain(&eleven).iter().any(|line| line.starts_with("   0) new")), "numbers right-aligned to two digits");
    }

    /// Twenty options on a screen of ten lines: room for seven between the question and the prompt.
    fn long() -> Menu {
        let mut menu = (1..=20).fold(Menu::new("Which?"), |menu, at| menu.pick(format!("option {at}")));
        menu.height = 10;
        menu
    }

    /// The numbers of the options in view, in order.
    fn shown(menu: &Menu) -> Vec<usize> {
        let numbered = |line: &String| line.trim_start().split(')').next()?.parse().ok();
        plain(menu).iter().filter_map(numbered).collect()
    }

    /// A list longer than the screen shows a window of it, the question above and the prompt
    /// below standing still. The keys line says how much is out of view each way — which is also
    /// what ↑ and ↓ bring in — and says nothing of it once the list fits.
    #[test]
    fn a_menu_longer_than_the_screen_scrolls_between_the_question_and_the_prompt() {
        let mut menu = long();
        let drawn = plain(&menu);
        assert_eq!(drawn.len(), 10, "{drawn:#?}");
        assert_eq!((drawn[0].as_str(), drawn[8].as_str()), ("Which?", "> ▏"));
        assert_eq!(shown(&menu), (1..=7).collect::<Vec<_>>());
        assert_eq!(drawn[9], "↓ 13 more · type a number · enter picks · esc cancels");

        assert_eq!(apply(&mut menu, Key::ArrowDown), MenuAction::Redraw);
        assert_eq!(shown(&menu), (2..=8).collect::<Vec<_>>());
        assert_eq!(plain(&menu)[9], "↑ 1 more · ↓ 12 more · type a number · enter picks · esc cancels");
        apply(&mut menu, Key::PageDown);
        assert_eq!(shown(&menu), (9..=15).collect::<Vec<_>>(), "a page: as many as are in view");
        apply(&mut menu, Key::PageDown);
        assert_eq!(shown(&menu), (14..=20).collect::<Vec<_>>(), "the last page ends with the list");
        assert_eq!(apply(&mut menu, Key::PageDown), MenuAction::Ignored, "nowhere further");
        assert_eq!(plain(&menu)[9], "↑ 13 more · type a number · enter picks · esc cancels");
        apply(&mut menu, Key::PageUp);
        apply(&mut menu, Key::PageUp);
        assert_eq!(shown(&menu), (1..=7).collect::<Vec<_>>());
        assert_eq!(apply(&mut menu, Key::ArrowUp), MenuAction::Ignored, "already at the top");

        menu.height = 30;
        assert_eq!(shown(&menu), (1..=20).collect::<Vec<_>>(), "a screen that grew shows it all");
        assert_eq!(plain(&menu).last().map(String::as_str), Some("type a number · enter picks · esc cancels"));
    }

    /// A number typed brings its option into view, scrolling no further than that; one already in
    /// view moves nothing. Erasing a digit is typing too.
    #[test]
    fn typing_a_number_brings_its_option_into_view() {
        let mut menu = long();
        apply(&mut menu, Key::Char('1'));
        assert_eq!(shown(&menu), (1..=7).collect::<Vec<_>>(), "1 is in view already");
        apply(&mut menu, Key::Char('5'));
        assert_eq!(shown(&menu), (9..=15).collect::<Vec<_>>(), "15 comes in at the bottom");
        apply(&mut menu, Key::Backspace);
        assert_eq!(shown(&menu), (1..=7).collect::<Vec<_>>(), "1 again, at the top");
        assert_eq!(apply(&mut menu, Key::Enter), MenuAction::Done(Chosen::Picked(0)));
    }

    /// The wheel scrolls three lines a notch, stopping at the ends; a click is nothing.
    #[test]
    fn the_wheel_scrolls_the_list() {
        let mut menu = long();
        let report = |seq: &str| Key::UnknownEscSeq(seq.chars().collect());
        assert_eq!(apply(&mut menu, report("[<65;5;5M")), MenuAction::Redraw);
        assert_eq!(shown(&menu), (4..=10).collect::<Vec<_>>());
        assert_eq!(apply(&mut menu, report("[<0;5;5M")), MenuAction::Ignored, "a click");
        apply(&mut menu, report("[<64;5;5M"));
        assert_eq!(apply(&mut menu, report("[<64;5;5M")), MenuAction::Ignored, "at the top already");
    }

    /// However short the screen, the menu is never drawn taller than it — the repaint climbs back
    /// over exactly what it drew — as long as there is a line for one option among the rest.
    #[test]
    fn a_menu_is_never_taller_than_its_screen() {
        for height in 5..=25 {
            let mut menu = long();
            menu.height = height;
            apply(&mut menu, Key::Char('9'));
            assert!(plain(&menu).len() <= height, "{height}: {:#?}", plain(&menu));
            apply(&mut menu, Key::Char('9'));
            apply(&mut menu, Key::Enter);
            assert!(menu.refused.is_some(), "there is no 99: a line more below the list");
            assert!(plain(&menu).len() <= height, "{height}: {:#?}", plain(&menu));
        }
    }

    /// No line may exceed the width it was drawn for — a wrapped line breaks the repaint, exactly
    /// as it would for the form.
    #[test]
    fn lines_are_clipped_to_the_width() {
        let long = Menu::new("?").locked("thing", "a reason long enough to run well past any terminal that was ever made, twice over");
        for line in render(&long, 30) {
            assert!(console::measure_text_width(&line) <= 30, "{line:?}");
        }
    }
}
