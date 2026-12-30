use std::rc::Rc;

use agent_core::AgentDefinition;
use agent_protocol::{AgentKind, t};
use indexmap::IndexMap;
use jskit::{Result, err};

pub struct Agents {
    definitions: IndexMap<AgentKind, Rc<dyn AgentDefinition>>,
}

impl Agents {
    pub fn new(definitions: impl IntoIterator<Item = Rc<dyn AgentDefinition>>) -> Rc<Self> {
        Rc::new(Agents { definitions: definitions.into_iter().map(|definition| (definition.kind(), definition)).collect() })
    }

    pub fn get(&self, kind: AgentKind) -> Result<Rc<dyn AgentDefinition>> {
        self.definitions.get(&kind).cloned().ok_or_else(|| err!("{}", t!("No agent definition for {kind}.", kind = kind.as_str())))
    }

    pub fn all(&self) -> Vec<Rc<dyn AgentDefinition>> {
        AgentKind::ALL.iter().filter_map(|kind| self.definitions.get(kind).cloned()).collect()
    }
}
