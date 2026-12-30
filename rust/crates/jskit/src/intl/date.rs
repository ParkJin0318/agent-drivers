use super::{DateOptions, DatePart, Language, Style};

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const KOREAN_WEEKDAYS: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];

#[derive(Default)]
struct Parts(Vec<DatePart>);

impl Parts {
    fn text(&mut self, text: &str) {
        match self.0.last_mut() {
            Some(("literal", last)) => last.push_str(text),
            _ => self.0.push(("literal", text.to_owned())),
        }
    }

    fn field(&mut self, kind: &'static str, value: impl ToString) {
        self.0.push((kind, value.to_string()));
    }

    fn digits(&mut self, kind: &'static str, value: i64, padded: bool) {
        self.field(kind, if padded { format!("{value:02}") } else { value.to_string() });
    }
}

struct Fields {
    weekday: Option<Style>,
    year: Option<Style>,
    month: Option<Style>,
    day: Option<Style>,
    hour: Option<Style>,
    minute: Option<Style>,
    second: Option<Style>,
}

impl Fields {
    fn of(language: Language, options: &DateOptions) -> Self {
        if options.date_style.is_some() || options.time_style.is_some() {
            return Self::styled(language, options);
        }
        let mut fields = Fields {
            weekday: options.weekday,
            year: options.year,
            month: options.month,
            day: options.day,
            hour: options.hour,
            minute: options.minute,
            second: options.second,
        };
        if !fields.has_date() && !fields.has_time() {
            (fields.year, fields.month, fields.day) = (Some(Style::Numeric), Some(Style::Numeric), Some(Style::Numeric));
        }
        fields
    }

    fn styled(language: Language, options: &DateOptions) -> Self {
        let date = options.date_style;
        let month = date.map(|style| match (language, style) {
            (_, Style::Long | Style::Full) => Style::Long,
            (Language::English, Style::Medium) => Style::Short,
            _ => Style::Numeric,
        });
        let two_digit_year = language == Language::English && date == Some(Style::Short);
        Fields {
            weekday: date.filter(|style| *style == Style::Full).map(|_| Style::Long),
            year: date.map(|_| if two_digit_year { Style::TwoDigit } else { Style::Numeric }),
            month,
            day: date.map(|_| Style::Numeric),
            hour: options.time_style.map(|_| Style::Numeric),
            minute: options.time_style.map(|_| Style::TwoDigit),
            second: options.time_style.filter(|style| *style != Style::Short).map(|_| Style::TwoDigit),
        }
    }

    fn has_date(&self) -> bool {
        self.weekday.is_some() || self.year.is_some() || self.month.is_some() || self.day.is_some()
    }

    fn has_time(&self) -> bool {
        self.hour.is_some() || self.minute.is_some() || self.second.is_some()
    }

    fn named_month(&self) -> bool {
        matches!(self.month, Some(Style::Short | Style::Long))
    }
}

fn two_digit(style: Option<Style>) -> bool {
    style == Some(Style::TwoDigit)
}

struct Clock {
    year: i64,
    month: i64,
    day: i64,
    weekday: usize,
    hour: i64,
    minute: i64,
    second: i64,
}

impl Clock {
    fn year(&self, parts: &mut Parts, style: Style) {
        match style {
            Style::TwoDigit => parts.digits("year", self.year % 100, true),
            _ => parts.field("year", self.year),
        }
    }
}

pub(super) fn parts(language: Language, options: &DateOptions, ms: i64) -> Vec<DatePart> {
    let at = match &options.time_zone {
        Some(zone) => crate::time::local(ms, zone),
        None => crate::time::here(ms),
    };
    let year = i64::from(at.year());
    let clock = Clock {
        year: if year > 0 { year } else { 1 - year },
        month: i64::from(at.month()),
        day: i64::from(at.day()),
        weekday: at.weekday().to_sunday_zero_offset() as usize,
        hour: i64::from(at.hour()),
        minute: i64::from(at.minute()),
        second: i64::from(at.second()),
    };
    let fields = Fields::of(language, options);
    let hour12 = options.hour12.unwrap_or(language != Language::Swedish);
    let mut out = Parts::default();
    match language {
        Language::English => english(&mut out, &fields, &clock, hour12),
        Language::Korean => korean(&mut out, &fields, &clock, hour12),
        Language::Swedish => swedish(&mut out, &fields, &clock, hour12),
    }
    out.0
}

fn english(out: &mut Parts, fields: &Fields, clock: &Clock, hour12: bool) {
    let weekday = fields.weekday.map(|style| if style == Style::Short { &WEEKDAYS[clock.weekday][..3] } else { WEEKDAYS[clock.weekday] });
    let mut weekday_last = None;
    let short_year = fields.month.is_none() && two_digit(fields.year) && fields.weekday == Some(Style::Short);
    match weekday {
        Some(name) if fields.day.is_some() || short_year => {
            out.field("weekday", name);
            out.text(if fields.month.is_some() { ", " } else { " " });
        }
        other => weekday_last = other,
    }
    if let Some(style) = fields.month {
        match style {
            Style::Short => out.field("month", &MONTHS[clock.month as usize - 1][..3]),
            Style::Long => out.field("month", MONTHS[clock.month as usize - 1]),
            _ => out.digits("month", clock.month, two_digit(fields.month)),
        }
    }
    let named = fields.named_month();
    if fields.day.is_some() {
        if fields.month.is_some() {
            out.text(if named { " " } else { "/" });
        }
        out.digits("day", clock.day, two_digit(fields.day));
    }
    if let Some(style) = fields.year {
        if fields.month.is_some() || fields.day.is_some() {
            out.text(match (fields.month.is_some(), named, fields.day.is_some()) {
                (true, false, _) => "/",
                (true, true, true) => ", ",
                _ => " ",
            });
        }
        clock.year(out, style);
    }
    if let Some(name) = weekday_last {
        if !out.0.is_empty() {
            out.text(" ");
        }
        out.field("weekday", name);
    }
    if !fields.has_time() {
        return;
    }
    if fields.has_date() {
        let only_weekday = fields.year.is_none() && fields.month.is_none() && fields.day.is_none();
        out.text(if named {
            " at "
        } else if only_weekday && (fields.minute.is_some() || fields.second.is_some()) {
            " "
        } else {
            ", "
        });
    }
    time(out, fields, clock, hour12, !hour12);
    if hour12 && fields.hour.is_some() {
        out.text(" ");
        out.field("dayPeriod", if clock.hour < 12 { "AM" } else { "PM" });
    }
}

fn korean(out: &mut Parts, fields: &Fields, clock: &Clock, hour12: bool) {
    let named = fields.named_month();
    let alone = fields.weekday.is_some() && fields.year.is_none() && fields.month.is_none() && fields.day.is_none();
    let dotted = fields.month.is_some() && !named && (fields.year.is_some() || fields.day.is_some());
    let mut first = true;
    let mut gap = |out: &mut Parts| {
        if !std::mem::take(&mut first) {
            out.text(" ");
        }
    };
    if let Some(style) = fields.year {
        gap(out);
        clock.year(out, style);
        out.text(if dotted { "." } else { "년" });
    }
    if fields.month.is_some() {
        gap(out);
        if named {
            out.field("month", format!("{}월", clock.month));
        } else {
            out.digits("month", clock.month, two_digit(fields.month) && (fields.year.is_none() || fields.day.is_some()));
            out.text(if dotted { "." } else { "월" });
        }
    }
    if fields.day.is_some() {
        gap(out);
        out.digits("day", clock.day, two_digit(fields.day));
        out.text(if dotted { "." } else { "일" });
    }
    if let Some(style) = fields.weekday {
        gap(out);
        let name = KOREAN_WEEKDAYS[clock.weekday];
        let short = style == Style::Short;
        let full_date = fields.year.is_some() && fields.month == Some(Style::Long);
        let wrapped = if alone { fields.minute.is_some() || fields.second.is_some() } else { short && fields.day.is_some() && !full_date };
        if wrapped {
            out.text("(");
        }
        out.field("weekday", if short { name.to_owned() } else { format!("{name}요일") });
        if wrapped {
            out.text(")");
        }
    }
    if !fields.has_time() {
        return;
    }
    gap(out);
    if hour12 && fields.hour.is_some() {
        out.field("dayPeriod", if clock.hour < 12 { "오전" } else { "오후" });
        out.text(" ");
    }
    let wide = [fields.hour, fields.minute, fields.second].into_iter().filter(|style| two_digit(*style)).count();
    if !hour12 && fields.hour.is_some() && fields.minute.is_some() && fields.second.is_some() && wide < 2 && !alone {
        out.digits("hour", clock.hour, two_digit(fields.hour));
        out.text("시 ");
        out.field("minute", clock.minute);
        out.text("분 ");
        out.field("second", clock.second);
        out.text("초");
        return;
    }
    time(out, fields, clock, hour12, !hour12 && fields.minute.is_some() && (alone || fields.second.is_none()));
    if fields.minute.is_none() && fields.second.is_none() {
        out.text("시");
    }
}

fn swedish(out: &mut Parts, fields: &Fields, clock: &Clock, hour12: bool) {
    if let Some(style) = fields.year {
        clock.year(out, style);
    }
    for (kind, style, value) in [("month", fields.month, clock.month), ("day", fields.day, clock.day)] {
        if style.is_some() {
            if !out.0.is_empty() {
                out.text("-");
            }
            out.digits(kind, value, true);
        }
    }
    if fields.has_time() {
        if fields.has_date() {
            out.text(" ");
        }
        time(out, fields, clock, hour12, fields.has_date());
    }
}

fn time(out: &mut Parts, fields: &Fields, clock: &Clock, hour12: bool, padded_hour: bool) {
    if fields.hour.is_some() {
        let hour = if hour12 { (clock.hour + 11) % 12 + 1 } else { clock.hour };
        out.digits("hour", hour, padded_hour || two_digit(fields.hour));
    }
    if fields.minute.is_some() {
        if fields.hour.is_some() {
            out.text(":");
        }
        out.digits("minute", clock.minute, fields.hour.is_some() || fields.second.is_some());
    }
    if fields.second.is_some() {
        if fields.hour.is_some() || fields.minute.is_some() {
            out.text(":");
        }
        out.digits("second", clock.second, fields.hour.is_some() || fields.minute.is_some());
    }
}
