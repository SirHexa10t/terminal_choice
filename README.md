# terminal_choice

Interactive terminal forms: checkboxes, radio buttons, steppers, text fields, rows of text, and fixed
comments — filled with arrow keys and Space, returned as answers. A library first; the bundled `terminal_choice` binary runs
the same forms standalone.

## The form, three ways

**In code** (the library route):

```rust
let mut form = terminal_choice::Form::new()
    .title("Pizza order")
    .comment("Comments are display-only: the cursor skips them.")
    .checkboxes("Toppings", &["olives", "onion", "feta"])
    .radio("Size", &["S", "M", "L"])
    .stepper("Slices", &["4", "6", "8"], "6")
    .text("Name", "");
match terminal_choice::run(&mut form)? {
    terminal_choice::Outcome::Submitted => {
        let toppings = form.checked("Toppings");   // Vec<&str>
        let size = form.chosen("Size");            // Option<&str>
        let slices = form.chosen("Slices");        // Option<&str>, always Some
        let name = form.text_value("Name");        // Option<&str>
    }
    terminal_choice::Outcome::Cancelled => { /* esc or ctrl+c — treat the form's state as noise */ }
}
```

**From TOML** (`Form::from_toml`, or `terminal_choice --file form.toml`):

```toml
title = "Pizza order"

[[item]]
kind = "comment"
text = "Display-only; may span lines."

[[item]]
kind = "checkboxes"
label = "Toppings"
options = ["olives", "onion", "feta"]
checked = ["onion"]          # optional pre-selection

[[item]]
kind = "radio"
label = "Size"
options = ["S", "M", "L"]
chosen = "M"                 # optional

[[item]]
kind = "stepper"
label = "Slices"
options = ["4", "6", "8"]
chosen = "6"                 # optional: the first otherwise

[[item]]
kind = "text"
label = "Name"
value = "optional prefill"
```

**From flags** (`Form::from_args`, or the binary), in the order given:

```sh
terminal_choice --title "Pizza order" \
       --comment "Display-only." \
       --checkbox "Toppings: olives, onion, feta = onion" \
       --radio    "Size: S, M, L = M" \
       --stepper  "Slices: 4, 6, 8 = 6" \
       --text     "Name"
```

A **stepper** asks what a radio asks, on one line: for a setting whose values are few and known —
yes or no, a number in a range, a word of a scale — it shows only the value it holds, `◂ 6 ▸`, and
steps through the others in place. It answers as a radio does, and always holds a value.

A text field takes anything typed, unless it is a **file-name** field — `.file_name("Save as",
"order")`, `accepts = "file-name"`, or `--file-name "Save as = order"` — which takes only what a
file's name can be, and a shell's word unquoted: letters, digits, `-`, `_` and `.`, never `-` or
`.` first. A space types as `-`; any other key is refused as it is pressed, so the answer needs no
checking afterwards.

A **number** field — `.number("Pizzas", "1", 1..=20)`, `accepts = "number"` with `min` and `max`,
or `--number "Pizzas: 1..20 = 1"` — takes a whole number, and a **date** field — `.date("Delivery",
"", "DD/MM/YY")`, `accepts = "date"` with `format`, or `--date "Delivery: DD/MM/YY"` — a date, a
time or both, written in its format, which its header shows: `Delivery (DD/MM/YY):`. A format is
written the way such a hint usually is: `YYYY` or `YY` a year, `MM` a month, `DD` a day, `HH` an
hour, `MM` after `HH` or before `SS` a minute, `SS` a second, and anything else as it stands —
`YYYY-MM-DD` (what a definition gets when it names none), `HH:MM`, `YYYY-MM-DD HH:MM`. Both refuse
the keys no answer is typed with, as a file-name field does, and a date types any separator key as
the one its format has at the caret. But keys that each fit can still make no answer — `13` for a
month, the 30th of February — so such a value is drawn red, and the form will not submit until it
is put right. Either may be left blank, answering `""`. A range's ends are both optional and, on a
command line, both in, as in a shell's `{1..20}`; in code it is a Rust range, `1..=20`.

A **secret** field — `.secret("Password", "")`, `accepts = "secret"`, or `--secret "Password"` —
takes anything a text field takes, and draws one `•` per character: the screen shows how much is
typed and never what. The answer is the text itself. `Ctrl+←`/`Ctrl+→` go to its ends, as
stopping at each word would show where its words break.

A **rows** item — `.rows("Errands", ["post office", "bank"])`, or `kind = "rows"` with an optional
`rows = [...]` — is lines of text the user adds to, deletes and reorders, for a list whose length is
theirs: each row is edited as a text field is (see *Keys*). It answers its rows as an array, leaving
out any left blank. There is no flag for it: rows are free text, commas included, so a comma could
not separate them as it does a group's options.

One-line fields that stand together — text fields and steppers — line their values up under the
widest label, as a list of settings reads.

A form with long lists can be **searchable** — `.searchable()`, `searchable = true`, or
`--searchable` — and then `/` opens a search line at its top. As you type, the lists narrow to the
entries whose row says every word typed: anywhere in its name or its note, case aside. A section
left with nothing to show goes, title and all; an entry out of sight keeps its answer; and the line
says how many entries it found.

## The binary's contract

The form draws on **stderr**; the answers print to **stdout** as one TOML document (keys sorted),
so `terminal_choice … > answers.toml` composes:

```toml
Name = "Ada"
Size = "L"
Slices = "6"
Toppings = ["olives", "feta"]
```

A group can carry **comment rows** of its own — `Choice::comment("# about these")` in an option's
slot. One is drawn as a comment is drawn, dim and boxless, but INSIDE the group: the cursor skips
it, it is never an answer, and it folds away with its section, so it can say something about one
section's options that a reader who folded that section will not see. (A form-level `.comment`
sits between groups and is always visible.)

Text fields, steppers, checkbox groups and rows always appear (an empty array means "asked, none
apply"); a radio nobody picked is omitted. An item with no label answers under its place among the
questions — `"#2"` for the second item that is not a comment — so a comment added anywhere, a `#`
line in a file included, moves no key. Exit codes: `0` submitted, `1` cancelled (nothing printed),
`2` the form, file, or terminal was unusable.

## The menu

The simplest thing here, for the question "which of these?": a numbered list and a number typed in
answer. No cursor — digits accumulate, `Enter` picks, `Backspace` edits, and `Esc` cancels at once
(`Ctrl+C` too, pressed twice as on a form; see *Keys*). An option
can be *locked*: shown dimmed with the reason, and refused with it if its number is typed, which is
how a menu says what will be on offer without pretending it already is. One option can be the
*zeroth*: numbered 0 and shown first, set apart from the list — a new item beside the existing ones
— so its number stays put however long the list grows (`.zeroth("[NEW] from template")`). A list
longer than the terminal scrolls between the question and the prompt — `↑`/`↓`, `PgUp`/`PgDn` or
the wheel — and a number typed brings its option into view; the keys line says how many options are
out of view each way.

```rust
let mut menu = Menu::new("Which do you want to rice?")
    .intro("Detected: Linux Mint 22, Wayland session.")
    .pick("Linux packages")
    .locked("Smartphone", "adb is not wired up yet");
match run_menu(&mut menu)? {
    Chosen::Picked(0) => { /* packages */ }
    Chosen::Picked(_) | Chosen::Cancelled => {}
}
```

## Keys

`↑`/`↓` move over the interactive rows — comments are never visited. In a grid `←`/`→` move along
the row and `↑`/`↓` between rows, keeping the column. A section's title is a stop, `>` shut or `v`
open: `→`, `Space` or `Tab` open a shut one and the cursor lands on its first entry (or stays on the
title if nothing inside can be selected); `←` folds an open one. The `^` closing line is drawn but
skipped. `Space` toggles a checkbox or picks a radio; in a text field it types, like any other
character. A text field is edited at its caret: `←`/`→` move it, `Ctrl+←`/`Ctrl+→` a word at a time,
`Home`/`End` (or `Ctrl+A`/`Ctrl+E`) to either end, and `Backspace`/`Del` erase either side of it;
each field keeps its caret where it was left. A row of a rows item is edited the same way, but its
caret goes with the cursor to the row above or below, in the same column as near as that row allows,
and is not kept once the cursor leaves the list. `Ctrl+N` opens a new row below it, `Ctrl+D` deletes
it, `Alt+↑`/`Alt+↓` move it past its neighbour, and `Ctrl+Z` takes back the latest of those — or the
latest row's typing, as one step. On a stepper `←`/`→` step its value back and on, round from either
end, and `Space` steps it on; a stepper with a single value is drawn but never visited. Outside a
line of text `Ctrl+A` ticks every checkbox, or clears them all when they already are, and `/` goes
to a searchable form's search line, opening it if it is shut. That line is edited as a text field
is; `↓`, `↑` or `Enter` go back to the list — a line left blank shuts behind them — and `Esc` there
takes the search back instead of cancelling the form. `Ctrl+S` submits from wherever the cursor is —
and does nothing while an objection stands, exactly like `Enter` on the dimmed button. `Tab` folds
the section the cursor is in, landing on its `>`, on forms that fold; it is not listed on ones that
do not. `Enter` confirms on `[ Submit ]` and otherwise hops to the next row, so
fill-Enter-fill-Enter walks the form. `Esc` or `Ctrl+C`, pressed twice in a row, cancels: the first
press only says what a second would do — "press ctrl+c again to cancel" — where the keys line was,
and any other key, or two seconds, takes it back: one press too many would lose the form.

The keys line under the form names only the keys that form answers to — no `Space` where there is
nothing to pick, no `Ctrl+A` where there are no boxes — and wraps between keys on a terminal too
narrow for it.

## What the boxes mean

`[■]` was already so when the form opened — a fact about the machine, drawn as a filled square so nobody
mistakes it for a choice. `[x]` is a tick the user added. A `[x]` in blue is a
suggestion: the form recommends it and asserts nothing, so declining it is an ordinary answer. A
red `[ ]` is a fact the user cleared — a removal, meant. Ticking a fact back brings the square back.

## Design notes

Four dependencies: `console` (keys, styling, line clearing), `toml` (definitions and answers),
`toml_edit` (where a definition file's comments sat, which `toml` drops), and `libc` (raw mode for
the whole run, and one blocking `poll`, so an idle form costs no CPU). Rendering and key
handling are pure functions (`ui::compose`, `ui::apply`), tested without a terminal; `run` is the
small loop that connects them to one. Duplicate labels are rejected at definition time — answers
are keyed by label, and two fields sharing one would silently shadow each other. A label spelled as
an unlabelled item's place (`#2`) is rejected for the same reason.
