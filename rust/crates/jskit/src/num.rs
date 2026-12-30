use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A JavaScript number in a wire type: integral values go out without a fraction, as `JSON.stringify` writes them.
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
pub struct Num(pub f64);

impl Serialize for Num {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if !self.0.is_finite() {
            serializer.serialize_unit()
        } else if self.0.fract() == 0.0 && self.0.abs() < 9_007_199_254_740_992.0 {
            serializer.serialize_i64(self.0 as i64)
        } else {
            serializer.serialize_f64(self.0)
        }
    }
}

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        f64::deserialize(deserializer).map(Num)
    }
}

impl From<f64> for Num {
    fn from(value: f64) -> Self {
        Num(value)
    }
}

impl From<i64> for Num {
    fn from(value: i64) -> Self {
        Num(value as f64)
    }
}

/// `String(number)`.
pub fn to_string(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    ryu_js::Buffer::new().format(value).to_owned()
}

fn radix(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let (mut sum, mut place) = (0.0, 1.0f64);
    for c in digits.chars().rev() {
        let Some(digit) = c.to_digit(radix) else { return f64::NAN };
        if digit != 0 {
            sum += f64::from(digit) * place;
        }
        place *= f64::from(radix);
    }
    sum
}

/// `Number(text)`; `NaN` where JavaScript gives `NaN`.
pub fn parse(text: &str) -> f64 {
    let text = crate::text::trim(text);
    if text.is_empty() {
        return 0.0;
    }
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return radix(hex, 16);
    }
    if let Some(octal) = text.strip_prefix("0o").or_else(|| text.strip_prefix("0O")) {
        return radix(octal, 8);
    }
    if let Some(binary) = text.strip_prefix("0b").or_else(|| text.strip_prefix("0B")) {
        return radix(binary, 2);
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E')) { text.parse().unwrap_or(f64::NAN) } else { f64::NAN }
}

/// `Number.parseInt(text, 10)`.
pub fn parse_int(text: &str) -> Option<f64> {
    let text = crate::text::trim_start(text);
    let (sign, digits) = match text.as_bytes().first() {
        Some(b'-') => (-1.0, &text[1..]),
        Some(b'+') => (1.0, &text[1..]),
        _ => (1.0, text),
    };
    let end = digits.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(digits.len());
    digits[..end].parse::<f64>().ok().map(|value| sign * value)
}

/// `Number.parseFloat(text)`.
pub fn parse_float(text: &str) -> Option<f64> {
    let text = crate::text::trim_start(text);
    let found = crate::re!(r"^[+-]?(?:Infinity|(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?)").find(text).ok()??;
    match found.as_str() {
        "Infinity" | "+Infinity" => Some(f64::INFINITY),
        "-Infinity" => Some(f64::NEG_INFINITY),
        number => number.parse().ok(),
    }
}

/// `Math.round`: halves go up, not away from zero.
pub fn round(value: f64) -> f64 {
    let low = value.floor();
    if value - low >= 0.5 { value.ceil() } else { low }
}

/// `value.toFixed(digits)`: exact ties round away from zero.
pub fn to_fixed(value: f64, digits: usize) -> String {
    if !value.is_finite() {
        return if value.is_nan() { "NaN".to_owned() } else { to_string(value) };
    }
    if value.abs() >= 1e21 {
        return to_string(value);
    }
    let long = format!("{:.*}", digits + 80, value.abs());
    let point = long.find('.').unwrap_or(long.len());
    let cut = if digits == 0 { point } else { point + 1 + digits };
    let kept = &long[..cut];
    let next = long[cut..].bytes().find(u8::is_ascii_digit).unwrap_or(b'0');
    let mut out: Vec<u8> = kept.bytes().collect();
    if next >= b'5' {
        let mut carry = true;
        for byte in out.iter_mut().rev() {
            if *byte == b'.' {
                continue;
            }
            if *byte == b'9' {
                *byte = b'0';
            } else {
                *byte += 1;
                carry = false;
                break;
            }
        }
        if carry {
            out.insert(0, b'1');
        }
    }
    let text = String::from_utf8(out).unwrap_or_default();
    if value < 0.0 { format!("-{text}") } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_print_like_javascript() {
        for (value, text) in
            [(1.0, "1"), (0.1, "0.1"), (1e21, "1e+21"), (1e-7, "1e-7"), (-0.0, "0"), (123456789012345680.0, "123456789012345680"), (f64::NAN, "NaN")]
        {
            assert_eq!(to_string(value), text);
        }
    }

    #[test]
    fn fixed_rounds_ties_away_from_zero() {
        for (value, digits, text) in [
            (2.5, 0, "3"),
            (0.5, 0, "1"),
            (1.005, 2, "1.00"),
            (9.995, 2, "9.99"),
            (99.95, 1, "100.0"),
            (-1.5, 0, "-2"),
            (0.0, 1, "0.0"),
            (1234.5678, 2, "1234.57"),
        ] {
            assert_eq!(to_fixed(value, digits), text, "{value}");
        }
    }

    #[test]
    fn numbers_parse_like_javascript() {
        assert_eq!(parse(" 12 "), 12.0);
        assert_eq!(parse(""), 0.0);
        assert_eq!(parse("0x1f"), 31.0);
        assert!(parse("12px").is_nan());
        assert!(parse("inf").is_nan());
        assert_eq!(parse_int("12px"), Some(12.0));
        assert_eq!(parse_int("px"), None);
        assert_eq!(parse_float("1.5e3x"), Some(1500.0));
        assert_eq!(round(-2.5), -2.0);
        assert_eq!(round(2.5), 3.0);
    }
}
