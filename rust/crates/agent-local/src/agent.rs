use std::rc::Rc;

use agent_core::{
    AgentConnection, AgentDefinition, AgentError, AgentFile, AgentGateDialect, AgentLaunchCommand, AgentMcp, AgentPlaces, AgentRoots, AgentSessionSpec,
    AgentTransport, AgentUserScope, GateCall, GateDecision, SessionOpen, SessionStore,
};
use agent_protocol::{AgentCapabilities, AgentKind, McpAction, jget, jobj, jstring, t};
use httpkit::Fetch;
use jskit::{Result, json, text};
use serde_json::{Value, json as value};

use crate::connection::{LocalConnection, LocalConnectionInit};
use crate::endpoint::ModelEndpoint;
use crate::paths::{join, which};
use crate::prompt::INSTRUCTION_FILES;
use crate::server::{LocalModelServers, ModelLaunch};
use crate::store::{LocalSessionFiles, local_session_store};

#[derive(Clone, Default)]
pub struct LocalAgentOptions {
    pub data_directory: String,
    pub endpoint: Option<Rc<dyn Fn() -> Option<String>>>,
    pub servers: Option<Rc<LocalModelServers>>,
    pub fetcher: Option<Fetch>,
}

pub fn local_sessions_directory(data_directory: &str) -> String {
    join(data_directory, "local-sessions")
}

pub struct LocalGate;

pub const LOCAL_GATE: LocalGate = LocalGate;

impl AgentGateDialect for LocalGate {
    fn tool_name(&self, name: &str) -> String {
        name.to_owned()
    }

    fn call(&self, payload: &Value) -> Option<GateCall> {
        Some(GateCall {
            tool_name: jstring(jget(payload, &["tool_name"]))?,
            input: jobj(jget(payload, &["tool_input"])).cloned().unwrap_or_default(),
            cwd: jstring(jget(payload, &["cwd"])),
            mode: None,
        })
    }

    fn command(&self, input: &Value) -> Option<String> {
        jstring(jget(input, &["command"]))
    }

    fn output(&self, decision: Option<&GateDecision>) -> Value {
        decision.map_or_else(|| value!({}), json::to_value)
    }

    fn hook_command(&self, command: &str) -> String {
        command.to_owned()
    }
}

struct LocalAgent {
    options: LocalAgentOptions,
    servers: Rc<LocalModelServers>,
    files: Rc<LocalSessionFiles>,
}

fn launchable(spec: &AgentSessionSpec) -> bool {
    let search = spec.env.get("PATH").map_or("", String::as_str);
    !text::trim(&spec.executable).is_empty() && (spec.executable.starts_with('/') || which(&spec.executable, search).is_some())
}

impl AgentPlaces for LocalAgent {
    fn instruction_files(&self, roots: &AgentRoots) -> Vec<AgentFile> {
        INSTRUCTION_FILES.iter().map(|name| AgentFile { path: join(&roots.cwd, name), label: t!("Project · {name}", name = *name) }).collect()
    }

    fn user_scopes(&self, _home: &str) -> Vec<AgentUserScope> {
        Vec::new()
    }

    fn settings_files(&self, _roots: &AgentRoots) -> Vec<AgentFile> {
        Vec::new()
    }
}

impl AgentMcp for LocalAgent {
    fn action(&self, _action: McpAction, _server: &str) -> Option<Vec<String>> {
        None
    }
}

impl AgentDefinition for LocalAgent {
    fn kind(&self) -> AgentKind {
        AgentKind::Local
    }

    fn label(&self) -> String {
        t!("Local model")
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities { ultrathink_keyword: false }
    }

    fn gate(&self) -> &dyn AgentGateDialect {
        &LOCAL_GATE
    }

    fn login_hint(&self) -> String {
        t!("The local model server isn't ready. Check the local model address and launch command in Settings.")
    }

    fn validate(&self, spec: &AgentSessionSpec) -> Result<()> {
        if spec.persona.as_deref().is_some_and(|persona| !persona.is_empty()) {
            return Err(AgentError::unsupported(t!("Local model sessions can't take an agent persona.")));
        }
        if spec.subagents.as_ref().is_some_and(|subagents| !subagents.is_empty()) {
            return Err(AgentError::unsupported(t!("Local model sessions can't run subagents.")));
        }
        Ok(())
    }

    fn command(&self, spec: &AgentSessionSpec) -> Result<AgentLaunchCommand> {
        Ok(AgentLaunchCommand { argv: vec![spec.executable.clone()], cwd: self.options.data_directory.clone(), env: spec.env.clone() })
    }

    fn connect(&self, spec: AgentSessionSpec, open: SessionOpen, _transport: Option<Rc<dyn AgentTransport>>) -> Result<Rc<dyn AgentConnection>> {
        let launch = launchable(&spec).then(|| ModelLaunch {
            executable: spec.executable.clone(),
            cwd: self.options.data_directory.clone(),
            env: spec.env.clone(),
            log: join(&self.options.data_directory, "local-model.log"),
        });
        let url = self.options.endpoint.as_ref().and_then(|endpoint| endpoint());
        Ok(LocalConnection::new(LocalConnectionInit {
            spec,
            open,
            endpoint: ModelEndpoint::new(url.as_deref(), self.options.fetcher.clone()),
            servers: self.servers.clone(),
            files: self.files.clone(),
            launch,
            models_cache: Some(join(&self.options.data_directory, "local-models.json")),
            fetcher: self.options.fetcher.clone(),
            now: None,
        }))
    }

    fn places(&self) -> &dyn AgentPlaces {
        self
    }

    fn mcp(&self) -> &dyn AgentMcp {
        self
    }

    fn sessions(&self, _home: &str) -> Rc<dyn SessionStore> {
        local_session_store(self.files.clone())
    }
}

pub fn local_agent(options: LocalAgentOptions) -> Rc<dyn AgentDefinition> {
    Rc::new(LocalAgent {
        servers: options.servers.clone().unwrap_or_else(LocalModelServers::shared),
        files: LocalSessionFiles::new(local_sessions_directory(&options.data_directory)),
        options,
    })
}
