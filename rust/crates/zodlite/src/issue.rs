use std::fmt;

use jskit::json::pretty;
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathPart {
    Key(String),
    Index(usize),
}

impl fmt::Display for PathPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathPart::Key(key) => f.write_str(key),
            PathPart::Index(index) => write!(f, "{index}"),
        }
    }
}

jskit::string_enum! {
    pub enum IssueCode {
        InvalidType = "invalid_type", InvalidValue = "invalid_value", TooBig = "too_big", TooSmall = "too_small", InvalidFormat = "invalid_format",
        UnrecognizedKeys = "unrecognized_keys", InvalidUnion = "invalid_union", InvalidKey = "invalid_key", Custom = "custom",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flow {
    Continue,
    Stop,
    Abort,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Issue {
    pub code: IssueCode,
    pub path: Vec<PathPart>,
    pub message: String,
    pub(crate) expected: Option<String>,
    pub(crate) flow: Flow,
}

impl Issue {
    pub fn at(&self) -> String {
        self.path.iter().map(PathPart::to_string).collect::<Vec<_>>().join(".")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SchemaError {
    pub issues: Vec<Issue>,
}

impl SchemaError {
    pub fn custom(message: impl Into<String>) -> Self {
        SchemaError { issues: vec![Issue { code: IssueCode::Custom, path: Vec::new(), message: message.into(), expected: None, flow: Flow::Stop }] }
    }
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let issues: Vec<Value> = self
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
                let mut shown = Map::new();
                if let Some(expected) = &issue.expected {
                    shown.insert("expected".to_owned(), json!(expected));
                }
                shown.extend([("code".to_owned(), json!(issue.code.as_str())), ("path".to_owned(), json!(path)), ("message".to_owned(), json!(issue.message))]);
                Value::Object(shown)
            })
            .collect();
        f.write_str(&pretty(&Value::Array(issues)))
    }
}

impl std::error::Error for SchemaError {}
