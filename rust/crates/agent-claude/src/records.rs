use std::path::{Path, PathBuf};
use std::rc::Rc;

use agent_core::paths::modified_ms;
use agent_core::{RecordPlace, SessionRecord, SessionRecordHead, SessionRecordTranscript, SessionRecordTurn, SessionRecords, each_line};
use agent_protocol::{jbool, jget, jstr, jstring, parse_json};
use indexmap::IndexMap;
use jskit::regex::RegexExt;
use jskit::rt::{self, LocalFuture};
use jskit::text::{self, trim};
use jskit::{Result, re};
use serde_json::Value;

use crate::history::{cwd_of_head, title_of_file};
use crate::human_turn::{INTERRUPTED_PREFIX, MACHINE_PREFIXES, claude_user_text, command_args, command_name};
use crate::transcript::projects_root_in;
use crate::usage::names;

pub fn claude_human_text(content: Option<&Value>) -> Option<String> {
    let raw = claude_user_text(content);
    let text = trim(&raw);
    if text.is_empty() || text.starts_with(INTERRUPTED_PREFIX) || MACHINE_PREFIXES.iter().any(|prefix| text.starts_with(prefix)) {
        return None;
    }
    if let Some(command) = command_name().group(text, 1) {
        let args = command_args().group(text, 1).unwrap_or_default();
        let (command, args) = (trim(&command), trim(&args));
        return Some(if args.is_empty() { command.to_owned() } else { format!("{command} {args}") });
    }
    let plain = re!(r"<system-reminder>[\s\S]*?</system-reminder>").replace_all(text, "");
    let plain = trim(&plain);
    if let Some(bash) = re!(r"^<bash-input>([\s\S]*?)</bash-input>$").group(plain, 1) {
        return Some(format!("! {}", trim(&bash)));
    }
    let kept: Vec<&str> = plain.split('\n').filter(|line| !re!(r"^\[Image(?:[: #][^\]]*)?\]$").test(trim(line))).collect();
    let kept = kept.join("\n");
    Some(trim(&kept)).filter(|text| !text.is_empty()).map(str::to_owned)
}

fn reply_text(content: Option<&Value>) -> String {
    let text = claude_user_text(content);
    if content.is_some_and(Value::is_string) { text } else { trim(&text).to_owned() }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineKind {
    User,
    Assistant,
    Meta,
}

#[derive(Default)]
pub struct ClaudeRecordReader {
    custom_title: Option<String>,
    ai_title: Option<String>,
    first_prompt: Option<String>,
    cwd: Option<String>,
    relocated: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
    turns: Vec<SessionRecordTurn>,
}

fn replace(target: &mut Option<String>, value: Option<&Value>) {
    if let Some(text) = jstring(value).filter(|text| !text.is_empty()) {
        *target = Some(text);
    }
}

impl ClaudeRecordReader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn line(&mut self, line: &str) {
        let kind = if line.contains(r#""type":"user""#) {
            LineKind::User
        } else if line.contains(r#""type":"assistant""#) {
            LineKind::Assistant
        } else if [r#""ai-title""#, r#""custom-title""#, r#""relocated""#].iter().any(|mark| line.contains(mark)) {
            LineKind::Meta
        } else {
            return;
        };
        let has_text = line.contains(r#""type":"text""#);
        if (kind == LineKind::Assistant && !has_text) || (kind == LineKind::User && line.contains(r#""tool_use_id""#) && !has_text) {
            return;
        }
        let Some(json) = parse_json(line) else { return };
        let assistant = match jstr(jget(&json, &["type"])) {
            Some("ai-title") => return replace(&mut self.ai_title, jget(&json, &["aiTitle"])),
            Some("custom-title") => return replace(&mut self.custom_title, jget(&json, &["customTitle"])),
            Some("relocated") => return replace(&mut self.relocated, jget(&json, &["relocatedCwd"])),
            Some("assistant") => true,
            Some("user") => false,
            _ => return,
        };
        let flag = |key: &str| jbool(jget(&json, &[key])) == Some(true);
        if flag("isSidechain") {
            return;
        }
        let at = jstring(jget(&json, &["timestamp"]));
        if at.is_some() {
            if self.started_at.is_none() {
                self.started_at = at.clone();
            }
            self.ended_at = at.clone();
        }
        if self.cwd.is_none() {
            self.cwd = jstring(jget(&json, &["cwd"]));
        }
        let content = jget(&json, &["message", "content"]);
        if assistant {
            if jstr(jget(&json, &["message", "model"])) == Some("<synthetic>") {
                return;
            }
            let text = reply_text(content);
            if text.is_empty() {
                return;
            }
            if self.turns.is_empty() {
                self.turns.push(SessionRecordTurn::default());
            }
            if let Some(turn) = self.turns.last_mut() {
                turn.reply = if turn.reply.is_empty() { text } else { format!("{}\n\n{text}", turn.reply) };
            }
            return;
        }
        if flag("isMeta") || flag("isCompactSummary") || flag("isVisibleInTranscriptOnly") {
            return;
        }
        if jstr(jget(&json, &["origin", "kind"])).is_some_and(|origin| origin != "human") {
            return;
        }
        let Some(human) = claude_human_text(content) else { return };
        if self.first_prompt.is_none() {
            self.first_prompt = human.split('\n').next().map(|line| text::slice(line, 0, 80).to_owned());
        }
        self.turns.push(SessionRecordTurn { at, human, reply: String::new() });
    }

    pub fn transcript(&self) -> SessionRecordTranscript {
        SessionRecordTranscript {
            title: self.custom_title.clone().or_else(|| self.ai_title.clone()).or_else(|| self.first_prompt.clone()),
            cwd: self.relocated.clone().or_else(|| self.cwd.clone()),
            turns: self.turns.iter().filter(|turn| !turn.human.is_empty()).cloned().collect(),
            started_at: self.started_at.clone(),
            ended_at: self.ended_at.clone(),
        }
    }
}

struct ClaudeSessionRecords {
    root: PathBuf,
}

pub fn claude_session_records(options: &RecordPlace) -> Rc<dyn SessionRecords> {
    Rc::new(ClaudeSessionRecords { root: projects_root_in(options.root.as_ref(), &options.home) })
}

impl SessionRecords for ClaudeSessionRecords {
    fn list(&self, since: f64) -> Result<Vec<SessionRecord>> {
        let mut found: IndexMap<String, SessionRecord> = IndexMap::new();
        for directory in names(&self.root) {
            if re!(r"^-(?:private-)?var-folders-.+?-T-").test(&directory) {
                continue;
            }
            for name in names(&self.root.join(&directory)) {
                let Some(reference) = name.strip_suffix(".jsonl") else { continue };
                let path = self.root.join(&directory).join(&name);
                let Some(stats) = std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file) else { continue };
                let modified_at = modified_ms(&stats);
                if modified_at < since || found.get(reference).is_some_and(|known| known.modified_at >= modified_at) {
                    continue;
                }
                let record = SessionRecord {
                    reference: reference.to_owned(),
                    path: path.to_string_lossy().into_owned(),
                    modified_at,
                    size: stats.len(),
                    directory: directory.clone(),
                    title: None,
                    cwd: None,
                };
                found.insert(record.reference.clone(), record);
            }
        }
        Ok(found.into_values().collect())
    }

    fn head(&self, record: &SessionRecord) -> Result<SessionRecordHead> {
        let path = Path::new(&record.path);
        let cwd = cwd_of_head(path, 64 * 1024);
        Ok(SessionRecordHead { title: title_of_file(path), cwd })
    }

    fn read(&self, record: &SessionRecord) -> LocalFuture<Result<SessionRecordTranscript>> {
        let path = PathBuf::from(&record.path);
        rt::boxed(async move {
            let mut reader = ClaudeRecordReader::new();
            each_line(&path, |line| reader.line(line)).await?;
            Ok(reader.transcript())
        })
    }
}
