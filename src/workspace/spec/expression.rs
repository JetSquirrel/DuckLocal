//! What a person types into a `filter` with a `type`, as the predicate that
//! stands in for its `$name`.
//!
//! ```text
//! filter "period" { type = "time"    column = order_date  default = "last 30 days" }
//! filter "region" { type = "string"  column = region      default = "east%, -east-test" }
//! filter "size"   { type = "number"  column = amount      default = ">= 10 and < 100" }
//! ```
//!
//! The grammar is a subset of Malloy's filter expressions, in Malloy's
//! spelling, so that it is not one more thing to learn (see ADR 0002):
//!
//! * **string**: clauses separated by `,`; `%` and `_` are wildcards, `-`
//!   in front negates, `null` and `empty` are words, `\` escapes. Positive
//!   clauses are OR'd and negated ones AND'd: `joy%, -%sad%` is "starts with
//!   joy and does not contain sad".
//! * **number**: clauses separated by `,`, OR'd; each a comparison (`42`,
//!   `!= 15`, `>= 10`), or several joined by `and`; `null`.
//! * **time**: one span — `today`, `last week`, `last 30 days`, `2026-Q3`,
//!   `3 months ago`, `2026-01 to 2026-04`, `before 2026`, ... — as
//!   `col >= 'START' AND col < 'END'`.
//!
//! The text is parsed here, never pasted: values reach the SQL only as
//! literals this module writes, quotes doubled, and the column only as a
//! quoted identifier, so nothing typed can turn a read into anything else.
//!
//! A time span's bounds carry the dashboard's offset as untyped strings
//! (`'2026-09-01 00:00:00+08:00'`), and DuckDB casts them to the column's
//! type: a `TIMESTAMPTZ` honours the offset — the span is that zone's day —
//! while a `DATE` or `TIMESTAMP`, which names no zone, compares wall clock to
//! wall clock. That is `zone.rs`'s rule: only a `TIMESTAMPTZ` moves.

use chrono::{
    Datelike as _, Days, FixedOffset, Local, Months, NaiveDate, NaiveDateTime, Offset as _,
    TimeZone as _, Utc,
};

use super::zone::Zone;

/// What a typed filter compares, so how its text is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Time,
    String,
    Number,
}

/// The names `type` may give, for the message when it gives another.
pub(crate) const KINDS: &[&str] = &["time", "string", "number"];

impl Kind {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "time" => Some(Self::Time),
            "string" => Some(Self::String),
            "number" => Some(Self::Number),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Time => "time",
            Self::String => "string",
            Self::Number => "number",
        }
    }

    /// What this kind accepts, said in a line, for a parse error to end on.
    fn accepts(self) -> &'static str {
        match self {
            Self::Time => {
                "a time filter reads today, yesterday, this|last|next week, last 30 days, \
                 3 months ago, 2026, 2026-Q3, 2026-09, 2026-09-01, A to B, before|after|starting|through A, null"
            }
            Self::String => {
                "a string filter reads values separated by commas: web, app%, %ops%, -test, null, empty"
            }
            Self::Number => {
                "a number filter reads comparisons separated by commas: 42, != 15, >= 10 and < 100, null"
            }
        }
    }
}

/// The time a time filter is read at, and the zone its days are in.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock {
    /// Now, on the zone's wall clock.
    pub now: NaiveDateTime,
    pub zone: Zone,
}

impl Clock {
    /// Now, in `zone`; with none, in the zone of this computer — the reader's
    /// today, as a dashboard without a `timezone` is read by whoever has it
    /// open.
    pub(crate) fn now(zone: Option<Zone>) -> Self {
        let zone = zone.unwrap_or(Zone::Local);
        let now = match zone {
            Zone::Utc => Utc::now().naive_utc(),
            Zone::Local => Local::now().naive_local(),
            Zone::Fixed(offset) => Utc::now().with_timezone(&offset).naive_local(),
        };
        Self { now, zone }
    }

    /// The zone's offset at `local`, its own wall-clock time: a local zone's
    /// can differ either side of a change of clocks.
    fn offset_at(&self, local: NaiveDateTime) -> FixedOffset {
        match self.zone {
            Zone::Utc => Utc.fix(),
            Zone::Fixed(offset) => offset,
            Zone::Local => match Local.offset_from_local_datetime(&local).earliest() {
                Some(offset) => offset.fix(),
                // A time the clocks skip over: the offset in force before it.
                None => Local.offset_from_utc_datetime(&local).fix(),
            },
        }
    }

    /// `local` as a bound DuckDB casts to the column's type.
    fn bound(&self, local: NaiveDateTime) -> String {
        let offset = self.offset_at(local);
        let at = offset
            .from_local_datetime(&local)
            .single()
            .expect("a fixed offset maps every local time to one instant");
        crate::sql::literal(&at.format("%Y-%m-%d %H:%M:%S%:z").to_string())
    }
}

/// Whether `text` reads as a `kind` filter, without a clock: what `check`
/// asks of a `default`.
pub(crate) fn check(kind: Kind, text: &str) -> Result<(), String> {
    match kind {
        Kind::String => strings(text).map(drop),
        Kind::Number => numbers(text).map(drop),
        Kind::Time => time(text).map(drop),
    }
}

/// The predicate `text` stands for on `column` — SQL that names a column,
/// quoted, as `Filter::column_sql` writes it — read at `clock`. Blank text
/// filters nothing: `TRUE`, as a filter with nothing picked is.
pub(crate) fn predicate(
    kind: Kind,
    column: &str,
    text: &str,
    clock: &Clock,
) -> Result<String, String> {
    if text.trim().is_empty() {
        return Ok("TRUE".into());
    }
    match kind {
        Kind::String => strings(text).map(|clauses| string_sql(column, &clauses)),
        Kind::Number => numbers(text).map(|clauses| number_sql(column, &clauses)),
        Kind::Time => time(text).map(|filter| time_sql(column, &filter, clock)),
    }
}

fn refuse(kind: Kind, text: &str, why: &str) -> String {
    format!("{:?}: {why}; {}", text.trim(), kind.accepts())
}

// ---------------------------------------------------------------- strings

#[derive(Debug, Clone, PartialEq)]
enum Match {
    Equal(String),
    /// A `LIKE` pattern with `\` as its escape.
    Like(String),
    Null,
    /// NULL or `''`.
    Empty,
}

#[derive(Debug, Clone, PartialEq)]
struct StringClause {
    negated: bool,
    matches: Match,
}

/// The clauses of a string filter. A clause left blank — `web, ` — is no
/// clause; one with only `-` is a mistake.
fn strings(text: &str) -> Result<Vec<StringClause>, String> {
    // Characters with whether a `\` came before them; the escape itself goes.
    let mut clauses: Vec<Vec<(char, bool)>> = vec![Vec::new()];
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some(next) => clauses.last_mut().unwrap().push((next, true)),
                None => {
                    return Err(refuse(
                        Kind::String,
                        text,
                        "it ends in \\, which escapes the character after it",
                    ))
                }
            },
            ',' => clauses.push(Vec::new()),
            _ => clauses.last_mut().unwrap().push((ch, false)),
        }
    }
    let mut out = Vec::new();
    for mut clause in clauses {
        // Space at either end is not part of the value unless escaped.
        while clause.first().is_some_and(|(c, e)| !e && c.is_whitespace()) {
            clause.remove(0);
        }
        while clause.last().is_some_and(|(c, e)| !e && c.is_whitespace()) {
            clause.pop();
        }
        if clause.is_empty() {
            continue;
        }
        let negated = clause[0] == ('-', false);
        if negated {
            clause.remove(0);
            if clause.is_empty() {
                return Err(refuse(
                    Kind::String,
                    text,
                    "a - stands before the value it excludes",
                ));
            }
        }
        let plain: String = clause.iter().map(|(c, _)| c).collect();
        let unescaped = clause.iter().all(|(_, e)| !e);
        let matches = if unescaped && plain.eq_ignore_ascii_case("null") {
            Match::Null
        } else if unescaped && plain.eq_ignore_ascii_case("empty") {
            Match::Empty
        } else if clause.iter().any(|(c, e)| !e && matches!(c, '%' | '_')) {
            let mut pattern = String::new();
            for (c, escaped) in &clause {
                if *c == '\\' || (*escaped && matches!(c, '%' | '_')) {
                    pattern.push('\\');
                }
                pattern.push(*c);
            }
            Match::Like(pattern)
        } else {
            Match::Equal(plain)
        };
        out.push(StringClause { negated, matches });
    }
    if out.is_empty() {
        return Err(refuse(Kind::String, text, "it names no value"));
    }
    Ok(out)
}

fn string_sql(column: &str, clauses: &[StringClause]) -> String {
    let one = |m: &Match| match m {
        Match::Equal(value) => format!("{column} = {}", crate::sql::literal(value)),
        Match::Like(pattern) => {
            format!("{column} LIKE {} ESCAPE '\\'", crate::sql::literal(pattern))
        }
        Match::Null => format!("{column} IS NULL"),
        Match::Empty => format!("({column} IS NULL OR {column} = '')"),
    };
    // "Not this value" keeps the rows that have no value: excluding a value
    // is not also asking for every NULL to go.
    let not = |m: &Match| match m {
        Match::Equal(value) => format!("{column} IS DISTINCT FROM {}", crate::sql::literal(value)),
        Match::Like(pattern) => format!(
            "({column} NOT LIKE {} ESCAPE '\\' OR {column} IS NULL)",
            crate::sql::literal(pattern)
        ),
        Match::Null => format!("{column} IS NOT NULL"),
        Match::Empty => format!("({column} IS NOT NULL AND {column} <> '')"),
    };
    let positive: Vec<String> = clauses
        .iter()
        .filter(|c| !c.negated)
        .map(|c| one(&c.matches))
        .collect();
    let mut parts: Vec<String> = Vec::new();
    match positive.len() {
        0 => {}
        1 => parts.push(positive[0].clone()),
        _ => parts.push(format!("({})", positive.join(" OR "))),
    }
    parts.extend(
        clauses
            .iter()
            .filter(|c| c.negated)
            .map(|c| not(&c.matches)),
    );
    format!("({})", parts.join(" AND "))
}

// ---------------------------------------------------------------- numbers

#[derive(Debug, Clone, PartialEq)]
enum NumberClause {
    Null {
        negated: bool,
    },
    /// Comparisons that must all hold: operator and the number as written.
    All(Vec<(&'static str, String)>),
}

fn numbers(text: &str) -> Result<Vec<NumberClause>, String> {
    let mut out = Vec::new();
    for clause in text.split(',') {
        let clause = clause.trim();
        if clause.is_empty() {
            continue;
        }
        match clause.to_ascii_lowercase().as_str() {
            "null" => {
                out.push(NumberClause::Null { negated: false });
                continue;
            }
            "-null" => {
                out.push(NumberClause::Null { negated: true });
                continue;
            }
            _ => {}
        }
        let mut all = Vec::new();
        for comparison in split_and(clause) {
            let comparison = comparison.trim();
            let (op, rest) = ["<=", ">=", "!=", "<", ">", "="]
                .iter()
                .find_map(|op| comparison.strip_prefix(op).map(|rest| (*op, rest)))
                .unwrap_or(("=", comparison));
            let number = rest.trim();
            if !is_number(number) {
                return Err(refuse(
                    Kind::Number,
                    text,
                    &format!("{comparison:?} is not a comparison with a number"),
                ));
            }
            all.push((op, number.to_string()));
        }
        out.push(NumberClause::All(all));
    }
    if out.is_empty() {
        return Err(refuse(Kind::Number, text, "it names no number"));
    }
    Ok(out)
}

/// `clause` split on the word `and`, in any case.
fn split_and(clause: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let lower = clause.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find("and") {
        let at = from + at;
        let before = lower[..at].chars().next_back();
        let after = lower[at + 3..].chars().next();
        if before.is_some_and(char::is_whitespace) && after.is_some_and(char::is_whitespace) {
            parts.push(&clause[start..at]);
            start = at + 3;
        }
        from = at + 3;
    }
    parts.push(&clause[start..]);
    parts
}

/// A decimal number as SQL reads one: `-12`, `3.5`, `.5`, `1e6`.
fn is_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = match digits.find(['e', 'E']) {
        Some(at) => (&digits[..at], Some(&digits[at + 1..])),
        None => (digits, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all_digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    let mantissa_ok =
        !(whole.is_empty() && fraction.is_empty()) && all_digits(whole) && all_digits(fraction);
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && all_digits(e)
    });
    mantissa_ok && exponent_ok
}

fn number_sql(column: &str, clauses: &[NumberClause]) -> String {
    let parts: Vec<String> = clauses
        .iter()
        .map(|clause| match clause {
            NumberClause::Null { negated: false } => format!("{column} IS NULL"),
            NumberClause::Null { negated: true } => format!("{column} IS NOT NULL"),
            NumberClause::All(all) => {
                let each: Vec<String> = all
                    .iter()
                    .map(|(op, number)| format!("{column} {op} {number}"))
                    .collect();
                match each.len() {
                    1 => each[0].clone(),
                    _ => format!("({})", each.join(" AND ")),
                }
            }
        })
        .collect();
    format!("({})", parts.join(" OR "))
}

// ---------------------------------------------------------------- time

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl Unit {
    fn parse(word: &str) -> Option<Self> {
        match word.strip_suffix('s').unwrap_or(word) {
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            "quarter" => Some(Self::Quarter),
            "year" => Some(Self::Year),
            _ => None,
        }
    }

    /// The start of the unit holding `day`. Weeks start on Monday, as
    /// DuckDB's `date_trunc('week', …)` and ISO 8601 start them.
    fn start(self, day: NaiveDate) -> NaiveDate {
        match self {
            Self::Day => day,
            Self::Week => day - Days::new(day.weekday().num_days_from_monday().into()),
            Self::Month => day.with_day(1).unwrap(),
            Self::Quarter => {
                NaiveDate::from_ymd_opt(day.year(), (day.month0() / 3) * 3 + 1, 1).unwrap()
            }
            Self::Year => NaiveDate::from_ymd_opt(day.year(), 1, 1).unwrap(),
        }
    }

    /// `day` moved by `count` of these units, either way. `None` past the
    /// calendar's ends.
    fn shift(self, day: NaiveDate, count: i64) -> Option<NaiveDate> {
        let (days, months) = match self {
            Self::Day => (count, 0),
            Self::Week => (count.checked_mul(7)?, 0),
            Self::Month => (0, count),
            Self::Quarter => (0, count.checked_mul(3)?),
            Self::Year => (0, count.checked_mul(12)?),
        };
        let day = if days >= 0 {
            day.checked_add_days(Days::new(days as u64))?
        } else {
            day.checked_sub_days(Days::new(days.unsigned_abs()))?
        };
        let months_u32 = u32::try_from(months.unsigned_abs()).ok()?;
        if months >= 0 {
            day.checked_add_months(Months::new(months_u32))
        } else {
            day.checked_sub_months(Months::new(months_u32))
        }
    }
}

/// A stretch of days: `count` units from the start of the unit `offset` away
/// from the one holding today, or from a date written out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Span {
    Relative { unit: Unit, offset: i64, count: i64 },
    Absolute { start: NaiveDate, unit: Unit },
}

impl Span {
    /// Its first day and the day after its last, read at `today`. `None`
    /// outside years 1 to 9999, which no literal can name.
    fn days(self, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
        let (unit, start, count) = match self {
            Self::Relative {
                unit,
                offset,
                count,
            } => (unit, unit.shift(unit.start(today), offset)?, count),
            Self::Absolute { start, unit } => (unit, start, 1),
        };
        let end = unit.shift(start, count)?;
        // Years as DuckDB writes them in a literal: four digits, after year 0.
        let written = |day: NaiveDate| (1..=9999).contains(&day.year());
        (written(start) && written(end)).then_some((start, end))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimeFilter {
    In(Span),
    /// From the start of the first up to the start of the second.
    Range(Span, Span),
    Before(Span),
    Starting(Span),
    After(Span),
    Through(Span),
    Null {
        negated: bool,
    },
}

/// The most units a relative span may count: past this it is a typo, and
/// past the calendar's ends chrono has no date for it.
const MAX_COUNT: i64 = 100_000;

fn time(text: &str) -> Result<TimeFilter, String> {
    let lower = text.trim().to_ascii_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    let refused = |why: &str| refuse(Kind::Time, text, why);
    match words.as_slice() {
        [] => Err(refused("it names no time")),
        ["null"] => Ok(TimeFilter::Null { negated: false }),
        ["-null"] => Ok(TimeFilter::Null { negated: true }),
        ["before", rest @ ..] => span(rest).map(TimeFilter::Before).map_err(|w| refused(&w)),
        ["after", rest @ ..] => span(rest).map(TimeFilter::After).map_err(|w| refused(&w)),
        ["starting", rest @ ..] => span(rest)
            .map(TimeFilter::Starting)
            .map_err(|w| refused(&w)),
        ["through", rest @ ..] => span(rest).map(TimeFilter::Through).map_err(|w| refused(&w)),
        _ => match words.iter().position(|w| *w == "to") {
            Some(at) => {
                let from = span(&words[..at]).map_err(|w| refused(&w))?;
                let to = span(&words[at + 1..]).map_err(|w| refused(&w))?;
                Ok(TimeFilter::Range(from, to))
            }
            None => span(&words).map(TimeFilter::In).map_err(|w| refused(&w)),
        },
    }
}

fn span(words: &[&str]) -> Result<Span, String> {
    let relative = |unit, offset, count| Span::Relative {
        unit,
        offset,
        count,
    };
    let unit = |word: &str| {
        Unit::parse(word)
            .ok_or_else(|| format!("{word:?} is not a unit: day, week, month, quarter or year"))
    };
    let count = |word: &str| match word.parse::<i64>() {
        Ok(n) if (1..=MAX_COUNT).contains(&n) => Ok(n),
        _ => Err(format!("{word:?} is not a count from 1 to {MAX_COUNT}")),
    };
    match words {
        [] => Err("a span of time is missing".into()),
        ["today"] => Ok(relative(Unit::Day, 0, 1)),
        ["yesterday"] => Ok(relative(Unit::Day, -1, 1)),
        ["tomorrow"] => Ok(relative(Unit::Day, 1, 1)),
        ["this", u] => Ok(relative(unit(u)?, 0, 1)),
        ["last", u] => Ok(relative(unit(u)?, -1, 1)),
        ["next", u] => Ok(relative(unit(u)?, 1, 1)),
        ["last", n, u] => {
            let n = count(n)?;
            Ok(relative(unit(u)?, -n, n))
        }
        ["next", n, u] => Ok(relative(unit(u)?, 1, count(n)?)),
        [n, u, "ago"] if is_digits(n) => Ok(relative(unit(u)?, -count(n)?, 1)),
        [n, u] if is_digits(n) => {
            let n = count(n)?;
            Ok(relative(unit(u)?, 1 - n, n))
        }
        [one] => literal(one),
        _ => Err(format!("{:?} is not a span of time", words.join(" "))),
    }
}

fn is_digits(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| c.is_ascii_digit())
}

/// `2026`, `2026-q3`, `2026-09`, `2026-09-01`.
fn literal(word: &str) -> Result<Span, String> {
    let wrong = || format!("{word:?} is not a time it knows");
    let parts: Vec<&str> = word.split('-').collect();
    let number = |s: &str, len: usize| -> Option<u32> {
        (s.len() == len && s.chars().all(|c| c.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    let year = number(parts[0], 4).ok_or_else(wrong)? as i32;
    let (start, unit) = match parts.as_slice() {
        [_] => (NaiveDate::from_ymd_opt(year, 1, 1), Unit::Year),
        [_, q] if q.starts_with('q') => {
            let quarter = number(&q[1..], 1).filter(|q| (1..=4).contains(q));
            (
                quarter.and_then(|q| NaiveDate::from_ymd_opt(year, (q - 1) * 3 + 1, 1)),
                Unit::Quarter,
            )
        }
        [_, m] => (
            number(m, 2).and_then(|m| NaiveDate::from_ymd_opt(year, m, 1)),
            Unit::Month,
        ),
        [_, m, d] => (
            number(m, 2)
                .zip(number(d, 2))
                .and_then(|(m, d)| NaiveDate::from_ymd_opt(year, m, d)),
            Unit::Day,
        ),
        _ => (None, Unit::Day),
    };
    start
        .map(|start| Span::Absolute { start, unit })
        .ok_or_else(wrong)
}

fn time_sql(column: &str, filter: &TimeFilter, clock: &Clock) -> String {
    let today = clock.now.date();
    let midnight = |day: NaiveDate| clock.bound(day.and_hms_opt(0, 0, 0).unwrap());
    let at_least = |day| format!("{column} >= {}", midnight(day));
    let below = |day| format!("{column} < {}", midnight(day));
    // A span outside years 1 to 9999 holds no row anyone has.
    let days = |span: Span| span.days(today);
    let sql = match *filter {
        TimeFilter::Null { negated: false } => format!("{column} IS NULL"),
        TimeFilter::Null { negated: true } => format!("{column} IS NOT NULL"),
        TimeFilter::In(span) => match days(span) {
            Some((start, end)) => format!("{} AND {}", at_least(start), below(end)),
            None => "FALSE".into(),
        },
        TimeFilter::Range(from, to) => match days(from).zip(days(to)) {
            Some(((start, _), (end, _))) => format!("{} AND {}", at_least(start), below(end)),
            None => "FALSE".into(),
        },
        TimeFilter::Before(span) => days(span).map_or("FALSE".into(), |(start, _)| below(start)),
        TimeFilter::Starting(span) => {
            days(span).map_or("FALSE".into(), |(start, _)| at_least(start))
        }
        TimeFilter::After(span) => days(span).map_or("FALSE".into(), |(_, end)| at_least(end)),
        TimeFilter::Through(span) => days(span).map_or("FALSE".into(), |(_, end)| below(end)),
    };
    format!("({sql})")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Thursday, 10 December 2026, 09:30, eight hours east of UTC.
    fn clock() -> Clock {
        Clock {
            now: NaiveDate::from_ymd_opt(2026, 12, 10)
                .unwrap()
                .and_hms_opt(9, 30, 0)
                .unwrap(),
            zone: Zone::Fixed(FixedOffset::east_opt(8 * 3600).unwrap()),
        }
    }

    fn time_of(text: &str) -> String {
        predicate(Kind::Time, "\"t\"", text, &clock()).unwrap()
    }

    fn span_of(start: &str, end: &str) -> String {
        format!("(\"t\" >= '{start} 00:00:00+08:00' AND \"t\" < '{end} 00:00:00+08:00')")
    }

    #[test]
    fn relative_spans_read_from_the_clock() {
        assert_eq!(time_of("today"), span_of("2026-12-10", "2026-12-11"));
        assert_eq!(time_of("yesterday"), span_of("2026-12-09", "2026-12-10"));
        assert_eq!(time_of("Tomorrow"), span_of("2026-12-11", "2026-12-12"));
        // The week starts on Monday, 7 December.
        assert_eq!(time_of("this week"), span_of("2026-12-07", "2026-12-14"));
        assert_eq!(time_of("last week"), span_of("2026-11-30", "2026-12-07"));
        assert_eq!(time_of("next month"), span_of("2027-01-01", "2027-02-01"));
        assert_eq!(time_of("this quarter"), span_of("2026-10-01", "2027-01-01"));
        assert_eq!(time_of("last year"), span_of("2025-01-01", "2026-01-01"));
        // `last N` is the N whole units before this one, today left out.
        assert_eq!(time_of("last 3 days"), span_of("2026-12-07", "2026-12-10"));
        assert_eq!(
            time_of("last 2 months"),
            span_of("2026-10-01", "2026-12-01")
        );
        assert_eq!(time_of("next 2 weeks"), span_of("2026-12-14", "2026-12-28"));
        // `N units` ends with this one, today in it.
        assert_eq!(time_of("2 days"), span_of("2026-12-09", "2026-12-11"));
        assert_eq!(time_of("1 month"), span_of("2026-12-01", "2027-01-01"));
        assert_eq!(time_of("2 days ago"), span_of("2026-12-08", "2026-12-09"));
        assert_eq!(
            time_of("1 quarter ago"),
            span_of("2026-07-01", "2026-10-01")
        );
    }

    #[test]
    fn written_times_and_ranges() {
        assert_eq!(time_of("2026"), span_of("2026-01-01", "2027-01-01"));
        assert_eq!(time_of("2026-Q4"), span_of("2026-10-01", "2027-01-01"));
        assert_eq!(time_of("2026-02"), span_of("2026-02-01", "2026-03-01"));
        assert_eq!(time_of("2024-02-29"), span_of("2024-02-29", "2024-03-01"));
        // A range runs up to, not into, the start of its end.
        assert_eq!(
            time_of("2026-01 to 2026-04"),
            span_of("2026-01-01", "2026-04-01")
        );
        assert_eq!(
            time_of("last month to today"),
            span_of("2026-11-01", "2026-12-10")
        );
        assert_eq!(
            time_of("before 2026"),
            "(\"t\" < '2026-01-01 00:00:00+08:00')"
        );
        assert_eq!(
            time_of("starting this week"),
            "(\"t\" >= '2026-12-07 00:00:00+08:00')"
        );
        assert_eq!(
            time_of("after 2026-Q3"),
            "(\"t\" >= '2026-10-01 00:00:00+08:00')"
        );
        assert_eq!(
            time_of("through yesterday"),
            "(\"t\" < '2026-12-10 00:00:00+08:00')"
        );
        assert_eq!(time_of("null"), "(\"t\" IS NULL)");
        assert_eq!(time_of("-null"), "(\"t\" IS NOT NULL)");
    }

    #[test]
    fn a_time_it_does_not_know_is_refused_with_what_it_reads() {
        for text in [
            "last fortnight",
            "2026-13",
            "2026-02-30",
            "2026-Q5",
            "last 0 days",
            "next tuesday",
            "now",
            "2 weeks ago for 2 days",
            "before",
            "2026 to",
        ] {
            let error = check(Kind::Time, text).unwrap_err();
            assert!(error.contains("a time filter reads"), "{text}: {error}");
        }
        assert!(
            check(Kind::Time, "Jan 2026")
                .unwrap_err()
                .contains("\"jan 2026\" is not a span of time"),
            "words that are not a count are not read as one"
        );
    }

    #[test]
    fn a_span_past_the_calendar_holds_nothing() {
        assert_eq!(time_of("100000 years ago"), "(FALSE)");
        assert_eq!(time_of("next 7974 years"), "(FALSE)");
    }

    fn string_of(text: &str) -> String {
        predicate(Kind::String, "\"c\"", text, &clock()).unwrap()
    }

    #[test]
    fn string_clauses_include_by_or_and_exclude_by_and() {
        assert_eq!(string_of("web"), "(\"c\" = 'web')");
        assert_eq!(
            string_of(" web , app "),
            "((\"c\" = 'web' OR \"c\" = 'app'))"
        );
        assert_eq!(
            string_of("joy%, -%sad%"),
            "(\"c\" LIKE 'joy%' ESCAPE '\\' AND (\"c\" NOT LIKE '%sad%' ESCAPE '\\' OR \"c\" IS NULL))"
        );
        assert_eq!(string_of("-test"), "(\"c\" IS DISTINCT FROM 'test')");
        assert_eq!(string_of("null"), "(\"c\" IS NULL)");
        assert_eq!(string_of("-NULL"), "(\"c\" IS NOT NULL)");
        assert_eq!(string_of("empty"), "((\"c\" IS NULL OR \"c\" = ''))");
        assert_eq!(
            string_of("web,"),
            "(\"c\" = 'web')",
            "a blank clause is none"
        );
    }

    #[test]
    fn escapes_keep_what_they_escape() {
        assert_eq!(string_of("\\null"), "(\"c\" = 'null')");
        assert_eq!(string_of("a\\,b"), "(\"c\" = 'a,b')");
        assert_eq!(string_of("\\-1"), "(\"c\" = '-1')");
        assert_eq!(string_of("100\\%"), "(\"c\" = '100%')");
        assert_eq!(
            string_of("100\\%%"),
            "(\"c\" LIKE '100\\%%' ESCAPE '\\')",
            "an escaped % is a percent sign in a pattern"
        );
        assert_eq!(string_of("it's"), "(\"c\" = 'it''s')");
        assert_eq!(string_of("\\ x\\ "), "(\"c\" = ' x ')");
        assert!(check(Kind::String, "x\\").is_err());
        assert!(check(Kind::String, "-").is_err());
        assert!(check(Kind::String, " , ").is_err());
    }

    fn number_of(text: &str) -> String {
        predicate(Kind::Number, "\"n\"", text, &clock()).unwrap()
    }

    #[test]
    fn number_clauses_are_comparisons() {
        assert_eq!(number_of("42"), "(\"n\" = 42)");
        assert_eq!(
            number_of("1, 2.5, -3"),
            "(\"n\" = 1 OR \"n\" = 2.5 OR \"n\" = -3)"
        );
        assert_eq!(number_of("!= 15"), "(\"n\" != 15)");
        assert_eq!(
            number_of(">= 10 AND < 1e3"),
            "((\"n\" >= 10 AND \"n\" < 1e3))"
        );
        assert_eq!(number_of("null, > 0"), "(\"n\" IS NULL OR \"n\" > 0)");
        assert_eq!(number_of("-null"), "(\"n\" IS NOT NULL)");
        for text in [
            "ten",
            "> ",
            "1; DROP TABLE t",
            "1 to 5",
            "0x10",
            "--1",
            "band 1",
        ] {
            assert!(check(Kind::Number, text).is_err(), "{text}");
        }
    }

    #[test]
    fn blank_text_filters_nothing() {
        assert_eq!(
            predicate(Kind::Time, "\"t\"", "  ", &clock()).unwrap(),
            "TRUE"
        );
    }

    /// The predicates select the rows they say, on the bundled DuckDB — a
    /// `TIMESTAMPTZ` by the zone's day, a `DATE` and a `TIMESTAMP` by the
    /// wall clock.
    #[test]
    fn predicates_select_their_rows_in_duckdb() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let count = |table: &str, kind: Kind, text: &str| -> i64 {
            let predicate = predicate(kind, "\"x\"", text, &clock()).unwrap();
            conn.query_row(
                &format!("SELECT count(*) FROM ({table}) AS t(x) WHERE {predicate}"),
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        let dates = "VALUES (DATE '2026-12-09'), (DATE '2026-12-10'), (NULL::DATE)";
        assert_eq!(count(dates, Kind::Time, "today"), 1);
        assert_eq!(count(dates, Kind::Time, "this week"), 2);
        assert_eq!(count(dates, Kind::Time, "-null"), 2);
        let wall = "VALUES (TIMESTAMP '2026-12-09 23:30:00'), (TIMESTAMP '2026-12-10 00:30:00')";
        assert_eq!(count(wall, Kind::Time, "today"), 1);
        // 2026-12-09 17:00 UTC is 01:00 on the 10th, eight hours east: today.
        let instants = "VALUES (TIMESTAMPTZ '2026-12-09 17:00:00+00'), \
                        (TIMESTAMPTZ '2026-12-09 15:00:00+00')";
        assert_eq!(count(instants, Kind::Time, "today"), 1);
        assert_eq!(count(instants, Kind::Time, "yesterday"), 1);

        let words = "VALUES ('web'), ('app'), ('web-test'), (NULL), ('')";
        assert_eq!(count(words, Kind::String, "web%, -%test"), 1);
        assert_eq!(count(words, Kind::String, "-web"), 4);
        assert_eq!(count(words, Kind::String, "empty"), 2);
        assert_eq!(count(words, Kind::String, "-empty"), 3);
        let numbers = "VALUES (1), (10), (15), (NULL::INTEGER)";
        assert_eq!(count(numbers, Kind::Number, ">= 10 and != 15"), 1);
        assert_eq!(count(numbers, Kind::Number, "1, null"), 2);
    }
}
