use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use jskit::intl::{self, DateOptions};
use jskit::{Num, num};
use serde_json::Value;

/// A value that fills a `{slot}`.
#[derive(Clone, Debug, PartialEq)]
pub enum Param {
    Text(String),
    Number(f64),
}

impl Param {
    pub fn text(&self) -> String {
        match self {
            Param::Text(text) => text.clone(),
            Param::Number(value) => num::to_string(*value),
        }
    }

    pub fn number(&self) -> f64 {
        match self {
            Param::Text(text) => num::parse(text),
            Param::Number(value) => *value,
        }
    }
}

macro_rules! from_number {
    ($($type:ty)*) => {$(
        impl From<$type> for Param {
            fn from(value: $type) -> Self { Param::Number(value as f64) }
        }
        impl From<&$type> for Param {
            fn from(value: &$type) -> Self { Param::Number(*value as f64) }
        }
    )*};
}
from_number!(i8 i16 i32 i64 u8 u16 u32 u64 usize isize f32 f64);

impl From<Num> for Param {
    fn from(value: Num) -> Self {
        Param::Number(value.0)
    }
}

macro_rules! from_text {
    ($($type:ty)*) => {$(
        impl From<$type> for Param {
            fn from(value: $type) -> Self { Param::Text(value.to_string()) }
        }
    )*};
}
from_text!(&str String &String &&str Cow<'_, str> bool char jskit::Error &jskit::Error);

impl From<&Value> for Param {
    fn from(value: &Value) -> Self {
        value.as_f64().map_or_else(|| Param::Text(jskit::json::display(value)), Param::Number)
    }
}

pub type Params<'a> = &'a [(&'a str, Param)];

/// Source text (or `context|source`) to translation.
pub type Catalog = HashMap<String, String>;

pub const KO_CATALOG: &str = include_str!("../locales/ko.json");

pub trait Translator: Send + Sync {
    fn translate(&self, context: Option<&str>, message: &str, params: Params<'_>) -> String;
    fn intl_locale(&self) -> String;
}

pub fn message_key<'a>(context: Option<&str>, message: &'a str) -> Cow<'a, str> {
    context.map_or(Cow::Borrowed(message), |context| Cow::Owned(format!("{context}|{message}")))
}

pub struct CatalogTranslator {
    tag: String,
    catalog: Catalog,
}

impl CatalogTranslator {
    pub fn new(tag: &str, catalog: Catalog) -> Self {
        CatalogTranslator { tag: tag.to_owned(), catalog }
    }
}

impl Translator for CatalogTranslator {
    fn translate(&self, context: Option<&str>, message: &str, params: Params<'_>) -> String {
        let text = self.catalog.get(message_key(context, message).as_ref()).map_or(message, String::as_str);
        if params.is_empty() { text.to_owned() } else { format(text, params, &self.tag) }
    }

    fn intl_locale(&self) -> String {
        self.tag.clone()
    }
}

static TRANSLATOR: RwLock<Option<Arc<dyn Translator>>> = RwLock::new(None);

pub fn set_translator(next: Arc<dyn Translator>) {
    *TRANSLATOR.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(next);
}

fn translator() -> Option<Arc<dyn Translator>> {
    TRANSLATOR.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

/// What `t!` and `tc!` call.
pub fn placeholder(name: &'static str) -> &'static str {
    name.strip_prefix("r#").unwrap_or(name)
}

pub fn translate(context: Option<&str>, message: &str, params: Params<'_>) -> String {
    match translator() {
        Some(translator) => translator.translate(context, message, params),
        None if params.is_empty() => message.to_owned(),
        None => format(message, params, "en-US"),
    }
}

pub fn intl_locale() -> String {
    translator().map_or_else(|| "en-US".to_owned(), |translator| translator.intl_locale())
}

/// The date in the current locale.
pub fn date_formatter(options: &DateOptions, ms: i64) -> String {
    intl::date(&intl_locale(), options, ms)
}

/// `t!("Text")`, `t!("Text {name}", name = value)`.
#[macro_export]
macro_rules! t {
    ($message:expr $(,)?) => { $crate::i18n::translate(::std::option::Option::None, $message, &[]) };
    ($message:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::translate(::std::option::Option::None, $message, &[$(($crate::i18n::placeholder(stringify!($name)), $crate::i18n::Param::from($value))),+])
    };
}

/// `t!` with a context first: `tc!("mcp", "Sign in")`.
#[macro_export]
macro_rules! tc {
    ($context:expr, $message:expr $(,)?) => { $crate::i18n::translate(::std::option::Option::Some($context), $message, &[]) };
    ($context:expr, $message:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::translate(::std::option::Option::Some($context), $message, &[$(($crate::i18n::placeholder(stringify!($name)), $crate::i18n::Param::from($value))),+])
    };
}

fn closing_brace(text: &str) -> Option<usize> {
    let mut depth = 0;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

fn select_plural<'a>(body: &'a str, count: f64, ordinal: bool, tag: &str) -> Option<&'a str> {
    let mut options: Vec<(&str, &str)> = Vec::new();
    let mut rest = body;
    while let Ok(Some(found)) = jskit::re!(r"^\s*(=[0-9]+|zero|one|two|few|many|other)\s*\{").captures(rest) {
        let open = found.get(0)?.end() - 1;
        let close = open + closing_brace(&rest[open..])?;
        options.push((found.get(1)?.as_str(), &rest[open + 1..close]));
        rest = &rest[close + 1..];
    }
    let find = |key: &str| options.iter().rev().find(|(name, _)| *name == key).map(|(_, text)| *text);
    find(&format!("={}", num::to_string(count))).or_else(|| find(intl::plural(tag, ordinal, count))).or_else(|| find("other"))
}

pub fn format(text: &str, params: Params<'_>, tag: &str) -> String {
    let mut out = String::new();
    let mut at = 0;
    while let Some(open) = text[at..].find('{').map(|found| at + found) {
        out.push_str(&text[at..open]);
        let literal = |out: &mut String| {
            out.push('{');
            open + 1
        };
        let found = jskit::re!(r"^\{([A-Za-z_$][A-Za-z0-9_$]*)(\}|\s*,\s*(plural|selectordinal)\s*,)").captures(&text[open..]).ok().flatten();
        let filled = found.as_ref().and_then(|found| {
            let name = found.get(1)?.as_str();
            let value = params.iter().find(|(own, _)| *own == name).map(|(_, value)| value)?;
            Some((found.get(0)?.end(), found.get(2)?.as_str(), found.get(3).map(|kind| kind.as_str()), value))
        });
        let Some((length, tail, kind, value)) = filled else {
            at = literal(&mut out);
            continue;
        };
        if tail == "}" {
            out.push_str(&value.text());
            at = open + length;
            continue;
        }
        let count = value.number();
        let chosen = closing_brace(&text[open..])
            .map(|close| open + close)
            .and_then(|close| Some((close, select_plural(&text[open + length..close], count, kind == Some("selectordinal"), tag)?)));
        let Some((close, chosen)) = chosen else {
            at = literal(&mut out);
            continue;
        };
        out.push_str(&format(&chosen.replace('#', &num::to_string(count)), params, tag));
        at = close + 1;
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_and_plurals_fill() {
        let text = "{count, plural, one {# file} other {# files}} in {place}";
        assert_eq!(format(text, &[("count", 1.into()), ("place", "a".into())], "en-US"), "1 file in a");
        assert_eq!(format(text, &[("count", 2.into()), ("place", "a".into())], "en-US"), "2 files in a");
        assert_eq!(format(text, &[("count", 1.into()), ("place", "a".into())], "ko-KR"), "1 files in a");
        assert_eq!(format("{x, plural, =0 {none} other {some}} {y}", &[("x", 0.into())], "en-US"), "none {y}");
        assert_eq!(format("{n, selectordinal, one {#st} two {#nd} few {#rd} other {#th}}", &[("n", 22.into())], "en-US"), "22nd");
    }
}
