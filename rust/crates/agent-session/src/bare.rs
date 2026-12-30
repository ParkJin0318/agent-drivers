use std::cell::Cell;
use std::rc::Rc;

use agent_core::{AgentConnection, AgentDefinition, AgentSessionSpec, Env, SessionOpen};
use agent_protocol::PermissionDecision;
use jskit::rt::{LocalFuture, ready};
use jskit::{Result, value};

use crate::{AgentSession, AgentSessionInit, AskTimeout, SessionClaims, SessionPolicy};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BareSpec {
    pub cwd: String,
    pub env: Env,
    pub executable: String,
}

pub type BareConnect = Rc<dyn Fn(&AgentSessionSpec, &SessionOpen) -> Rc<dyn AgentConnection>>;

#[derive(Clone)]
pub struct BareInput {
    pub definition: Rc<dyn AgentDefinition>,
    pub spec: BareSpec,
    pub connection: Option<BareConnect>,
    pub timeout_ms: Option<u64>,
}

pub fn bare_spec(definition: &dyn AgentDefinition, spec: BareSpec) -> AgentSessionSpec {
    AgentSessionSpec { env: spec.env, bare: true, ..AgentSessionSpec::new(definition.kind(), spec.cwd, spec.executable) }
}

thread_local! {
    static ASKED: Cell<u64> = const { Cell::new(0) };
}

fn next_asked() -> u64 {
    ASKED.set(ASKED.get() + 1);
    ASKED.get()
}

pub fn ask_bare<Answer: 'static>(
    input: BareInput,
    ask: impl FnOnce(Rc<dyn AgentConnection>) -> LocalFuture<Result<Answer>>,
    timeout: AskTimeout,
) -> LocalFuture<Result<Answer>> {
    let BareInput { definition, spec, connection, timeout_ms } = input;
    let spec = bare_spec(&*definition, spec);
    let connection = connection.map(|connect| connect(&spec, &SessionOpen::New));
    let session = AgentSession::new(AgentSessionInit {
        policy: SessionPolicy {
            permission: Some(Rc::new(|_| ready(Ok(PermissionDecision::Cancelled)))),
            elicitation: Some(Rc::new(|_| ready(Ok(value!({ "action": "cancel" }))))),
        },
        claims: Some(SessionClaims::new(|_| Ok(false))),
        connection,
        ..AgentSessionInit::new(format!("bare-{}-{}", definition.kind().as_str(), next_asked()), definition, spec)
    });
    session.ask(ask, AskTimeout { ms: timeout_ms.unwrap_or(timeout.ms), message: timeout.message })
}
