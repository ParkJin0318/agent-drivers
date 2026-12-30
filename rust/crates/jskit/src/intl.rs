mod collate;
mod date;
mod locale;

use jiff::tz::TimeZone;

pub use collate::{Collator, compare};
pub use locale::{canonical_locale, language_name};

crate::string_enum! {
    pub enum Style { Numeric = "numeric", TwoDigit = "2-digit", Short = "short", Long = "long", Medium = "medium", Full = "full" }
    pub enum RelativeUnit { Second = "second", Minute = "minute", Hour = "hour", Day = "day", Week = "week", Month = "month", Year = "year" }
}

/// `Intl.DateTimeFormatOptions`; `time_zone: None` is the system zone.
#[derive(Clone, Debug, Default)]
pub struct DateOptions {
    pub weekday: Option<Style>,
    pub year: Option<Style>,
    pub month: Option<Style>,
    pub day: Option<Style>,
    pub hour: Option<Style>,
    pub minute: Option<Style>,
    pub second: Option<Style>,
    pub hour12: Option<bool>,
    pub date_style: Option<Style>,
    pub time_style: Option<Style>,
    pub time_zone: Option<TimeZone>,
}

/// One entry of `formatToParts`: the part type (`"hour"`, `"literal"`, `"dayPeriod"` …) and its text.
pub type DatePart = (&'static str, String);

/// `new Intl.DateTimeFormat(tag, options).formatToParts(ms)` for Korean, Swedish and, for every other tag, US English.
/// Time zone names, which `timeStyle: "long"` and `"full"` add, are left out.
pub fn date_parts(tag: &str, options: &DateOptions, ms: i64) -> Vec<DatePart> {
    date::parts(Language::of(tag), options, ms)
}

/// `new Intl.DateTimeFormat(tag, options).format(ms)`.
pub fn date(tag: &str, options: &DateOptions, ms: i64) -> String {
    date_parts(tag, options, ms).into_iter().map(|(_, text)| text).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Language {
    English,
    Korean,
    Swedish,
}

impl Language {
    fn of(tag: &str) -> Self {
        match tag.split('-').next() {
            Some("ko") => Language::Korean,
            Some("sv") => Language::Swedish,
            _ => Language::English,
        }
    }
}

/// Which plural form `Intl.PluralRules` selects, for the locales the catalogs have.
pub fn plural(tag: &str, ordinal: bool, count: f64) -> &'static str {
    if !tag.starts_with("en") {
        return "other";
    }
    let count = count.abs();
    if !ordinal {
        return if count == 1.0 { "one" } else { "other" };
    }
    let (ten, hundred) = (count % 10.0, count % 100.0);
    if ten == 1.0 && hundred != 11.0 {
        "one"
    } else if ten == 2.0 && hundred != 12.0 {
        "two"
    } else if ten == 3.0 && hundred != 13.0 {
        "few"
    } else {
        "other"
    }
}

/// `value.toLocaleString(tag)`: grouped, at most three fraction digits. English and Korean write numbers alike.
pub fn number(_tag: &str, value: f64) -> String {
    grouped(value, false)
}

fn grouped(value: f64, half_even: bool) -> String {
    let sign = if value.is_sign_negative() && !value.is_nan() { "-" } else { "" };
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value.is_infinite() {
        return format!("{sign}∞");
    }
    let (whole, fraction) = rounded(value.abs(), half_even);
    let mut out = String::with_capacity(whole.len() * 4 / 3 + 5);
    out.push_str(sign);
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    if !fraction.is_empty() {
        out.push('.');
        out.push_str(&fraction);
    }
    out
}

fn rounded(value: f64, half_even: bool) -> (String, String) {
    const DIGITS: usize = 3;
    let text = value.to_string();
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    if fraction.len() <= DIGITS {
        return (whole.to_owned(), fraction.to_owned());
    }
    let mut digits: Vec<u8> = whole.bytes().chain(fraction.bytes().take(DIGITS)).collect();
    let tail = &fraction[DIGITS..];
    if tail > "5" || tail == "5" && (!half_even || digits.last().is_some_and(|digit| digit % 2 == 1)) {
        let nines = digits.iter().rev().take_while(|digit| **digit == b'9').count();
        let kept = digits.len() - nines;
        digits[kept..].fill(b'0');
        match kept.checked_sub(1) {
            Some(last) => digits[last] += 1,
            None => digits.insert(0, b'1'),
        }
    }
    let text: String = digits.into_iter().map(char::from).collect();
    let (whole, fraction) = text.split_at(text.len() - DIGITS);
    (whole.to_owned(), fraction.trim_end_matches('0').to_owned())
}

/// `new Intl.RelativeTimeFormat(tag, { numeric, style }).format(value, unit)`.
pub fn relative(tag: &str, value: f64, unit: RelativeUnit, auto: bool, short: bool) -> String {
    let korean = Language::of(tag) == Language::Korean;
    if auto && let Some(word) = relative_word(korean, value, unit, short) {
        return word.to_owned();
    }
    let count = grouped(value.abs(), true);
    if korean {
        let unit = match unit {
            RelativeUnit::Second => "초",
            RelativeUnit::Minute => "분",
            RelativeUnit::Hour => "시간",
            RelativeUnit::Day => "일",
            RelativeUnit::Week => "주",
            RelativeUnit::Month => "개월",
            RelativeUnit::Year => "년",
        };
        return format!("{count}{unit} {}", if value.is_sign_negative() { "전" } else { "후" });
    }
    let plural = if count == "1" { "" } else { "s" };
    let unit = match (unit, short) {
        (RelativeUnit::Second, true) => "sec.".to_owned(),
        (RelativeUnit::Minute, true) => "min.".to_owned(),
        (RelativeUnit::Hour, true) => "hr.".to_owned(),
        (RelativeUnit::Week, true) => "wk.".to_owned(),
        (RelativeUnit::Month, true) => "mo.".to_owned(),
        (RelativeUnit::Year, true) => "yr.".to_owned(),
        (unit, _) => format!("{unit}{plural}"),
    };
    if value.is_sign_negative() { format!("{count} {unit} ago") } else { format!("in {count} {unit}") }
}

fn relative_word(korean: bool, value: f64, unit: RelativeUnit, short: bool) -> Option<&'static str> {
    use RelativeUnit::{Day, Hour, Minute, Month, Second, Week, Year};
    let near = [-2, -1, 0, 1, 2].into_iter().find(|step| (value * 100.0).round() == f64::from(step * 100))?;
    Some(match (korean, unit, near, short) {
        (false, Second, 0, _) => "now",
        (false, Minute, 0, _) => "this minute",
        (false, Hour, 0, _) => "this hour",
        (false, Day, -1, _) => "yesterday",
        (false, Day, 0, _) => "today",
        (false, Day, 1, _) => "tomorrow",
        (false, Week, -1, false) => "last week",
        (false, Week, 0, false) => "this week",
        (false, Week, 1, false) => "next week",
        (false, Month, -1, false) => "last month",
        (false, Month, 0, false) => "this month",
        (false, Month, 1, false) => "next month",
        (false, Year, -1, false) => "last year",
        (false, Year, 0, false) => "this year",
        (false, Year, 1, false) => "next year",
        (false, Week, -1, true) => "last wk.",
        (false, Week, 0, true) => "this wk.",
        (false, Week, 1, true) => "next wk.",
        (false, Month, -1, true) => "last mo.",
        (false, Month, 0, true) => "this mo.",
        (false, Month, 1, true) => "next mo.",
        (false, Year, -1, true) => "last yr.",
        (false, Year, 0, true) => "this yr.",
        (false, Year, 1, true) => "next yr.",
        (true, Second, 0, _) => "지금",
        (true, Minute, 0, _) => "현재 분",
        (true, Hour, 0, _) => "현재 시간",
        (true, Day, -2, _) => "그저께",
        (true, Day, -1, _) => "어제",
        (true, Day, 0, _) => "오늘",
        (true, Day, 1, _) => "내일",
        (true, Day, 2, _) => "모레",
        (true, Week, -1, _) => "지난주",
        (true, Week, 0, _) => "이번 주",
        (true, Week, 1, _) => "다음 주",
        (true, Month, -1, _) => "지난달",
        (true, Month, 0, _) => "이번 달",
        (true, Month, 1, _) => "다음 달",
        (true, Year, -1, _) => "작년",
        (true, Year, 0, _) => "올해",
        (true, Year, 1, _) => "내년",
        _ => return None,
    })
}
