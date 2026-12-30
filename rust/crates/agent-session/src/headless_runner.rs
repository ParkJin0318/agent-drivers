use std::cell::RefCell;
use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

use agent_core::{
    AgentConnection, AgentSessionSpec, AppTool, AppToolServer, Env, GateCommand, GateDecision, GateEntry, PromptInput, SessionClose, connection_error_text,
    create_tool_server, tool_error, tool_text,
};
use agent_protocol::{
    JsonObject, LEGACY_AGENT_KIND, PermissionDecision, PermissionRequest, PermissionWant, PromptAsset, SessionUpdate, option_of, prompt_asset, render_prompt, t,
};
use jskit::rt::{self, LocalFuture, ready};
use jskit::{Result, Value, text, value};

use crate::detached::detached;
use crate::{
    AgentRunError, AgentRunRequest, AgentRunResult, AgentRunner, AgentSession, AgentSessionInit, Agents, McpHttpEndpoints, SessionClaims, SessionEvent,
    SessionPolicy, SessionPreferences, SessionWiring, SessionWiringInput, wire_session,
};

static SUBMIT_PROMPT: LazyLock<PromptAsset> =
    LazyLock::new(|| prompt_asset("submit-result", include_str!("../prompts/submit-result.md")).expect("the submit-result prompt declares its parameters"));
const RESULT_SERVER: &str = "result";
const SUBMIT_TOOL: &str = "submit_result";
const SUBMIT_FULL_NAME: &str = "mcp__result__submit_result";
const TERMINATED_EXIT_CODE: i32 = 15;

pub type ExecutableFinder = Rc<dyn Fn(&str, Option<&str>) -> Option<String>>;

#[derive(Clone)]
pub struct HeadlessRunnerInit {
    pub agents: Rc<Agents>,
    pub environment: Option<Rc<dyn Fn() -> LocalFuture<Result<Env>>>>,
    pub host_environment: Option<Rc<dyn Fn(&str, &Env) -> Env>>,
    pub gate_command: Option<Rc<dyn Fn(&Env) -> Option<GateCommand>>>,
    pub default_cwd: Option<String>,
    pub resolve_executable: Option<ExecutableFinder>,
    pub connection: Option<Rc<dyn Fn(&AgentSessionSpec) -> Rc<dyn AgentConnection>>>,
    pub endpoints: Option<Rc<McpHttpEndpoints>>,
}

impl HeadlessRunnerInit {
    pub fn new(agents: Rc<Agents>) -> Self {
        HeadlessRunnerInit {
            agents,
            environment: None,
            host_environment: None,
            gate_command: None,
            default_cwd: None,
            resolve_executable: None,
            connection: None,
            endpoints: None,
        }
    }
}

fn schema_problem(schema: &JsonObject, value: &Value) -> Option<String> {
    let Value::Object(record) = value else { return Some("결과는 오브젝트여야 합니다.".to_owned()) };
    let required = schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    for key in required {
        if !record.contains_key(key) {
            return Some(format!("필수 칸이 없습니다: {key}"));
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object).into_iter().flatten();
    for (key, property) in properties {
        let Some(value) = record.get(key) else { continue };
        let wanted = match property.get("type").and_then(Value::as_str) {
            Some("string") if !value.is_string() => "글이어야",
            Some("number" | "integer") if !value.is_number() => "숫자여야",
            Some("boolean") if !value.is_boolean() => "참·거짓이어야",
            Some("array") if !value.is_array() => "배열이어야",
            _ => continue,
        };
        return Some(format!("{key} 는 {wanted} 합니다."));
    }
    None
}

fn submit_tool(schema: JsonObject, accept: impl Fn(JsonObject) + 'static) -> AppTool {
    AppTool {
        name: SUBMIT_TOOL.to_owned(),
        description: "Submit the final result of this run. Call exactly once; the input is the result.".to_owned(),
        input_schema: schema.clone(),
        always_load: false,
        long_running: false,
        annotations: None,
        call: Rc::new(move |args| {
            if let Some(problem) = schema_problem(&schema, &args) {
                return ready(Ok(tool_error(format!("{problem} 고쳐서 다시 제출하십시오."))));
            }
            if let Value::Object(result) = args {
                accept(result);
            }
            ready(Ok(tool_text("Submitted. End your turn now.")))
        }),
    }
}

fn which(name: &str) -> Option<String> {
    let runs = |path: &PathBuf| path.metadata().is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0);
    if name.contains('/') {
        return Some(PathBuf::from(name)).filter(runs).map(|path| path.to_string_lossy().into_owned());
    }
    let path = env::var_os("PATH")?;
    env::split_paths(&path).map(|folder| folder.join(name)).find(runs).map(|path| path.to_string_lossy().into_owned())
}

fn default_executable(name: &str, _path: Option<&str>) -> Option<String> {
    if name.starts_with('/') { Some(name.to_owned()) } else { which(name) }
}

fn process_environment() -> Env {
    env::vars_os().map(|(name, value)| (name.to_string_lossy().into_owned(), value.to_string_lossy().into_owned())).collect()
}

fn choose(permission: &PermissionRequest) -> PermissionDecision {
    let want = if permission.tool_name == SUBMIT_FULL_NAME { PermissionWant::Allow } else { PermissionWant::Reject };
    match option_of(&permission.options, want) {
        Some(option) => PermissionDecision::Selected { option_id: option.option_id.clone(), feedback: None },
        None => PermissionDecision::Cancelled,
    }
}

#[derive(Default)]
struct RunState {
    text: String,
    submitted: Option<JsonObject>,
    failure: Option<String>,
    exit_code: Option<i32>,
    stderr: String,
}

struct Run {
    init: HeadlessRunnerInit,
    endpoints: Rc<McpHttpEndpoints>,
    request: AgentRunRequest,
    state: Rc<RefCell<RunState>>,
}

pub struct HeadlessRunner {
    init: HeadlessRunnerInit,
    endpoints: Rc<McpHttpEndpoints>,
}

impl HeadlessRunner {
    pub fn new(init: HeadlessRunnerInit) -> Rc<Self> {
        let endpoints = init.endpoints.clone().unwrap_or_else(McpHttpEndpoints::shared);
        Rc::new(HeadlessRunner { init, endpoints })
    }
}

impl AgentRunner for HeadlessRunner {
    fn run(&self, request: AgentRunRequest) -> LocalFuture<Result<AgentRunResult>> {
        let run = Run { init: self.init.clone(), endpoints: self.endpoints.clone(), request, state: Rc::default() };
        let base = run.init.environment.as_ref().map_or_else(|| ready(Ok(Env::new())), |environment| environment());
        detached(async move { run.finish(base.await?).await })
    }
}

impl Run {
    fn cwd(&self) -> String {
        if let Some(cwd) = &self.request.cwd {
            return cwd.clone();
        }
        let preferred = self.init.default_cwd.clone().filter(|cwd| Path::new(cwd).exists());
        preferred.unwrap_or_else(|| env::temp_dir().to_string_lossy().trim_end_matches('/').to_owned())
    }

    fn environment(&self, base: &Env) -> Env {
        let mut env = process_environment();
        env.extend(base.clone());
        env.extend(self.request.environment.clone().unwrap_or_default());
        if let Some(host) = &self.init.host_environment {
            env.extend(host(&self.request.run_id, base));
        }
        env
    }

    fn executable(&self, env: &Env) -> String {
        let name = self.request.executable.as_str();
        let path = env.get("PATH").map(String::as_str);
        let found = match &self.init.resolve_executable {
            Some(resolve) => resolve(name, path),
            None => default_executable(name, path),
        };
        found.unwrap_or_else(|| name.to_owned())
    }

    fn servers(&self) -> Vec<AppToolServer> {
        let Some(schema) = self.request.plan.output_schema.clone() else { return Vec::new() };
        let state = self.state.clone();
        let accept = move |result| {
            state.borrow_mut().submitted.get_or_insert(result);
        };
        vec![create_tool_server(RESULT_SERVER, vec![submit_tool(schema, accept)])]
    }

    fn append(&self) -> Result<Option<String>> {
        let plan = &self.request.plan;
        let submit = plan.output_schema.as_ref().map(|_| render_prompt(&SUBMIT_PROMPT, &[("tool", SUBMIT_TOOL)])).transpose()?;
        let parts: Vec<String> = [plan.append_system_prompt.clone(), submit].into_iter().flatten().filter(|part| !text::trim(part).is_empty()).collect();
        Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
    }

    async fn finish(self, base: Env) -> Result<AgentRunResult> {
        let env = self.environment(&base);
        let executable = self.executable(&env);
        let tools_off = self.request.plan.builtin_tools.as_ref().is_some_and(Vec::is_empty);
        let gate_command = self.init.gate_command.as_ref().and_then(|command| command(&env));
        let wiring = wire_session(SessionWiringInput {
            tools_key: Some(format!("run-{}", self.request.run_id)),
            servers: self.servers(),
            endpoints: Some(self.endpoints.clone()),
            gate_command,
            ..SessionWiringInput::new(
                self.request.run_id.clone(),
                GateEntry::new(move |call| {
                    (tools_off && call.tool_name != SUBMIT_FULL_NAME)
                        .then(|| GateDecision::deny(format!("이 런에서는 {SUBMIT_TOOL} 도구만 씁니다. 다른 도구를 부르지 말고 결과를 제출하십시오.")))
                }),
            )
        });
        let ran = rt::caught(self.converse(env, executable, tools_off, &wiring)).await.flatten();
        wiring.release();
        ran?;
        let RunState { text, submitted, failure, exit_code, stderr } = self.state.take();
        let failure = failure.filter(|_| submitted.is_none());
        let exit_code = match (&failure, exit_code.unwrap_or(TERMINATED_EXIT_CODE)) {
            (None, _) => 0,
            (Some(_), 0) => 1,
            (Some(_), code) => code,
        };
        Ok(AgentRunResult { text, structured: submitted, failure, exit_code, stderr })
    }

    async fn converse(&self, env: Env, executable: String, tools_off: bool, wiring: &SessionWiring) -> Result<()> {
        let plan = &self.request.plan;
        let agent = plan.agent.unwrap_or(LEGACY_AGENT_KIND);
        let spec = AgentSessionSpec {
            env,
            packs: plan.plugin_dirs.clone(),
            additional_directories: plan.add_dirs.clone(),
            mcp_servers: wiring.spec.mcp_servers.clone(),
            gate_command: wiring.spec.gate_command.clone(),
            gate: Some(wiring.spec.gate.clone()),
            system_prompt_append: self.append()?,
            no_builtin_tools: tools_off,
            ..AgentSessionSpec::new(agent, self.cwd(), executable)
        };
        let connection = self.init.connection.as_ref().map(|connect| connect(&spec));
        let session = AgentSession::new(AgentSessionInit {
            preferences: Some(SessionPreferences { mode: None, model: Some(plan.model.clone()), effort: plan.effort.clone() }),
            policy: SessionPolicy {
                permission: Some(Rc::new(|permission| ready(Ok(choose(&permission))))),
                elicitation: Some(Rc::new(|_| ready(Ok(value!({ "action": "decline" }))))),
            },
            claims: Some(SessionClaims::new(|_| Ok(false))),
            connection,
            ..AgentSessionInit::new(format!("run-{}", self.request.run_id), self.init.agents.get(agent)?, spec)
        });
        self.collect(&session);
        session.start().map_err(|error| AgentRunError::launch_failed(&error.message()))?;
        let prompting = session.prompt(PromptInput::text(plan.prompt.clone()));
        let Some(answered) = rt::within((self.request.timeout * 1000.0) as u64, prompting).await else {
            session.terminate_now();
            return Err(AgentRunError::timed_out(self.request.timeout));
        };
        let failure = match answered {
            Ok(result) if result.stop_reason == "end_turn" || self.state.borrow().submitted.is_some() => None,
            Ok(result) => Some(t!("The run ended with {stopReason}.", stopReason = result.stop_reason)),
            Err(error) => Some(connection_error_text(&error)),
        };
        self.state.borrow_mut().failure = failure;
        session.shutdown(SessionClose::default()).await;
        Ok(())
    }

    fn collect(&self, session: &Rc<AgentSession>) {
        let state = self.state.clone();
        session.listen(move |event| match event {
            SessionEvent::Update { update: SessionUpdate::AgentText { text, parent_tool_use_id: None, .. } } => state.borrow_mut().text.push_str(text),
            SessionEvent::Exited { code, stderr_tail } => {
                let mut state = state.borrow_mut();
                state.exit_code = Some(*code);
                state.stderr.clone_from(stderr_tail);
            }
            _ => {}
        });
    }
}
