#![allow(dead_code)]

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use jskit::re;

#[derive(Clone, Debug)]
pub struct MessageCall {
    pub file: String,
    pub snippet: String,
    pub source: String,
    pub key: Option<String>,
    pub message: Option<String>,
    pub params: Option<BTreeSet<String>>,
    pub top_level: bool,
}

pub fn source_files(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    entries.sort();
    entries
        .into_iter()
        .flat_map(|path| {
            if path.is_dir() {
                source_files(&path)
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                vec![path]
            } else {
                Vec::new()
            }
        })
        .collect()
}

pub fn message_calls(root: &Path, path: &Path) -> Vec<MessageCall> {
    let file = path.strip_prefix(root).unwrap().display().to_string();
    calls_in(&file, &std::fs::read_to_string(path).unwrap())
}

pub fn calls_in(file: &str, src: &str) -> Vec<MessageCall> {
    let masked = without_test_modules(mask_source(src));
    let deferred = function_scopes(&masked);
    re!(r"(?<![A-Za-z0-9_$])(tc?)!\s*\(")
        .captures_iter(&masked)
        .map(|found| found.unwrap())
        .map(|found| {
            let whole = found.get(0).unwrap();
            let open = whole.end() - 1;
            let close = closing_paren(&masked, open).unwrap_or_else(|| panic!("{file}: 닫는 괄호가 없다"));
            let args = top_level_parts(&masked, open + 1..close);
            let text = |index: usize| args.get(index).and_then(|part| literal(&src[part.clone()], &masked[part.clone()]));
            let contextual = &found[1] == "tc";
            let message = text(usize::from(contextual));
            let key = if contextual { text(0).zip(message.as_ref()).map(|(context, message)| format!("{context}|{message}")) } else { message.clone() };
            let params = args.iter().skip(1 + usize::from(contextual)).map(|part| param_name(&masked[part.clone()])).collect();
            let source = &src[whole.start()..=close];
            MessageCall {
                file: file.to_owned(),
                snippet: re!(r"\s+").replace_all(source, " ").chars().take(120).collect(),
                source: unescaped(source),
                message: key.as_ref().and(message),
                key,
                params,
                top_level: !deferred[whole.start()],
            }
        })
        .collect()
}

pub fn has_hangul(text: &str) -> bool {
    text.chars().any(|ch| matches!(ch, '가'..='힣' | 'ㄱ'..='ㆎ'))
}

fn closing_brace(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    text.bytes().enumerate().skip(open).find_map(|(at, byte)| {
        match byte {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => return None,
        }
        (depth == 0).then_some(at)
    })
}

pub fn placeholder_names(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut at = 0;
    while let Some(open) = text[at..].find('{').map(|found| at + found) {
        at = open + 1;
        let found = re!(r"^\{([A-Za-z_$][A-Za-z0-9_$]*)(\}|\s*,\s*(?:plural|selectordinal)\s*,)").captures(&text[open..]).unwrap();
        let Some(found) = found else { continue };
        names.insert(found[1].to_owned());
        if &found[2] == "}" {
            continue;
        }
        let Some(close) = closing_brace(text, open) else { continue };
        let mut rest = &text[open + found[0].len()..close];
        while let Some(option) = re!(r"^\s*(?:=[0-9]+|zero|one|two|few|many|other)\s*\{").find(rest).unwrap() {
            let Some(end) = closing_brace(rest, option.end() - 1) else { break };
            names.extend(placeholder_names(&rest[option.end()..end]));
            rest = &rest[end + 1..];
        }
        at = close + 1;
    }
    names
}

pub fn braces_balanced(text: &str) -> bool {
    let depth = text.bytes().try_fold(0usize, |depth, byte| match byte {
        b'{' => Some(depth + 1),
        b'}' => depth.checked_sub(1),
        _ => Some(depth),
    });
    depth == Some(0)
}

fn literal(code: &str, mask: &str) -> Option<String> {
    let (code, mask) = (code.trim(), mask.trim());
    let found = re!(r##"^(r#*)?"\s*"#*$"##).captures(mask).unwrap()?;
    let inner = &code[code.find('"')? + 1..code.rfind('"')?];
    if found.get(1).is_some() { Some(inner.to_owned()) } else { Some(decoded(inner)) }
}

fn decoded(inner: &str) -> String {
    let mut out = String::new();
    let mut rest = inner;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let escape = &rest[at + 1..];
        let kind = escape.chars().next().unwrap();
        rest = &escape[kind.len_utf8()..];
        match kind {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            '\n' => rest = rest.trim_start(),
            'u' => {
                let end = rest.find('}').unwrap();
                out.push(char::from_u32(u32::from_str_radix(&rest[1..end], 16).unwrap()).unwrap());
                rest = &rest[end + 1..];
            }
            'x' => {
                out.push(char::from(u8::from_str_radix(&rest[..2], 16).unwrap()));
                rest = &rest[2..];
            }
            other => out.push(other),
        }
    }
    out + rest
}

fn unescaped(code: &str) -> String {
    re!(r"\\u\{([0-9a-fA-F]+)\}")
        .replace_all(code, |found: &jskit::regex::Captures<'_>| {
            u32::from_str_radix(&found[1], 16).ok().and_then(char::from_u32).map(String::from).unwrap_or_default()
        })
        .into_owned()
}

fn param_name(mask: &str) -> Option<String> {
    re!(r"^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=[^=>]").captures(mask).unwrap().map(|found| found[1].to_owned())
}

fn top_level_parts(mask: &str, range: Range<usize>) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut start = range.start;
    for at in range.clone() {
        match mask.as_bytes()[at] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(start..at);
                start = at + 1;
            }
            _ => {}
        }
    }
    if !mask[start..range.end].trim().is_empty() {
        parts.push(start..range.end);
    }
    parts
}

fn closing_paren(mask: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    mask.bytes().enumerate().skip(open).find_map(|(at, byte)| {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => return None,
        }
        (depth == 0).then_some(at)
    })
}

fn blank(out: &mut [u8], range: Range<usize>) {
    for byte in &mut out[range] {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
}

pub fn mask_source(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = bytes.to_vec();
    let is_word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    let mut at = 0;
    while at < bytes.len() {
        let rest = &src.as_bytes()[at..];
        let fresh = at == 0 || !is_word(bytes[at - 1]);
        if rest.starts_with(b"//") {
            let end = rest.iter().position(|byte| *byte == b'\n').map_or(bytes.len(), |length| at + length);
            blank(&mut out, at..end);
            at = end;
        } else if rest.starts_with(b"/*") {
            let mut depth = 0;
            let mut end = at;
            loop {
                if bytes[end..].starts_with(b"/*") {
                    depth += 1;
                    end += 2;
                } else if bytes[end..].starts_with(b"*/") {
                    depth -= 1;
                    end += 2;
                } else {
                    end += 1;
                }
                if depth == 0 || end >= bytes.len() {
                    break;
                }
            }
            let end = end.min(bytes.len());
            blank(&mut out, at..end);
            at = end;
        } else if fresh && let Some(prefix) = raw_prefix(rest) {
            let fence = format!("\"{}", "#".repeat(prefix.hashes));
            let from = at + prefix.length;
            let to = src[from..].find(&fence).map_or(bytes.len(), |length| from + length);
            blank(&mut out, from..to);
            at = (to + fence.len()).min(bytes.len());
        } else if rest[0] == b'"' {
            let mut end = at + 1;
            while end < bytes.len() && bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            blank(&mut out, at + 1..end.min(bytes.len()));
            at = end + 1;
        } else if rest[0] == b'\'' {
            at = match char_literal_end(src, at) {
                Some(end) => {
                    blank(&mut out, at + 1..end);
                    end + 1
                }
                None => at + 1,
            };
        } else {
            at += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

struct RawPrefix {
    length: usize,
    hashes: usize,
}

fn raw_prefix(rest: &[u8]) -> Option<RawPrefix> {
    let letters = usize::from(rest.first().is_some_and(|byte| matches!(byte, b'b' | b'c')));
    if rest.get(letters) != Some(&b'r') {
        return None;
    }
    let hashes = rest[letters + 1..].iter().take_while(|byte| **byte == b'#').count();
    let quote = letters + 1 + hashes;
    (rest.get(quote) == Some(&b'"')).then_some(RawPrefix { length: quote + 1, hashes })
}

fn char_literal_end(src: &str, at: usize) -> Option<usize> {
    let inner = &src[at + 1..];
    let first = inner.chars().next()?;
    if first == '\\' {
        let escaped = inner[1..].chars().next()?.len_utf8();
        return inner[1 + escaped..].find('\'').map(|length| at + 2 + escaped + length);
    }
    let end = at + 1 + first.len_utf8();
    (src.as_bytes().get(end) == Some(&b'\'')).then_some(end)
}

fn without_test_modules(masked: String) -> String {
    let modules: Vec<Range<usize>> = re!(r"#\[cfg\(test\)\]\s*mod\s+[^\s{;]+\s*\{")
        .find_iter(&masked)
        .map(|found| found.unwrap())
        .map(|found| found.start()..closing_brace(&masked, found.end() - 1).unwrap() + 1)
        .collect();
    let mut out = masked.into_bytes();
    for module in modules {
        blank(&mut out, module);
    }
    String::from_utf8(out).unwrap()
}

struct Scope {
    brace: bool,
    deferred: bool,
    start: usize,
}

fn deferred_after(header: &str, inherited: bool) -> bool {
    let header = header.trim_start();
    if re!(r"(?:^|[^A-Za-z0-9_])fn\s+[^\s(]").is_match(header).unwrap() {
        return true;
    }
    inherited && !re!(r"^(?:pub(?:\([^)]*\))?\s+)?(?:static|const|thread_local!)(?![A-Za-z0-9_])").is_match(header).unwrap()
}

fn function_scopes(mask: &str) -> Vec<bool> {
    let mut stack = vec![Scope { brace: true, deferred: false, start: 0 }];
    let mut deferred = Vec::with_capacity(mask.len());
    for (at, byte) in mask.bytes().enumerate() {
        let top = stack.last_mut().unwrap();
        if byte == b't' {
            deferred.push(top.deferred && deferred_after(&mask[top.start..at], true));
        } else {
            deferred.push(top.deferred);
        }
        match byte {
            b'{' => {
                let scope = Scope { brace: true, deferred: deferred_after(&mask[top.start..at], top.deferred), start: at + 1 };
                stack.push(scope);
            }
            b'(' | b'[' => {
                let scope = Scope { brace: false, deferred: top.deferred, start: top.start };
                stack.push(scope);
            }
            b')' | b']' | b'}' => {
                stack.pop();
                let parent = stack.last_mut().unwrap();
                if byte == b'}' && parent.brace {
                    parent.start = at + 1;
                }
            }
            b';' if top.brace => top.start = at + 1,
            _ => {}
        }
    }
    deferred
}
