use serde::{Deserialize, Serialize};

use crate::update::AgentKind;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHistoryEntry {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub agent: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchHit {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub directory_label: String,
    pub modified_at: jskit::Num,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentKind>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSearchResult {
    pub hits: Vec<SessionSearchHit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
}

pub fn code_rewind_context(files: usize) -> String {
    format!(
        "<system-reminder>\nThe user restored the working tree to its state from before an earlier message in this conversation. {files} file{} changed on disk since your last turn. Re-read files before editing them; do not assume your earlier edits are still present.\n</system-reminder>",
        if files == 1 { "" } else { "s" }
    )
}

jskit::string_enum! {
    pub enum RewindScope { Both = "both", Conversation = "conversation", Code = "code" }
    pub enum RewindStatus { Added = "added", Modified = "modified", Deleted = "deleted" }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RewindPoint {
    #[serde(rename = "itemID")]
    pub item_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    pub code: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RewindChange {
    pub path: String,
    pub status: RewindStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RewindStat {
    pub insertions: i64,
    pub deletions: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RewindPreview {
    pub turns: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<RewindChange>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stat: Option<RewindStat>,
    pub native: bool,
}
