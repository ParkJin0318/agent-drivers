use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::schema::{Check, Kind, Presence, Schema, Unknown, resolve};

const SAFE: f64 = 9_007_199_254_740_991.0;

type Id = usize;
type Body = IndexMap<String, Part>;

#[derive(Clone)]
enum Part {
    Absent,
    Plain(Value),
    Node(Id),
    List(Vec<Part>),
    Fields(IndexMap<String, Id>),
}

struct Seen {
    schema: Schema,
    body: Body,
    definition: Option<Body>,
    name: Option<String>,
    source: Option<Id>,
    parent: Option<Id>,
    cycle: bool,
    flat: bool,
}

#[derive(Default)]
struct Conversion {
    seen: IndexMap<Id, Seen>,
    named: usize,
}

#[derive(Default)]
struct Limits {
    low: Option<f64>,
    high: Option<f64>,
    above: Option<f64>,
    below: Option<f64>,
    int: bool,
    format: Option<&'static str>,
    patterns: Vec<String>,
}

fn number(value: f64) -> Part {
    Part::Plain(if value.fract() == 0.0 && value.abs() <= SAFE { json!(value as i64) } else { json!(value) })
}

fn raise(held: &mut Option<f64>, value: f64) {
    *held = Some(held.map_or(value, |held| held.max(value)));
}

fn lower(held: &mut Option<f64>, value: f64) {
    *held = Some(held.map_or(value, |held| held.min(value)));
}

fn limits(checks: &[Check]) -> Limits {
    let mut found = Limits::default();
    for check in checks {
        match check {
            Check::Min(value) => raise(&mut found.low, *value),
            Check::Max(value) => lower(&mut found.high, *value),
            Check::Above(value) => raise(&mut found.above, *value),
            Check::Below(value) => lower(&mut found.below, *value),
            Check::Int => {
                found.int = true;
                raise(&mut found.low, -SAFE);
                lower(&mut found.high, SAFE);
            }
            Check::Length(length) => {
                raise(&mut found.low, *length as f64);
                lower(&mut found.high, *length as f64);
            }
            Check::Pattern(pattern) => {
                found.format = None;
                found.patterns.push(pattern.source.clone());
            }
            Check::Url => found.format = Some("uri"),
            Check::Trim | Check::Refine(..) => {}
        }
    }
    found
}

fn identity(schema: &Schema) -> Id {
    let node = &schema.0;
    match node.kind {
        Kind::Lazy(make) if node.parent.is_none() && node.checks.is_empty() => make as usize,
        _ => Arc::as_ptr(node) as usize,
    }
}

fn presence(schema: &Schema) -> Presence {
    match &schema.0.kind {
        Kind::Preprocess(_, inner) | Kind::Catch(inner, _) => presence(inner),
        _ => schema.presence_in(),
    }
}

fn assign(target: &mut Body, source: &Body) {
    for (key, part) in source {
        target.insert(key.clone(), part.clone());
    }
}

fn join_types(names: &mut Vec<Value>, bare: &Value) -> Option<()> {
    let members = if let Value::Array(members) = bare { members.as_slice() } else { std::slice::from_ref(bare) };
    for member in members {
        if !member.is_string() {
            return None;
        }
        if !names.contains(member) {
            names.push(member.clone());
        }
    }
    Some(())
}

fn one_or_list(mut names: Vec<Value>) -> Option<Value> {
    match names.len() {
        0 => None,
        1 => names.pop(),
        _ => Some(Value::Array(names)),
    }
}

fn plain_type(fields: &mut Map<String, Value>) -> Option<&Value> {
    if !fields.contains_key("type")
        && let Some(names) = fields.get_mut("anyOf").and_then(Value::as_array_mut).and_then(|options| plain_types(options))
    {
        fields.shift_remove("anyOf");
        fields.insert("type".to_owned(), names);
    }
    if fields.len() == 1 { fields.get("type") } else { None }
}

fn plain_types(options: &mut [Value]) -> Option<Value> {
    let mut names = Vec::new();
    for option in options {
        join_types(&mut names, plain_type(option.as_object_mut()?)?)?;
    }
    one_or_list(names)
}

impl Schema {
    /// `z.toJSONSchema(schema, { io: "input", unrepresentable: "any" })` without `$schema`.
    pub fn json_schema(&self) -> Map<String, Value> {
        let mut conversion = Conversion::default();
        let root = conversion.process(self, &mut Vec::new());
        conversion.extract(root);
        for index in (0..conversion.seen.len()).rev() {
            let id = *conversion.seen.get_index(index).expect("a seen schema").0;
            conversion.flatten(id);
        }
        let ids: Vec<Id> = conversion.seen.keys().copied().collect();
        for id in ids {
            let mut body = conversion.own(id).clone();
            conversion.compact(&mut body);
            *conversion.own_mut(id) = body;
        }
        conversion.finish(root)
    }
}

impl Conversion {
    fn own(&self, id: Id) -> &Body {
        let seen = &self.seen[&id];
        seen.definition.as_ref().unwrap_or(&seen.body)
    }

    fn own_mut(&mut self, id: Id) -> &mut Body {
        let seen = &mut self.seen[&id];
        seen.definition.as_mut().unwrap_or(&mut seen.body)
    }

    fn process(&mut self, schema: &Schema, path: &mut Vec<Id>) -> Id {
        let id = identity(schema);
        if let Some(seen) = self.seen.get_mut(&id) {
            seen.cycle |= path.contains(&id);
            return id;
        }
        let blank = Seen { schema: schema.clone(), body: Body::new(), definition: None, name: None, source: None, parent: None, cycle: false, flat: false };
        self.seen.insert(id, blank);
        path.push(id);
        let (mut body, mut source) = self.describe(schema, path);
        let parent = schema.0.parent.as_ref().map(|parent| self.process(parent, path));
        source = source.or(parent);
        path.pop();
        for (key, value) in schema.metadata() {
            body.insert(key, Part::Plain(value));
        }
        if self.transforms(schema, &mut Vec::new()) {
            body.shift_remove("examples");
            body.shift_remove("default");
        }
        let seen = &mut self.seen[&id];
        seen.body = body;
        seen.source = source;
        seen.parent = parent;
        id
    }

    fn describe(&mut self, schema: &Schema, path: &mut Vec<Id>) -> (Body, Option<Id>) {
        let mut body = Body::new();
        let mut source = None;
        let mut put = |key: &str, part: Part| {
            body.insert(key.to_owned(), part);
        };
        let kind = |name: &str| Part::Plain(json!(name));
        let found = limits(&schema.0.checks);
        match &schema.0.kind {
            Kind::String => {
                put("type", kind("string"));
                if let Some(low) = found.low {
                    put("minLength", number(low));
                }
                if let Some(high) = found.high {
                    put("maxLength", number(high));
                }
                if let Some(format) = found.format {
                    put("format", kind(format));
                }
                match found.patterns.as_slice() {
                    [] => {}
                    [only] => put("pattern", kind(only)),
                    many => put("allOf", Part::Plain(many.iter().map(|pattern| json!({ "pattern": pattern })).collect())),
                }
            }
            Kind::Number => {
                put("type", kind(if found.int { "integer" } else { "number" }));
                match (found.above, found.low) {
                    (Some(above), low) if low.is_none_or(|low| above >= low) => put("exclusiveMinimum", number(above)),
                    (_, Some(low)) => put("minimum", number(low)),
                    _ => {}
                }
                match (found.below, found.high) {
                    (Some(below), high) if high.is_none_or(|high| below <= high) => put("exclusiveMaximum", number(below)),
                    (_, Some(high)) => put("maximum", number(high)),
                    _ => {}
                }
            }
            Kind::Boolean => put("type", kind("boolean")),
            Kind::Null => put("type", kind("null")),
            Kind::Unknown => {}
            Kind::Enum(values) if values.is_empty() => put("not", Part::Plain(json!({}))),
            Kind::Enum(values) => {
                put("type", kind("string"));
                put("enum", Part::Plain(json!(values)));
            }
            Kind::Literal(value) => {
                let name = match value {
                    Value::Null => "null",
                    Value::Bool(_) => "boolean",
                    Value::Number(_) => "number",
                    Value::String(_) => "string",
                    Value::Array(_) | Value::Object(_) => "object",
                };
                put("type", kind(name));
                put("const", Part::Plain(value.clone()));
            }
            Kind::Array(element) => {
                if let Some(low) = found.low {
                    put("minItems", number(low));
                }
                if let Some(high) = found.high {
                    put("maxItems", number(high));
                }
                put("type", kind("array"));
                put("items", Part::Node(self.process(element, path)));
            }
            Kind::Object { shape, unknown } => {
                put("type", kind("object"));
                put("properties", Part::Fields(shape.iter().map(|(key, field)| (key.clone(), self.process(field, path))).collect()));
                let required: Vec<&String> = shape.iter().filter(|(_, field)| presence(field) == Presence::Required).map(|(key, _)| key).collect();
                if !required.is_empty() {
                    put("required", Part::Plain(json!(required)));
                }
                match unknown {
                    Unknown::Strip => {}
                    Unknown::Strict => put("additionalProperties", Part::Plain(json!(false))),
                    Unknown::Keep(rest) => put("additionalProperties", Part::Node(self.process(rest, path))),
                }
            }
            Kind::Record { key, value } => {
                put("type", kind("object"));
                put("propertyNames", Part::Node(self.process(key, path)));
                put("additionalProperties", Part::Node(self.process(value, path)));
                let names: Vec<String> = key
                    .values()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|name| name.is_string() || name.is_number())
                    .map(|name| jskit::json::display(&name))
                    .collect();
                if !names.is_empty() && presence(value) == Presence::Required {
                    put("required", Part::Plain(json!(names)));
                }
            }
            Kind::Union(options) => put("anyOf", Part::List(options.iter().map(|option| Part::Node(self.process(option, path))).collect())),
            Kind::Discriminated { options, .. } => put("oneOf", Part::List(options.iter().map(|option| Part::Node(self.process(option, path))).collect())),
            Kind::Nullable(inner) => put("anyOf", Part::List(vec![Part::Node(self.process(inner, path)), Part::Plain(json!({ "type": "null" }))])),
            Kind::Lazy(make) => {
                let inner = resolve(*make);
                source = Some(self.process(&inner, path));
            }
            Kind::Optional(inner) | Kind::Transform(inner, _) | Kind::Preprocess(_, inner) => source = Some(self.process(inner, path)),
            Kind::Default(inner, value) => {
                source = Some(self.process(inner, path));
                put("default", Part::Plain(value.clone()));
            }
            Kind::Catch(inner, value) => {
                source = Some(self.process(inner, path));
                put("default", value.clone().map_or(Part::Absent, Part::Plain));
            }
        }
        (body, source)
    }

    fn transforms(&mut self, schema: &Schema, known: &mut Vec<Id>) -> bool {
        let id = identity(schema);
        if known.contains(&id) {
            return false;
        }
        known.push(id);
        match &schema.0.kind {
            Kind::Transform(..) | Kind::Preprocess(..) => true,
            Kind::Array(inner) | Kind::Optional(inner) | Kind::Nullable(inner) | Kind::Default(inner, _) | Kind::Catch(inner, _) => {
                self.transforms(inner, known)
            }
            Kind::Lazy(make) => {
                let inner = resolve(*make);
                self.transforms(&inner, known)
            }
            Kind::Record { key, value } => self.transforms(key, known) || self.transforms(value, known),
            Kind::Object { shape, .. } => shape.values().any(|field| self.transforms(field, known)),
            Kind::Union(options) | Kind::Discriminated { options, .. } => options.iter().any(|option| self.transforms(option, known)),
            _ => false,
        }
    }

    fn extract(&mut self, root: Id) {
        for (id, seen) in &mut self.seen {
            let named = seen.schema.metadata().get("id").is_some_and(|id| id.as_str() != Some(""));
            if (*id != root && !named && !seen.cycle) || seen.body.contains_key("$ref") {
                continue;
            }
            let own_name = match seen.body.get("id") {
                Some(Part::Plain(Value::String(name))) if !name.is_empty() => Some(name.clone()),
                _ => None,
            };
            let reference = if *id == root && own_name.is_none() {
                "#".to_owned()
            } else {
                let name = own_name.unwrap_or_else(|| {
                    let name = format!("__schema{}", self.named);
                    self.named += 1;
                    name
                });
                let reference = format!("#/$defs/{}", name.replace('~', "~0").replace('/', "~1"));
                seen.name = Some(name);
                reference
            };
            seen.definition = Some(std::mem::take(&mut seen.body));
            seen.body.insert("$ref".to_owned(), Part::Plain(Value::from(reference)));
        }
    }

    fn flatten(&mut self, id: Id) {
        let seen = &mut self.seen[&id];
        if seen.flat {
            return;
        }
        seen.flat = true;
        let (source, parent) = (seen.source, seen.parent);
        let own = self.own(id).clone();
        if let Some(source) = source {
            self.flatten(source);
            let mut body = self.own(id).clone();
            assign(&mut body, &self.seen[&source].body);
            assign(&mut body, &own);
            if parent == Some(source) {
                body.retain(|key, _| key == "$ref" || key == "allOf" || own.contains_key(key));
            }
            self.drop_shared(&mut body, source);
            *self.own_mut(id) = body;
        }
        if let Some(parent) = parent.filter(|parent| Some(*parent) != source) {
            self.flatten(parent);
            if let Some(reference) = self.seen[&parent].body.get("$ref").cloned() {
                let mut body = self.own(id).clone();
                body.insert("$ref".to_owned(), reference);
                self.drop_shared(&mut body, parent);
                *self.own_mut(id) = body;
            }
        }
    }

    fn drop_shared(&self, body: &mut Body, source: Id) {
        let seen = &self.seen[&source];
        let Some(definition) = seen.definition.as_ref().filter(|_| seen.body.contains_key("$ref")) else { return };
        body.retain(|key, part| key == "$ref" || key == "allOf" || definition.get(key).is_none_or(|shared| self.render(shared) != self.render(part)));
    }

    fn compact(&mut self, body: &mut Body) {
        if body.contains_key("type") {
            return;
        }
        let names = match body.get_mut("anyOf") {
            Some(Part::List(options)) => self.bare_types(options),
            Some(Part::Plain(Value::Array(options))) => plain_types(options),
            _ => None,
        };
        if let Some(names) = names {
            body.shift_remove("anyOf");
            body.insert("type".to_owned(), Part::Plain(names));
        }
    }

    fn bare_types(&mut self, options: &mut [Part]) -> Option<Value> {
        let mut names = Vec::new();
        for option in options {
            match option {
                Part::Node(id) => {
                    let mut inner = self.seen[&*id].body.clone();
                    self.compact(&mut inner);
                    let bare = match inner.get("type") {
                        Some(Part::Plain(bare)) if inner.len() == 1 => Some(bare.clone()),
                        _ => None,
                    };
                    self.seen[&*id].body = inner;
                    join_types(&mut names, &bare?)?;
                }
                Part::Plain(Value::Object(fields)) => join_types(&mut names, plain_type(fields)?)?,
                _ => return None,
            }
        }
        one_or_list(names)
    }

    fn render(&self, part: &Part) -> Option<Value> {
        Some(match part {
            Part::Absent => return None,
            Part::Plain(value) => value.clone(),
            Part::Node(id) => Value::Object(self.render_body(&self.seen[id].body)),
            Part::List(parts) => parts.iter().filter_map(|part| self.render(part)).collect(),
            Part::Fields(fields) => Value::Object(fields.iter().map(|(key, id)| (key.clone(), Value::Object(self.render_body(&self.seen[id].body)))).collect()),
        })
    }

    fn render_body(&self, body: &Body) -> Map<String, Value> {
        body.iter().filter_map(|(key, part)| Some((key.clone(), self.render(part)?))).collect()
    }

    fn finish(&self, root: Id) -> Map<String, Value> {
        let top = &self.seen[&root];
        let mut result = self.render_body(if top.name.is_some() { &top.body } else { self.own(root) });
        let mut definitions = Map::new();
        for seen in self.seen.values() {
            if let (Some(definition), Some(name)) = (&seen.definition, &seen.name) {
                let mut rendered = self.render_body(definition);
                if rendered.get("id").and_then(Value::as_str) == Some(name) {
                    rendered.shift_remove("id");
                }
                definitions.insert(name.clone(), Value::Object(rendered));
            }
        }
        if !definitions.is_empty() {
            result.insert("$defs".to_owned(), Value::Object(definitions));
        }
        result
    }
}
