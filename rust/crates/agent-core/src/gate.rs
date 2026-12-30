use std::rc::Rc;

use agent_protocol::JsonObject;
use jskit::string_enum;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateCall {
    pub tool_name: String,
    pub input: JsonObject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

string_enum! {
    pub enum GateKind { Ask = "ask", Deny = "deny" }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateDecision {
    pub kind: GateKind,
    pub reason: String,
}

impl GateDecision {
    pub fn ask(reason: impl Into<String>) -> Self {
        GateDecision { kind: GateKind::Ask, reason: reason.into() }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        GateDecision { kind: GateKind::Deny, reason: reason.into() }
    }
}

pub type GateJudge = Rc<dyn Fn(&GateCall) -> Option<GateDecision>>;

#[derive(Clone)]
pub struct GateEntry {
    pub judge: GateJudge,
    pub asked: Option<Rc<dyn Fn(&GateCall, &str)>>,
    pub passed: Option<Rc<dyn Fn(&GateCall)>>,
    pub mode: Option<Rc<dyn Fn() -> Option<String>>>,
}

impl GateEntry {
    pub fn new(judge: impl Fn(&GateCall) -> Option<GateDecision> + 'static) -> Self {
        GateEntry { judge: Rc::new(judge), asked: None, passed: None, mode: None }
    }
}

pub const BROWSER_GATE_TOOL: &str = "AgyBrowser";
