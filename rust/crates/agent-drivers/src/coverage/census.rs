use std::borrow::Cow;

use indexmap::{IndexMap, IndexSet};
use jskit::intl::Collator;
use jskit::re;
use jskit::regex::Regex;
use serde::{Deserialize, Serialize};

struct Depth(i64);

impl Depth {
    fn step(&mut self, bytes: &[u8], at: usize) -> bool {
        match bytes[at] {
            b'{' | b'(' | b'[' | b'<' => self.0 += 1,
            b'}' | b')' | b']' => self.0 -= 1,
            b'>' if at == 0 || bytes[at - 1] != b'=' => self.0 -= 1,
            _ => return self.0 == 0,
        }
        false
    }
}

fn type_body<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let head = Regex::new(&format!(r"(?:^|\n)(?:export )?declare type {name}(?:<[^=]*>)? = ")).ok()?;
    let start = head.find(source).ok()??.end();
    let bytes = source.as_bytes();
    let mut depth = Depth(0);
    (start..bytes.len()).find(|&at| depth.step(bytes, at) && bytes[at] == b';').map(|end| &source[start..end])
}

fn split_top(body: &str, separator: u8) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut depth = Depth(0);
    let mut from = 0;
    let mut parts = Vec::new();
    for at in 0..bytes.len() {
        if depth.step(bytes, at) && bytes[at] == separator {
            parts.push(&body[from..at]);
            from = at + 1;
        }
    }
    parts.push(&body[from..]);
    parts.into_iter().map(str::trim).filter(|part| !part.is_empty()).collect()
}

fn top_props(body: &str) -> IndexMap<&str, &str> {
    let mut props = IndexMap::new();
    let Some(inner) = body.trim().strip_prefix('{').and_then(|rest| rest.strip_suffix('}')) else { return props };
    for part in split_top(inner, b';') {
        let property = re!(r#"^(?:readonly\s+)?['"]?([A-Za-z_$][A-Za-z0-9_$]*)['"]?\??\s*:\s*((?s:.+))$"#).captures(part).ok().flatten();
        let method = || re!(r"^([A-Za-z_$][A-Za-z0-9_$]*)\??\s*[(<]").captures(part).ok().flatten();
        if let Some(found) = property {
            props.insert(found.get(1).unwrap().as_str(), found.get(2).unwrap().as_str().trim());
        } else if let Some(found) = method() {
            props.insert(found.get(1).unwrap().as_str(), "");
        }
    }
    props
}

fn literals(text: Option<&str>) -> Vec<&str> {
    let found = |text| re!("'([^']*)'").captures_iter(text).flatten().map(|found| found.get(1).unwrap().as_str());
    text.into_iter().flat_map(found).collect()
}

fn leaves<'a>(source: &'a str, body: &'a str, seen: &mut IndexSet<&'a str>, out: &mut Vec<&'a str>) {
    let mut piece = |piece: &'a str| {
        if piece.starts_with('{') {
            out.push(piece);
            return true;
        }
        if !re!(r"^[A-Za-z_$][A-Za-z0-9_$]*$").is_match(piece).unwrap_or(false) || !seen.insert(piece) {
            return false;
        }
        if let Some(next) = type_body(source, piece) {
            leaves(source, next, seen, out);
        }
        true
    };
    for member in split_top(body, b'|') {
        if !piece(member) {
            split_top(member, b'&').into_iter().for_each(|part| {
                piece(part);
            });
        }
    }
}

fn leaves_of<'a>(source: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    if let Some(body) = type_body(source, name) {
        leaves(source, body, &mut IndexSet::new(), &mut out);
    }
    out
}

fn sorted<T: Into<String>>(values: impl IntoIterator<Item = T>) -> Vec<String> {
    let unique: IndexSet<String> = values.into_iter().map(Into::into).collect();
    let english = Collator::new(Some("en"), false);
    let mut values: Vec<String> = unique.into_iter().collect();
    values.sort_by(|left, right| english.compare(left, right));
    values
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeWireCensus {
    pub requests: Vec<String>,
    pub messages: Vec<String>,
    pub hooks: Vec<String>,
    pub options: Vec<String>,
    pub functions: Vec<String>,
}

pub fn claude_wire_census(declarations: &str) -> ClaudeWireCensus {
    let source: Cow<str> = re!(r"(?s)/\*.*?\*/").replace_all(declarations, "");
    let source = source.as_ref();
    let requests = leaves_of(source, "SDKControlRequestInner").into_iter().flat_map(|leaf| literals(top_props(leaf).get("subtype").copied()));
    let messages = leaves_of(source, "SDKMessage").into_iter().flat_map(|leaf| {
        let props = top_props(leaf);
        let subtypes = literals(props.get("subtype").copied());
        let named = |kind: &str| match subtypes.as_slice() {
            [] => vec![kind.to_owned()],
            subtypes => subtypes.iter().map(|subtype| format!("{kind}/{subtype}")).collect(),
        };
        literals(props.get("type").copied()).into_iter().flat_map(named).collect::<Vec<_>>()
    });
    let hooks = re!(r"declare const HOOK_EVENTS: readonly \[([^\]]*)\]").captures(source).ok().flatten();
    let functions = re!(r"(?:^|\n)export declare (?:async )?function ([A-Za-z_$][A-Za-z0-9_$]*)").captures_iter(source).flatten();
    ClaudeWireCensus {
        requests: sorted(requests),
        messages: sorted(messages),
        hooks: sorted(literals(hooks.map(|found| found.get(1).unwrap().as_str()))),
        options: sorted(type_body(source, "Options").map(top_props).unwrap_or_default().into_keys()),
        functions: sorted(functions.map(|found| found.get(1).unwrap().as_str())),
    }
}

pub fn help_flags(help: &str) -> Vec<String> {
    let head = re!(r"^\s{0,4}((?:-[A-Za-z],?\s+)?--[A-Za-z][A-Za-z0-9_-]*(?:,\s*--[A-Za-z][A-Za-z0-9_-]*)*)");
    let heads = help.split('\n').filter_map(|line| head.captures(line).ok().flatten()).map(|found| found.get(1).unwrap().as_str());
    sorted(heads.flat_map(|head| re!("--[A-Za-z][A-Za-z0-9_-]*").find_iter(head).flatten().map(|flag| flag.as_str())))
}

fn varint(bytes: &[u8], at: usize, end: usize) -> Option<(u64, usize)> {
    let mut result = 0;
    for (index, byte) in bytes[at..end].iter().take(8).enumerate() {
        result |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((result, at + index + 1));
        }
    }
    None
}

fn sized(bytes: &[u8], at: usize, end: usize) -> Option<(usize, usize)> {
    let (length, start) = varint(bytes, at, end)?;
    let stop = usize::try_from(length).ok()?.checked_add(start)?;
    (stop <= end).then_some((start, stop))
}

enum ProtoValue<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

struct ProtoField<'a> {
    number: u64,
    value: ProtoValue<'a>,
}

fn proto_fields(bytes: &[u8]) -> Option<Vec<ProtoField<'_>>> {
    let end = bytes.len();
    let mut fields = Vec::new();
    let mut position = 0;
    while position < end {
        let (tag, next) = varint(bytes, position, end)?;
        let number = tag / 8;
        if number == 0 {
            return None;
        }
        position = match tag % 8 {
            0 => {
                let (value, next) = varint(bytes, next, end)?;
                fields.push(ProtoField { number, value: ProtoValue::Number(value) });
                next
            }
            2 => {
                let (start, stop) = sized(bytes, next, end)?;
                fields.push(ProtoField { number, value: ProtoValue::Bytes(&bytes[start..stop]) });
                stop
            }
            1 => next + 8,
            5 => next + 4,
            _ => return None,
        };
    }
    (position == end).then_some(fields)
}

fn bytes_of<'a>(fields: &[ProtoField<'a>], number: u64) -> Option<&'a [u8]> {
    fields.iter().filter(|field| field.number == number).find_map(|field| match field.value {
        ProtoValue::Bytes(bytes) => Some(bytes),
        ProtoValue::Number(_) => None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtoMethod {
    pub name: String,
    pub streaming: bool,
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let mut at = from;
    loop {
        at += haystack.get(at..)?.iter().position(|byte| *byte == needle[0])?;
        if haystack[at..].starts_with(needle) {
            return Some(at);
        }
        at += 1;
    }
}

fn places<'a>(haystack: &'a [u8], needle: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    std::iter::successors(find_bytes(haystack, needle, 0), move |found| find_bytes(haystack, needle, found + 1))
}

pub fn proto_service_methods(binary: &[u8], file: &str, service: &str) -> Vec<ProtoMethod> {
    let name = file.as_bytes();
    for found in places(binary, name) {
        for back in 0..=found.saturating_sub(2).min(200) {
            let start = found - back;
            let length = back + name.len();
            if start < 2 || length > 127 || usize::from(binary[start - 1]) != length || binary[start - 2] != 0x0a {
                continue;
            }
            let methods = service_in(&binary[start - 2..], service);
            if !methods.is_empty() {
                return methods;
            }
        }
    }
    Vec::new()
}

fn service_in(bytes: &[u8], service: &str) -> Vec<ProtoMethod> {
    let end = bytes.len();
    let mut position = 0;
    let mut last = 0;
    while position < end {
        let Some((tag, next)) = varint(bytes, position, end) else { break };
        let number = tag / 8;
        if !(1..=14).contains(&number) || number < last || (number == 1 && last != 0) {
            break;
        }
        position = match tag % 8 {
            0 => match varint(bytes, next, end) {
                Some((_, next)) => next,
                None => break,
            },
            2 => {
                let Some((start, stop)) = sized(bytes, next, end) else { break };
                if number == 6
                    && let Some(methods) = methods_of(&bytes[start..stop], service)
                {
                    return methods;
                }
                stop
            }
            _ => break,
        };
        last = number;
    }
    Vec::new()
}

fn methods_of(bytes: &[u8], service: &str) -> Option<Vec<ProtoMethod>> {
    let fields = proto_fields(bytes)?;
    if String::from_utf8_lossy(bytes_of(&fields, 1)?) != service {
        return None;
    }
    let method = |field: &ProtoField| {
        let ProtoValue::Bytes(body) = field.value else { return None };
        let inner = proto_fields(body)?;
        let name = String::from_utf8_lossy(bytes_of(&inner, 1)?).into_owned();
        let streaming = inner.iter().any(|field| field.number == 6 && matches!(field.value, ProtoValue::Number(value) if value != 0));
        Some(ProtoMethod { name, streaming })
    };
    Some(fields.iter().filter(|field| field.number == 2).filter_map(method).collect())
}

pub const AGY_SERVER_PROTO: &str = "language_server_pb/language_server.proto";
pub const AGY_SERVER_SERVICE: &str = "LanguageServerService";

fn hook_name(argument: &str) -> &str {
    match argument {
        "pre_tool_hook_args" => "PreToolUse",
        "post_tool_hook_args" => "PostToolUse",
        "pre_invocation_hook_args" => "PreInvocation",
        "post_invocation_hook_args" => "PostInvocation",
        "stop_hook_args" => "Stop",
        "session_start_hook_args" => "SessionStart",
        _ => argument,
    }
}

pub fn agy_hook_events(binary: &[u8]) -> Vec<String> {
    let marker = b"_hook_args";
    let mut events = IndexSet::new();
    for found in places(binary, marker) {
        let mut start = found;
        while start > 0 && matches!(binary[start - 1], b'a'..=b'z' | b'_') && found - start < 40 {
            start -= 1;
        }
        if start > 0 && binary[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        let name = String::from_utf8_lossy(&binary[start..found + marker.len()]);
        if re!("^[a-z]+(?:_[a-z]+)*_hook_args$").is_match(&name).unwrap_or(false) {
            events.insert(hook_name(&name).to_owned());
        }
    }
    sorted(events)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyWireCensus {
    pub rpc: Vec<String>,
    pub hooks: Vec<String>,
}

pub fn agy_wire_census(binary: &[u8]) -> AgyWireCensus {
    let methods = proto_service_methods(binary, AGY_SERVER_PROTO, AGY_SERVER_SERVICE);
    AgyWireCensus { rpc: sorted(methods.into_iter().map(|method| method.name)), hooks: agy_hook_events(binary) }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

pub fn census_diff(before: &[String], after: &[String]) -> CensusDiff {
    let missing = |from: &[String], of: &[String]| {
        let known: IndexSet<&String> = of.iter().collect();
        from.iter().filter(|item| !known.contains(item)).cloned().collect()
    };
    CensusDiff { added: missing(after, before), removed: missing(before, after) }
}
