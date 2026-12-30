use agent_protocol::SessionUpdate;
use jskit::Result;

use crate::ListedSession;

pub trait SessionStore {
    fn list(&self, cwd: &str, limit: Option<usize>) -> Result<Vec<ListedSession>>;
    fn info(&self, session_id: &str, cwd: &str) -> Result<Option<ListedSession>>;
    fn read(&self, session_id: &str, cwd: &str) -> Result<Option<Vec<SessionUpdate>>>;
    fn rename(&self, session_id: &str, cwd: &str, title: &str) -> Result<bool>;
}
