use agent_core::AgentError;
use agent_protocol::{PlanUsage, t};
use jskit::Result;
use jskit::rt::{LocalFuture, ready};

use crate::{AskTimeout, BareInput, ask_bare};

pub fn probe_plan_usage(input: BareInput) -> LocalFuture<Result<PlanUsage>> {
    ask_bare(
        input,
        |connection| connection.plan_usage().unwrap_or_else(|| ready(Err(AgentError::unsupported(t!("This agent doesn't report plan limits."))))),
        AskTimeout { ms: 25_000, message: t!("Checking plan limits timed out.") },
    )
}
