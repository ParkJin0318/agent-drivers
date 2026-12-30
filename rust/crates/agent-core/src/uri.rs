use jskit::{Result, err};

const RESERVED: &[u8] = b";/?:@&=+$,#";
const UNESCAPED: &[u8] = b"-_.!~*'()";

/// Escapes a whole URI: the reserved characters ``;/?:@&=+$,#`` stay as they are.
pub fn encode_uri(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || UNESCAPED.contains(&byte) || RESERVED.contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode(text: &str, reserved: &[u8]) -> Result<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'%' {
            out.push(bytes[at]);
            at += 1;
            continue;
        }
        let pair = bytes.get(at + 1..at + 3).filter(|pair| pair.iter().all(u8::is_ascii_hexdigit)).ok_or_else(|| err!("URI error"))?;
        let byte = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
        if reserved.contains(&byte) {
            out.extend_from_slice(&bytes[at..at + 3]);
        } else {
            out.push(byte);
        }
        at += 3;
    }
    String::from_utf8(out).map_err(|_| err!("URI error"))
}

/// Undoes `encode_uri`: the escape of a reserved character stays escaped.
pub fn decode_uri(text: &str) -> Result<String> {
    decode(text, RESERVED)
}

/// Decodes every escape, those of reserved characters too.
pub fn decode_uri_component(text: &str) -> Result<String> {
    decode(text, b"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 주소에_쓰는_글자는_두고_나머지만_바꾼다() {
        assert_eq!(encode_uri("/Users/가 나/a#b?c=[1]&d%"), "/Users/%EA%B0%80%20%EB%82%98/a#b?c=%5B1%5D&d%25");
        assert_eq!(decode_uri("/%EA%B0%80%20%2Fa%23b%3f%41").unwrap(), "/가 %2Fa%23b%3fA");
        assert_eq!(decode_uri_component("/%EA%B0%80%20%2Fa%23b%3f%41").unwrap(), "/가 /a#b?A");
    }

    #[test]
    fn 풀_수_없는_주소는_오류다() {
        for text in ["%", "%4", "%zz", "%EA%B0", "%80", "%C0%80", "%ED%A0%80", "%EA가", "%+1"] {
            assert_eq!(decode_uri(text).unwrap_err().to_string(), "URI error", "{text}");
        }
    }
}
