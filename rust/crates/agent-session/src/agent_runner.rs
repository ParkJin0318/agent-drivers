use std::fmt;

use agent_core::Env;
use agent_protocol::{AgentKind, JsonObject};
use jskit::rt::LocalFuture;
use jskit::{Error, Result, num, string_enum};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunPlan {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentKind>,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<JsonObject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_tools: Option<Vec<String>>,
    pub plugin_dirs: Vec<String>,
    pub add_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append_system_prompt: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunRequest {
    #[serde(rename = "runID")]
    pub run_id: String,
    pub executable: String,
    pub plan: AgentRunPlan,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub timeout: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<Env>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunResult {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<JsonObject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub exit_code: i32,
    pub stderr: String,
}

string_enum! {
    pub enum AgentRunErrorKind { LaunchFailed = "launchFailed", TimedOut = "timedOut" }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRunError {
    pub kind: AgentRunErrorKind,
    pub message: String,
    pub detail: String,
}

impl AgentRunError {
    pub fn launch_failed(detail: &str) -> Error {
        AgentRunError { kind: AgentRunErrorKind::LaunchFailed, message: format!("launchFailed(\"{detail}\")"), detail: detail.to_owned() }.into()
    }

    pub fn timed_out(seconds: f64) -> Error {
        let message = format!("timedOut({})", num::to_string(seconds));
        AgentRunError { kind: AgentRunErrorKind::TimedOut, detail: message.clone(), message }.into()
    }
}

impl fmt::Display for AgentRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AgentRunError {}

pub trait AgentRunner {
    fn run(&self, request: AgentRunRequest) -> LocalFuture<Result<AgentRunResult>>;
}
