use jskit::text;

fn wide(c: char) -> bool {
    matches!(c, '\u{1100}'..='\u{11ff}' | '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}')
}

pub fn estimate_tokens(text: &str) -> i64 {
    let wide = text.chars().filter(|c| wide(*c)).count() as f64;
    (wide + (text::len(text) as f64 - wide) / 3.5).ceil() as i64
}
