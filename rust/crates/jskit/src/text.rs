use std::borrow::Cow;

use unicode_segmentation::UnicodeSegmentation;

pub fn is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// `text.trim()`. Rust's own `trim` disagrees on U+FEFF and U+0085.
pub fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

pub fn trim_start(text: &str) -> &str {
    text.trim_start_matches(is_space)
}

pub fn trim_end(text: &str) -> &str {
    text.trim_end_matches(is_space)
}

/// `text.normalize("NFC")`.
pub fn nfc(text: &str) -> Cow<'_, str> {
    if text.chars().all(|c| c < '\u{300}' || matches!(c, '\u{ac00}'..='\u{d7a3}')) { Cow::Borrowed(text) } else { Cow::Owned(composed(text)) }
}

#[cfg(not(target_arch = "wasm32"))]
fn composed(text: &str) -> String {
    unicode_normalization::UnicodeNormalization::nfc(text).collect()
}

#[cfg(target_arch = "wasm32")]
fn composed(text: &str) -> String {
    js_sys::JsString::from(text).normalize("NFC").into()
}

/// `text.length`.
pub fn len(text: &str) -> usize {
    if text.is_ascii() { text.len() } else { text.chars().map(char::len_utf16).sum() }
}

/// Byte offset of a UTF-16 offset; an offset inside a surrogate pair moves back to the start of its character.
pub fn byte_at(text: &str, units: usize) -> usize {
    if text.is_ascii() {
        return units.min(text.len());
    }
    let mut seen = 0;
    for (at, c) in text.char_indices() {
        if seen + c.len_utf16() > units {
            return at;
        }
        seen += c.len_utf16();
    }
    text.len()
}

/// UTF-16 offset of a byte offset.
pub fn units_at(text: &str, byte: usize) -> usize {
    len(&text[..byte])
}

fn clamp(index: i64, length: usize) -> usize {
    if index < 0 { (length as i64 + index).max(0) as usize } else { (index as usize).min(length) }
}

/// `text.slice(start)` with JavaScript's negative offsets.
pub fn slice_from(text: &str, start: i64) -> &str {
    let start = clamp(start, len(text));
    &text[byte_at(text, start)..]
}

/// `text.slice(start, end)`.
pub fn slice(text: &str, start: i64, end: i64) -> &str {
    let length = len(text);
    let (start, end) = (clamp(start, length), clamp(end, length));
    if start >= end { "" } else { &text[byte_at(text, start)..byte_at(text, end)] }
}

/// `text.charCodeAt(index)`.
pub fn unit(text: &str, index: usize) -> Option<u16> {
    text.encode_utf16().nth(index)
}

/// `text.indexOf(needle)` in UTF-16 offsets.
pub fn index_of(text: &str, needle: &str) -> Option<usize> {
    text.find(needle).map(|at| units_at(text, at))
}

/// How JavaScript's `<` orders strings: by UTF-16 unit.
pub fn compare(left: &str, right: &str) -> std::cmp::Ordering {
    if left.is_ascii() && right.is_ascii() { left.cmp(right) } else { left.encode_utf16().cmp(right.encode_utf16()) }
}

pub fn graphemes(text: &str) -> impl DoubleEndedIterator<Item = &str> {
    text.graphemes(true)
}

pub fn pad_start(text: &str, length: usize, fill: char) -> String {
    let missing = length.saturating_sub(len(text));
    let mut out: String = std::iter::repeat_n(fill, missing).collect();
    out.push_str(text);
    out
}

pub fn pad_end(text: &str, length: usize, fill: char) -> String {
    let missing = length.saturating_sub(len(text));
    let mut out = text.to_owned();
    out.extend(std::iter::repeat_n(fill, missing));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_count_utf16_units() {
        assert_eq!(len("가😀a"), 4);
        assert_eq!(slice("가😀a", 1, 3), "😀");
        assert_eq!(slice("가😀a", -1, 9), "a");
        assert_eq!(slice("hello", 1, -1), "ell");
        assert_eq!(slice_from("hello", -2), "lo");
        assert_eq!(index_of("가😀a", "a"), Some(3));
    }

    #[test]
    fn trimming_follows_javascript() {
        assert_eq!(trim("\u{feff} a \u{a0}"), "a");
        assert_eq!(trim("\u{85}a"), "\u{85}a");
    }
}
