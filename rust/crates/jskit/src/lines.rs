/// `TextDecoder` with `{ stream: true }`: a character split over two chunks waits for its other half, and a byte order mark at the start is dropped.
#[derive(Default)]
pub struct Utf8Stream {
    pending: Vec<u8>,
    started: bool,
}

impl Utf8Stream {
    pub fn push(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let mut out = String::new();
        let mut at = 0;
        loop {
            match std::str::from_utf8(&self.pending[at..]) {
                Ok(text) => {
                    out.push_str(text);
                    at = self.pending.len();
                    break;
                }
                Err(error) => {
                    let valid = at + error.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(&self.pending[at..valid]));
                    at = valid;
                    let Some(bad) = error.error_len() else { break };
                    out.push('\u{fffd}');
                    at += bad;
                }
            }
        }
        self.pending.drain(..at);
        if !self.started && !out.is_empty() {
            self.started = true;
            if out.starts_with('\u{feff}') {
                out.remove(0);
            }
        }
        out
    }

    pub fn finish(&mut self) -> String {
        self.started = false;
        if self.pending.is_empty() {
            return String::new();
        }
        self.pending.clear();
        "\u{fffd}".to_owned()
    }
}

#[derive(Default)]
pub struct LineBuffer {
    pending: String,
    decoder: Utf8Stream,
}

impl LineBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let text = self.decoder.push(chunk);
        self.push_str(&text)
    }

    pub fn push_str(&mut self, text: &str) -> Vec<String> {
        self.pending.push_str(text);
        let Some(last) = self.pending.rfind('\n') else { return Vec::new() };
        let rest = self.pending.split_off(last + 1);
        let done = std::mem::replace(&mut self.pending, rest);
        done[..last].split('\n').map(str::to_owned).collect()
    }

    pub fn rest(&mut self) -> String {
        let mut rest = std::mem::take(&mut self.pending);
        rest.push_str(&self.decoder.finish());
        rest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_survive_split_characters() {
        let mut lines = LineBuffer::new();
        let bytes = "가나\n다".as_bytes();
        assert!(lines.push(&bytes[..4]).is_empty());
        assert_eq!(lines.push(&bytes[4..]), ["가나"]);
        assert_eq!(lines.rest(), "다");
        assert_eq!(lines.push_str("a\n\nb\n"), ["a", "", "b"]);
    }
}
