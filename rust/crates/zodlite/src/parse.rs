use jskit::json::order_own_keys;
use jskit::num;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::issue::{Flow, Issue, IssueCode, PathPart, SchemaError};
use crate::schema::{Check, Kind, Presence, Schema, Shape, Unknown, resolve};

const SAFE: f64 = 9_007_199_254_740_991.0;
const PROTOTYPE: &str = "__proto__";

type Issues = Vec<Issue>;

struct Outcome {
    value: Option<Value>,
    issues: Issues,
    aborted: bool,
}

impl Outcome {
    fn stopped(&self) -> bool {
        self.aborted || self.issues.iter().any(|issue| issue.flow != Flow::Continue)
    }

    fn halted(&self) -> bool {
        self.aborted || self.issues.iter().any(|issue| issue.flow == Flow::Abort)
    }
}

fn good(value: Option<Value>) -> Outcome {
    Outcome { value, issues: Vec::new(), aborted: false }
}

fn bad(value: Option<Value>, issue: Issue) -> Outcome {
    Outcome { value, issues: vec![issue], aborted: false }
}

fn issue(code: IssueCode, message: String, flow: Flow) -> Issue {
    Issue { code, path: Vec::new(), message, expected: None, flow }
}

fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn type_issue(expected: &str, value: Option<&Value>, flow: Flow) -> Issue {
    let message = format!("Invalid input: expected {expected}, received {}", received(value));
    Issue { expected: Some(expected.to_owned()), ..issue(IssueCode::InvalidType, message, flow) }
}

fn wrong_type(expected: &str, value: Option<Value>) -> Outcome {
    let found = type_issue(expected, value.as_ref(), Flow::Stop);
    bad(value, found)
}

fn unrecognized(keys: &[String]) -> Issue {
    let plural = if keys.len() > 1 { "s" } else { "" };
    let names: Vec<_> = keys.iter().map(|key| format!("\"{key}\"")).collect();
    issue(IssueCode::UnrecognizedKeys, format!("Unrecognized key{plural}: {}", names.join(", ")), Flow::Continue)
}

fn primitive(value: &Value) -> String {
    match value {
        Value::String(text) => format!("\"{text}\""),
        other => jskit::json::display(other),
    }
}

fn nest(issues: Issues, part: &PathPart) -> impl Iterator<Item = Issue> {
    issues.into_iter().map(move |mut issue| {
        issue.path.insert(0, part.clone());
        issue
    })
}

fn plain_number(value: Value) -> Value {
    match value.as_f64() {
        Some(number) if value.is_f64() && number.fract() == 0.0 && number.abs() <= SAFE && !(number == 0.0 && number.is_sign_negative()) => {
            Value::from(number as i64)
        }
        _ => value,
    }
}

impl Schema {
    pub fn parse(&self, value: &Value) -> Result<Value, SchemaError> {
        self.parse_present(Some(value.clone())).map(|value| value.unwrap_or(Value::Null))
    }

    /// `None` stands for `undefined` on both sides.
    pub fn parse_present(&self, value: Option<Value>) -> Result<Option<Value>, SchemaError> {
        let outcome = self.run(value);
        if outcome.issues.is_empty() { Ok(outcome.value) } else { Err(SchemaError { issues: outcome.issues }) }
    }

    /// Parse, then read the result into a type.
    pub fn decode<T: DeserializeOwned>(&self, value: &Value) -> Result<T, SchemaError> {
        serde_json::from_value(self.parse(value)?).map_err(|error| SchemaError::custom(error.to_string()))
    }

    pub fn accepts(&self, value: &Value) -> bool {
        self.run(Some(value.clone())).issues.is_empty()
    }

    fn run(&self, input: Option<Value>) -> Outcome {
        let mut outcome = self.run_kind(input);
        let mut stopped = outcome.stopped();
        for check in &self.0.checks {
            let skipped = if check.measures(&self.0.kind, &outcome) { outcome.halted() } else { stopped };
            if skipped {
                continue;
            }
            if let Some(found) = check.run(&mut outcome.value) {
                stopped |= found.flow != Flow::Continue;
                outcome.issues.push(found);
            }
        }
        outcome
    }

    fn run_kind(&self, input: Option<Value>) -> Outcome {
        match &self.0.kind {
            Kind::String => match input {
                Some(Value::String(_)) => good(input),
                other => wrong_type("string", other),
            },
            Kind::Number => match input {
                Some(value @ Value::Number(_)) => good(Some(plain_number(value))),
                other => wrong_type("number", other),
            },
            Kind::Boolean => match input {
                Some(Value::Bool(_)) => good(input),
                other => wrong_type("boolean", other),
            },
            Kind::Null => match input {
                Some(Value::Null) => good(input),
                other => wrong_type("null", other),
            },
            Kind::Unknown => good(input),
            Kind::Enum(values) => {
                if input.as_ref().and_then(Value::as_str).is_some_and(|text| values.iter().any(|value| value == text)) {
                    return good(input);
                }
                let message = match values.as_slice() {
                    [only] => format!("Invalid input: expected \"{only}\""),
                    many => format!("Invalid option: expected one of {}", many.iter().map(|value| format!("\"{value}\"")).collect::<Vec<_>>().join("|")),
                };
                bad(input, issue(IssueCode::InvalidValue, message, Flow::Stop))
            }
            Kind::Literal(expected) => {
                if input.as_ref().is_some_and(|value| jskit::json::equals(value, expected)) {
                    return good(input);
                }
                let message = format!("Invalid input: expected {}", primitive(expected));
                bad(input, issue(IssueCode::InvalidValue, message, Flow::Stop))
            }
            Kind::Array(element) => match input {
                Some(Value::Array(items)) => self.run_array(element, items),
                other => wrong_type("array", other),
            },
            Kind::Object { shape, unknown } => match input {
                Some(Value::Object(fields)) => run_object(shape, unknown, fields),
                other => wrong_type("object", other),
            },
            Kind::Record { key, value } => match input {
                Some(Value::Object(fields)) => run_record(key, value, fields),
                other => wrong_type("record", other),
            },
            Kind::Union(options) => run_union(options, input),
            Kind::Discriminated { key, options } => run_discriminated(key, options, input),
            Kind::Lazy(make) => resolve(*make).run(input),
            Kind::Optional(inner) => {
                if input.is_some() {
                    return inner.run(input);
                }
                if inner.presence_in() != Presence::Defaulted {
                    return good(None);
                }
                let result = inner.run(None);
                good(if result.issues.is_empty() { result.value } else { None })
            }
            Kind::Nullable(inner) => match input {
                Some(Value::Null) => good(input),
                other => inner.run(other),
            },
            Kind::Default(inner, value) => {
                if input.is_none() {
                    return good(Some(value.clone()));
                }
                let mut result = inner.run(input);
                result.value.get_or_insert_with(|| value.clone());
                result
            }
            Kind::Catch(inner, value) => {
                let result = inner.run(input);
                good(if result.issues.is_empty() { result.value } else { value.clone() })
            }
            Kind::Transform(inner, change) => {
                let mut result = inner.run(input);
                if result.issues.iter().any(|issue| issue.code != IssueCode::UnrecognizedKeys) {
                    result.aborted = true;
                    return result;
                }
                Outcome { value: change(result.value), issues: result.issues, aborted: false }
            }
            Kind::Preprocess(change, inner) => inner.run(change(input)),
        }
    }

    fn run_array(&self, element: &Schema, items: Vec<Value>) -> Outcome {
        let size = items.len();
        let leading = self.0.checks.iter().take_while(|check| matches!(check, Check::Min(_) | Check::Max(_) | Check::Length(_)));
        let over = leading.into_iter().find(|check| match check {
            Check::Max(limit) => size as f64 > *limit,
            Check::Length(length) => size > *length,
            _ => false,
        });
        if let Some(check) = over {
            let mut outcome = good(Some(Value::Array(items)));
            outcome.issues.extend(check.run(&mut outcome.value).map(|found| Issue { flow: Flow::Abort, ..found }));
            return outcome;
        }
        let mut out = Vec::with_capacity(size);
        let mut issues = Vec::new();
        for (index, item) in items.into_iter().enumerate() {
            let result = element.run(Some(item));
            issues.extend(nest(result.issues, &PathPart::Index(index)));
            out.push(result.value.unwrap_or(Value::Null));
        }
        Outcome { value: Some(Value::Array(out)), issues, aborted: false }
    }
}

fn settle(schema: &Schema, key: &str, given: Option<Value>, out: &mut Map<String, Value>, issues: &mut Issues) {
    let absent = given.is_none();
    let presence = schema.presence_in();
    let result = schema.run(given);
    if absent && presence != Presence::Required && schema.optional_out() && (presence == Presence::Optional || !result.issues.is_empty()) {
        return;
    }
    let part = PathPart::Key(key.to_owned());
    if absent && presence == Presence::Required {
        let found = if result.issues.is_empty() { vec![type_issue("nonoptional", None, Flow::Stop)] } else { result.issues };
        issues.extend(nest(found, &part));
        return;
    }
    issues.extend(nest(result.issues, &part));
    if let Some(value) = result.value {
        out.insert(key.to_owned(), value);
    }
}

fn run_object(shape: &Shape, unknown: &Unknown, mut fields: Map<String, Value>) -> Outcome {
    let mut out = Map::new();
    let mut issues = Vec::new();
    for (key, field) in shape {
        if key != PROTOTYPE {
            settle(field, key, fields.get_mut(key).map(Value::take), &mut out, &mut issues);
        }
    }
    let rest = fields.into_iter().filter(|(key, _)| !shape.contains_key(key));
    match unknown {
        Unknown::Strip => {}
        Unknown::Strict => {
            let keys: Vec<String> = rest.map(|(key, _)| key).collect();
            if !keys.is_empty() {
                issues.push(unrecognized(&keys));
            }
        }
        Unknown::Keep(schema) => {
            for (key, value) in rest.filter(|(key, _)| key != PROTOTYPE) {
                settle(schema, &key, Some(value), &mut out, &mut issues);
            }
        }
    }
    order_own_keys(&mut out);
    Outcome { value: Some(Value::Object(out)), issues, aborted: false }
}

fn run_record(key_schema: &Schema, value_schema: &Schema, mut fields: Map<String, Value>) -> Outcome {
    let mut out = Map::new();
    let mut issues = Vec::new();
    let mut entry = |key: &str, value: Option<Value>, issues: &mut Issues| {
        let checked = key_schema.run(Some(Value::from(key)));
        let part = PathPart::Key(key.to_owned());
        if !checked.issues.is_empty() {
            issues.extend(nest(vec![issue(IssueCode::InvalidKey, "Invalid key in record".to_owned(), Flow::Stop)], &part));
            return;
        }
        let name = checked.value.as_ref().map_or_else(|| "undefined".to_owned(), jskit::json::display);
        if name == PROTOTYPE {
            return;
        }
        let result = value_schema.run(value);
        issues.extend(nest(result.issues, &part));
        if let Some(value) = result.value {
            out.insert(name, value);
        }
    };
    if let Some(values) = key_schema.values() {
        let names: Vec<String> = values.iter().flatten().filter(|value| value.is_string() || value.is_number()).map(jskit::json::display).collect();
        for name in names.iter().filter(|name| *name != PROTOTYPE) {
            entry(name, fields.get_mut(name).map(Value::take), &mut issues);
        }
        let extra: Vec<String> = fields.into_iter().map(|(key, _)| key).filter(|key| !names.contains(key)).collect();
        if !extra.is_empty() {
            issues.push(unrecognized(&extra));
        }
    } else {
        for (key, value) in fields {
            if key != PROTOTYPE {
                entry(&key, Some(value), &mut issues);
            }
        }
    }
    order_own_keys(&mut out);
    Outcome { value: Some(Value::Object(out)), issues, aborted: false }
}

fn run_union(options: &[Schema], input: Option<Value>) -> Outcome {
    if let [only] = options {
        return only.run(input);
    }
    let mut results = Vec::new();
    for option in options {
        let result = option.run(input.clone());
        if result.issues.is_empty() {
            return result;
        }
        results.push(result);
    }
    results.retain(|result| !result.stopped());
    if results.len() == 1 {
        return results.remove(0);
    }
    bad(input, issue(IssueCode::InvalidUnion, "Invalid input".to_owned(), Flow::Stop))
}

fn run_discriminated(key: &str, options: &[Schema], input: Option<Value>) -> Outcome {
    let Some(Value::Object(fields)) = &input else { return wrong_type("object", input) };
    let tag = fields.get(key);
    let mut known: Vec<(Option<Value>, Option<&Schema>)> = Vec::new();
    for (index, option) in options.iter().enumerate() {
        let tags = option.tags(key);
        assert!(!tags.is_empty(), "Invalid discriminated union option at index \"{index}\"");
        for value in tags {
            match known.iter_mut().find(|(seen, _)| *seen == value) {
                Some((None, choice)) => *choice = None,
                Some((Some(value), _)) => panic!("Duplicate discriminator value {}", primitive(value)),
                None => known.push((value, Some(option))),
            }
        }
    }
    let same = |value: &Option<Value>| match (value, tag) {
        (Some(value), Some(tag)) => jskit::json::equals(value, tag),
        (None, None) => true,
        _ => false,
    };
    if let Some(option) = known.iter().find(|(value, _)| same(value)).and_then(|(_, option)| *option) {
        return option.run(input);
    }
    let names: Vec<String> = known
        .iter()
        .filter(|(_, option)| option.is_some())
        .map(|(value, _)| format!("'{}'", value.as_ref().map_or_else(|| "undefined".to_owned(), jskit::json::display)))
        .collect();
    let message = if names.is_empty() { "Invalid input".to_owned() } else { format!("Invalid discriminator value. Expected {}", names.join(" | ")) };
    let mut wrong = issue(IssueCode::InvalidUnion, message, Flow::Stop);
    wrong.path.push(PathPart::Key(key.to_owned()));
    bad(input, wrong)
}

struct Measure {
    size: f64,
    origin: &'static str,
    unit: &'static str,
}

fn measure(value: Option<&Value>) -> Option<Measure> {
    match value? {
        Value::String(text) => Some(Measure { size: text.chars().count() as f64, origin: "string", unit: " characters" }),
        Value::Array(items) => Some(Measure { size: items.len() as f64, origin: "array", unit: " items" }),
        Value::Object(fields) => fields.get("length")?.as_f64().map(|size| Measure { size, origin: "unknown", unit: "" }),
        _ => None,
    }
}

fn limit(low: bool, sign: &str, bound: f64, origin: &str, unit: &str) -> Issue {
    let (code, word) = if low { (IssueCode::TooSmall, "small") } else { (IssueCode::TooBig, "big") };
    let verb = if unit.is_empty() { "be" } else { "have" };
    issue(code, format!("Too {word}: expected {origin} to {verb} {sign}{}{unit}", num::to_string(bound)), Flow::Continue)
}

impl Check {
    fn measures(&self, kind: &Kind, outcome: &Outcome) -> bool {
        let of_size = matches!(self, Check::Min(_) | Check::Max(_) | Check::Length(_)) && !matches!(kind, Kind::Number);
        of_size && measure(outcome.value.as_ref()).is_some()
    }

    fn run(&self, value: &mut Option<Value>) -> Option<Issue> {
        let number = value.as_ref().and_then(Value::as_f64);
        match self {
            Check::Min(bound) | Check::Max(bound) => {
                let low = matches!(self, Check::Min(_));
                let sign = if low { ">=" } else { "<=" };
                let Measure { size, origin, unit } = measure(value.as_ref()).or_else(|| Some(Measure { size: number?, origin: "number", unit: "" }))?;
                (if low { size < *bound } else { size > *bound }).then(|| limit(low, sign, *bound, origin, unit))
            }
            Check::Length(length) => {
                let exact = *length as f64;
                let Measure { size, origin, unit } = measure(value.as_ref())?;
                (size != exact).then(|| limit(size < exact, "exactly ", exact, origin, unit))
            }
            Check::Above(bound) => (number? <= *bound).then(|| limit(true, ">", *bound, "number", "")),
            Check::Below(bound) => (number? >= *bound).then(|| limit(false, "<", *bound, "number", "")),
            Check::Int => {
                let size = number?;
                if size.fract() != 0.0 {
                    Some(type_issue("int", value.as_ref(), Flow::Abort))
                } else if size > SAFE {
                    Some(limit(false, "<=", SAFE, "int", ""))
                } else if size < -SAFE {
                    Some(limit(true, ">=", -SAFE, "int", ""))
                } else {
                    None
                }
            }
            Check::Pattern(pattern) => {
                let text = value.as_ref()?.as_str()?;
                (!pattern.regex.is_match(text).unwrap_or(false)).then(|| {
                    let message =
                        pattern.message.clone().unwrap_or_else(|| format!("Invalid string: must match pattern /{}/{}", pattern.source, pattern.flags));
                    issue(IssueCode::InvalidFormat, message, Flow::Continue)
                })
            }
            Check::Url => {
                let text = jskit::text::trim(value.as_ref()?.as_str()?);
                if url::Url::parse(text).is_err() {
                    return Some(issue(IssueCode::InvalidFormat, "Invalid URL".to_owned(), Flow::Continue));
                }
                *value = Some(Value::from(text.replace(['\t', '\n', '\r'], "")));
                None
            }
            Check::Trim => {
                *value = Some(Value::from(jskit::text::trim(value.as_ref()?.as_str()?)));
                None
            }
            Check::Refine(accepts, message) => {
                (!accepts(value.as_ref().unwrap_or(&Value::Null))).then(|| issue(IssueCode::Custom, message.clone(), Flow::Continue))
            }
        }
    }
}
