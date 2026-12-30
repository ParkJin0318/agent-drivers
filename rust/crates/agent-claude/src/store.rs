use std::cell::RefCell;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::rc::Rc;

use agent_core::paths::modified_ms;
use agent_core::{ListedSession, SessionStore};
use agent_protocol::{BackgroundTaskUpdate, McpServerState, SessionUpdate};
use jskit::text::trim;
use jskit::{Result, json, time};
use serde_json::json;
use uuid::Uuid;

use crate::history::title_of_file;
use crate::messages::{ClaudeStream, ClaudeStreamSink};
use crate::transcript::{claude_transcript_path, list_claude_sessions, read_claude_subagents, read_claude_transcript};

#[derive(Default)]
struct Collected(RefCell<Vec<SessionUpdate>>);

impl ClaudeStreamSink for Collected {
    fn update(&self, update: SessionUpdate) {
        self.0.borrow_mut().push(update);
    }
    fn background_task(&self, _update: BackgroundTaskUpdate) {}
    fn mcp_servers(&self, _servers: Vec<McpServerState>) {}
}

pub fn replay_claude_transcript(path: &str, cwd: &str, up_to: Option<&str>) -> Vec<SessionUpdate> {
    let updates = Rc::new(Collected::default());
    let stream = ClaudeStream::new(updates.clone(), cwd);
    for entry in read_claude_transcript(path, up_to) {
        stream.receive(&entry, true);
    }
    for entry in read_claude_subagents(path).iter().flat_map(|subagent| &subagent.entries) {
        stream.receive(entry, true);
    }
    stream.replayed();
    updates.0.take()
}

struct ClaudeSessionStore {
    home: String,
}

pub fn claude_session_store(home: &str) -> Rc<dyn SessionStore> {
    Rc::new(ClaudeSessionStore { home: home.to_owned() })
}

impl ClaudeSessionStore {
    fn describe(&self, session_id: &str, cwd: &str) -> Option<(String, ListedSession)> {
        let path = claude_transcript_path(&self.home, cwd, session_id)?;
        let title = title_of_file(Path::new(&path));
        let modified = modified_ms(&std::fs::metadata(&path).ok()?);
        let listed = ListedSession { session_id: session_id.to_owned(), title, updated_at: Some(time::iso(modified as i64)), cwd: Some(cwd.to_owned()) };
        Some((path, listed))
    }
}

impl SessionStore for ClaudeSessionStore {
    fn list(&self, cwd: &str, limit: Option<usize>) -> Result<Vec<ListedSession>> {
        Ok(list_claude_sessions(&self.home, cwd, limit))
    }

    fn info(&self, session_id: &str, cwd: &str) -> Result<Option<ListedSession>> {
        Ok(self.describe(session_id, cwd).map(|(_, listed)| listed))
    }

    fn read(&self, session_id: &str, cwd: &str) -> Result<Option<Vec<SessionUpdate>>> {
        Ok(self.describe(session_id, cwd).map(|(path, listed)| {
            let mut updates = replay_claude_transcript(&path, cwd, None);
            updates.extend(listed.title.map(|title| SessionUpdate::SessionInfo { title: Some(title) }));
            updates
        }))
    }

    fn rename(&self, session_id: &str, cwd: &str, title: &str) -> Result<bool> {
        let title = trim(title);
        let Some((path, _)) = self.describe(session_id, cwd).filter(|_| !title.is_empty()) else { return Ok(false) };
        let line = json!({
            "type": "custom-title", "sessionId": session_id, "customTitle": title, "uuid": Uuid::new_v4().to_string(), "timestamp": time::now_iso(),
        });
        let appended =
            OpenOptions::new().append(true).create(true).open(path).and_then(|mut file| file.write_all(format!("{}\n", json::stringify(&line)).as_bytes()));
        Ok(appended.is_ok())
    }
}
