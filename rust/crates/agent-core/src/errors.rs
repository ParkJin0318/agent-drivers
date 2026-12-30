use std::fmt;

use agent_protocol::t;
use jskit::{Error, string_enum};

string_enum! {
    pub enum AgentErrorCode {
        AuthRequired = "auth-required",
        LaunchFailed = "launch-failed",
        Closed = "closed",
        Timeout = "timeout",
        Unsupported = "unsupported",
        Busy = "busy",
        NotFound = "not-found",
        Rejected = "rejected",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentError {
    pub code: AgentErrorCode,
    pub message: String,
}

impl AgentError {
    #[allow(clippy::new_ret_no_self)]
    pub fn new(code: AgentErrorCode, message: impl Into<String>) -> Error {
        AgentError { code, message: message.into() }.into()
    }

    pub fn auth_required() -> Error {
        Self::new(AgentErrorCode::AuthRequired, t!("You need to sign in."))
    }

    pub fn unsupported(message: impl Into<String>) -> Error {
        Self::new(AgentErrorCode::Unsupported, message)
    }

    pub fn closed(message: impl Into<String>) -> Error {
        Self::new(AgentErrorCode::Closed, message)
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AgentError {}

pub fn agent_error_code(error: &Error) -> Option<AgentErrorCode> {
    error.find::<AgentError>().map(|error| error.code)
}

pub fn connection_error_text(error: &Error) -> String {
    error.message()
}
