use std::collections::HashMap;
use std::rc::Rc;

use agent_core::paths::join;
use agent_core::{ListedSession, SessionStore};
use agent_protocol::{CompactionStatus, SessionUpdate, jget, jstring};
use jskit::Result;

use crate::conversation_db::{AgyReplayEntry, agy_conversation_path, agy_replay_entries, agy_subagent_spawns, read_agy_steps};
use crate::history::list_agy_sessions;
use crate::stdio_decode::decode_session_update;

const SUBAGENT_LIMIT: usize = 50;

fn replayed(entry: &AgyReplayEntry) -> SessionUpdate {
    match entry {
        AgyReplayEntry::Checkpoint { index } => {
            SessionUpdate::Compaction { id: format!("checkpoint-{index}"), status: CompactionStatus::Completed, summary: None, error: None }
        }
        AgyReplayEntry::Update { update, .. } => decode_session_update(Some(update)),
    }
}

pub(crate) fn under_parent(mut update: SessionUpdate, parent: &str) -> Option<SessionUpdate> {
    let own = match &mut update {
        SessionUpdate::AgentText { parent_tool_use_id, .. } | SessionUpdate::Thought { parent_tool_use_id, .. } => parent_tool_use_id,
        SessionUpdate::ToolCall { update, .. } => &mut update.parent_tool_use_id,
        _ => return None,
    };
    own.get_or_insert_with(|| parent.to_owned());
    Some(update)
}

pub fn read_agy_transcript(home: &str, session_id: &str, cwd: &str) -> Option<Vec<SessionUpdate>> {
    let root = join(home, &[".gemini", "antigravity-cli"]);
    let rows = read_agy_steps(&agy_conversation_path(&root, session_id)?)?;
    let entries = agy_replay_entries(&rows, cwd);
    if !rows.is_empty() && entries.is_empty() {
        return None;
    }
    let mut updates: Vec<SessionUpdate> = entries.iter().map(replayed).collect();
    let mut call_at = HashMap::new();
    for entry in &entries {
        if let AgyReplayEntry::Update { index, update } = entry
            && update["sessionUpdate"] == "tool_call"
            && let Some(id) = jstring(jget(update, &["toolCallId"]))
        {
            call_at.insert(*index, id);
        }
    }
    for spawn in agy_subagent_spawns(&root, session_id).iter().take(SUBAGENT_LIMIT) {
        let at = spawn.step as i64;
        let Some(parent) = call_at.get(&at).filter(|_| at as f64 == spawn.step) else { continue };
        let Some(rows) = agy_conversation_path(&root, &spawn.id).and_then(|path| read_agy_steps(&path)) else { continue };
        updates.extend(
            agy_replay_entries(&rows, cwd)
                .iter()
                .filter(|entry| matches!(entry, AgyReplayEntry::Update { .. }))
                .filter_map(|entry| under_parent(replayed(entry), parent)),
        );
    }
    Some(updates)
}

struct AgySessionStore {
    home: String,
}

impl AgySessionStore {
    fn found(&self, session_id: &str, cwd: &str) -> Option<ListedSession> {
        list_agy_sessions(&self.home, cwd, Some(500)).into_iter().find(|entry| entry.session_id == session_id)
    }
}

impl SessionStore for AgySessionStore {
    fn list(&self, cwd: &str, limit: Option<usize>) -> Result<Vec<ListedSession>> {
        Ok(list_agy_sessions(&self.home, cwd, limit))
    }

    fn info(&self, session_id: &str, cwd: &str) -> Result<Option<ListedSession>> {
        Ok(self.found(session_id, cwd))
    }

    fn read(&self, session_id: &str, cwd: &str) -> Result<Option<Vec<SessionUpdate>>> {
        let Some(mut updates) = read_agy_transcript(&self.home, session_id, cwd) else { return Ok(None) };
        if let Some(title) = self.found(session_id, cwd).and_then(|entry| entry.title).filter(|title| !title.is_empty()) {
            updates.push(SessionUpdate::SessionInfo { title: Some(title) });
        }
        Ok(Some(updates))
    }

    fn rename(&self, _session_id: &str, _cwd: &str, _title: &str) -> Result<bool> {
        Ok(false)
    }
}

pub fn agy_session_store(home: &str) -> Rc<dyn SessionStore> {
    Rc::new(AgySessionStore { home: home.to_owned() })
}
