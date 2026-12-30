use std::cell::{Cell, RefCell};
use std::rc::Rc;

use agent_core::{AgentMcpServer, AgentSessionSpec, AppToolServer, GateCall, GateCommand, GateDecision, GateEntry, GateJudge};
use indexmap::IndexSet;
use jskit::re;
use jskit::regex::RegexExt;
use jskit::rt::Unsubscribe;

use crate::{AnnouncedCheck, GateHooks, McpHttpEndpoints};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolPolicy {
    pub denied_tools: Vec<String>,
    pub no_builtin_tools: bool,
}

impl From<&AgentSessionSpec> for ToolPolicy {
    fn from(spec: &AgentSessionSpec) -> Self {
        ToolPolicy { denied_tools: spec.denied_tools.clone().unwrap_or_default(), no_builtin_tools: spec.no_builtin_tools }
    }
}

#[derive(Clone)]
pub struct SessionWiringInput {
    pub key: String,
    pub tools_key: Option<String>,
    pub servers: Vec<AppToolServer>,
    pub gate: GateEntry,
    pub tools: Option<ToolPolicy>,
    pub gate_command: Option<GateCommand>,
    pub announced: Option<AnnouncedCheck>,
    pub endpoints: Option<Rc<McpHttpEndpoints>>,
    pub gates: Option<Rc<GateHooks>>,
}

impl SessionWiringInput {
    pub fn new(key: impl Into<String>, gate: GateEntry) -> Self {
        SessionWiringInput {
            key: key.into(),
            tools_key: None,
            servers: Vec::new(),
            gate,
            tools: None,
            gate_command: None,
            announced: None,
            endpoints: None,
            gates: None,
        }
    }
}

pub trait SessionServerSwitch {
    fn names(&self) -> Vec<String>;
    fn enabled(&self, name: &str) -> bool;
    fn reached(&self, name: &str) -> bool;
    fn set(&self, name: &str, enabled: bool) -> bool;
}

#[derive(Clone)]
pub struct WiredSpec {
    pub mcp_servers: Vec<AgentMcpServer>,
    pub gate_command: Option<GateCommand>,
    pub gate: GateJudge,
}

pub struct SessionWiring {
    pub spec: WiredSpec,
    pub servers: Rc<dyn SessionServerSwitch>,
    tools_key: String,
    endpoints: Rc<McpHttpEndpoints>,
    unregister_gate: Unsubscribe,
    released: Cell<bool>,
}

struct Switch {
    names: Vec<String>,
    off: RefCell<IndexSet<String>>,
    tools_key: String,
    endpoints: Rc<McpHttpEndpoints>,
}

impl Switch {
    fn refusal(&self, tool_name: &str) -> Option<GateDecision> {
        let server = mcp_server_of(tool_name).filter(|server| !self.enabled(server))?;
        Some(GateDecision::deny(format!(
            "MCP 서버 {server} 는 이 세션에서 꺼져 있습니다. 그 도구를 다시 부르지 않습니다 — 필요하면 사람에게 /mcp 에서 켜 달라고 합니다."
        )))
    }
}

impl SessionServerSwitch for Switch {
    fn names(&self) -> Vec<String> {
        self.names.clone()
    }

    fn enabled(&self, name: &str) -> bool {
        !self.off.borrow().contains(name)
    }

    fn reached(&self, name: &str) -> bool {
        self.endpoints.reached(&self.tools_key, name)
    }

    fn set(&self, name: &str, enabled: bool) -> bool {
        if !self.names.iter().any(|known| known == name) {
            return false;
        }
        if enabled {
            self.off.borrow_mut().shift_remove(name);
        } else {
            self.off.borrow_mut().insert(name.to_owned());
        }
        true
    }
}

pub fn wire_session(input: SessionWiringInput) -> Rc<SessionWiring> {
    let SessionWiringInput { key, tools_key, servers, gate, tools, gate_command, announced, endpoints, gates } = input;
    let endpoints = endpoints.unwrap_or_else(McpHttpEndpoints::shared);
    let gates = gates.unwrap_or_else(GateHooks::shared);
    let tools_key = tools_key.unwrap_or_else(|| key.clone());
    let mcp_servers = endpoints.register(&tools_key, &servers, announced);
    let switch = Rc::new(Switch {
        names: servers.into_iter().map(|server| server.name).collect(),
        off: RefCell::default(),
        tools_key: tools_key.clone(),
        endpoints: endpoints.clone(),
    });
    let (judge, refusing) = (gate.judge.clone(), switch.clone());
    let entry = GateEntry {
        judge: Rc::new(move |call: &GateCall| {
            refusing
                .refusal(&call.tool_name)
                .or_else(|| tools.as_ref().and_then(|policy| tool_policy_decision(policy, &call.tool_name)))
                .or_else(|| judge(call))
        }),
        ..gate
    };
    let unregister_gate = gates.register(&key, entry);
    let gate: GateJudge = Rc::new(move |call| gates.judge(&key, call));
    Rc::new(SessionWiring {
        spec: WiredSpec { mcp_servers, gate_command, gate },
        servers: switch,
        tools_key,
        endpoints,
        unregister_gate,
        released: Cell::new(false),
    })
}

impl SessionWiring {
    pub fn bind_announced(&self, announced: AnnouncedCheck) {
        self.endpoints.bind_announced(&self.tools_key, announced);
    }

    pub fn release(&self) {
        if self.released.replace(true) {
            return;
        }
        (self.unregister_gate)();
        self.endpoints.unregister(&self.tools_key);
    }
}

pub fn mcp_server_of(tool_name: &str) -> Option<String> {
    re!(r"^mcp__([^\n\r\x{2028}\x{2029}]+?)__").group(tool_name, 1)
}

pub fn tool_policy_decision(policy: &ToolPolicy, tool_name: &str) -> Option<GateDecision> {
    if policy.denied_tools.iter().any(|denied| denied == tool_name) {
        return Some(GateDecision::deny(format!("이 세션에서는 {tool_name} 도구를 쓰지 않습니다.")));
    }
    if policy.no_builtin_tools && !tool_name.starts_with("mcp__") {
        return Some(GateDecision::deny("이 세션에는 내장 도구가 없습니다. 앱이 실은 도구만 씁니다."));
    }
    None
}
