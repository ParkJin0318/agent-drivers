use agent_core::AgentOptions;
use agent_protocol::t;
use jskit::Result;
use jskit::rt::LocalFuture;

use crate::{AskTimeout, BareInput, ask_bare};

pub type ProbeInput = BareInput;

pub fn probe_agent_options(input: ProbeInput) -> LocalFuture<Result<AgentOptions>> {
    ask_bare(input, |connection| connection.options(), AskTimeout { ms: 30_000, message: t!("The agent didn't report its settings.") })
}
