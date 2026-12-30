use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;

/// `Date.now()`.
#[cfg(not(target_arch = "wasm32"))]
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as i64)
}

#[cfg(target_arch = "wasm32")]
pub fn now_ms() -> i64 {
    js_sys::Date::now() as i64
}

const DAY: i64 = 86_400_000;
const LAST: i64 = 8_640_000_000_000_000;

fn utc(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
    let months = year * 12 + month - 1;
    let (year, month) = (months.div_euclid(12), months.rem_euclid(12) + 1);
    let year = if month <= 2 { year - 1 } else { year };
    let (era, of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let of_year = (153 * ((month + 9) % 12) + 2) / 5;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468 + day - 1;
    days * DAY + ((hour * 60 + minute) * 60 + second) * 1000
}

/// `new Date(ms).toISOString()`.
pub fn iso(ms: i64) -> String {
    let (days, left) = (ms.div_euclid(DAY) + 719_468, ms.rem_euclid(DAY));
    let (era, of_era) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let years = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * years + years / 4 - years / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = era * 400 + years + i64::from(month <= 2);
    let year = if (0..=9999).contains(&year) { format!("{year:04}") } else { format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs()) };
    format!("{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", left / 3_600_000, left / 60_000 % 60, left / 1000 % 60, left % 1000)
}

pub fn now_iso() -> String {
    iso(now_ms())
}

/// `Date.parse(text)` for ISO text and for `year-month-day` with loose digits and spaces; `None` where JavaScript gives `NaN`.
/// An ISO date alone is UTC, a time without an offset is local. Month names, slashes and AM/PM are not read.
pub fn parse(text: &str) -> Option<i64> {
    let exact = crate::re!(r"^([+-][0-9]{6}|[0-9]{4})(?:-([0-9]{2})(?:-([0-9]{2}))?)?(?:[Tt]([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]+))?)?([+-][0-9]{2}:?[0-9]{2})?([Zz])?)?$").captures(text).ok()?;
    let strict = exact.is_some();
    let groups = match exact {
        Some(groups) => groups,
        None => crate::re!(r"^[\t-\r ]*([0-9]{4})-([0-9]{1,2})-([0-9]{1,2})(?:[\t-\r ]+([0-9]{1,2}):([0-9]{1,2})(?::([0-9]{1,2})(?:\.([0-9]+))?)?[\t-\r ]*([+-][0-9]{2}(?::?[0-9]{2})?)?)?[\t-\r ]*([Zz])?[\t-\r ]*$").captures(text).ok()??,
    };
    let field = |index: usize| groups.get(index).map(|m| m.as_str());
    let number = |index: usize, missing: i64| field(index).map_or(Some(missing), |digits| digits.parse::<i64>().ok());
    let (year, month, day) = (number(1, 0)?, number(2, 1)?, number(3, 1)?);
    let (hour, minute, second) = (number(4, 0)?, number(5, 0)?, number(6, 0)?);
    let millis = field(7).map_or(Some(0), |digits| format!("{digits:0<3}")[..3].parse::<i64>().ok())?;
    let whole = hour < 24 || hour == 24 && minute == 0 && second == 0 && millis == 0;
    if field(1) == Some("-000000") || !(1..=12).contains(&month) || !(1..=31).contains(&day) || !whole || minute > 59 || second > 59 {
        return None;
    }
    let year = match year {
        0..50 if !strict => year + 2000,
        50..100 if !strict => year + 1900,
        _ => year,
    };
    let wall = utc(year, month, day, hour, minute, second) + millis;
    let at = match (field(8), field(9)) {
        (Some(_), Some(_)) if strict => return None,
        (_, Some(_)) => wall,
        (Some(offset), None) => {
            let digits: String = offset.chars().filter(char::is_ascii_digit).collect();
            let (hours, minutes) = (digits[..2].parse::<i64>().ok()?, digits.get(2..4).map_or(Some(0), |digits| digits.parse::<i64>().ok())?);
            if strict && hours > 23 || minutes > 59 {
                return None;
            }
            wall - if offset.starts_with('-') { -1 } else { 1 } * (hours * 60 + minutes) * 60_000
        }
        (None, None) if strict && field(4).is_none() => wall,
        (None, None) => from_wall(wall)?,
    };
    (at.abs() <= LAST).then_some(at)
}

#[cfg(not(target_arch = "wasm32"))]
fn from_wall(wall: i64) -> Option<i64> {
    zoned(TimeZone::UTC.to_datetime(Timestamp::from_millisecond(wall).ok()?), &TimeZone::system())
}

#[cfg(target_arch = "wasm32")]
fn from_wall(wall: i64) -> Option<i64> {
    let at = TimeZone::UTC.to_datetime(Timestamp::from_millisecond(wall).ok()?);
    if at.year() < 100 {
        return Some(wall * 2 - wall_of(wall));
    }
    let (month, day) = (i32::from(at.month()) - 1, i32::from(at.day()));
    let (hour, minute, second) = (i32::from(at.hour()), i32::from(at.minute()), i32::from(at.second()));
    let date = js_sys::Date::new_with_year_month_day_hr_min_sec_milli(at.year() as u32, month, day, hour, minute, second, i32::from(at.millisecond()));
    let ms = date.get_time();
    (!ms.is_nan()).then_some(ms as i64)
}

#[cfg(target_arch = "wasm32")]
fn wall_of(ms: i64) -> i64 {
    let date = js_sys::Date::new(&(ms as f64).into());
    if date.get_time().is_nan() {
        return ms;
    }
    let field = |value: u32| i64::from(value as i32);
    let (hour, minute, second) = (field(date.get_hours()), field(date.get_minutes()), field(date.get_seconds()));
    utc(field(date.get_full_year()), field(date.get_month()) + 1, field(date.get_date()), hour, minute, second) + ms.rem_euclid(1000)
}

/// The wall clock of an instant in a time zone.
pub fn local(ms: i64, zone: &TimeZone) -> DateTime {
    let at = Timestamp::from_millisecond(ms).unwrap_or(if ms < 0 { Timestamp::MIN } else { Timestamp::MAX });
    zone.to_datetime(at).saturating_add(jiff::SignedDuration::from_millis(ms.saturating_sub(at.as_millisecond())))
}

/// The instant of a wall clock, resolving gaps and folds as JavaScript does.
pub fn zoned(at: DateTime, zone: &TimeZone) -> Option<i64> {
    zone.to_ambiguous_zoned(at).compatible().ok().map(|zoned| zoned.timestamp().as_millisecond())
}

/// `new Date(year, month - 1, day, hour, minute, second).getTime()`, with overflowing fields carried over and years 0 to 99 meaning 1900 to 1999, as JavaScript does.
pub fn from_local(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> Option<i64> {
    let year = if (0..=99).contains(&year) { year + 1900 } else { year };
    from_wall(utc(year, month, day, hour, minute, second))
}

/// The wall clock of an instant in the system time zone.
#[cfg(not(target_arch = "wasm32"))]
pub fn here(ms: i64) -> DateTime {
    local(ms, &TimeZone::system())
}

#[cfg(target_arch = "wasm32")]
pub fn here(ms: i64) -> DateTime {
    local(wall_of(ms), &TimeZone::UTC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trips() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(parse("2026-12-29T12:13:14.567Z").map(iso).as_deref(), Some("2026-12-29T12:13:14.567Z"));
        assert_eq!(parse("2026-12-29T21:13:14+09:00").map(iso).as_deref(), Some("2026-12-29T12:13:14.000Z"));
        assert_eq!(parse("2026-12-29").map(iso).as_deref(), Some("2026-12-29T00:00:00.000Z"));
        assert_eq!(parse("2026-02-30").map(iso).as_deref(), Some("2026-03-02T00:00:00.000Z"));
        assert_eq!(parse("2026-02-32"), None);
        assert_eq!(parse("soon"), None);
    }

    #[test]
    fn local_fields_carry_over() {
        assert_eq!(from_local(2026, 13, 1, 0, 0, 0), from_local(2027, 1, 1, 0, 0, 0));
        assert_eq!(from_local(2026, 3, 0, 0, 0, 0), from_local(2026, 2, 28, 0, 0, 0));
    }
}
