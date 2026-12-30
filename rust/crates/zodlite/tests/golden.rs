use std::collections::HashMap;
use std::path::{Path, PathBuf};

use jskit::json::stringify;
use jskit::text;
use serde_json::{Map, Value, json};
use zodlite::*;

fn golden_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn golden(name: &str) -> Vec<Value> {
    let path = golden_folder().join(format!("{name}.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn check(name: &str, count: usize, wrong: Vec<String>) {
    assert!(wrong.is_empty(), "{name}: {} of {count} differ\n{}", wrong.len(), wrong.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}

fn outcome(schema: &Schema, input: Option<Value>) -> Value {
    match schema.parse_present(input) {
        Ok(value) => json!([1, value.map(|value| stringify(&value))]),
        Err(error) => {
            let issues: Vec<Value> = error
                .issues
                .iter()
                .map(|issue| {
                    let path: Vec<Value> = issue
                        .path
                        .iter()
                        .map(|part| match part {
                            PathPart::Key(key) => json!(key),
                            PathPart::Index(index) => json!(index),
                        })
                        .collect();
                    json!([issue.code.as_str(), path, issue.message])
                })
                .collect();
            json!([0, issues])
        }
    }
}

fn compare(file: &str, schemas: Vec<(&str, Schema)>) {
    let schemas: HashMap<&str, Schema> = schemas.into_iter().collect();
    let (mut count, mut wrong) = (0, Vec::new());
    let cases = golden(file);
    assert_eq!(cases.len(), schemas.len());
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let schema = &schemas[name];
        count += 1;
        let shape = stringify(&Value::Object(schema.json_schema()));
        if shape != case["json"].as_str().unwrap() {
            wrong.push(format!("{name}: schema\n  want {}\n  got  {shape}", case["json"].as_str().unwrap()));
        }
        for parse in case["parses"].as_array().unwrap() {
            count += 1;
            let input = parse[0].as_str().map(|text| serde_json::from_str(text).unwrap());
            let want = json!([parse[1], parse[2]]);
            let got = outcome(schema, input);
            if got != want {
                wrong.push(format!("{name} <- {}\n  want {want}\n  got  {got}", parse[0].as_str().unwrap_or("undefined")));
            }
        }
    }
    check(file, count, wrong);
}

fn meta(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("not an object"),
    }
}

fn s() -> Schema {
    string()
}

fn n() -> Schema {
    number()
}

fn length(value: &Value) -> usize {
    match value {
        Value::String(text) => text::len(text),
        Value::Array(list) => list.len(),
        Value::Object(map) => map.len(),
        _ => panic!("no length"),
    }
}

fn longest(max: usize) -> impl Fn(&Value) -> bool + Send + Sync + 'static {
    move |value| (value.is_string() || value.is_array()) && length(value) <= max
}

fn odd(value: &Value) -> bool {
    value.as_f64().is_some_and(|value| value % 2.0 == 1.0)
}

fn count(value: Value) -> Value {
    json!(length(&value))
}

fn cheer(value: Value) -> Value {
    json!(format!("{}!", value.as_str().unwrap()))
}

fn present(value: Option<Value>) -> Option<Value> {
    value.filter(|value| !value.is_null())
}

fn starts(prefix: &'static str) -> impl Fn(&Value) -> bool + Send + Sync + 'static {
    move |value| value.as_str().unwrap().starts_with(prefix)
}

fn is(text: &'static str) -> impl Fn(&Value) -> bool + Send + Sync + 'static {
    move |value| value == text
}

#[test]
fn scalars_match() {
    compare(
        "scalars",
        vec![
            ("string", s()),
            ("number", n()),
            ("boolean", boolean()),
            ("null", null()),
            ("unknown", unknown()),
            ("any", any()),
            ("literal text", literal("a")),
            ("literal number", literal(1)),
            ("literal true", literal(true)),
            ("enum one", enumeration(["a"])),
            ("enum", enumeration(["a", "ab", "c \"q\""])),
            ("string min max", s().min(2).max(3)),
            ("string min min", s().min(2).min(4).max(9).max(5)),
            ("string length", s().length(3)),
            ("string nonempty", s().nonempty()),
            ("string trim", s().trim()),
            ("string trim min max", s().trim().min(3).max(4)),
            ("string min trim", s().min(3).trim()),
            ("string regex", s().js_regex("^[0-9a-f]{2,4}$")),
            ("string regex message", s().js_regex_or(r"^@[A-Za-z0-9]+:e\d+$", "Use a ref")),
            ("string regex flags", s().js_regex_flags("^ab.?$", "iu")),
            ("string regex slash", s().js_regex("^a\\/b \"c\"$")),
            ("string regex twice", s().min(1).max(9).js_regex("a").js_regex("b$")),
            ("string min regex", s().min(3).js_regex("^a")),
            ("string refine", s().refine(is("ab"), "not ab")),
            ("string refine twice", s().refine(|value| length(value) > 1, "short").refine(starts("a"), "no a")),
            ("string refine then min", s().refine(longest(1), "long").min(2)),
            ("string min then refine", s().min(2).refine(starts("b"), "no b")),
            ("string refine default message", s().refine(is("ab"), "Invalid input")),
            ("string describe", s().describe("words")),
            ("string describe min", s().describe("words").min(2)),
            ("string min describe", s().min(2).max(4).describe("words")),
            ("string meta", s().meta(meta(json!({ "title": "T", "description": "D", "examples": ["a"], "x-order": 3 })))),
            ("string meta describe", s().meta(meta(json!({ "title": "T", "description": "D" }))).describe("E")),
            ("number min max", n().min(0).max(7)),
            ("number int", n().int()),
            ("number int min max", n().int().min(0).max(7)),
            ("number int far", n().int().min(-9007199254740991.0)),
            ("number min int", n().min(1).int()),
            ("number positive", n().positive()),
            ("number int positive", n().int().positive()),
            ("number nonnegative", n().nonnegative()),
            ("number int nonnegative", n().int().nonnegative()),
            ("number gt lt", n().gt(0).lt(7)),
            ("number gt min", n().gt(1).min(1)),
            ("number min gt", n().min(2).gt(1).max(6).lt(9)),
            ("number finite", n().finite()),
            ("number fraction limits", n().min(0.5).max(1.5)),
            ("number refine", n().refine(odd, "even")),
            ("number int refine", n().int().refine(odd, "even")),
            ("number describe", n().describe("count").int()),
            ("url", s().url()),
            ("url min", s().url().min(20)),
        ],
    );
}

#[test]
fn wrappers_match() {
    let same = |value: Option<Value>| value;
    compare(
        "wrappers",
        vec![
            ("optional", s().optional()),
            ("optional optional", s().optional().optional()),
            ("nullable", s().nullable()),
            ("nullable enum", enumeration(["a", "ab"]).nullable()),
            ("nullable literal", literal("a").nullable()),
            ("nullable number", n().int().min(0).nullable()),
            ("nullable array", array(s()).nullable()),
            ("nullable nullable", s().nullable().nullable()),
            ("nullable described", s().describe("D").nullable()),
            ("nullable described outside", s().describe("D").nullable().describe("E")),
            ("nullish", s().nullish()),
            ("default", s().default("d")),
            ("default of min", s().min(3).default("d")),
            ("default optional", s().default("d").optional()),
            ("optional default", s().optional().default("d")),
            ("default array", array(s()).default(json!([]))),
            ("default object", object(shape! { "a": s() }).default(json!({ "a": "d" }))),
            ("default described", s().default("d").describe("D")),
            ("described default", s().describe("D").default("d")),
            ("default nullable", s().default("d").nullable()),
            ("catch", s().catch("c")),
            ("catch optional", s().catch("c").optional()),
            ("optional catch absent", s().optional().catch_absent()),
            ("enum optional catch absent", enumeration(["a", "ab"]).optional().catch_absent()),
            ("int optional catch absent", n().int().min(0).max(7).optional().catch_absent()),
            ("object catch absent", object(shape! { "a": enumeration(["x", "y"]).catch("y") }).optional().catch_absent()),
            ("default catch", s().default("d").catch("c")),
            ("catch default", s().catch("c").default("d")),
            ("transform", s().transform(cheer)),
            ("min transform", s().min(2).transform(count)),
            ("refine transform", s().refine(|value| value != "a", "no a").transform(count)),
            ("nullish transform", s().nullish().transform_any(present)),
            ("optional transform", s().optional().transform_any(|value| Some(value.unwrap_or(json!("none"))))),
            ("transform optional", s().transform(cheer).optional()),
            ("transform default", s().transform(count).default(9)),
            ("transform described", s().transform(count).describe("D")),
            ("transform refine", s().transform(count).refine(odd, "even")),
            ("preprocess any", preprocess(same, any())),
            ("preprocess any meta", preprocess(same, any()).meta(meta(json!({ "type": "string", "description": "D" })))),
            ("preprocess number", preprocess(|value| if value == Some(json!("1")) { Some(json!(1)) } else { value }, n())),
            ("preprocess string", preprocess(present, s().min(1).optional())),
            ("preprocess fills", preprocess(|value| Some(present(value).unwrap_or(json!("f"))), s())),
            ("any optional meta", any().optional().meta(meta(json!({ "type": "integer", "minimum": 3 })))),
            ("optional meta", s().optional().meta(meta(json!({ "description": "D" })))),
            ("described optional", s().describe("D").optional()),
            ("described optional described", s().describe("D").optional().describe("E")),
            ("int optional described", n().int().min(1).max(50).optional().describe("D")),
            ("lazy", lazy(s)),
            ("lazy optional", lazy(s).optional()),
            ("lazy of optional", lazy(|| s().optional())),
            ("lazy described", lazy(|| s().min(1)).describe("D")),
        ],
    );
}

#[test]
fn structures_match() {
    let same = |value: Option<Value>| value;
    let as_text = |value: Value| if value.is_string() { value } else { json!(stringify(&value)) };
    let ab = || object(shape! { "a": s(), "b": s() });
    let bc = || shape! { "b": n(), "c": n() };
    compare(
        "structures",
        vec![
            ("object empty", object(shape! {})),
            ("object", object(shape! { "a": s() })),
            ("object two", object(shape! { "b": n(), "a": s() })),
            ("object optional", object(shape! { "a": s().optional(), "b": n() })),
            ("object unknown", object(shape! { "a": unknown(), "b": any() })),
            ("object unknown optional", object(shape! { "a": unknown().optional() })),
            ("object default", object(shape! { "a": s().default("d"), "b": n().default(3), "c": array(s()).default(json!(["q"])) })),
            ("object nullish", object(shape! { "a": s().nullish(), "b": n().nullable() })),
            ("object catch", object(shape! { "a": s().catch("c"), "b": n().optional().catch_absent() })),
            ("object nullish transform", object(shape! { "a": s().nullish().transform_any(present) })),
            ("object transform", object(shape! { "a": s().transform(count) })),
            ("object preprocess", object(shape! { "a": preprocess(same, any()), "b": preprocess(same, any()).meta(meta(json!({ "type": "string" }))) })),
            ("object preprocess string", object(shape! { "a": preprocess(same, s()) })),
            ("object literal", object(shape! { "a": literal("x"), "b": literal(2).optional() })),
            ("object union optional", object(shape! { "a": union([s().optional(), n()]) })),
            ("object union default", object(shape! { "a": union([n(), s().default("d")]) })),
            ("object lazy optional", object(shape! { "a": lazy(|| s().optional()), "b": lazy(n) })),
            ("object strict", object(shape! { "a": s(), "b": n().optional() }).strict()),
            ("object strict refine", object(shape! { "a": s() }).strict().refine(|value| value["a"] == "q", "not q")),
            ("object passthrough", object(shape! { "a": s() }).passthrough()),
            ("object catchall", object(shape! { "a": s() }).catchall(n())),
            ("object catchall transform", object(shape! { "a": s() }).catchall(union([n(), s()]).transform(as_text))),
            ("object partial", object(shape! { "a": s(), "b": n().default(1) }).partial()),
            ("object partial catch", object(shape! { "a": enumeration(["x"]).catch("x"), "b": n() }).partial()),
            ("object extend", ab().strict().extend(bc())),
            ("object merge", ab().merge(&object(bc()).strict())),
            ("object described strict", object(shape! { "a": s() }).describe("D").strict()),
            ("object strict described", object(shape! { "a": s() }).strict().describe("D")),
            ("object refine", object(shape! { "a": s(), "b": n() }).refine(|value| value["b"].as_f64().unwrap() > 5.0, "small")),
            ("object nested", object(shape! { "a": object(shape! { "b": s() }), "list": array(object(shape! { "c": s() })).optional() })),
            (
                "object nested strict",
                object(shape! { "a": object(shape! { "b": s() }).strict(), "list": array(object(shape! { "c": s() }).strict()).optional() }),
            ),
            ("object optional trailing", object(shape! { "a": s(), "b": s().optional(), "c": s().default("d"), "d": s().catch("e") })),
            ("object key names", object(shape! { "a b": s(), "x-1": n().optional(), "가": boolean() })),
            ("array", array(s())),
            ("array min", array(s()).min(2)),
            ("array max", array(s()).max(1)),
            ("array min max", array(s()).min(1).max(2)),
            ("array length", array(n()).length(2)),
            ("array nonempty", array(s()).nonempty()),
            ("array refine", array(n()).refine(longest(2), "long")),
            ("array refine max", array(n()).refine(longest(2), "long").max(1)),
            ("array max refine", array(n()).max(2).refine(longest(1), "long")),
            ("array max described", array(n()).max(2).describe("D").max(1)),
            ("array optional elements", array(s().optional())),
            ("array default elements", array(s().default("d"))),
            ("array of arrays", array(array(union([s(), n(), boolean(), null()])))),
            ("array transform", array(n().int().min(0).max(2)).transform(count)),
            ("array method", s().min(1).array().max(2)),
            ("record", record(n())),
            ("record min key", record_of(s().min(2), n())),
            ("record regex key", record_of(s().js_regex("^[a-z]+$"), s())),
            ("record enum key", record_of(enumeration(["a", "b"]), n())),
            ("record enum key optional", record_of(enumeration(["a", "b"]), n().optional())),
            ("record enum key default", record_of(enumeration(["a", "b"]), n().default(4))),
            ("record of records", record(record(s()))),
            ("record of arrays", record(array(s()))),
            ("record transform", record(n().int().min(0).max(5)).transform(count)),
            ("record default", record(s()).default(json!({}))),
            ("record described", record(boolean()).optional().describe("D")),
            ("record trimmed values", record(s().trim())),
        ],
    );
}

fn json_value() -> Schema {
    lazy(|| union([null(), boolean(), number(), string(), array(json_value()), record(json_value())]))
}

fn tree() -> Schema {
    lazy(|| object(shape! { "name": s(), "children": array(tree()).optional() }))
}

#[test]
fn unions_match() {
    let kind = |name: &str| object(shape! { "kind": literal(name) });
    let b = || object(shape! { "kind": literal("b"), "n": n() });
    compare(
        "unions",
        vec![
            ("union", union([s(), n()])),
            ("union one", union([s()])),
            ("union null first", union([null(), s()])),
            ("union refine", union([s().min(3), n()])),
            ("union refines", union([s().min(3), s().js_regex("^b")])),
            ("union regexes", union([s().js_regex("^a.$"), s().js_regex("^b")])),
            ("union refine custom", union([s().refine(is("q"), "not q"), n()])),
            ("union optional", union([s().optional(), n()])),
            ("union literals", union([literal("a"), literal(1), literal(true)])),
            ("union objects", union([object(shape! { "a": s() }), object(shape! { "b": n() })])),
            ("union strict objects", union([object(shape! { "a": s() }).strict(), object(shape! { "b": n(), "c": n() }).strict()])),
            ("union strict object one", union([object(shape! { "a": s() }).strict(), n()])),
            ("union transforms", union([s().transform(count), array(n()).transform(count)])),
            ("union described", union([s().describe("S"), n().describe("N")]).describe("D")),
            ("union nested", union([union([s(), n()]), boolean()])),
            ("union nullable", union([s(), n()]).nullable()),
            ("union arrays", union([array(s()), array(n())])),
            ("union array sizes", union([array(s()).max(1), n()])),
            ("union enum default", union([enumeration(["a", "b"]), n()]).default("a")),
            (
                "union in object",
                object(shape! { "a": union([s().min(3), n()]), "b": union([object(shape! { "q": s() }), object(shape! { "w": s() })]).optional() }),
            ),
            ("discriminated", discriminated("kind", [kind("a"), b()])),
            ("discriminated enum", discriminated("kind", [object(shape! { "kind": enumeration(["a", "c"]) }), b().strict()])),
            ("discriminated null", discriminated("kind", [kind("a"), object(shape! { "kind": null(), "a": s() })])),
            ("discriminated optional tag", discriminated("kind", [object(shape! { "kind": literal("a").optional() }), b()])),
            ("discriminated nested", discriminated("kind", [discriminated("kind", [kind("a"), kind("c")]), b()])),
            ("discriminated in object", object(shape! { "source": discriminated("kind", [kind("a"), b()]), "q": s().optional() })),
            ("discriminated described", discriminated("kind", [kind("a").describe("A"), b()]).optional().describe("D")),
            ("json value", json_value()),
            ("json value optional", object(shape! { "value": json_value().optional() })),
            ("json value twice", object(shape! { "a": json_value(), "b": record(json_value()), "c": array(json_value()).optional() })),
            ("json value catchall", object(shape! { "a": s() }).catchall(json_value())),
            ("tree", tree()),
            ("tree in object", object(shape! { "root": tree(), "spare": tree().optional() })),
        ],
    );
}

#[test]
fn shared_nodes_match() {
    let shared = object(shape! { "id": s().min(1), "tag": enumeration(["x", "y"]).optional() });
    let leaf = s();
    let meta = json!({
        "properties": {
            "needed": { "type": "string", "default": "d", "examples": ["e"] }, "spare": { "type": "string", "default": "d", "examples": ["e"] },
            "nested": { "anyOf": [{ "anyOf": [{ "type": "string" }, { "type": "number" }] }, { "type": ["null", "string"] }] },
            "described": { "anyOf": [{ "type": "string" }, { "type": "null" }], "description": "D", "default": null },
            "typed": { "anyOf": [{ "anyOf": [{ "type": "string" }] }, { "type": "string", "minLength": 1 }] },
            "same": { "anyOf": [{ "type": "string" }, { "type": "string" }] }, "empty": { "anyOf": [] }, "held": { "type": "object", "anyOf": [{ "type": "string" }] },
            "one": { "oneOf": [{ "type": "string" }, { "type": "null" }] }, "all": { "allOf": [{ "$ref": "#/$defs/A" }] },
            "deep": { "type": "object", "properties": { "a": { "anyOf": [{ "type": "string" }, { "type": "null" }] } } },
            "defs": { "$defs": { "A": { "type": "string" } }, "$ref": "#/$defs/A" },
        },
        "required": ["needed", "nested", "all"],
    });
    compare(
        "sharing",
        vec![
            ("shared node", object(shape! { "a": shared.clone(), "b": shared.clone(), "c": array(shared.clone()) })),
            ("shared described", object(shape! { "a": shared.describe("A"), "b": shared.describe("B"), "c": shared.clone() })),
            ("shared optional", object(shape! { "a": shared.optional(), "b": shared.nullable(), "c": shared.default(json!({ "id": "d" })) })),
            ("advertised meta", advertised(&meta)),
            ("shared leaf", object(shape! { "a": leaf.clone(), "b": leaf.min(1), "c": leaf.describe("C") })),
        ],
    );
}

fn pattern() -> Schema {
    s().refine(|value| jskit::regex::Regex::new(value.as_str().unwrap()).is_ok(), "정규식이 아닙니다")
}

fn texts() -> Schema {
    array(s())
}

fn vault_rules() -> Schema {
    let attributes = record(texts());
    let size = || n().int().positive();
    let raw = object(shape! {
        "dir": s().default("raw"), "manifest": s().default("manifest.jsonl"), "item": pattern(), "manifestFields": texts(), "kinds": texts(), "vias": texts(),
        "forbiddenExtensions": texts(), "imageExtensions": texts(), "imageMaxBytes": size(), "imageMaxEdge": size(), "fileMaxBytes": size(), "ignore": texts().default(json!([".DS_Store"])),
    });
    let svg = object(shape! { "tags": attributes.clone(), "paintAttributes": texts(), "paint": pattern(), "classes": texts() });
    let none = || texts().default(json!([]));
    let wiki = object(shape! {
        "dir": s().default("wiki"), "index": s().default("index.html"), "stylesheet": s(), "lang": s().default("ko"), "types": record(s()), "typeLabels": record(s()),
        "indexTitle": s().default("위키 목록"), "slug": pattern(), "meta": object(shape! { "type": s(), "created": s(), "updated": s(), "raw": s() }), "requiredMeta": texts(),
        "sourceType": s(), "rels": texts(), "html": object(shape! { "globalAttributes": texts(), "tags": attributes, "codeClass": pattern(), "svg": svg }),
        "frame": object(shape! { "headings": none(), "headTypes": none() }).default(json!({ "headings": [], "headTypes": [] })),
        "lint": object(shape! { "duplicate": n().default(0.94), "near": n().default(0.8), "mentionTypes": none() }).default(json!({ "duplicate": 0.94, "near": 0.8, "mentionTypes": [] })),
        "structure": object(shape! { "sections": record(texts()).default(json!({})), "linkSection": s().optional(), "titleColonTypes": none() })
            .default(json!({ "sections": {}, "titleColonTypes": [] })),
    });
    object(shape! { "raw": raw.optional(), "wiki": wiki, "vaults": record(s()).default(json!({})) })
}

fn advertised(schema: &Value) -> Schema {
    let required = schema["required"].as_array().unwrap();
    let mut shape = Shape::new();
    for (key, property) in schema["properties"].as_object().unwrap() {
        let meta = property.as_object().cloned().unwrap_or_default();
        let field = if required.contains(&json!(key)) { preprocess(|value| value, any()).meta(meta) } else { any().optional().meta(meta) };
        shape.insert(key.clone(), field);
    }
    object(shape)
}

#[test]
fn real_schemas_match() {
    let sha = s().js_regex("^[0-9a-f]{7,64}$");
    let finite = n().finite();
    let modifiers = n().int().min(0).max(15).optional();
    let optional_string = s().nullish().transform_any(present);
    let byte = || n().int().min(0).max(255);
    let bytes = union([s().transform(count), array(byte()).transform(count), record(byte()).transform(count)]);
    let agents = || enumeration(["claude", "agy", "local"]);
    let iso_date = s().js_regex(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$");
    let version = enumeration(["v0.9", "v0.9.1"]).optional();
    let short = || s().min(1).max(80);
    let surface_id = short();
    let component = object(shape! { "id": short(), "component": short() }).catchall(json_value());
    let message = |name: &str, body: Shape| {
        let mut shape = shape! { "version": version.clone() };
        shape.insert(name.to_owned(), object(body));
        object(shape).strict()
    };
    let binding = object(shape! { "path": s().refine(|value| value == "" || value.as_str().unwrap().starts_with('/'), "경로는 / 로 시작한다") }).strict();
    let segment = object(shape! { "speaker": s().optional(), "start": n(), "end": n(), "text": s() });
    let coverage =
        object(shape! { "duration": n(), "gaps": array(object(shape! { "start": n(), "end": n() })).default(json!([])), "recoveredSeconds": n().default(0) });
    let subscription = object(shape! { "endpoint": s().url(), "keys": object(shape! { "p256dh": s().min(1), "auth": s().min(1) }) });
    let on_off = || enumeration(["off", "on"]);
    let schema = json!({
        "type": "object",
        "properties": {
            "path": { "type": "string", "description": "Where" }, "count": { "type": "integer", "minimum": 1, "default": 3 }, "bare": true,
            "list": { "type": "array", "items": { "type": "string" } }, "either": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
            "ref": { "$ref": "#/$defs/x" }, "title": { "title": "T", "enum": ["a", "b"] },
        },
        "required": ["path", "bare", "either"],
    });
    compare(
        "real",
        vec![
            ("iso date", iso_date.clone()),
            (
                "a2ui message",
                union([
                    message("createSurface", shape! { "surfaceId": surface_id.clone(), "catalogId": s().min(1), "sendDataModel": boolean().optional() }),
                    message("updateComponents", shape! { "surfaceId": surface_id.clone(), "components": array(component).min(1) }),
                    message("updateDataModel", shape! { "surfaceId": surface_id.clone(), "path": s().optional(), "value": json_value().optional() }),
                    message("deleteSurface", shape! { "surfaceId": surface_id.clone() }),
                ]),
            ),
            (
                "a2ui action",
                object(shape! { "name": short(), "surfaceId": surface_id, "sourceComponentId": short(), "timestamp": s(), "context": record(json_value()) }),
            ),
            ("binding", binding.clone()),
            ("dynamic string", union([s(), binding.clone()])),
            ("action", object(shape! { "event": object(shape! { "name": short(), "context": record(union([binding, json_value()])).optional() }) })),
            ("children", array(s().min(1)).max(40)),
            ("vault rules", vault_rules()),
            (
                "meeting",
                object(shape! {
                    "id": s(), "title": s(), "scheduledAt": iso_date.clone(), "startedAt": iso_date.optional(), "endedAt": iso_date.optional(), "pausedSeconds": n().default(0),
                    "status": enumeration(["scheduled", "recording", "transcribing", "summarizing", "done", "failed"]), "systemAudioPath": s().optional(), "micAudioPath": s().optional(),
                    "mixedAudioPath": s().optional(), "segments": array(segment).default(json!([])), "speakerNames": record(s()).default(json!({})), "diarizationNote": s().optional(),
                    "coverage": coverage.optional(), "origin": object(shape! { "appName": s(), "bundleID": s(), "windowTitle": s() }).optional(), "transcript": s().default(""),
                    "summary": s().default(""), "failureReason": s().optional(), "failedStep": enumeration(["summary"]).optional(), "importedFrom": s().optional(),
                }),
            ),
            (
                "pack manifest",
                object(shape! {
                    "name": s(), "description": optional_string.clone(), "version": optional_string.clone(),
                    "author": object(shape! { "name": optional_string.clone(), "email": optional_string }).nullish().transform_any(present),
                }),
            ),
            (
                "push subscribe",
                object(shape! { "deviceId": s().js_regex("^[A-Za-z0-9_-]{8,100}$"), "label": s().max(60).optional(), "subscription": subscription }),
            ),
            ("session image", array(object(shape! { "id": s(), "mediaType": s(), "data": bytes }))),
            (
                "permission answer",
                discriminated(
                    "kind",
                    [
                        object(shape! { "kind": literal("allow") }),
                        object(shape! { "kind": literal("deny"), "feedback": s().optional() }),
                        object(shape! { "kind": literal("option"), "optionId": s() }),
                    ],
                ),
            ),
            ("session answer", object(shape! { "action": enumeration(["accept", "decline", "cancel"]), "values": record(union([s(), boolean()])).optional() })),
            (
                "history entry",
                object(
                    shape! { "sessionID": s().min(1), "title": s().default(""), "cwd": s().default(""), "agent": agents().default("claude"), "updatedAt": s().optional() },
                ),
            ),
            (
                "live tab",
                object(shape! {
                    "id": s(), "agent": agents().optional().catch_absent(), "cwd": s().optional(),
                    "earlier": array(object(shape! { "sessionID": s(), "agent": agents(), "cwd": s() })).optional().catch_absent(),
                }),
            ),
            (
                "settings",
                object(shape! {
                    "modules": texts().optional(), "locale": enumeration(["ko", "en"]).optional().catch_absent(),
                    "theme": object(shape! { "mode": enumeration(["light", "dark"]).catch("dark") }).optional().catch_absent(),
                    "sessionNotifications": object(shape! { "permission": on_off().catch("on"), "idle": on_off().catch("off") }).partial().optional().catch_absent(),
                    "sessionWorkerLimit": n().int().min(1).max(8).optional().catch_absent(), "boostInputVolume": boolean().optional(),
                }),
            ),
            (
                "git source",
                object(shape! {
                    "source": discriminated("kind", [
                        object(shape! { "kind": literal("working") }),
                        object(shape! { "kind": literal("commit"), "sha": sha.clone() }),
                        object(shape! { "kind": literal("range"), "from": sha.clone(), "to": sha.clone() }),
                    ]),
                    "path": s(),
                }),
            ),
            (
                "git co-author",
                object(
                    shape! { "name": s().trim().min(1).max(200).js_regex(r"^[^<>\r\n]+$"), "email": s().trim().min(3).max(320).js_regex(r"^[^<>\s]+@[^<>\s]+$") },
                ),
            ),
            (
                "git shas",
                object(shape! { "shas": array(sha.clone()).min(1).max(3), "before": sha.optional(), "changes": enumeration(["stash", "bring"]).optional() }),
            ),
            ("git optional args", object(shape! { "skip": n().int().min(0).optional() }).optional()),
            ("calendar week", object(shape! { "anchor": s().refine(|value| jskit::time::parse(value.as_str().unwrap()).is_some(), "Invalid input") })),
            ("calendar events", object(shape! { "from": s().js_regex(r"^\d{4}-\d{2}-\d{2}$").optional(), "days": n().int().min(1).max(62).optional() })),
            (
                "browser input",
                discriminated(
                    "type",
                    [
                        object(shape! {
                            "type": literal("mouse"), "event": enumeration(["mousePressed", "mouseReleased", "mouseMoved", "mouseWheel"]), "x": finite.clone(), "y": finite.clone(),
                            "button": enumeration(["none", "left", "middle", "right"]).optional(), "clickCount": n().int().min(0).max(3).optional(), "deltaX": finite.optional(),
                            "modifiers": modifiers.clone(),
                        }),
                        object(shape! {
                            "type": literal("key"), "event": enumeration(["keyDown", "rawKeyDown", "keyUp"]), "key": s().max(32), "code": s().max(32), "text": s().max(8).optional(),
                            "keyCode": byte(), "modifiers": modifiers, "commands": array(s().max(64)).max(4).optional(),
                        }),
                        object(shape! { "type": literal("text"), "text": s().min(1).max(100_000) }),
                        object(
                            shape! { "type": literal("viewport"), "width": n().int().min(200).max(4000), "height": n().int().min(200).max(4000), "scale": n().min(1).max(3) },
                        ),
                    ],
                ),
            ),
            ("advertised", advertised(&schema)),
            (
                "table tool",
                object(shape! {
                    "title": s().optional().describe("Caption"), "columns": texts().describe("Column headers"),
                    "rows": array(array(union([s(), n(), boolean(), null()]))).describe("Rows of cells"), "source": s().describe("Provenance"),
                }),
            ),
            (
                "desktop tool",
                object(shape! {
                    "app": s().min(1).optional().describe("Name of an attached app. Leave it out when exactly one app is attached"),
                    "ref": s().js_regex_or(r"^@[A-Za-z0-9]+:e\d+$", "Use a qualified ref (@<snapshot_id>:eN) exactly as printed").describe("The element"),
                    "text": s().max(20_000).describe("Text to type"), "surface": enumeration(["window", "menu"]).optional(),
                    "timeout_ms": n().int().min(0).max(120_000).optional().describe("Wait"), "interval_ms": n().int().min(1).max(2000).optional().describe("Every N ms"),
                }),
            ),
            (
                "turn tool",
                object(shape! {
                    "scope": enumeration(["first_task", "continuation", "new_task"]).optional().describe("Scope"),
                    "items": array(object(shape! { "content": s().describe("The step"), "status": enumeration(["pending", "in_progress", "completed"]) })).optional().describe("Steps"),
                    "done": array(n().int()).optional().describe("Numbers"), "start": n().int().optional().describe("Start"), "advance": boolean().optional().describe("Next"),
                }),
            ),
            ("raw messages", object(shape! { "messages": array(unknown()).describe("Messages") })),
            (
                "hook event",
                object(shape! {
                    "event": object(shape! { "session_id": s().optional(), "tool_input": object(shape! { "file_path": s().optional() }).optional() }).passthrough(),
                    "payload": unknown(), "offset": n().int().nonnegative().optional(),
                }),
            ),
        ],
    );
}

#[test]
fn urls_match() {
    let schema = s().url();
    let cases = golden("urls");
    let wrong = cases
        .iter()
        .filter_map(|case| {
            let got = schema.parse(&case[0]).unwrap_or(Value::Null);
            (got != case[1]).then(|| format!("{}: want {} got {got}", case[0], case[1]))
        })
        .collect();
    check("urls", cases.len(), wrong);
}

#[test]
fn javascript_regexes_match() {
    let lines = golden("regex-lines");
    let (mut count, mut wrong) = (0, Vec::new());
    for case in golden("regex") {
        let (source, flags) = (case[0].as_str().unwrap(), case[1].as_str().unwrap());
        let regex = jskit::regex::js(source, flags);
        for (line, want) in lines.iter().zip(case[2].as_array().unwrap()) {
            if *want == 0 {
                continue;
            }
            count += 1;
            let found = regex.find(line.as_str().unwrap()).unwrap().map(|found| found.as_str().to_owned());
            if json!(found) != *want {
                wrong.push(format!("/{source}/{flags} on {line}: want {want} got {found:?}"));
            }
        }
    }
    check("regex", count, wrong);
}

#[test]
fn 자료형_오류의_글은_기대한_자료형을_먼저_적는다() {
    let error = object(shape! { "name": string() }).parse(&json!({ "name": 3 })).unwrap_err();
    let want = r#"[
  {
    "expected": "string",
    "code": "invalid_type",
    "path": [
      "name"
    ],
    "message": "Invalid input: expected string, received number"
  }
]"#;
    assert_eq!(error.to_string(), want);
}
