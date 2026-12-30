use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use agent_protocol::t;
use indexmap::IndexMap;
use jskit::{Error, Result, string_enum};

pub type IsLiveElsewhere = Rc<dyn Fn(&str) -> Result<bool>>;

string_enum! {
    pub enum LiveSessionStartErrorKind { SessionInUse = "sessionInUse" }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSessionStartError {
    pub kind: LiveSessionStartErrorKind,
    pub message: String,
}

impl LiveSessionStartError {
    pub fn new(kind: LiveSessionStartErrorKind) -> Self {
        LiveSessionStartError { kind, message: t!("This session is open somewhere else. Close it there, then open it again.") }
    }
}

impl fmt::Display for LiveSessionStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LiveSessionStartError {}

fn in_use() -> Error {
    LiveSessionStartError::new(LiveSessionStartErrorKind::SessionInUse).into()
}

thread_local! {
    static SHARED: Rc<SessionClaims> = SessionClaims::new(|_| Ok(false));
}

pub struct SessionClaims {
    is_live_elsewhere: IsLiveElsewhere,
    owners: RefCell<IndexMap<String, String>>,
}

impl SessionClaims {
    pub fn new(is_live_elsewhere: impl Fn(&str) -> Result<bool> + 'static) -> Rc<Self> {
        Rc::new(SessionClaims { is_live_elsewhere: Rc::new(is_live_elsewhere), owners: RefCell::default() })
    }

    pub fn shared() -> Rc<Self> {
        SHARED.with(Rc::clone)
    }

    pub fn claim(&self, session_id: &str, owner: &str) -> Result<()> {
        if self.holder(session_id).is_some_and(|holder| holder != owner) {
            return Err(in_use());
        }
        self.owners.borrow_mut().insert(session_id.to_owned(), owner.to_owned());
        let live = (self.is_live_elsewhere)(session_id);
        if !matches!(live, Ok(false)) {
            self.release(session_id, owner);
        }
        if live? { Err(in_use()) } else { Ok(()) }
    }

    pub fn adopt(&self, session_id: &str, owner: &str) {
        self.owners.borrow_mut().entry(session_id.to_owned()).or_insert_with(|| owner.to_owned());
    }

    pub fn release_all(&self, owner: &str) {
        self.owners.borrow_mut().retain(|_, holder| holder != owner);
    }

    pub fn holder(&self, session_id: &str) -> Option<String> {
        self.owners.borrow().get(session_id).cloned()
    }

    fn release(&self, session_id: &str, owner: &str) {
        let mut owners = self.owners.borrow_mut();
        if owners.get(session_id).is_some_and(|holder| holder == owner) {
            owners.shift_remove(session_id);
        }
    }
}
