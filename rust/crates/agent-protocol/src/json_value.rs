use serde_json::{Map, Value};

pub type JsonValue = Value;
pub type JsonObject = Map<String, Value>;

pub use jskit::json::{equals as json_equals, parse as parse_json};

pub fn jget<'a>(json: impl Into<Option<&'a Value>>, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(json.into()?, |current, key| current.as_object()?.get(*key))
}

pub fn jstr<'a>(json: impl Into<Option<&'a Value>>) -> Option<&'a str> {
    json.into()?.as_str()
}

pub fn jstring<'a>(json: impl Into<Option<&'a Value>>) -> Option<String> {
    jstr(json).map(str::to_owned)
}

pub fn jnum<'a>(json: impl Into<Option<&'a Value>>) -> Option<f64> {
    json.into()?.as_f64()
}

pub fn jint<'a>(json: impl Into<Option<&'a Value>>) -> Option<i64> {
    let json = json.into()?;
    json.as_i64().or_else(|| json.as_f64().map(|value| value.trunc() as i64))
}

pub fn jbool<'a>(json: impl Into<Option<&'a Value>>) -> Option<bool> {
    json.into()?.as_bool()
}

pub fn jarr<'a>(json: impl Into<Option<&'a Value>>) -> Option<&'a Vec<Value>> {
    json.into()?.as_array()
}

pub fn jstrings<'a>(json: impl Into<Option<&'a Value>>) -> Vec<String> {
    jarr(json).into_iter().flatten().filter_map(|value| value.as_str().map(str::to_owned)).collect()
}

pub fn jobj<'a>(json: impl Into<Option<&'a Value>>) -> Option<&'a JsonObject> {
    json.into()?.as_object()
}
