use std::fs;
use std::path::Path;
use std::rc::Rc;

use agent_core::paths::{join, modified_ms};
use agent_core::{RecordPlace, SessionRecord, SessionRecordHead, SessionRecordTranscript, SessionRecordTurn, SessionRecords, each_line, temp_cwd};
use agent_protocol::strings::last_path_component;
use agent_protocol::{jget, jstr, jstring, parse_json};
use jskit::regex::RegexExt;
use jskit::rt::{self, LocalFuture};
use jskit::{Result, re, text};
use rusqlite::Connection;

use crate::history::agy_workspace_paths;
use crate::summaries_db::{column_text, open_agy_summaries};

async fn read_agy_record(record: SessionRecord) -> Result<SessionRecordTranscript> {
    let mut read = SessionRecordTranscript::default();
    let mut first_prompt: Option<String> = None;
    each_line(Path::new(&record.path), |line| {
        if !line.contains("\"USER_INPUT\"") && !line.contains("\"PLANNER_RESPONSE\"") {
            return;
        }
        let Some(json) = parse_json(line) else { return };
        let at = jstring(jget(&json, &["created_at"]));
        let content = text::trim(jstr(jget(&json, &["content"])).unwrap_or(""));
        if content.is_empty() {
            return;
        }
        if at.is_some() {
            read.started_at = read.started_at.take().or_else(|| at.clone());
            read.ended_at = at.clone();
        }
        match jstr(jget(&json, &["type"])) {
            Some("USER_INPUT") => {
                let inner = re!(r"<USER_REQUEST>\s*([\s\S]*?)\s*</USER_REQUEST>").group(content, 1).unwrap_or_else(|| {
                    re!(r"<(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>[\s\S]*?</(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>")
                        .replace_with(content, |_| String::new())
                });
                let human = text::trim(&inner);
                if human.is_empty() {
                    return;
                }
                first_prompt.get_or_insert_with(|| text::slice(human.split('\n').next().unwrap_or(""), 0, 80).to_owned());
                read.turns.push(SessionRecordTurn { at, human: human.to_owned(), reply: String::new() });
            }
            Some("PLANNER_RESPONSE") => {
                let Some(turn) = read.turns.last_mut() else { return };
                if !turn.reply.is_empty() {
                    turn.reply.push_str("\n\n");
                }
                turn.reply.push_str(content);
            }
            _ => {}
        }
    })
    .await?;
    read.title = record.title.filter(|title| !title.is_empty()).or(first_prompt);
    read.cwd = record.cwd;
    Ok(read)
}

struct AgySessionRecords {
    root: String,
}

impl AgySessionRecords {
    fn record(&self, conversation: &str, title: Option<&str>, workspace_uris: Option<&str>, since: f64) -> Option<SessionRecord> {
        let path = join(&self.root, &["brain", conversation, ".system_generated", "logs", "transcript.jsonl"]);
        let stats = fs::metadata(&path).ok()?;
        let modified_at = modified_ms(&stats);
        if !stats.is_file() || modified_at < since {
            return None;
        }
        let cwd = workspace_uris.map(agy_workspace_paths).unwrap_or_default().into_iter().next();
        if cwd.as_deref().is_some_and(|cwd| temp_cwd().test(cwd)) {
            return None;
        }
        let title = text::trim(title?);
        Some(SessionRecord {
            reference: conversation.to_owned(),
            path,
            modified_at,
            size: stats.len(),
            directory: cwd.as_deref().map_or("Antigravity", last_path_component).to_owned(),
            title: (!title.is_empty()).then(|| title.to_owned()),
            cwd,
        })
    }
}

type SummaryColumns = (Option<String>, Option<String>, Option<String>);

fn summaries(db: &Connection) -> rusqlite::Result<Vec<SummaryColumns>> {
    let mut query = db.prepare(
        "SELECT conversation_id, title, workspace_uris
           FROM conversation_summaries
           WHERE parent_conversation_id = ''",
    )?;
    let rows = query.query_map([], |row| Ok((column_text(row.get_ref(0)?), column_text(row.get_ref(1)?), column_text(row.get_ref(2)?))))?;
    rows.collect()
}

impl SessionRecords for AgySessionRecords {
    fn list(&self, since: f64) -> Result<Vec<SessionRecord>> {
        if !Path::new(&self.root).join("brain").exists() {
            return Ok(Vec::new());
        }
        let rows = open_agy_summaries(&join(&self.root, &["conversation_summaries.db"])).and_then(|db| summaries(&db).ok());
        Ok(rows
            .unwrap_or_default()
            .iter()
            .filter_map(|(conversation, title, uris)| self.record(conversation.as_deref()?, title.as_deref(), uris.as_deref(), since))
            .collect())
    }

    fn head(&self, record: &SessionRecord) -> Result<SessionRecordHead> {
        Ok(SessionRecordHead { title: record.title.clone(), cwd: record.cwd.clone() })
    }

    fn read(&self, record: &SessionRecord) -> LocalFuture<Result<SessionRecordTranscript>> {
        rt::boxed(read_agy_record(record.clone()))
    }
}

pub fn agy_session_records(place: &RecordPlace) -> Rc<dyn SessionRecords> {
    let root = place.root.clone().unwrap_or_else(|| join(&place.home, &[".gemini", "antigravity-cli"]));
    Rc::new(AgySessionRecords { root })
}
