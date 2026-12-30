#![allow(dead_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use agent_agy::{AgyAgentOptions, agy_agent};
use agent_claude::{ClaudeAgentOptions, claude_agent};
use agent_core::AgentDefinition;
use agent_protocol::AgentKind;
use agent_protocol::i18n::{CatalogTranslator, KO_CATALOG};
use agent_session::{Agents, GateHooks, SessionEvent};
use jskit::rt;
use serde_json::Value;

pub fn korean() {
    let catalog = serde_json::from_str(KO_CATALOG).unwrap();
    agent_protocol::set_translator(Arc::new(CatalogTranslator::new("ko-KR", catalog)));
}

pub fn run<T>(test: impl Future<Output = T>) -> T {
    korean();
    rt::run(test)
}

pub fn claude() -> Rc<dyn AgentDefinition> {
    claude_agent(ClaudeAgentOptions::default())
}

pub fn agy() -> Rc<dyn AgentDefinition> {
    agy_agent(AgyAgentOptions { workspace: "/tmp/acme-drivers-test-agy".into(), ..Default::default() })
}

pub fn agents() -> Rc<Agents> {
    Agents::new([claude(), agy()])
}

pub fn gate_answer(gates: &GateHooks, key: &str, agent: AgentKind, payload: Value) -> Value {
    gates.answer(key, agents().get(agent).unwrap().gate(), &payload)
}

pub fn event_kind(event: &SessionEvent) -> &'static str {
    match event {
        SessionEvent::Replay { .. } => "replay",
        SessionEvent::Opened { .. } => "opened",
        SessionEvent::Ready => "ready",
        SessionEvent::Failed { .. } => "failed",
        SessionEvent::Update { .. } => "update",
        SessionEvent::BackgroundTask { .. } => "backgroundTask",
        SessionEvent::McpServers { .. } => "mcpServers",
        SessionEvent::TurnStarted => "turnStarted",
        SessionEvent::TurnOpened { .. } => "turnOpened",
        SessionEvent::TurnEnded { .. } => "turnEnded",
        SessionEvent::TurnFailed { .. } => "turnFailed",
        SessionEvent::Permission { .. } => "permission",
        SessionEvent::Elicitation { .. } => "elicitation",
        SessionEvent::Withdrawn { .. } => "withdrawn",
        SessionEvent::Answered { .. } => "answered",
        SessionEvent::Exited { .. } => "exited",
    }
}

#[derive(Clone)]
pub struct Seen<T>(Rc<RefCell<Vec<T>>>);

impl<T: Clone + 'static> Seen<T> {
    pub fn new() -> Self {
        Seen(Rc::default())
    }

    pub fn push(&self, value: T) {
        self.0.borrow_mut().push(value);
    }

    pub fn all(&self) -> Vec<T> {
        self.0.borrow().clone()
    }

    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }

    pub fn last(&self) -> Option<T> {
        self.0.borrow().last().cloned()
    }
}

pub fn matches(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => expected.iter().all(|(key, value)| actual.get(key).is_some_and(|found| matches(found, value))),
        _ => actual == expected,
    }
}
