use jskit::{num, text};

pub fn prefix_characters(value: &str, count: usize) -> &str {
    if text::len(value) <= count {
        return value;
    }
    let end: usize = text::graphemes(value).take(count).map(str::len).sum();
    &value[..end]
}

fn is_whitespace_or_newline(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{85}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{2028}' | '\u{2029}'
    )
}

pub fn trim_whitespaces_and_newlines(value: &str) -> &str {
    value.trim_matches(is_whitespace_or_newline)
}

pub fn split_omitting_empty<'a>(value: &'a str, separator: &'a str) -> Vec<&'a str> {
    value.split(separator).filter(|part| !part.is_empty()).collect()
}

/// `num::to_fixed`, except that an exact tie goes to the even digit.
pub fn format_fixed(value: f64, digits: usize) -> String {
    if !value.is_finite() {
        return num::to_string(value);
    }
    let scaled = value.abs() * 2f64.powi(digits as i32 + 1);
    if scaled.fract() == 0.0 && scaled % 2.0 == 1.0 {
        let factor = 10f64.powi(digits as i32);
        let lower = (value.abs() * factor).floor();
        let chosen = if lower % 2.0 == 0.0 { lower } else { lower + 1.0 };
        let text = num::to_fixed(chosen / factor, digits);
        return if value < 0.0 && chosen != 0.0 { format!("-{text}") } else { text };
    }
    num::to_fixed(value, digits)
}

pub fn last_path_component(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() { "" } else { "/" };
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_ties() {
        assert_eq!(last_path_component("/a/b//"), "b");
        assert_eq!(last_path_component("//"), "/");
        assert_eq!(last_path_component(""), "");
        assert_eq!(format_fixed(1.25, 1), "1.2");
        assert_eq!(format_fixed(1.75, 1), "1.8");
        assert_eq!(format_fixed(-0.25, 0), "-0");
        assert_eq!(prefix_characters("👨‍👩‍👧가나", 2), "👨‍👩‍👧가");
    }
}
