use std::fs::{self, File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use agent_core::paths::modified_ms;
use agent_core::{HistoryLatest, HistorySearch};
use agent_protocol::strings::{last_path_component, prefix_characters, split_omitting_empty, trim_whitespaces_and_newlines};
use agent_protocol::{AgentKind, SessionHistoryEntry, SessionSearchHit, SessionSearchResult, jarr, jbool, jget, jstr, jstring, parse_json};
use jskit::regex::RegexExt;
use jskit::text::{self, is_space, trim};
use jskit::{Num, re, rt, time};
use serde_json::Value;

use crate::human_turn::block_type;
use crate::transcript::projects_root_in;

struct Candidate {
    path: PathBuf,
    session_id: String,
    directory: String,
    modified_at: f64,
    size: u64,
}

const DEFAULT_MAX_FILES: usize = 400;
const DEFAULT_MAX_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_BUDGET_MS: i64 = 1_500;
const SNIPPET_BEFORE: usize = 30;
const SNIPPET_AFTER: usize = 70;
const MAX_PROBES: usize = 40;

pub fn project_directory_name(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn text_blocks(content: Option<&Value>) -> Vec<&str> {
    if let Some(text) = jstr(content) {
        return vec![text];
    }
    jarr(content).into_iter().flatten().filter(|block| block_type(block) == Some("text")).filter_map(|block| jstr(jget(block, &["text"]))).collect()
}

fn prompt_line(content: Option<&Value>) -> Option<String> {
    text_blocks(content)
        .into_iter()
        .map(trim_whitespaces_and_newlines)
        .find(|trimmed| !trimmed.is_empty() && !trimmed.starts_with('<'))
        .map(|trimmed| prefix_characters(split_omitting_empty(trimmed, "\n").first().copied().unwrap_or(""), 80).to_owned())
}

fn read_window(file: &mut File, from: u64, length: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(from))?;
    let mut out = Vec::new();
    file.take(length).read_to_end(&mut out)?;
    Ok(out)
}

pub fn title_of_file(path: &Path) -> Option<String> {
    const WINDOW: u64 = 256 * 1024;
    let mut file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let head = read_window(&mut file, 0, size.min(WINDOW)).ok()?;
    let tail = if size > WINDOW { read_window(&mut file, size - WINDOW, WINDOW).ok()? } else { Vec::new() };
    let (head, tail) = (String::from_utf8_lossy(&head), String::from_utf8_lossy(&tail));
    let mut custom_title = None;
    let mut ai_title = None;
    let mut first_prompt = None;
    for line in head.split('\n').chain(tail.split('\n')) {
        if !line.contains("\"ai-title\"") && !line.contains("\"custom-title\"") && !(first_prompt.is_none() && line.contains("\"type\":\"user\"")) {
            continue;
        }
        let Some(json) = parse_json(line) else { continue };
        let own = |key: &str| jstring(jget(&json, &[key])).filter(|title| !title.is_empty());
        let flag = |key: &str| jbool(jget(&json, &[key])) == Some(true);
        match block_type(&json) {
            Some("custom-title") => custom_title = own("customTitle").or(custom_title),
            Some("ai-title") => ai_title = own("aiTitle").or(ai_title),
            Some("user") if first_prompt.is_none() && !flag("isMeta") && !flag("isSidechain") => {
                first_prompt = prompt_line(jget(&json, &["message", "content"]))
            }
            _ => {}
        }
    }
    custom_title.or(ai_title).or(first_prompt)
}

pub(crate) fn cwd_of_head(path: &Path, length: u64) -> Option<String> {
    let head = read_window(&mut File::open(path).ok()?, 0, length).ok()?;
    let quoted = re!(r#""cwd":("(?:[^"\\]|\\[^\n\r\u{2028}\u{2029}])*")"#).group(&String::from_utf8_lossy(&head), 1)?;
    jstring(&parse_json(&quoted)?).filter(|cwd| !cwd.is_empty())
}

fn spoken_text(line: &str) -> Option<String> {
    if !line.contains("\"type\":\"user\"") && !line.contains("\"type\":\"assistant\"") {
        return None;
    }
    let json = parse_json(line)?;
    if !matches!(block_type(&json), Some("user" | "assistant")) {
        return None;
    }
    let content = jget(&json, &["message", "content"]);
    let texts = text_blocks(content);
    if texts.is_empty() { None } else { Some(texts.join("\n")) }
}

fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        if !is_space(c) {
            out.push(c);
        } else if !in_space {
            out.push(' ');
        }
        in_space = is_space(c);
    }
    out
}

fn snippet_around(spoken: &str, at: usize, length: usize) -> String {
    let start = at.saturating_sub(SNIPPET_BEFORE);
    let total = text::len(spoken);
    let end = total.min(at + length + SNIPPET_AFTER);
    let body = collapse_spaces(text::slice(spoken, start as i64, end as i64));
    format!("{}{}{}", if start > 0 { "…" } else { "" }, trim(&body), if end < total { "…" } else { "" })
}

struct Lowered<'a> {
    body: &'a str,
    text: String,
    aligned: bool,
}

impl<'a> Lowered<'a> {
    fn new(body: &'a str) -> Self {
        let aligned = body.is_ascii() || body.chars().all(|c| c.to_lowercase().map(char::len_utf8).sum::<usize>() == c.len_utf8());
        Lowered { body, text: body.to_lowercase(), aligned }
    }

    fn find(&self, query: &str, from: usize) -> Option<usize> {
        if self.aligned {
            return Some(from + self.text[from..].find(query)?);
        }
        let from = text::byte_at(&self.text, text::units_at(self.body, from));
        let hit = from + self.text[from..].find(query)?;
        Some(text::byte_at(self.body, text::units_at(&self.text, hit)))
    }
}

fn snippet_in_body(body: &str, query: &str) -> Option<String> {
    let lowered = Lowered::new(body);
    let mut offset = 0;
    for _ in 0..MAX_PROBES {
        let hit = lowered.find(query, offset)?;
        let line_start = body.as_bytes()[..(hit + 1).min(body.len())].iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
        let line_end = body[hit..].find('\n').map(|at| hit + at);
        if let Some(spoken) = spoken_text(body.get(line_start..line_end.unwrap_or(body.len())).unwrap_or(""))
            && let Some(at) = text::index_of(&spoken.to_lowercase(), query)
        {
            return Some(snippet_around(&spoken, at, text::len(query)));
        }
        offset = line_end? + 1;
        if offset >= body.len() {
            return None;
        }
    }
    None
}

fn visible_sessions(directory: &Path) -> Vec<(PathBuf, String)> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            Some((entry.path(), name.strip_suffix(".jsonl").filter(|_| !name.starts_with('.'))?.to_owned()))
        })
        .collect()
}

fn candidates(projects_root: &Path) -> Vec<Candidate> {
    let mut found = Vec::new();
    for entry in fs::read_dir(projects_root).into_iter().flatten().flatten() {
        let directory = entry.file_name().to_string_lossy().into_owned();
        if directory.starts_with('.') {
            continue;
        }
        for (path, session_id) in visible_sessions(&entry.path()) {
            let Some(stats) = fs::metadata(&path).ok().filter(Metadata::is_file) else { continue };
            found.push(Candidate { path, session_id, directory: directory.clone(), modified_at: modified_ms(&stats), size: stats.len() });
        }
    }
    found.sort_by(|left, right| right.modified_at.total_cmp(&left.modified_at));
    found
}

pub async fn search_claude_sessions(raw_query: &str, options: &HistorySearch) -> SessionSearchResult {
    let root = projects_root_in(options.projects_root.as_ref(), &options.home);
    let query = trim(raw_query).to_lowercase();
    let mut result = SessionSearchResult::default();
    let started = time::now_ms();
    let mut scanned = 0;
    for candidate in candidates(&root) {
        if result.hits.len() >= options.limit {
            break;
        }
        if scanned >= DEFAULT_MAX_FILES || (!query.is_empty() && time::now_ms() - started > DEFAULT_BUDGET_MS) {
            result.partial = Some(true);
            break;
        }
        scanned += 1;
        let Some(title) = title_of_file(&candidate.path) else { continue };
        let cwd = cwd_of_head(&candidate.path, 32 * 1024);
        let directory_label = cwd.as_deref().map_or_else(|| candidate.directory.clone(), |cwd| last_path_component(cwd).to_owned());
        let named = query.is_empty() || title.to_lowercase().contains(&query) || directory_label.to_lowercase().contains(&query);
        let mut hit = SessionSearchHit {
            session_id: candidate.session_id,
            title,
            cwd,
            directory_label,
            modified_at: Num(candidate.modified_at),
            snippet: None,
            agent: Some(AgentKind::Claude),
        };
        if named {
            result.hits.push(hit);
            continue;
        }
        if candidate.size > DEFAULT_MAX_BYTES {
            continue;
        }
        let Ok(body) = fs::read(&candidate.path) else { continue };
        hit.snippet = snippet_in_body(&String::from_utf8_lossy(&body), &query);
        if hit.snippet.is_some() {
            result.hits.push(hit);
        }
        if scanned % 16 == 0 {
            rt::tick().await;
        }
    }
    result
}

pub fn latest_claude_session_in(cwd: &str, options: &HistoryLatest) -> Option<SessionHistoryEntry> {
    let root = projects_root_in(options.projects_root.as_ref(), &options.home);
    let mut entries: Vec<(PathBuf, String, f64)> = visible_sessions(&root.join(project_directory_name(cwd)))
        .into_iter()
        .filter(|(_, session_id)| !options.excluding.contains(session_id))
        .filter_map(|(path, session_id)| {
            let stats = fs::metadata(&path).ok().filter(Metadata::is_file)?;
            Some((path, session_id, modified_ms(&stats)))
        })
        .collect();
    entries.sort_by(|left, right| right.2.total_cmp(&left.2));
    entries.into_iter().find_map(|(path, session_id, modified_at)| {
        Some(SessionHistoryEntry {
            title: title_of_file(&path)?,
            session_id,
            cwd: cwd.to_owned(),
            agent: AgentKind::Claude,
            updated_at: Some(time::iso(modified_at as i64)),
        })
    })
}
