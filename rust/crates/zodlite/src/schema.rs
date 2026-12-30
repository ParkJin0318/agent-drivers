use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use indexmap::IndexMap;
use jskit::json::key_rank;
use jskit::regex::Regex;
use serde_json::{Map, Value};

pub type Shape = IndexMap<String, Schema>;

pub(crate) type Refinement = Arc<dyn Fn(&Value) -> bool + Send + Sync>;
pub(crate) type Transformation = Arc<dyn Fn(Option<Value>) -> Option<Value> + Send + Sync>;

#[derive(Clone)]
pub struct Schema(pub(crate) Arc<Node>);

#[derive(Clone)]
pub(crate) struct Node {
    pub kind: Kind,
    pub checks: Vec<Check>,
    pub meta: Map<String, Value>,
    pub parent: Option<Schema>,
}

#[derive(Clone)]
pub(crate) enum Unknown {
    Strip,
    Strict,
    Keep(Schema),
}

#[derive(Clone)]
pub(crate) enum Kind {
    String,
    Number,
    Boolean,
    Null,
    Unknown,
    Enum(Vec<String>),
    Literal(Value),
    Array(Schema),
    Object { shape: Shape, unknown: Unknown },
    Record { key: Schema, value: Schema },
    Union(Vec<Schema>),
    Discriminated { key: String, options: Vec<Schema> },
    Lazy(fn() -> Schema),
    Optional(Schema),
    Nullable(Schema),
    Default(Schema, Value),
    Catch(Schema, Option<Value>),
    Transform(Schema, Transformation),
    Preprocess(Transformation, Schema),
}

#[derive(Clone)]
pub(crate) struct Pattern {
    pub regex: Regex,
    pub source: String,
    pub flags: String,
    pub message: Option<String>,
}

#[derive(Clone)]
pub(crate) enum Check {
    Min(f64),
    Max(f64),
    Above(f64),
    Below(f64),
    Int,
    Length(usize),
    Pattern(Pattern),
    Url,
    Trim,
    Refine(Refinement, String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presence {
    Required,
    Optional,
    Defaulted,
}

fn new(kind: Kind) -> Schema {
    Schema(Arc::new(Node { kind, checks: Vec::new(), meta: Map::new(), parent: None }))
}

pub(crate) fn resolve(make: fn() -> Schema) -> Schema {
    static MADE: LazyLock<Mutex<HashMap<usize, Schema>>> = LazyLock::new(Mutex::default);
    let made = || MADE.lock().unwrap_or_else(PoisonError::into_inner);
    let known = made().get(&(make as usize)).cloned();
    known.unwrap_or_else(|| {
        let schema = make();
        made().entry(make as usize).or_insert(schema).clone()
    })
}

pub fn string() -> Schema {
    new(Kind::String)
}

pub fn number() -> Schema {
    new(Kind::Number)
}

pub fn boolean() -> Schema {
    new(Kind::Boolean)
}

pub fn null() -> Schema {
    new(Kind::Null)
}

pub fn unknown() -> Schema {
    new(Kind::Unknown)
}

pub fn any() -> Schema {
    new(Kind::Unknown)
}

pub fn literal(value: impl Into<Value>) -> Schema {
    new(Kind::Literal(value.into()))
}

pub fn enumeration<T: ToString>(values: impl IntoIterator<Item = T>) -> Schema {
    let mut names: Vec<String> = values.into_iter().map(|value| value.to_string()).collect();
    names.sort_by_key(|name| key_rank(name));
    new(Kind::Enum(names))
}

pub fn array(element: Schema) -> Schema {
    new(Kind::Array(element))
}

fn order(shape: &mut Shape) {
    shape.sort_by(|left, _, right, _| key_rank(left).cmp(&key_rank(right)));
}

pub fn object(mut shape: Shape) -> Schema {
    order(&mut shape);
    new(Kind::Object { shape, unknown: Unknown::Strip })
}

/// An object with any keys, whose values all follow `value`.
pub fn record(value: Schema) -> Schema {
    record_of(string(), value)
}

pub fn record_of(key: Schema, value: Schema) -> Schema {
    new(Kind::Record { key, value })
}

pub fn union(options: impl IntoIterator<Item = Schema>) -> Schema {
    new(Kind::Union(options.into_iter().collect()))
}

pub fn discriminated(key: &str, options: impl IntoIterator<Item = Schema>) -> Schema {
    new(Kind::Discriminated { key: key.to_owned(), options: options.into_iter().collect() })
}

/// A schema that may refer to itself. One function stands for one schema: it runs once, and every `lazy` of it is the same node in JSON Schema.
pub fn lazy(schema: fn() -> Schema) -> Schema {
    new(Kind::Lazy(schema))
}

pub fn preprocess(change: impl Fn(Option<Value>) -> Option<Value> + Send + Sync + 'static, schema: Schema) -> Schema {
    new(Kind::Preprocess(Arc::new(change), schema))
}

impl Schema {
    fn child(&self, change: impl FnOnce(&mut Node)) -> Schema {
        let mut node = Node { kind: self.0.kind.clone(), checks: self.0.checks.clone(), meta: Map::new(), parent: Some(self.clone()) };
        change(&mut node);
        Schema(Arc::new(node))
    }

    fn with(&self, check: Check) -> Schema {
        self.child(|node| node.checks.push(check))
    }

    fn object_with(&self, change: impl FnOnce(&mut Shape, &mut Unknown, &mut Vec<Check>)) -> Schema {
        let mut node = Node { kind: self.0.kind.clone(), checks: self.0.checks.clone(), meta: Map::new(), parent: None };
        match &mut node.kind {
            Kind::Object { shape, unknown } => {
                change(shape, unknown, &mut node.checks);
                order(shape);
            }
            _ => panic!("not an object schema"),
        }
        Schema(Arc::new(node))
    }

    fn matching(&self, regex: &Regex, source: &str, flags: &str, message: Option<&str>) -> Schema {
        self.with(Check::Pattern(Pattern { regex: regex.clone(), source: source.to_owned(), flags: flags.to_owned(), message: message.map(str::to_owned) }))
    }

    /// Smallest value of a number, or shortest length of a string or array.
    pub fn min(&self, limit: impl Into<f64>) -> Schema {
        self.with(Check::Min(limit.into()))
    }

    pub fn max(&self, limit: impl Into<f64>) -> Schema {
        self.with(Check::Max(limit.into()))
    }

    pub fn length(&self, length: usize) -> Schema {
        self.with(Check::Length(length))
    }

    pub fn nonempty(&self) -> Schema {
        self.min(1)
    }

    pub fn gt(&self, limit: impl Into<f64>) -> Schema {
        self.with(Check::Above(limit.into()))
    }

    pub fn lt(&self, limit: impl Into<f64>) -> Schema {
        self.with(Check::Below(limit.into()))
    }

    pub fn positive(&self) -> Schema {
        self.gt(0)
    }

    pub fn nonnegative(&self) -> Schema {
        self.min(0)
    }

    pub fn int(&self) -> Schema {
        self.with(Check::Int)
    }

    pub fn finite(&self) -> Schema {
        self.clone()
    }

    pub fn regex(&self, pattern: &Regex) -> Schema {
        self.matching(pattern, pattern.as_str(), "", None)
    }

    pub fn regex_or(&self, pattern: &Regex, message: &str) -> Schema {
        self.matching(pattern, pattern.as_str(), "", Some(message))
    }

    /// `.regex(/source/)` with the JavaScript source, which the message and the JSON Schema show as written.
    pub fn js_regex(&self, source: &str) -> Schema {
        self.matching(&jskit::regex::js(source, ""), source, "", None)
    }

    pub fn js_regex_or(&self, source: &str, message: &str) -> Schema {
        self.matching(&jskit::regex::js(source, ""), source, "", Some(message))
    }

    pub fn js_regex_flags(&self, source: &str, flags: &str) -> Schema {
        self.matching(&jskit::regex::js(source, flags), source, flags, None)
    }

    pub fn url(&self) -> Schema {
        self.with(Check::Url)
    }

    pub fn trim(&self) -> Schema {
        self.with(Check::Trim)
    }

    pub fn refine(&self, accepts: impl Fn(&Value) -> bool + Send + Sync + 'static, message: &str) -> Schema {
        self.with(Check::Refine(Arc::new(accepts), message.to_owned()))
    }

    pub fn optional(&self) -> Schema {
        new(Kind::Optional(self.clone()))
    }

    pub fn nullable(&self) -> Schema {
        new(Kind::Nullable(self.clone()))
    }

    pub fn nullish(&self) -> Schema {
        self.nullable().optional()
    }

    pub fn default(&self, value: impl Into<Value>) -> Schema {
        new(Kind::Default(self.clone(), value.into()))
    }

    pub fn catch(&self, value: impl Into<Value>) -> Schema {
        new(Kind::Catch(self.clone(), Some(value.into())))
    }

    /// `.catch(undefined)`.
    pub fn catch_absent(&self) -> Schema {
        new(Kind::Catch(self.clone(), None))
    }

    pub fn transform(&self, change: impl Fn(Value) -> Value + Send + Sync + 'static) -> Schema {
        self.transform_any(move |value| value.map(&change))
    }

    /// A transform that also sees, or returns, a missing value.
    pub fn transform_any(&self, change: impl Fn(Option<Value>) -> Option<Value> + Send + Sync + 'static) -> Schema {
        new(Kind::Transform(self.clone(), Arc::new(change)))
    }

    pub fn describe(&self, text: &str) -> Schema {
        self.child(|node| {
            node.meta.insert("description".to_owned(), Value::from(text));
        })
    }

    pub fn meta(&self, meta: Map<String, Value>) -> Schema {
        self.child(|node| node.meta = meta)
    }

    pub fn description(&self) -> Option<&str> {
        match self.0.meta.get("description") {
            Some(text) => text.as_str(),
            None => self.0.parent.as_ref()?.description(),
        }
    }

    pub fn array(&self) -> Schema {
        array(self.clone())
    }

    pub fn shape(&self) -> &Shape {
        match &self.0.kind {
            Kind::Object { shape, .. } => shape,
            _ => panic!("not an object schema"),
        }
    }

    pub fn strict(&self) -> Schema {
        self.object_with(|_, unknown, _| *unknown = Unknown::Strict)
    }

    pub fn passthrough(&self) -> Schema {
        self.catchall(crate::unknown())
    }

    pub fn catchall(&self, schema: Schema) -> Schema {
        self.object_with(|_, unknown, _| *unknown = Unknown::Keep(schema))
    }

    pub fn extend(&self, more: Shape) -> Schema {
        self.object_with(|shape, _, _| shape.extend(more))
    }

    pub fn merge(&self, other: &Schema) -> Schema {
        let Kind::Object { shape: more, unknown: rest } = &other.0.kind else { panic!("not an object schema") };
        self.object_with(|shape, unknown, checks| {
            shape.extend(more.clone());
            *unknown = rest.clone();
            *checks = other.0.checks.clone();
        })
    }

    pub fn partial(&self) -> Schema {
        self.object_with(|shape, _, checks| {
            checks.clear();
            for field in shape.values_mut() {
                *field = field.optional();
            }
        })
    }

    pub(crate) fn metadata(&self) -> Map<String, Value> {
        let mut all = self.0.parent.as_ref().map(Schema::metadata).unwrap_or_default();
        all.shift_remove("id");
        jskit::json::assign(&mut all, &self.0.meta);
        all
    }

    pub(crate) fn presence_in(&self) -> Presence {
        let at_least_optional = |inner: Presence| if inner == Presence::Defaulted { inner } else { Presence::Optional };
        match &self.0.kind {
            Kind::Optional(inner) | Kind::Catch(inner, _) => at_least_optional(inner.presence_in()),
            Kind::Default(..) => Presence::Defaulted,
            Kind::Preprocess(..) => Presence::Optional,
            Kind::Nullable(inner) | Kind::Transform(inner, _) => inner.presence_in(),
            Kind::Lazy(make) => resolve(*make).presence_in(),
            Kind::Union(options) | Kind::Discriminated { options, .. } => options
                .iter()
                .map(Schema::presence_in)
                .fold(Presence::Required, |found, next| if next == Presence::Required || found == Presence::Defaulted { found } else { next }),
            _ => Presence::Required,
        }
    }

    pub(crate) fn optional_out(&self) -> bool {
        match &self.0.kind {
            Kind::Optional(_) => true,
            Kind::Nullable(inner) | Kind::Catch(inner, _) | Kind::Preprocess(_, inner) => inner.optional_out(),
            Kind::Lazy(make) => resolve(*make).optional_out(),
            Kind::Union(options) | Kind::Discriminated { options, .. } => options.iter().any(Schema::optional_out),
            _ => false,
        }
    }

    pub(crate) fn values(&self) -> Option<Vec<Option<Value>>> {
        let joined = |inner: &Schema, extra: Option<Value>| {
            let mut values = inner.values()?;
            if !values.contains(&extra) {
                values.push(extra);
            }
            Some(values)
        };
        match &self.0.kind {
            Kind::Null => Some(vec![Some(Value::Null)]),
            Kind::Enum(names) => Some(names.iter().map(|name| Some(Value::from(name.as_str()))).collect()),
            Kind::Literal(value) => Some(vec![Some(value.clone())]),
            Kind::Optional(inner) => joined(inner, None),
            Kind::Nullable(inner) => joined(inner, Some(Value::Null)),
            Kind::Default(inner, _) | Kind::Catch(inner, _) | Kind::Transform(inner, _) => inner.values(),
            Kind::Union(options) => {
                let mut all: Vec<Option<Value>> = Vec::new();
                for option in options {
                    for value in option.values()? {
                        if !all.contains(&value) {
                            all.push(value);
                        }
                    }
                }
                Some(all)
            }
            _ => None,
        }
    }

    pub(crate) fn tags(&self, key: &str) -> Vec<Option<Value>> {
        let add = |all: &mut Vec<Option<Value>>, more: Vec<Option<Value>>| {
            for value in more {
                if !all.contains(&value) {
                    all.push(value);
                }
            }
        };
        match &self.0.kind {
            Kind::Object { shape, .. } => {
                let Some(field) = shape.get(key) else { return Vec::new() };
                let Some(mut values) = field.values() else { return Vec::new() };
                if field.presence_in() != Presence::Required {
                    add(&mut values, vec![None]);
                }
                values
            }
            Kind::Discriminated { key: own, options } => {
                let mut all = Vec::new();
                let mut absent = 0;
                for option in options {
                    let tags = option.tags(key);
                    absent += usize::from(own == key && tags.contains(&None));
                    add(&mut all, tags);
                }
                if absent > 1 {
                    all.retain(Option::is_some);
                }
                all
            }
            Kind::Transform(inner, _) => inner.tags(key),
            Kind::Lazy(make) => resolve(*make).tags(key),
            _ => Vec::new(),
        }
    }
}
