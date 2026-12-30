use std::path::{Path, PathBuf};

use jskit::json::stringify;
use jskit::text;
use serde_json::{Value, json};
use zodlite::*;

fn golden_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn even(value: &Value) -> bool {
    let size = match value {
        Value::String(text) => text::len(text) as f64,
        Value::Array(list) => list.len() as f64,
        other => other.as_f64().unwrap_or(0.0),
    };
    size % 2.0 == 0.0
}

fn small(value: &Value) -> bool {
    value.as_f64().is_none_or(|value| value <= 5.0) && value.as_array().is_none_or(|list| list.len() <= 1)
}

fn not_this(value: &Value) -> bool {
    !value.is_null() && value != "a"
}

fn json_value() -> Schema {
    union([null(), boolean(), number(), string(), array(lazy(json_value)), record(lazy(json_value))])
}

fn tree() -> Schema {
    object(shape! { "name": string(), "children": array(lazy(tree)).optional() })
}

fn prepared(value: Option<Value>) -> Option<Value> {
    match value {
        Some(Value::Null) => None,
        Some(value) if value.as_f64() == Some(1.0) => Some(json!("one")),
        other => other,
    }
}

fn fields(specs: &Value) -> Shape {
    specs.as_object().unwrap().iter().map(|(key, spec)| (key.clone(), build(spec))).collect()
}

fn list(specs: &Value) -> Vec<Schema> {
    specs.as_array().unwrap().iter().map(build).collect()
}

fn checked(spec: &Value) -> Schema {
    let inner = build(&spec[1]);
    let argument = &spec[3];
    let limit = || argument.as_f64().unwrap();
    match spec[2].as_str().unwrap() {
        "min" => inner.min(limit()),
        "max" => inner.max(limit()),
        "gt" => inner.gt(limit()),
        "lt" => inner.lt(limit()),
        "length" => inner.length(limit() as usize),
        "nonempty" => inner.nonempty(),
        "positive" => inner.positive(),
        "nonnegative" => inner.nonnegative(),
        "finite" => inner.finite(),
        "int" => inner.int(),
        "trim" => inner.trim(),
        "url" => inner.url(),
        "regex" => inner.js_regex(argument.as_str().unwrap()),
        "regexOr" => inner.js_regex_or(argument.as_str().unwrap(), spec[4].as_str().unwrap()),
        "refine" => match argument.as_str().unwrap() {
            "even" => inner.refine(even, "even"),
            "small" => inner.refine(small, "small"),
            message => inner.refine(not_this, message),
        },
        other => panic!("{other}"),
    }
}

fn build(spec: &Value) -> Schema {
    let inner = || build(&spec[1]);
    match spec[0].as_str().unwrap() {
        "string" => string(),
        "number" => number(),
        "boolean" => boolean(),
        "null" => null(),
        "unknown" => unknown(),
        "json" => lazy(json_value),
        "tree" => lazy(tree),
        "literal" => literal(spec[1].clone()),
        "enum" => enumeration(spec[1].as_array().unwrap().iter().map(|name| name.as_str().unwrap())),
        "array" => array(inner()),
        "object" => object(fields(&spec[1])),
        "strict" => inner().strict(),
        "passthrough" => inner().passthrough(),
        "catchall" => inner().catchall(build(&spec[2])),
        "partial" => inner().partial(),
        "extend" => inner().extend(fields(&spec[2])),
        "merge" => inner().merge(&build(&spec[2])),
        "record" => record_of(inner(), build(&spec[2])),
        "union" => union(list(&spec[1])),
        "discriminated" => discriminated(spec[1].as_str().unwrap(), list(&spec[2])),
        "optional" => inner().optional(),
        "nullable" => inner().nullable(),
        "nullish" => inner().nullish(),
        "default" => inner().default(spec[2].clone()),
        "catch" => inner().catch(spec[2].clone()),
        "catchAbsent" => inner().catch_absent(),
        "describe" => inner().describe(spec[2].as_str().unwrap()),
        "meta" => inner().meta(spec[2].as_object().unwrap().clone()),
        "wrap" => inner().transform_any(|value| Some(json!([value]))),
        "pre" => preprocess(prepared, inner()),
        "check" => checked(spec),
        other => panic!("{other}"),
    }
}

fn outcome(schema: &Schema, input: Option<Value>) -> Value {
    match schema.parse_present(input) {
        Ok(value) => json!([1, value.map(|value| stringify(&value))]),
        Err(error) => {
            let place = |part: &PathPart| match part {
                PathPart::Key(key) => json!(key),
                PathPart::Index(index) => json!(index),
            };
            let issues: Vec<Value> =
                error.issues.iter().map(|issue| json!([issue.code.as_str(), issue.path.iter().map(place).collect::<Vec<_>>(), issue.message])).collect();
            json!([0, issues])
        }
    }
}

#[test]
fn random_schemas_match() {
    let cases: Vec<Value> = serde_json::from_slice(&std::fs::read(golden_folder().join("random.json")).unwrap()).unwrap();
    let mut wrong = Vec::new();
    for case in &cases {
        let schema = build(&case[0]);
        let shape = stringify(&Value::Object(schema.json_schema()));
        if shape != case[1].as_str().unwrap() {
            wrong.push(format!("{}\n  schema want {}\n  schema got  {shape}", case[0], case[1].as_str().unwrap()));
        }
        for parse in case[2].as_array().unwrap() {
            let input = parse[0].as_str().map(|text| jskit::json::parse(text).unwrap());
            let (want, got) = (json!([parse[1], parse[2]]), outcome(&schema, input));
            if got != want {
                wrong.push(format!("{} <- {}\n  want {want}\n  got  {got}", case[0], parse[0]));
            }
        }
    }
    wrong.sort_by_key(String::len);
    assert!(wrong.is_empty(), "{} schemas, {} differences\n{}", cases.len(), wrong.len(), wrong.iter().take(25).cloned().collect::<Vec<_>>().join("\n"));
}
