type Lexed<T> = Result<T, String>;

const UNKNOWN: &str = "Unable to parse JSON string";
const DEEPEST: usize = 200;

enum Token {
    End,
    Mark(char),
    Text,
    Scalar,
    Name(String),
}

struct Scanner {
    units: Vec<u16>,
    at: usize,
    depth: usize,
}

fn named(char: char) -> bool {
    char.is_ascii_alphanumeric() || matches!(char, '_' | '$')
}

impl Scanner {
    fn peek(&self) -> Option<char> {
        self.units.get(self.at).map(|unit| char::from_u32(u32::from(*unit)).unwrap_or(char::REPLACEMENT_CHARACTER))
    }

    fn take(&mut self, wanted: impl Fn(char) -> bool) -> String {
        let from = self.at;
        while self.peek().is_some_and(&wanted) {
            self.at += 1;
        }
        String::from_utf16_lossy(&self.units[from..self.at])
    }

    fn starts_with(&self, word: &str) -> bool {
        word.encode_utf16().enumerate().all(|(index, unit)| self.units.get(self.at + index) == Some(&unit))
    }

    fn string(&mut self) -> Lexed<Token> {
        loop {
            self.at += 1;
            match self.peek() {
                Some('"') => {
                    self.at += 1;
                    return Ok(Token::Text);
                }
                Some('\\') => self.escape()?,
                None | Some('\0'..='\u{1f}') => return Err("Unterminated string".to_owned()),
                Some(_) => {}
            }
        }
    }

    fn escape(&mut self) -> Lexed<()> {
        self.at += 1;
        match self.peek() {
            None => Err("Unterminated string".to_owned()),
            Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => Ok(()),
            Some('u') => {
                let Some(code) = self.units.get(self.at + 1..self.at + 5).map(String::from_utf16_lossy) else {
                    return Err("\\u must be followed by 4 hex digits".to_owned());
                };
                if !code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(format!("\"\\u{code}\" is not a valid unicode escape"));
                }
                self.at += 4;
                Ok(())
            }
            Some(char) => Err(format!("Invalid escape character {char}")),
        }
    }

    fn number(&mut self) -> Lexed<Token> {
        let digit = |char: char| char.is_ascii_digit();
        if self.peek() == Some('-') {
            self.at += 1;
        }
        match self.peek() {
            Some('0') => self.at += 1,
            Some('1'..='9') => {
                self.take(digit);
            }
            _ => return Err("Invalid number".to_owned()),
        }
        if self.peek() == Some('.') {
            self.at += 1;
            if self.take(digit).is_empty() {
                return Err("Invalid digits after decimal point".to_owned());
            }
        }
        let end = self.at;
        if matches!(self.peek(), Some('e' | 'E')) {
            self.at += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.at += 1;
            }
            if self.take(digit).is_empty() {
                self.at = end;
            }
        }
        Ok(Token::Scalar)
    }

    fn next(&mut self) -> Lexed<Token> {
        self.take(|char| matches!(char, ' ' | '\t' | '\r' | '\n'));
        let Some(char) = self.peek() else { return Ok(Token::End) };
        match char {
            '[' | ']' | '{' | '}' | '(' | ')' | ',' | ':' | ';' | '.' | '=' => {
                self.at += 1;
                Ok(Token::Mark(char))
            }
            '"' => self.string(),
            '-' | '0'..='9' => self.number(),
            '\'' => Err("Single quotes (') are not allowed in JSON".to_owned()),
            _ if named(char) => {
                if let Some(word) = ["true", "false", "null"].into_iter().find(|word| self.starts_with(word)) {
                    self.at += word.len();
                    return Ok(Token::Scalar);
                }
                Ok(Token::Name(self.take(named)))
            }
            _ => Err(format!("Unrecognized token '{char}'")),
        }
    }

    fn array(&mut self) -> Lexed<()> {
        let mut token = self.next()?;
        if matches!(token, Token::Mark(']')) {
            return Ok(());
        }
        loop {
            self.value(token)?;
            match self.next()? {
                Token::Mark(']') => return Ok(()),
                Token::Mark(',') => token = self.next()?,
                _ => return Err("Expected ']'".to_owned()),
            }
            if matches!(token, Token::Mark(']')) {
                return Err("Unexpected comma at the end of array expression".to_owned());
            }
        }
    }

    fn object(&mut self) -> Lexed<()> {
        match self.next()? {
            Token::Mark('}') => return Ok(()),
            Token::Text => {}
            _ => return Err("Expected '}'".to_owned()),
        }
        loop {
            if !matches!(self.next()?, Token::Mark(':')) {
                return Err("Expected ':' before value in object property definition".to_owned());
            }
            let token = self.next()?;
            self.value(token)?;
            match self.next()? {
                Token::Mark('}') => return Ok(()),
                Token::Mark(',') if matches!(self.next()?, Token::Text) => {}
                Token::Mark(',') => return Err("Property name must be a string literal".to_owned()),
                _ => return Err("Expected '}'".to_owned()),
            }
        }
    }

    fn nested(&mut self, read: fn(&mut Self) -> Lexed<()>) -> Lexed<()> {
        if self.depth == DEEPEST {
            return Err(UNKNOWN.to_owned());
        }
        self.depth += 1;
        read(self)?;
        self.depth -= 1;
        Ok(())
    }

    fn value(&mut self, token: Token) -> Lexed<()> {
        match token {
            Token::Mark('[') => self.nested(Self::array),
            Token::Mark('{') => self.nested(Self::object),
            Token::Mark(char) => Err(format!("Unexpected token '{char}'")),
            Token::Name(name) => Err(format!("Unexpected identifier \"{name}\"")),
            Token::Text | Token::Scalar => Ok(()),
            Token::End => Err("Unexpected EOF".to_owned()),
        }
    }

    fn document(&mut self) -> Lexed<()> {
        let token = self.next()?;
        self.value(token)?;
        self.next().map(|_| ())
    }
}

/// What `JSON.parse` says about a text it refuses.
pub fn reason(text: &str) -> String {
    let told = Scanner { units: text.encode_utf16().collect(), at: 0, depth: 0 }.document();
    format!("JSON Parse error: {}", told.err().unwrap_or_else(|| UNKNOWN.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::reason;

    fn told(text: &str) -> String {
        reason(text).replace("JSON Parse error: ", "")
    }

    #[test]
    fn 런타임이_내는_파싱_오류_글을_그대로_낸다() {
        for (text, expected) in [
            ("", "Unexpected EOF"),
            ("nope", "Unexpected identifier \"nope\""),
            ("{a:1}", "Expected '}'"),
            ("{\"a\" 1}", "Expected ':' before value in object property definition"),
            ("{\"a\":1,}", "Property name must be a string literal"),
            ("{\"a\":1 ?}", "Unrecognized token '?'"),
            ("[1,]", "Unexpected comma at the end of array expression"),
            ("[1 2]", "Expected ']'"),
            ("[1e+]", "Expected ']'"),
            ("[1.]", "Invalid digits after decimal point"),
            ("[-]", "Invalid number"),
            ("[null1]", "Expected ']'"),
            ("[}", "Unexpected token '}'"),
            ("{} x", "Unable to parse JSON string"),
            ("01", "Unable to parse JSON string"),
            ("'a'", "Single quotes (') are not allowed in JSON"),
            ("한글", "Unrecognized token '한'"),
            ("😀", "Unrecognized token '\u{FFFD}'"),
            ("\"\\😀\"", "Invalid escape character \u{FFFD}"),
            ("\"\\u12😀\"", "\"\\u12😀\" is not a valid unicode escape"),
            ("\"abc", "Unterminated string"),
            ("\"a\tb\"", "Unterminated string"),
            ("\"a\\x\"", "Invalid escape character x"),
            ("\"\\u12\"", "\\u must be followed by 4 hex digits"),
            ("\"\\u12G4\"", "\"\\u12G4\" is not a valid unicode escape"),
        ] {
            assert_eq!(told(text), expected, "{text}");
        }
    }

    #[test]
    fn 아주_깊게_겹친_글도_오류로_끝난다() {
        for open in ["[", "{\"a\":"] {
            assert_eq!(told(&open.repeat(200_000)), "Unable to parse JSON string");
        }
        assert_eq!(told(&format!("{}1,]", "[".repeat(150))), "Unexpected comma at the end of array expression");
    }
}
