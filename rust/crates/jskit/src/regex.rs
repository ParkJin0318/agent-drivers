use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

pub use fancy_regex::{Captures, Match, Regex};

const DIGITS: &str = "0-9";
const WORDS: &str = "A-Za-z0-9_";
const SPACES: &str = r"\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";
const LINE_ENDS: &str = r"\n\r\u{2028}\u{2029}";

fn boundary(inside: bool) -> String {
    let (word, other) = if inside { ("=", "!") } else { ("!", "=") };
    format!("(?:(?<=[{WORDS}])(?{word}[{WORDS}])|(?<![{WORDS}])(?{other}[{WORDS}]))")
}

fn translate(source: &str) -> String {
    let mut out = String::with_capacity(source.len() + 16);
    let mut chars = source.chars().peekable();
    let mut in_class = false;
    let (mut starts, mut open) = (false, false);
    while let Some(char) = chars.next() {
        if in_class && char == '-' {
            let next: Vec<char> = chars.clone().take(2).collect();
            let ranges = starts && !matches!(next[..], [] | [']', ..] | ['\\', 'd' | 'w' | 's' | 'D' | 'W' | 'S']);
            out.push_str(if ranges { "-" } else { r"\-" });
            (starts, open) = (!ranges && !open, ranges);
            continue;
        }
        (starts, open) = (in_class && !open, false);
        match char {
            '\\' => {
                let Some(escaped) = chars.next() else {
                    out.push('\\');
                    break;
                };
                let set = match escaped {
                    'd' | 'D' => DIGITS,
                    'w' | 'W' => WORDS,
                    's' | 'S' => SPACES,
                    _ => "",
                };
                starts = starts && set.is_empty();
                match escaped {
                    'd' | 'w' | 's' if in_class => out.push_str(set),
                    'd' | 'w' | 's' => out.push_str(&format!("[{set}]")),
                    'D' | 'W' | 'S' => out.push_str(&format!("[^{set}]")),
                    'b' if in_class => out.push_str(r"\x08"),
                    'b' | 'B' => out.push_str(&boundary(escaped == 'B')),
                    'u' if chars.peek() != Some(&'{') => {
                        let code: String = chars.by_ref().take(4).collect();
                        out.push_str(&format!(r"\x{{{code}}}"));
                    }
                    '0' => out.push_str(r"\x00"),
                    '/' | '<' | '>' => out.push(escaped),
                    _ => out.extend(['\\', escaped]),
                }
            }
            '[' if in_class => out.push_str(r"\["),
            '[' if chars.clone().take(2).eq(['^', ']']) => {
                chars.nth(1);
                out.push_str("(?s:.)");
            }
            '[' => {
                in_class = true;
                out.push('[');
                if chars.next_if_eq(&'^').is_some() {
                    out.push('^');
                }
            }
            ']' => {
                in_class = false;
                out.push(']');
            }
            '&' | '~' if in_class => out.extend(['\\', char]),
            '.' if !in_class => out.push_str(&format!("[^{LINE_ENDS}]")),
            '$' if !in_class => out.push_str(r"\z"),
            _ => out.push(char),
        }
    }
    out
}

/// `new RegExp(source, flags)` for the flags `i`, `g`, `u` and `y`, compiled once per source; `None` where the source is no pattern.
pub fn try_js(source: &str, flags: &str) -> Option<Regex> {
    static KNOWN: LazyLock<Mutex<HashMap<String, Regex>>> = LazyLock::new(Mutex::default);
    assert!(!flags.contains(['m', 's', 'v']), "regex flags {flags} are not translated");
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let name = format!("{source}/{flags}");
    if let Some(regex) = known.get(&name) {
        return Some(regex.clone());
    }
    let case = if flags.contains('i') { "(?i)" } else { "" };
    let regex = Regex::new(&format!("{case}{}", translate(source))).ok()?;
    known.insert(name, regex.clone());
    Some(regex)
}

/// `/source/flags` as written in JavaScript: `try_js` for a literal.
pub fn js(source: &str, flags: &str) -> Regex {
    try_js(source, flags).expect("regex literal")
}

/// A Rust pattern in which `(?-u:\w)`, `(?-u:\d)`, `(?-u:\s)`, `(?-u:\b)` and their opposites mean the JavaScript classes.
pub fn native(pattern: &str) -> Regex {
    let mut plain = String::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(at) = rest.find(r"(?-u:\") {
        let (class, after) = rest[at + 5..].split_once(')').expect("a closed group");
        plain.push_str(&rest[..at]);
        plain.push_str(&translate(class));
        rest = after;
    }
    plain.push_str(rest);
    Regex::new(&plain).expect("regex literal")
}

/// A regex literal compiled once. `\d`, `\w` and `\b` must be ASCII as in JavaScript: write `[0-9]` or `(?-u:\w)` where text can be Korean.
#[macro_export]
macro_rules! re {
    ($pattern:expr) => {{
        static REGEX: ::std::sync::LazyLock<$crate::regex::Regex> = ::std::sync::LazyLock::new(|| $crate::regex::native($pattern));
        &*REGEX
    }};
}

pub trait RegexExt {
    fn test(&self, text: &str) -> bool;
    /// `regex.exec(text)` as owned groups; an unmatched group is `None`.
    fn groups(&self, text: &str) -> Option<Vec<Option<String>>>;
    fn group(&self, text: &str, index: usize) -> Option<String>;
    /// `text.replace(/…/g, callback)`.
    fn replace_with(&self, text: &str, each: impl FnMut(&Captures<'_>) -> String) -> String;
}

impl RegexExt for Regex {
    fn test(&self, text: &str) -> bool {
        self.is_match(text).unwrap_or(false)
    }

    fn groups(&self, text: &str) -> Option<Vec<Option<String>>> {
        let captures = self.captures(text).ok()??;
        Some((0..captures.len()).map(|index| captures.get(index).map(|m| m.as_str().to_owned())).collect())
    }

    fn group(&self, text: &str, index: usize) -> Option<String> {
        Some(self.captures(text).ok()??.get(index)?.as_str().to_owned())
    }

    fn replace_with(&self, text: &str, mut each: impl FnMut(&Captures<'_>) -> String) -> String {
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for captures in self.captures_iter(text).map_while(Result::ok) {
            let Some(whole) = captures.get(0) else { continue };
            out.push_str(&text[at..whole.start()]);
            out.push_str(&each(&captures));
            at = whole.end();
        }
        out.push_str(&text[at..]);
        out
    }
}
