# terminal_choice

Interactive terminal forms: checkboxes, radio buttons, steppers, text fields, and fixed comments — filled
with arrow keys and Space, returned as answers. A library first; the bundled `terminal_choice` binary runs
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
    terminal_choice::Outcome::Cancelled => { /* esc — treat the form's state as noise */ }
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

One-line fields that stand together — text fields and steppers — line their values up under the
widest label, as a list of settings reads.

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

Text fields, steppers and checkbox groups always appear (an empty array means "asked, none
apply"); a radio nobody picked is omitted. Exit codes: `0` submitted, `1` cancelled (nothing printed), `2` the
form, file, or terminal was unusable.

## The menu

The simplest thing here, for the question "which of these?": a numbered list and a number typed in
answer. No cursor — digits accumulate, `Enter` picks, `Esc` cancels, `Backspace` edits. An option
can be *locked*: shown dimmed with the reason, and refused with it if its number is typed, which is
how a menu says what will be on offer without pretending it already is. One option can be the
*zeroth*: numbered 0 and shown first, set apart from the list — a new item beside the existing ones
— so its number stays put however long the list grows (`.zeroth("[NEW] from template")`).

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
open: `→`, `Space` or `Tab` open a shut one and the cursor lands on its first entry (or stays on
the title if nothing inside can be selected); `←` folds an open one. The `^` closing line is drawn
but skipped. `Space` toggles a checkbox or picks a radio; in a text field it types, like any other
character. On a stepper `←`/`→` step its value back and on, round from either end, and `Space`
steps it on; a stepper with a single value is drawn but never visited. `Ctrl+A` ticks every checkbox, or clears them all when they already are. `Ctrl+S`
submits from wherever the cursor is — and does nothing while an objection stands, exactly like
`Enter` on the dimmed button. `Tab` folds the section the cursor is in, landing on its `>`, on
forms that fold; it is not listed on ones that do not. `Enter` confirms on `[ Submit ]` and
otherwise hops to the next row, so fill-Enter-fill-Enter walks the form. `Esc` (or `Ctrl+C`)
cancels.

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
are keyed by label, and two fields sharing one would silently shadow each other.
