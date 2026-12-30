#[path = "support/i18n_scan.rs"]
mod i18n_scan;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use i18n_scan::{MessageCall, braces_balanced, calls_in, has_hangul, message_calls, placeholder_names, source_files};
use jskit::re;

type Catalog = BTreeMap<String, String>;

const NONE: [String; 0] = [];

fn crates() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned()
}

static CALLS: LazyLock<Vec<MessageCall>> = LazyLock::new(|| {
    let root = crates();
    let mut sources: Vec<PathBuf> = std::fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().path().join("src")).filter(|dir| dir.is_dir()).collect();
    sources.sort();
    sources.iter().flat_map(|dir| source_files(dir)).flat_map(|path| message_calls(&root, &path)).collect()
});

static CATALOGS: LazyLock<Vec<(String, Catalog)>> = LazyLock::new(|| {
    let mut files: Vec<PathBuf> = std::fs::read_dir(crates().join("agent-protocol/locales")).unwrap().map(|entry| entry.unwrap().path()).collect();
    files.retain(|path| path.extension().is_some_and(|extension| extension == "json"));
    files.sort();
    files
        .iter()
        .map(|path| (path.file_stem().unwrap().to_str().unwrap().to_owned(), serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()))
        .collect()
});

fn spot(call: &MessageCall) -> String {
    format!("{}: {}", call.file, call.snippet)
}

fn spots(bad: impl Fn(&MessageCall) -> bool) -> Vec<String> {
    CALLS.iter().filter(|call| bad(call)).map(spot).collect()
}

fn per_catalog(bad: impl Fn(&Catalog) -> Vec<String>) {
    assert!(!CATALOGS.is_empty());
    for (locale, catalog) in CATALOGS.iter() {
        assert_eq!(bad(catalog), NONE, "{locale}");
    }
}

mod 드라이버의_글_t_는_영어_원문을_열쇠로_카탈로그에서_글을_찾는다 {
    use super::*;

    #[test]
    fn 검사가_소스의_t_호출을_찾는다() {
        assert!(CALLS.len() > 200, "{}", CALLS.len());
    }

    #[test]
    fn t_의_첫_인자는_글자_그대로의_영어_문장이다() {
        assert_eq!(spots(|call| call.message.as_deref().is_none_or(str::is_empty) || call.key.as_deref().is_none_or(has_hangul)), NONE);
    }

    #[test]
    fn t_에_넘기는_값에_한국어_글이_없다() {
        assert_eq!(spots(|call| has_hangul(&call.source)), NONE);
    }

    #[test]
    fn 모듈_최상위에서_t_를_부르지_않는다() {
        assert_eq!(spots(|call| call.top_level), NONE);
    }

    #[test]
    fn 영어_원문의_자리표시자는_호출이_모두_넘긴다() {
        assert_eq!(spots(|call| call.params.is_none()), NONE);
        let bad = spots(|call| match (&call.message, &call.params) {
            (Some(message), Some(params)) => !placeholder_names(message).is_subset(params),
            _ => false,
        });
        assert_eq!(bad, NONE);
    }
}

mod 카탈로그 {
    use super::*;

    #[test]
    fn 소스의_모든_문장이_카탈로그에_있다() {
        per_catalog(|catalog| spots(|call| call.key.as_ref().is_some_and(|key| !catalog.contains_key(key))));
    }

    #[test]
    fn 번역_글의_자리표시자는_호출이_넘기는_값_안에_있다() {
        per_catalog(|catalog| {
            let unknown = |call: &MessageCall| -> Option<String> {
                let names = placeholder_names(catalog.get(call.key.as_ref()?)?);
                let missing: Vec<&str> = names.difference(call.params.as_ref()?).map(String::as_str).collect();
                (!missing.is_empty()).then(|| format!("{} -> {{{}}}", spot(call), missing.join("}, {")))
            };
            CALLS.iter().filter_map(unknown).collect()
        });
    }

    #[test]
    fn 쓰지_않는_문장이_카탈로그에_남지_않는다() {
        let used: BTreeSet<&String> = CALLS.iter().filter_map(|call| call.key.as_ref()).collect();
        per_catalog(|catalog| catalog.keys().filter(|key| !used.contains(key)).cloned().collect());
    }

    #[test]
    fn 번역_글은_비어_있지_않고_중괄호와_복수형의_짝이_맞는다() {
        let broken = |value: &str| {
            let forms = re!(r"\{[A-Za-z0-9_$]+\s*,\s*(?:plural|selectordinal)\s*,").find_iter(value).count();
            let others = re!(r"(?:^|[\s}])other\s*\{").find_iter(value).count();
            value.trim().is_empty() || !braces_balanced(value) || others < forms
        };
        per_catalog(|catalog| catalog.iter().filter(|(_, value)| broken(value)).map(|(key, _)| key.clone()).collect());
    }
}

mod 검사_자신 {
    use super::*;

    const SAMPLE: &str = r##"
// t!("comment")
/* t!("block /* nested */ comment") */
static LABEL: LazyLock<String> = LazyLock::new(|| t!("At load"));
const PATTERN: &str = r#"t!("raw")"#;
const QUOTE: char = '"';
fn label<'a>(name: &'a str) -> String {
    let quoted = "t!(\"string\")";
    static CACHED: LazyLock<String> = LazyLock::new(|| { let x = 1; t!("Cached") });
    bail!("{}", t!("Hello \"{name}\", {count, plural, one {# {unit}} other {# {unit}s}}", name = name, count = size(a, b)));
    agent_protocol::tc!("mcp", "Sign \
        in")
}
fn dynamic(text: &str) -> String { t!(text) }
#[cfg(test)]
mod tests { fn a() { t!("Only a test"); } }
"##;

    #[test]
    fn 주석과_글과_시험_모듈은_건너뛰고_호출만_읽는다() {
        let calls = calls_in("sample.rs", SAMPLE);
        let keys: Vec<Option<&str>> = calls.iter().map(|call| call.key.as_deref()).collect();
        let hello = "Hello \"{name}\", {count, plural, one {# {unit}} other {# {unit}s}}";
        assert_eq!(keys, [Some("At load"), Some("Cached"), Some(hello), Some("mcp|Sign in"), None]);
        assert_eq!(calls.iter().map(|call| call.top_level).collect::<Vec<_>>(), [true, true, false, false, false]);
        assert_eq!(calls[2].params, Some(["count", "name"].map(str::to_owned).into()));
        assert_eq!(placeholder_names(hello), ["count", "name", "unit"].map(str::to_owned).into());
    }
}
