//! A date field's format — `YYYY-MM-DD`, `DD/MM/YY`, `HH:MM` — read as a template, character for
//! character: each part stands for as many digits as it has letters, and anything else is written
//! as it is. What [`crate::Accepts::Date`] types by, checks by, and shows in the field's header.
//!
//! The notation is the one such a field's hint is written in, ISO 8601's own: `YYYY` or `YY` a
//! year, `MM` a month, `DD` a day, `HH` an hour, `MM` a minute and `SS` a second, in either case.
//! `MM` is minutes after `HH` or before `SS` — `HH:MM`, `MM:SS` — and a month anywhere else, as a
//! reader takes it. Every part is written in full, `04` and never `4`, so each digit has its place
//! and a value can be checked against the format a character at a time.

/// The format a definition's date field takes when it names none: ISO 8601's, which also sorts.
pub(crate) const ISO_DATE: &str = "YYYY-MM-DD";

/// What a run of digits in a format stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Year,
    /// `YY`: a year of this century, as far as which ones are leap years goes.
    ShortYear,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

impl Unit {
    /// How many digits it is written with: as many as its part has letters.
    const fn width(self) -> usize {
        match self {
            Self::Year => 4,
            _ => 2,
        }
    }

    /// The values it may take. A day's are bounded by its month too: see [`_days_in`].
    const fn range(self) -> std::ops::RangeInclusive<u32> {
        match self {
            Self::Year => 0..=9999,
            Self::ShortYear => 0..=99,
            Self::Month => 1..=12,
            Self::Day => 1..=31,
            Self::Hour => 0..=23,
            Self::Minute | Self::Second => 0..=59,
        }
    }

    /// What a definition's error calls it.
    const fn name(self) -> &'static str {
        match self {
            Self::Year | Self::ShortYear => "year",
            Self::Month => "month",
            Self::Day => "day",
            Self::Hour => "hour",
            Self::Minute => "minute",
            Self::Second => "second",
        }
    }

    const fn of_time(self) -> bool {
        matches!(self, Self::Hour | Self::Minute | Self::Second)
    }
}

/// One piece of a format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// A run of digits, as many as its unit's [`Unit::width`].
    Digits(Unit),
    /// A character written as it is.
    Literal(char),
}

/// The parts, longest first so that `YYYY` is never read as two `YY`. Matched in either case.
const PARTS: [(&str, Unit); 6] = [
    ("YYYY", Unit::Year),
    ("YY", Unit::ShortYear),
    ("MM", Unit::Month),
    ("DD", Unit::Day),
    ("HH", Unit::Hour),
    ("SS", Unit::Second),
];

/// What a definition's error lists as the parts to write.
const PARTS_SAID: &str = "YYYY, YY, MM, DD, HH, MM or SS";

/// `format`, part by part. What no part reads is a literal — a lone `M` too, which a definition
/// refuses (see [`problem`]) and a builder takes as written.
fn _parts(format: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut rest = format;
    while let Some(first) = rest.chars().next() {
        let named = PARTS.iter().find(|(part, _)| {
            rest.get(..part.len()).is_some_and(|head| head.eq_ignore_ascii_case(part))
        });
        let (part, taken) = match named {
            Some((letters, unit)) => (Part::Digits(*unit), letters.len()),
            None => (Part::Literal(first), first.len_utf8()),
        };
        parts.push(part);
        rest = &rest[taken..];
    }
    // Read as a month above; minutes where the part before it is an hour or the one after a second.
    let units: Vec<(usize, Unit)> = parts
        .iter()
        .enumerate()
        .filter_map(|(at, part)| match part {
            Part::Digits(unit) => Some((at, *unit)),
            Part::Literal(_) => None,
        })
        .collect();
    for (nth, &(at, unit)) in units.iter().enumerate() {
        let before = nth.checked_sub(1).map(|before| units[before].1);
        let after = units.get(nth + 1).map(|&(_, unit)| unit);
        if unit == Unit::Month && (before == Some(Unit::Hour) || after == Some(Unit::Second)) {
            parts[at] = Part::Digits(Unit::Minute);
        }
    }
    parts
}

/// The units `format` is written with, in order.
fn _units(format: &str) -> Vec<Unit> {
    _parts(format)
        .into_iter()
        .filter_map(|part| match part {
            Part::Digits(unit) => Some(unit),
            Part::Literal(_) => None,
        })
        .collect()
}

/// What a key that is no digit types at character `at` of a field written in `format`: the
/// character the format writes there, or the next one it writes after it — whichever separator
/// the hand is used to. `None` for a key that is no separator — neither one of ` -/.:` nor a
/// character the format writes — and where the format writes nothing further.
pub(crate) fn separator(format: &str, at: usize, key: char) -> Option<char> {
    let written: Vec<Option<char>> = _parts(format)
        .into_iter()
        .flat_map(|part| match part {
            Part::Digits(unit) => vec![None; unit.width()],
            Part::Literal(written) => vec![Some(written)],
        })
        .collect();
    let known = matches!(key, ' ' | '-' | '/' | '.' | ':')
        || written.iter().flatten().any(|written| written.eq_ignore_ascii_case(&key));
    known.then(|| written.iter().skip(at).find_map(|slot| *slot)).flatten()
}

/// Whether `value` is written in `format` and names a moment there is: digits where the format
/// has a part, each in its unit's range, every other character as the format writes it, and the
/// day one its month has — the 29th of February only in a leap year, or with no year to say.
pub(crate) fn fits(format: &str, value: &str) -> bool {
    let mut rest = value;
    let mut read: Vec<(Unit, u32)> = Vec::new();
    for part in _parts(format) {
        match part {
            Part::Literal(written) => match rest.strip_prefix(written) {
                Some(after) => rest = after,
                None => return false,
            },
            Part::Digits(unit) => {
                let digits = rest
                    .get(..unit.width())
                    .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()));
                // At most four digits: always a number, and never too big for one.
                let Some(number) = digits.and_then(|digits| digits.parse::<u32>().ok()) else {
                    return false;
                };
                if !unit.range().contains(&number) {
                    return false;
                }
                read.push((unit, number));
                rest = &rest[unit.width()..];
            }
        }
    }
    let year = read.iter().find_map(|&(unit, number)| match unit {
        Unit::Year => Some(number),
        Unit::ShortYear => Some(2000 + number),
        _ => None,
    });
    let of = |wanted: Unit| read.iter().find_map(|&(unit, number)| (unit == wanted).then_some(number));
    rest.is_empty() && of(Unit::Day).is_none_or(|day| day <= _days_in(of(Unit::Month), year))
}

/// How many days `month` has in `year` — the most it can have, where either is not known.
fn _days_in(month: Option<u32>, year: Option<u32>) -> u32 {
    let leap = year.is_none_or(|year| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0));
    match month {
        Some(4 | 6 | 9 | 11) => 30,
        Some(2) if leap => 29,
        Some(2) => 28,
        _ => 31,
    }
}

/// What `format` asks for, in the words of a field's objection: `a date`, `a time`, or `a date
/// and time`.
pub(crate) fn kind(format: &str) -> &'static str {
    let units = _units(format);
    match (units.iter().any(|unit| !unit.of_time()), units.iter().any(|unit| unit.of_time())) {
        (true, true) => "a date and time",
        (false, true) => "a time",
        _ => "a date",
    }
}

/// Why a definition may not give `format`, or `None` when it may: a letter of a part that makes
/// none (`YYYY-M-DD`), no part at all, or a unit written twice. A builder is not asked — what it
/// is given, it takes as written.
pub(crate) fn problem(format: &str) -> Option<String> {
    let lone = _parts(format).into_iter().find_map(|part| match part {
        Part::Literal(letter) if "YMDHS".contains(letter.to_ascii_uppercase()) => Some(letter),
        _ => None,
    });
    let units = _units(format);
    // By name, so `YYYY` and `YY` are one year written twice.
    let twice = units
        .iter()
        .enumerate()
        .find(|&(at, unit)| units[..at].iter().any(|before| before.name() == unit.name()));
    match (lone, units.is_empty(), twice) {
        (Some(letter), ..) => {
            Some(format!("{format:?} has a lone {letter} — write each part as {PARTS_SAID}"))
        }
        (None, true, _) => Some(format!("{format:?} has no part to type — write one as {PARTS_SAID}")),
        (None, false, Some((_, unit))) => Some(format!("{format:?} has the {} twice", unit.name())),
        (None, false, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A format is read part by part in either case; `MM` is minutes after `HH` or before `SS`
    /// and a month anywhere else, and what no part reads is written as it is.
    #[test]
    fn a_format_is_read_part_by_part() {
        use Part::{Digits, Literal};
        assert_eq!(
            _parts("YYYY-MM-DD"),
            [Digits(Unit::Year), Literal('-'), Digits(Unit::Month), Literal('-'), Digits(Unit::Day)]
        );
        assert_eq!(_parts("hh:mm"), [Digits(Unit::Hour), Literal(':'), Digits(Unit::Minute)]);
        assert_eq!(_parts("MM:SS"), [Digits(Unit::Minute), Literal(':'), Digits(Unit::Second)]);
        assert_eq!(
            _units("DD/MM HH:MM"),
            [Unit::Day, Unit::Month, Unit::Hour, Unit::Minute],
            "the first MM is the day's month, the second the hour's minutes"
        );
        assert_eq!(_units("YYYYMMDD"), [Unit::Year, Unit::Month, Unit::Day], "no separators needed");
        assert_eq!(_parts("YYY"), [Digits(Unit::ShortYear), Literal('Y')], "the longest part first");
        assert_eq!(_parts("DD.MM.YY"), [Digits(Unit::Day), Literal('.'), Digits(Unit::Month), Literal('.'), Digits(Unit::ShortYear)]);
    }

    /// A separator key types as the character the format writes where the caret is, or the next
    /// one — whichever separator the hand reaches for. A key the format has no use for, and one
    /// typed past the last thing it writes, type nothing.
    #[test]
    fn a_separator_types_as_the_one_the_format_writes_there() {
        assert_eq!(separator("YYYY-MM-DD", 4, '/'), Some('-'));
        assert_eq!(separator("DD/MM/YY", 2, ' '), Some('/'));
        assert_eq!(separator("HH:MM", 2, '.'), Some(':'));
        assert_eq!(separator("YYYY-MM-DD HH:MM", 10, '-'), Some(' '), "the one at the caret");
        assert_eq!(separator("YYYY-MM-DD HH:MM", 13, '/'), Some(':'));
        assert_eq!(separator("YYYY-MM-DD", 5, '-'), Some('-'), "from a digit's place, the next");
        assert_eq!(separator("YYYY-MM-DDTHH:MM", 10, 't'), Some('T'), "a letter the format writes");
        assert_eq!(separator("YYYY-MM-DDTHH:MM", 10, ' '), Some('T'));
        assert_eq!(separator("YYYY-MM-DD", 4, 'x'), None, "no separator");
        assert_eq!(separator("YYYY-MM-DD", 8, '-'), None, "nothing further to write");
    }

    /// A value fits when it is written as the format says and names a moment there is.
    #[test]
    fn a_value_fits_when_written_so_and_on_the_calendar() {
        assert!(fits("YYYY-MM-DD", "2026-12-04"));
        assert!(fits("YYYY-MM-DD", "2024-02-29"), "a leap year");
        assert!(!fits("YYYY-MM-DD", "2026-02-29"), "not a leap year");
        assert!(!fits("YYYY-MM-DD", "1900-02-29"), "a century is not, but every fourth one");
        assert!(fits("YYYY-MM-DD", "2000-02-29"));
        assert!(!fits("YYYY-MM-DD", "2026-13-01"), "no 13th month");
        assert!(!fits("YYYY-MM-DD", "2026-04-31"), "April has 30 days");
        assert!(!fits("YYYY-MM-DD", "2026-12-00"), "nor a 0th day");
        assert!(!fits("YYYY-MM-DD", "2026-2-3"), "every part written in full");
        assert!(!fits("YYYY-MM-DD", "2026/12/04"), "the separators the format writes");
        assert!(!fits("YYYY-MM-DD", "2026-12-045"), "nothing after");
        assert!(fits("MM-DD", "02-29"), "with no year, the 29th of February may be");
        assert!(fits("DD/MM/YY", "29/02/24") && !fits("DD/MM/YY", "29/02/25"), "YY is this century's");
        assert!(fits("HH:MM", "23:59") && !fits("HH:MM", "24:00") && !fits("HH:MM", "12:60"));
        assert!(fits("HH:MM:SS", "00:00:59") && !fits("HH:MM:SS", "00:00:60"));
        assert!(fits("hh:mm", "09:30"), "either case");
        assert!(!fits("YYYY-MM-DD", "２０２６-12-04"), "digits are ASCII ones");
    }

    /// An objection says what is asked for: a date, a time, or both.
    #[test]
    fn a_format_asks_for_a_date_a_time_or_both() {
        assert_eq!(kind("DD/MM/YY"), "a date");
        assert_eq!(kind("HH:MM"), "a time");
        assert_eq!(kind("YYYY-MM-DD HH:MM"), "a date and time");
    }

    /// A definition's format must make sense: no letter of a part left over, a part to type, and
    /// no unit twice. The default makes sense.
    #[test]
    fn a_definition_s_format_must_make_sense() {
        assert_eq!(problem(ISO_DATE), None);
        assert_eq!(problem("YYYY-MM-DDTHH:MM:SS"), None, "a T between is written as it is");
        assert_eq!(
            problem("YYYY-M-DD"),
            Some("\"YYYY-M-DD\" has a lone M — write each part as YYYY, YY, MM, DD, HH, MM or SS".into())
        );
        assert_eq!(
            problem("today"),
            Some("\"today\" has a lone d — write each part as YYYY, YY, MM, DD, HH, MM or SS".into())
        );
        assert_eq!(
            problem("--"),
            Some("\"--\" has no part to type — write one as YYYY, YY, MM, DD, HH, MM or SS".into())
        );
        assert_eq!(problem("YYYY YY"), Some("\"YYYY YY\" has the year twice".into()));
    }
}
