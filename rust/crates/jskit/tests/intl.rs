use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use jiff::tz::TimeZone;
use jskit::intl::{self, Collator, DateOptions, RelativeUnit, Style};
use serde_json::Value;

fn golden_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn golden(name: &str) -> Value {
    let path = golden_folder().join(format!("{name}.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn check(name: &str, count: usize, wrong: Vec<String>) {
    assert!(wrong.is_empty(), "{name}: {} of {count} differ\n{}", wrong.len(), wrong.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}

fn options(value: &Value) -> DateOptions {
    let style = |key: &str| value[key].as_str().map(|text| Style::parse(text).unwrap());
    DateOptions {
        weekday: style("weekday"),
        year: style("year"),
        month: style("month"),
        day: style("day"),
        hour: style("hour"),
        minute: style("minute"),
        second: style("second"),
        hour12: value["hour12"].as_bool(),
        date_style: style("dateStyle"),
        time_style: style("timeStyle"),
        time_zone: None,
    }
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or_else(|| value.as_str().unwrap().parse().unwrap())
}

#[test]
fn dates_match_in_every_zone() {
    let (mut count, mut wrong) = (0, Vec::new());
    for case in golden("intl-dates").as_array().unwrap() {
        let (tag, zone) = (case[0].as_str().unwrap(), case[1].as_str().unwrap());
        let options = DateOptions { time_zone: Some(TimeZone::get(zone).unwrap()), ..options(&case[2]) };
        for at in case[3].as_array().unwrap() {
            count += 1;
            let text = intl::date(tag, &options, at[0].as_i64().unwrap());
            if text != at[1].as_str().unwrap() {
                wrong.push(format!("{tag} {zone} {} {}: {} but {text}", case[2], jskit::time::iso(at[0].as_i64().unwrap()), at[1]));
            }
        }
    }
    check("dates", count, wrong);
}

#[test]
fn date_parts_match_for_every_mix_of_fields() {
    let at = jskit::time::parse("2026-03-05T00:05:07.089Z").unwrap();
    for tag in ["en-US", "ko-KR"] {
        let cases = golden(&format!("intl-parts-{tag}"));
        let mut wrong = Vec::new();
        for case in cases.as_array().unwrap() {
            let style = |index: usize| case[0][index].as_str().map(|text| Style::parse(text).unwrap());
            let options = DateOptions {
                weekday: style(0),
                year: style(1),
                month: style(2),
                day: style(3),
                hour: style(4),
                minute: style(5),
                second: style(6),
                hour12: case[0][7].as_bool(),
                time_zone: Some(TimeZone::UTC),
                ..DateOptions::default()
            };
            let text = intl::date_parts(tag, &options, at).into_iter().map(|(kind, text)| format!("{kind}|{text}")).collect::<Vec<_>>().join("|");
            if text != case[1].as_str().unwrap() {
                wrong.push(format!("{}: {} but {text}", case[0], case[1]));
            }
        }
        check(tag, cases.as_array().unwrap().len(), wrong);
    }
}

#[test]
fn numbers_match() {
    let cases = golden("intl-numbers");
    let mut wrong = Vec::new();
    for case in cases.as_array().unwrap() {
        for (tag, index) in [("en-US", 1), ("ko-KR", 2)] {
            let text = intl::number(tag, number(&case[0]));
            if text != case[index].as_str().unwrap() {
                wrong.push(format!("{tag} {}: {} but {text}", case[0], case[index]));
            }
        }
    }
    check("numbers", cases.as_array().unwrap().len() * 2, wrong);
    assert_eq!(intl::number("en", f64::NAN), "NaN");
    assert_eq!(intl::number("en", f64::NEG_INFINITY), "-∞");
}

#[test]
fn relative_times_match() {
    let (mut count, mut wrong) = (0, Vec::new());
    for case in golden("intl-relative").as_array().unwrap() {
        let unit = RelativeUnit::parse(case[3].as_str().unwrap()).unwrap();
        for pair in case[4].as_array().unwrap() {
            count += 1;
            let text = intl::relative(case[0].as_str().unwrap(), number(&pair[0]), unit, case[1].as_bool().unwrap(), case[2].as_bool().unwrap());
            if text != pair[1].as_str().unwrap() {
                wrong.push(format!("{} auto={} short={} {unit} {}: {} but {text}", case[0], case[1], case[2], pair[0], pair[1]));
            }
        }
    }
    check("relative", count, wrong);
}

#[test]
fn plural_forms_match() {
    let (mut count, mut wrong) = (0, Vec::new());
    for case in golden("intl-plural").as_array().unwrap() {
        for pair in case[2].as_array().unwrap() {
            count += 1;
            let form = intl::plural(case[0].as_str().unwrap(), case[1].as_bool().unwrap(), number(&pair[0]));
            if form != pair[1].as_str().unwrap() {
                wrong.push(format!("{} ordinal={} {}: {} but {form}", case[0], case[1], pair[0], pair[1]));
            }
        }
    }
    check("plural", count, wrong);
}

#[test]
fn locales_and_language_names_match() {
    let cases = golden("intl-locales");
    let mut wrong = Vec::new();
    for case in cases.as_array().unwrap() {
        let tag = case[0].as_str().unwrap();
        let locale = intl::canonical_locale(tag);
        if locale.as_deref() != case[1].as_str() {
            wrong.push(format!("{tag:?}: {} but {locale:?}", case[1]));
        }
        let name = intl::language_name(tag, tag);
        if case.as_array().unwrap().len() == 3 && name.as_deref() != case[2].as_str() {
            wrong.push(format!("name of {tag:?}: {} but {name:?}", case[2]));
        }
    }
    check("locales", cases.as_array().unwrap().len() * 2, wrong);
}

#[test]
fn collation_matches() {
    let cases = golden("intl-collation");
    let words: Vec<&str> = cases["words"].as_array().unwrap().iter().map(|word| word.as_str().unwrap()).collect();
    for config in cases["ranks"].as_array().unwrap() {
        let collator = Collator::new(config[0].as_str(), config[1].as_bool().unwrap());
        let ranks: Vec<u64> = config[2].as_array().unwrap().iter().map(|rank| rank.as_u64().unwrap()).collect();
        let mut wrong = Vec::new();
        for (left, left_rank) in words.iter().zip(&ranks) {
            for (right, right_rank) in words.iter().zip(&ranks) {
                let order = collator.compare(left, right);
                if order != left_rank.cmp(right_rank) {
                    wrong.push(format!("{left:?} {right:?}: {:?} but {order:?}", left_rank.cmp(right_rank)));
                }
            }
        }
        check(&format!("{} numeric={}", config[0], config[1]), words.len() * words.len(), wrong);
    }
    assert_eq!(intl::compare("a", "B"), Ordering::Less);
    assert_eq!(intl::compare("b", "가"), Ordering::Less);
    assert_eq!(Collator::new(Some("ko"), false).compare("b", "가"), Ordering::Greater);
}
