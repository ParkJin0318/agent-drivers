use std::path::Path;

use jskit::lines::LineBuffer;
use jskit::regex::Regex;
use jskit::rt::LocalFuture;
use jskit::{Result, re, rt};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    #[serde(rename = "ref")]
    pub reference: String,
    pub path: String,
    pub modified_at: f64,
    pub size: u64,
    pub directory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecordTurn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub human: String,
    pub reply: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecordTranscript {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub turns: Vec<SessionRecordTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecordHead {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

pub trait SessionRecords {
    fn list(&self, since: f64) -> Result<Vec<SessionRecord>>;
    fn head(&self, record: &SessionRecord) -> Result<SessionRecordHead>;
    fn read(&self, record: &SessionRecord) -> LocalFuture<Result<SessionRecordTranscript>>;
}

pub fn temp_cwd() -> &'static Regex {
    re!(r"^/(?:private/)?var/folders/.+?/T/")
}

pub async fn each_line(path: &Path, mut feed: impl FnMut(&str)) -> Result<()> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut lines = LineBuffer::default();
    let mut chunk = vec![0; 256 * 1024];
    loop {
        let read = file.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        for line in lines.push(&chunk[..read]) {
            feed(&line);
        }
        rt::tick().await;
    }
    let rest = lines.rest();
    if !rest.is_empty() {
        feed(&rest);
    }
    Ok(())
}
