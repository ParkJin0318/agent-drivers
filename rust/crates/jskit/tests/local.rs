use std::path::{Path, PathBuf};

use jskit::time;
use serde_json::Value;

fn golden_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

#[test]
fn local_time_matches_in_new_york() {
    unsafe { std::env::set_var("TZ", "America/New_York") };
    let path = golden_folder().join("local.json");
    let golden: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut wrong = Vec::new();
    for case in golden["dates"].as_array().unwrap() {
        let found = time::parse(case[0].as_str().unwrap());
        if found != case[1].as_i64() {
            wrong.push(format!("parse {case} but {found:?}"));
        }
    }
    for case in golden["fields"].as_array().unwrap() {
        let [year, month, day, hour, minute, second] = serde_json::from_value(case[0].clone()).unwrap();
        let found = time::from_local(year, month, day, hour, minute, second);
        if found != case[1].as_i64() {
            wrong.push(format!("fields {case} but {found:?}"));
        }
    }
    for case in golden["instants"].as_array().unwrap() {
        let at = time::here(case[0].as_i64().unwrap());
        let found = [
            i64::from(at.year()),
            at.month().into(),
            at.day().into(),
            at.hour().into(),
            at.minute().into(),
            at.second().into(),
            at.millisecond().into(),
            at.weekday().to_sunday_zero_offset().into(),
        ];
        if serde_json::json!(found) != case[1] {
            wrong.push(format!("clock {case} but {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{} differ\n{}", wrong.len(), wrong.join("\n"));
}
