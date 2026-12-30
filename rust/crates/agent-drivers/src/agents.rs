use std::rc::Rc;

use agent_agy::{AgyAgentOptions, agy_agent};
use agent_claude::{ClaudeAgentOptions, claude_agent};
use agent_local::{LocalAgentOptions, local_agent};
use agent_session::Agents;

#[derive(Clone, Default)]
pub struct AgentsOptions {
    pub claude: ClaudeAgentOptions,
    pub agy: AgyAgentOptions,
    pub local: Option<LocalAgentOptions>,
}

pub fn create_agents(options: AgentsOptions) -> Rc<Agents> {
    let local = options.local.map(local_agent);
    Agents::new([claude_agent(options.claude), agy_agent(options.agy)].into_iter().chain(local))
}
