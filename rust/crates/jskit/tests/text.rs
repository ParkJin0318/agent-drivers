use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use jskit::lines::Utf8Stream;
use jskit::{Num, json, num, text, time};
use serde_json::Value;

fn golden_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn golden(name: &str) -> Vec<Value> {
    let path = golden_folder().join(format!("{name}.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[derive(Default)]
struct Tally {
    count: usize,
    wrong: Vec<String>,
}

impl Tally {
    fn same<T: PartialEq + std::fmt::Debug>(&mut self, what: impl std::fmt::Display, found: T, expected: T) {
        self.count += 1;
        if found != expected {
            self.wrong.push(format!("{what}: {expected:?} but {found:?}"));
        }
    }
}

impl Drop for Tally {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(self.count > 0);
            assert!(
                self.wrong.is_empty(),
                "{} of {} differ\n{}",
                self.wrong.len(),
                self.count,
                self.wrong.iter().take(40).cloned().collect::<Vec<_>>().join("\n")
            );
        }
    }
}

fn float(bits: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(bits.as_str().unwrap(), 16).unwrap())
}

fn bits(value: f64) -> Option<String> {
    (!value.is_nan()).then(|| format!("{:x}", value.to_bits()))
}

fn text_of(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

#[test]
fn numbers_print_and_round_alike() {
    let mut tally = Tally::default();
    for case in golden("numbers") {
        let value = float(&case[0]);
        let expect = |index: usize| case[index].as_str().unwrap().to_owned();
        tally.same(format!("String({value:e})"), num::to_string(value), expect(1));
        tally.same(format!("stringify({value:e})"), json::stringify(&Num(value)), expect(2));
        tally.same(format!("round({value:e})"), bits(num::round(value)), bits(float(&case[3])));
        for (digits, fixed) in [0, 1, 2, 3, 6, 20].into_iter().zip(case[4].as_array().unwrap()) {
            tally.same(format!("({value:e}).toFixed({digits})"), num::to_fixed(value, digits), fixed.as_str().unwrap().to_owned());
        }
    }
}

#[test]
fn numbers_are_read_alike() {
    let mut tally = Tally::default();
    for case in golden("number-texts") {
        let text = case[0].as_str().unwrap();
        tally.same(format!("Number({text:?})"), bits(num::parse(text)), text_of(&case[1]));
        tally.same(format!("parseInt({text:?})"), num::parse_int(text).and_then(bits), text_of(&case[2]));
        tally.same(format!("parseFloat({text:?})"), num::parse_float(text).and_then(bits), text_of(&case[3]));
    }
}

#[test]
fn strings_are_cut_alike() {
    let mut tally = Tally::default();
    for case in golden("texts") {
        let source = case["text"].as_str().unwrap();
        let is = |value: &Value| value.as_str().unwrap().to_owned();
        tally.same(format!("{source:?}.length"), text::len(source), case["length"].as_u64().unwrap() as usize);
        for (name, found, expected) in [
            ("trim", text::trim(source), &case["trim"][0]),
            ("trimStart", text::trim_start(source), &case["trim"][1]),
            ("trimEnd", text::trim_end(source), &case["trim"][2]),
        ] {
            tally.same(format!("{source:?}.{name}"), found.to_owned(), is(expected));
        }
        tally.same(
            format!("graphemes {source:?}"),
            text::graphemes(source).map(str::to_owned).collect::<Vec<_>>(),
            case["graphemes"].as_array().unwrap().iter().map(is).collect(),
        );
        for from in case["from"].as_array().unwrap() {
            let start = from[0].as_i64().unwrap();
            tally.same(format!("{source:?}.slice({start})"), text::slice_from(source, start).to_owned(), is(&from[1]));
        }
        for part in case["slices"].as_array().unwrap() {
            let (start, end) = (part[0].as_i64().unwrap(), part[1].as_i64().unwrap());
            tally.same(format!("{source:?}.slice({start}, {end})"), text::slice(source, start, end).to_owned(), is(&part[2]));
        }
        for (index, unit) in case["units"].as_array().unwrap().iter().enumerate() {
            tally.same(format!("{source:?}.charCodeAt({index})"), text::unit(source, index).map(u64::from), unit.as_u64());
        }
        for find in case["find"].as_array().unwrap() {
            let found = text::index_of(source, find[0].as_str().unwrap()).map_or(-1, |at| at as i64);
            tally.same(format!("{source:?}.indexOf({})", find[0]), found, find[1].as_i64().unwrap());
        }
        for pad in case["pads"].as_array().unwrap() {
            let length = pad[0].as_u64().unwrap() as usize;
            tally.same(format!("{source:?}.padStart({length})"), text::pad_start(source, length, '0'), is(&pad[1]));
            tally.same(format!("{source:?}.padEnd({length})"), text::pad_end(source, length, ' '), is(&pad[2]));
        }
    }
}

#[test]
fn strings_are_ordered_alike() {
    let mut tally = Tally::default();
    let cases = golden("order");
    for case in &cases {
        let left = case[0].as_str().unwrap();
        for (right, expected) in cases.iter().map(|other| other[0].as_str().unwrap()).zip(case[1].as_str().unwrap().chars()) {
            let found = match text::compare(left, right) {
                Ordering::Less => '<',
                Ordering::Equal => '=',
                Ordering::Greater => '>',
            };
            tally.same(format!("{left:?} {right:?}"), found, expected);
        }
    }
}

#[test]
fn json_is_read_and_written_alike() {
    let mut tally = Tally::default();
    for case in golden("documents") {
        let source = case[0].as_str().unwrap();
        let value = json::parse(source);
        tally.same(format!("stringify {source:?}"), value.as_ref().map(json::stringify), text_of(&case[1]));
        tally.same(format!("pretty {source:?}"), value.as_ref().map(json::pretty), text_of(&case[2]));
        tally.same(format!("String {source:?}"), value.as_ref().map(json::display), text_of(&case[3]));
    }
    for case in golden("halves") {
        let source = case[0].as_str().unwrap();
        tally.same(format!("halves {source:?}"), json::parse(source).as_ref().map(json::stringify), text_of(&case[1]));
    }
}

#[test]
fn bytes_are_decoded_alike() {
    let mut tally = Tally::default();
    let mut stream = Utf8Stream::default();
    for case in golden("chunks") {
        let chunks: Vec<Vec<u8>> = serde_json::from_value(case[0].clone()).unwrap();
        let pushed: Vec<String> = serde_json::from_value(case[1].clone()).unwrap();
        tally.same(format!("{chunks:x?}"), chunks.iter().map(|chunk| stream.push(chunk)).collect(), pushed);
        tally.same(format!("{chunks:x?} at the end"), stream.finish(), case[2].as_str().unwrap().to_owned());
    }
}

#[test]
fn instants_print_and_read_back() {
    let mut tally = Tally::default();
    for case in golden("instants") {
        let (at, expected) = (case[0].as_i64().unwrap(), case[1].as_str().unwrap());
        tally.same(at, time::iso(at), expected.to_owned());
        tally.same(expected, time::parse(expected), Some(at));
    }
}

#[test]
fn ascii_word_edges_work_beside_other_letters() {
    let task = jskit::re!(r"(?-u:\b)task_[0-9a-z]{8}(?-u:\b)");
    assert!(task.is_match("작업task_0a1b2c3d을").unwrap());
    assert!(task.is_match("(task_0a1b2c3d)").unwrap());
    assert!(!task.is_match("atask_0a1b2c3d").unwrap());
    assert!(!task.is_match("task_0a1b2c3dz").unwrap());
}

#[test]
fn nfc_composes_as_the_tables_do() {
    use unicode_normalization::UnicodeNormalization;
    let samples = [
        "",
        "plain",
        "한글 문서",
        "\u{1112}\u{1161}\u{11ab}글",
        "가\u{11a8}",
        "e\u{301}",
        "\u{212b}",
        "ﾊﾟ",
        "漢字",
        "\u{f900}",
        "👩\u{200d}🚀",
        "a\u{328}\u{301}",
    ];
    for sample in samples {
        assert_eq!(text::nfc(sample), sample.nfc().collect::<String>(), "{sample:?}");
    }
    let apart: Vec<char> = (0..=0x10ffff).filter_map(char::from_u32).filter(|c| text::nfc(c.encode_utf8(&mut [0; 4])) != c.nfc().collect::<String>()).collect();
    assert_eq!(apart, Vec::<char>::new());
}
