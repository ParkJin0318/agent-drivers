use std::collections::HashSet;

use agent_core::ListedSession;
use agent_core::paths::join;
use agent_core::uri::decode_uri_component;
use agent_protocol::strings::last_path_component;
use agent_protocol::{AgentKind, SessionHistoryEntry, SessionSearchHit, SessionSearchResult, parse_json};
use jskit::regex::RegexExt;
use jskit::{Num, Result, bail, err, re, text, time};
use rusqlite::{Connection, Params, Row};
use serde_json::Value;

use crate::summaries_db::{column_text, open_agy_summaries};

struct SummaryRow {
    conversation_id: String,
    title: Option<String>,
    preview: Option<String>,
    workspace_uris: Option<String>,
    last_modified_time: Option<String>,
    extra: Option<String>,
}

fn db_path(home: &str) -> String {
    join(home, &[".gemini", "antigravity-cli", "conversation_summaries.db"])
}

fn decode_valid_pairs(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let byte = text.get(at + 1..at + 3).filter(|_| bytes[at] == b'%').filter(|pair| pair.bytes().all(|byte| byte.is_ascii_hexdigit()));
        out.push(byte.and_then(|pair| u8::from_str_radix(pair, 16).ok()).unwrap_or(bytes[at]));
        at += if byte.is_some() { 3 } else { 1 };
    }
    String::from_utf8(out).unwrap_or_default()
}

fn file_url_to_path(raw: &str) -> Result<String> {
    let url = url::Url::parse(raw)?;
    if url.scheme() != "file" {
        bail!("The URL must be of scheme file");
    }
    if url.host_str().is_some_and(|host| !host.is_empty()) {
        bail!("File URL host must be \"localhost\" or empty on darwin");
    }
    if url.path().to_ascii_lowercase().contains("%2f") {
        bail!("File URL path must not include encoded / characters");
    }
    let rest = raw.strip_prefix("file://").unwrap_or(raw);
    let after_host = &rest[rest.find('/').unwrap_or(rest.len())..];
    let extra = after_host.bytes().take_while(|byte| *byte == b'/').count().saturating_sub(1);
    Ok(decode_valid_pairs(&format!("{}{}", "/".repeat(extra), url.path())))
}

pub fn agy_workspace_paths(raw: &str) -> Vec<String> {
    let Some(Value::Array(parsed)) = parse_json(raw) else { return Vec::new() };
    let mut paths = Vec::new();
    for entry in parsed.iter().filter_map(Value::as_str) {
        let path = match entry.strip_prefix("file://") {
            None => entry.to_owned(),
            Some(rest) => match file_url_to_path(entry).or_else(|_| decode_uri_component(rest)) {
                Ok(path) => path,
                Err(_) => return Vec::new(),
            },
        };
        if !path.is_empty() && !path.ends_with("/agy-workspace") && !path.ends_with("/agy-app") {
            paths.push(path);
        }
    }
    paths
}

fn workspaces(row: &SummaryRow) -> Vec<String> {
    row.workspace_uris.as_deref().map(agy_workspace_paths).unwrap_or_default()
}

fn primary_cwd(row: &SummaryRow) -> Option<String> {
    workspaces(row).into_iter().next()
}

fn needed(text: Option<&String>) -> Result<&str> {
    text.map(String::as_str).ok_or_else(|| err!("null is not an object"))
}

fn parsed_time(row: &SummaryRow) -> Result<i64> {
    let raw = needed(row.last_modified_time.as_ref())?;
    let parsed = if raw.contains('T') { time::parse(raw) } else { time::parse(&raw.replacen(' ', "T", 1)) };
    Ok(parsed.unwrap_or(0))
}

fn fts_query(raw: &str) -> Option<String> {
    let terms: Vec<String> = raw.split(text::is_space).filter(|term| !term.is_empty()).map(|term| format!("\"{}\"*", term.replace('"', "\"\""))).collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

fn one_line(raw: &str) -> String {
    text::trim(&re!(r"[\s\x{FEFF}]+").replace_with(raw, |_| " ".to_owned())).to_owned()
}

fn clean_title(row: &SummaryRow) -> Result<String> {
    let title = text::trim(needed(row.title.as_ref())?);
    if !title.is_empty() {
        return Ok(title.to_owned());
    }
    let preview = one_line(needed(row.preview.as_ref())?);
    Ok(if preview.is_empty() { text::slice(&row.conversation_id, 0, 8).to_owned() } else { text::slice(&preview, 0, 80).to_owned() })
}

fn to_hit(row: &SummaryRow, snippet: Option<&str>) -> Result<SessionSearchHit> {
    let cwd = primary_cwd(row);
    Ok(SessionSearchHit {
        session_id: row.conversation_id.clone(),
        title: clean_title(row)?,
        directory_label: cwd.as_deref().map_or("Antigravity", last_path_component).to_owned(),
        modified_at: Num(parsed_time(row)? as f64),
        agent: Some(AgentKind::Agy),
        cwd,
        snippet: snippet.map(one_line).filter(|snippet| !snippet.is_empty()),
    })
}

fn summary_row(row: &Row<'_>) -> rusqlite::Result<SummaryRow> {
    let column = |index: usize| Ok::<_, rusqlite::Error>(column_text(row.get_ref(index)?));
    Ok(SummaryRow {
        conversation_id: row.get(0)?,
        title: column(1)?,
        preview: column(2)?,
        workspace_uris: column(3)?,
        last_modified_time: column(4)?,
        extra: if row.as_ref().column_count() > 5 { column(5)? } else { None },
    })
}

fn rows(db: &Connection, sql: &str, params: impl Params) -> Result<Vec<SummaryRow>> {
    let mut query = db.prepare(sql)?;
    let found = query.query_map(params, summary_row)?.collect::<rusqlite::Result<_>>()?;
    Ok(found)
}

const RECENT: &str = "SELECT conversation_id, title, preview, workspace_uris, last_modified_time
         FROM conversation_summaries
         WHERE parent_conversation_id = '' AND (title != '' OR preview != '')
         ORDER BY last_modified_time DESC
         LIMIT ?";

fn recent(db: &Connection, limit: i64) -> Result<Vec<SummaryRow>> {
    rows(db, RECENT, [limit])
}

fn searched(db: &Connection, raw_query: &str, limit: usize) -> Result<Vec<SessionSearchHit>> {
    let query = text::trim(raw_query);
    if query.is_empty() {
        return recent(db, limit as i64)?.iter().map(|row| to_hit(row, None)).collect();
    }
    let mut seen = HashSet::new();
    let mut hits = Vec::new();

    if let Some(expression) = fts_query(query) {
        let found = rows(
            db,
            "SELECT s.conversation_id, s.title, s.preview, s.workspace_uris, s.last_modified_time,
                  COALESCE(NULLIF(snippet(conversations_fts, 13, '', '', '…', 18), ''),
                           NULLIF(snippet(conversations_fts, 14, '', '', '…', 18), ''),
                           s.preview) AS snippet
           FROM conversations_fts
           JOIN conversation_summaries s ON s.conversation_id = conversations_fts.conversation_id
           WHERE conversations_fts MATCH ? AND s.parent_conversation_id = ''
           GROUP BY s.conversation_id
           ORDER BY s.last_modified_time DESC
           LIMIT ?",
            (expression, limit as i64),
        );
        for row in found.unwrap_or_default() {
            seen.insert(row.conversation_id.clone());
            let Ok(hit) = to_hit(&row, row.extra.as_deref()) else { break };
            hits.push(hit);
        }
    }

    if hits.len() < limit {
        let like = format!("%{query}%");
        let found = rows(
            db,
            "SELECT conversation_id, title, preview, workspace_uris, last_modified_time
         FROM conversation_summaries
         WHERE parent_conversation_id = ''
           AND (title LIKE ? OR preview LIKE ? OR workspace_uris LIKE ?)
         ORDER BY last_modified_time DESC
         LIMIT ?",
            (&like, &like, &like, limit as i64),
        )?;
        for row in found {
            if !seen.insert(row.conversation_id.clone()) {
                continue;
            }
            hits.push(to_hit(&row, row.preview.as_deref())?);
            if hits.len() >= limit {
                break;
            }
        }
    }
    Ok(hits)
}

pub fn search_agy_sessions(raw_query: &str, home: &str, limit: usize) -> SessionSearchResult {
    let hits = open_agy_summaries(&db_path(home)).and_then(|db| searched(&db, raw_query, limit).ok()).unwrap_or_default();
    SessionSearchResult { hits, ..Default::default() }
}

pub fn list_agy_sessions(home: &str, cwd: &str, limit: Option<usize>) -> Vec<ListedSession> {
    let limit = limit.unwrap_or(100);
    let list = |db: Connection| -> Result<Vec<ListedSession>> {
        recent(&db, (limit * 5).max(200) as i64)?
            .iter()
            .filter(|row| workspaces(row).iter().any(|path| path == cwd))
            .take(limit)
            .map(|row| {
                Ok(ListedSession {
                    session_id: row.conversation_id.clone(),
                    title: Some(clean_title(row)?),
                    cwd: Some(cwd.to_owned()),
                    updated_at: Some(time::iso(parsed_time(row)?)),
                })
            })
            .collect()
    };
    open_agy_summaries(&db_path(home)).and_then(|db| list(db).ok()).unwrap_or_default()
}

pub fn latest_agy_session_in(cwd: &str, home: &str, excluding: &HashSet<String>) -> Option<SessionHistoryEntry> {
    let db = open_agy_summaries(&db_path(home))?;
    let rows = recent(&db, 200).ok()?;
    let row = rows.iter().find(|row| !excluding.contains(&row.conversation_id) && workspaces(row).iter().any(|path| path == cwd))?;
    Some(SessionHistoryEntry {
        session_id: row.conversation_id.clone(),
        title: clean_title(row).ok()?,
        cwd: cwd.to_owned(),
        agent: AgentKind::Agy,
        updated_at: Some(time::iso(parsed_time(row).ok()?)),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgyExternalSession {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub busy: bool,
    pub modified_at: i64,
}

pub fn live_agy_sessions(home: &str, excluding: &HashSet<String>) -> Vec<AgyExternalSession> {
    let live = |db: Connection| -> Result<Vec<AgyExternalSession>> {
        rows(
            &db,
            "SELECT conversation_id, title, preview, workspace_uris, last_modified_time, status
       FROM conversation_summaries
       WHERE (parent_conversation_id = '' OR parent_conversation_id IS NULL)
         AND (killed = 0 OR killed IS NULL)
         AND (status = 'CASCADE_RUN_STATUS_RUNNING' OR not_fully_idle = 1)
       ORDER BY last_modified_time DESC
       LIMIT 30",
            [],
        )?
        .iter()
        .filter(|row| !excluding.contains(&row.conversation_id))
        .map(|row| {
            Ok(AgyExternalSession {
                session_id: row.conversation_id.clone(),
                title: clean_title(row)?,
                cwd: primary_cwd(row).unwrap_or_else(|| home.to_owned()),
                busy: row.extra.as_deref() == Some("CASCADE_RUN_STATUS_RUNNING"),
                modified_at: parsed_time(row)?,
            })
        })
        .collect()
    };
    open_agy_summaries(&db_path(home)).and_then(|db| live(db).ok()).unwrap_or_default()
}
