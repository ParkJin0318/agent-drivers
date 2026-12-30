use std::path::Path;

use jskit::rt::LocalFuture;
use jskit::{Result, rt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenLedgerFile {
    pub path: String,
    pub size: u64,
    pub modified_at: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenEvent {
    pub at: i64,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub input: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
}

pub type TokenFeed = Box<dyn FnMut(TokenEvent)>;

pub trait TokenLedgers {
    fn list(&self) -> Result<Vec<TokenLedgerFile>>;
    fn read(&self, file: &TokenLedgerFile, from: u64, feed: TokenFeed) -> LocalFuture<Result<u64>>;
}

const CHUNK: usize = 256 * 1024;

pub async fn each_line_from(path: &Path, from: u64, mut feed: impl FnMut(&[u8])) -> Result<u64> {
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(std::io::SeekFrom::Start(from)).await?;
    let mut offset = from;
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = file.read(&mut chunk).await?;
        if read == 0 {
            return Ok(offset);
        }
        let mut rest = &chunk[..read];
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            let piece = &rest[..end];
            offset += (pending.len() + piece.len() + 1) as u64;
            if pending.is_empty() {
                feed(piece);
            } else {
                pending.extend_from_slice(piece);
                feed(&pending);
                pending.clear();
            }
            rest = &rest[end + 1..];
        }
        pending.extend_from_slice(rest);
        rt::tick().await;
    }
}

pub fn token_count(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).filter(|value| value.is_finite() && *value > 0.0).unwrap_or(0.0)
}
