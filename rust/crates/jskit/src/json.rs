use std::io;

use serde::Serialize;
use serde_json::ser::{CompactFormatter, Formatter, PrettyFormatter};
use serde_json::{Map, Value};

const EXACT: u64 = 1 << 53;

struct Js<F>(F);

macro_rules! forward {
    ($($name:ident($($arg:ident: $type:ty),*);)*) => {
        $(fn $name<W: ?Sized + io::Write>(&mut self, writer: &mut W $(, $arg: $type)*) -> io::Result<()> {
            self.0.$name(writer $(, $arg)*)
        })*
    };
}

impl<F: Formatter> Formatter for Js<F> {
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(crate::num::to_string(value).as_bytes())
    }

    fn write_i64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i64) -> io::Result<()> {
        if value.unsigned_abs() > EXACT { self.write_f64(writer, value as f64) } else { self.0.write_i64(writer, value) }
    }

    fn write_u64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u64) -> io::Result<()> {
        if value > EXACT { self.write_f64(writer, value as f64) } else { self.0.write_u64(writer, value) }
    }

    fn write_f32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f32) -> io::Result<()> {
        self.write_f64(writer, f64::from(value))
    }

    fn write_number_str<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: &str) -> io::Result<()> {
        writer.write_all(value.as_bytes())
    }

    forward! {
        begin_array();
        end_array();
        begin_array_value(first: bool);
        end_array_value();
        begin_object();
        end_object();
        begin_object_key(first: bool);
        end_object_key();
        begin_object_value();
        end_object_value();
    }
}

fn write<T: Serialize + ?Sized, F: Formatter>(value: &T, formatter: F) -> String {
    let mut out = Vec::with_capacity(128);
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, Js(formatter));
    if value.serialize(&mut serializer).is_err() {
        return "null".to_owned();
    }
    String::from_utf8(out).unwrap_or_default()
}

/// `JSON.stringify(value)`.
pub fn stringify<T: Serialize + ?Sized>(value: &T) -> String {
    write(value, CompactFormatter)
}

/// `JSON.stringify(value, null, 2)`.
pub fn pretty<T: Serialize + ?Sized>(value: &T) -> String {
    write(value, PrettyFormatter::with_indent(b"  "))
}

/// `JSON.parse(text)`, with `None` where it would throw. Half of a surrogate pair becomes U+FFFD, which is what JavaScript writes for it as UTF-8.
pub fn parse(text: &str) -> Option<Value> {
    let mut value = serde_json::from_str(text).ok().or_else(|| serde_json::from_str(&whole_escapes(text)?).ok())?;
    order_keys(&mut value);
    Some(value)
}

/// `JSON.parse(text)`, with the message of its `SyntaxError` where it would throw.
pub fn read(text: &str) -> Result<Value, String> {
    parse(text).ok_or_else(|| crate::json_syntax::reason(text))
}

fn whole_escapes(text: &str) -> Option<String> {
    let unit = |at: usize| {
        let digits = text.get(at..at + 6)?.strip_prefix("\\u")?;
        if digits.bytes().all(|b| b.is_ascii_hexdigit()) { u16::from_str_radix(digits, 16).ok() } else { None }
    };
    let (mut out, mut copied, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some(next) = text[at..].find('\\') {
        at += next;
        match unit(at) {
            Some(0xd800..=0xdbff) if matches!(unit(at + 6), Some(0xdc00..=0xdfff)) => at += 12,
            Some(0xd800..=0xdfff) => {
                out.push_str(&text[copied..at]);
                out.push_str("\\ufffd");
                at += 6;
                copied = at;
            }
            Some(_) => at += 6,
            None => at += 1 + text[at + 1..].chars().next().map_or(0, char::len_utf8),
        }
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

fn index(key: &str) -> Option<u32> {
    let digits = key.as_bytes();
    if !digits.first()?.is_ascii_digit() || digits.len() > 10 || digits[0] == b'0' && digits.len() > 1 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    key.parse().ok().filter(|index| *index != u32::MAX)
}

/// The place JavaScript gives a key among its object's keys: a stable sort by this rank gives the order of `Object.keys`.
pub fn key_rank(key: &str) -> u32 {
    index(key).unwrap_or(u32::MAX)
}

/// Put keys such as `"10"` first and in ascending order, as a JavaScript object keeps them.
pub fn order_own_keys(map: &mut Map<String, Value>) {
    if map.keys().any(|key| index(key).is_some()) {
        let mut entries: Vec<_> = std::mem::take(map).into_iter().collect();
        entries.sort_by_key(|(key, _)| key_rank(key));
        map.extend(entries);
    }
}

/// `order_own_keys` at every depth.
pub fn order_keys(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(order_keys),
        Value::Object(map) => {
            map.values_mut().for_each(order_keys);
            order_own_keys(map);
        }
        _ => {}
    }
}

/// Turn a value into JSON; a type that cannot be represented becomes `null`.
pub fn to_value<T: Serialize>(value: T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Structural equality in which `1` and `1.0` are the same number and key order does not matter.
pub fn equals(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a == b || a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equals(a, b)),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| equals(a, b))),
        _ => left == right,
    }
}

/// `String(value)` for a value that came out of JSON.
pub fn display(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.as_f64().map(crate::num::to_string).unwrap_or_default(),
        Value::String(value) => value.clone(),
        Value::Array(items) => items.iter().map(|item| if item.is_null() { String::new() } else { display(item) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// `{ ...target, ...source }` in place.
pub fn assign(target: &mut Map<String, Value>, source: &Map<String, Value>) {
    for (key, value) in source {
        target.insert(key.clone(), value.clone());
    }
}

/// For `Option<Value>` fields where `null` and "absent" differ: `#[serde(default, deserialize_with = "jskit::json::present")]`.
pub fn present<'de, T: serde::Deserialize<'de>, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_matches_json_stringify() {
        assert_eq!(stringify(&json!({ "b": 1.0, "a": [1.5, 1e21, null, "가\n\u{2028}"] })), "{\"b\":1,\"a\":[1.5,1e+21,null,\"가\\n\u{2028}\"]}");
        assert_eq!(pretty(&json!({ "a": [], "b": {}, "c": [1] })), "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1\n  ]\n}");
    }

    #[test]
    fn equality_ignores_order_and_number_form() {
        assert!(equals(&json!({ "a": 1, "b": [1.0] }), &json!({ "b": [1], "a": 1.0 })));
        assert!(!equals(&json!({ "a": 1 }), &json!({ "a": 1, "b": 2 })));
    }
}
