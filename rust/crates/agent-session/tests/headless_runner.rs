mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use agent_core::{AgentConnection, AgentSessionSpec, Env, GateCall, GateKind};
use agent_protocol::AgentKind;
use agent_session::testing::{CalledTool, FakeAgent, FakeAgentInit, FakeConfigChange, FakePromptInput, McpRequestOptions, call_http_tool, mcp_request};
use agent_session::{
    AgentRunError, AgentRunErrorKind, AgentRunPlan, AgentRunRequest, AgentRunner, GateHooks, HeadlessRunner, HeadlessRunnerInit, McpHttpEndpoints,
};
use jskit::rt::ready;
use jskit::{Result, bail, value};
use serde_json::Value;
use support::{Seen, agents, gate_answer, matches, run};

const GATE_ENV: &str = "TEST_SESSION_GATE";
const BASE: &str = "http://agent-drivers-test.invalid";

fn schema() -> Value {
    value!({ "type": "object", "properties": { "title": { "type": "string" }, "points": { "type": "array" } }, "required": ["title"] })
}

fn plan() -> AgentRunPlan {
    AgentRunPlan { prompt: "요약해 주십시오".into(), model: "haiku".into(), ..Default::default() }
}

fn submitting_plan() -> AgentRunPlan {
    AgentRunPlan { output_schema: schema().as_object().cloned(), ..plan() }
}

fn request(run_id: &str, plan: AgentRunPlan) -> AgentRunRequest {
    AgentRunRequest { run_id: run_id.into(), executable: "claude".into(), plan, cwd: Some("/tmp".into()), timeout: 10.0, environment: None }
}

#[derive(Clone)]
struct Launched {
    spec: AgentSessionSpec,
    agent: Rc<FakeAgent>,
}

struct Harness {
    runner: Rc<HeadlessRunner>,
    launched: Seen<Launched>,
    endpoints: Rc<McpHttpEndpoints>,
}

fn endpoints() -> Rc<McpHttpEndpoints> {
    McpHttpEndpoints::new(|| Some(BASE.into()))
}

fn harness<F>(script: impl Fn(Rc<FakeAgent>, FakePromptInput, Launched, Rc<McpHttpEndpoints>) -> F + 'static) -> Harness
where
    F: Future<Output = Result<Option<String>>> + 'static,
{
    let endpoints = endpoints();
    let launched = Seen::new();
    let script = Rc::new(script);
    let mut init = HeadlessRunnerInit::new(agents());
    init.host_environment = Some(Rc::new(|run_id, _| Env::from([(GATE_ENV.to_string(), run_id.to_string())])));
    init.environment = Some(Rc::new(|| ready(Ok(Env::from([("PATH".to_string(), "/login/bin".to_string())])))));
    init.resolve_executable = Some(Rc::new(|name, _| Some(format!("/login/bin/{name}"))));
    init.endpoints = Some(endpoints.clone());
    let (seen, served) = (launched.clone(), endpoints.clone());
    init.connection = Some(Rc::new(move |spec| {
        let agent = FakeAgent::new(FakeAgentInit { spec: Some(spec.clone()), ..Default::default() });
        let (script, served, spec) = (script.clone(), served.clone(), spec.clone());
        seen.push(Launched { spec: spec.clone(), agent: agent.clone() });
        agent.set_script(move |fake, input| script(fake.clone(), input, Launched { spec: spec.clone(), agent: fake }, served.clone()));
        agent
    }));
    Harness { runner: HeadlessRunner::new(init), launched, endpoints }
}

#[test]
fn 제출_도구의_입력이_구조화_결과다_틀린_입력은_고칠_말로_돌려주고_첫_제출만_받는다() {
    run(async {
        let run_id = "run-test-1";
        let replies: Seen<CalledTool> = Seen::new();
        let permissions: Seen<Value> = Seen::new();
        let gate: Seen<Value> = Seen::new();
        let (replied, permitted, gated) = (replies.clone(), permissions.clone(), gate.clone());
        let harness = harness(move |fake, input, launched, endpoints| {
            let (replied, permitted, gated) = (replied.clone(), permitted.clone(), gated.clone());
            async move {
                for (id, name) in [("a", "mcp__result__submit_result"), ("b", "Bash")] {
                    let params = value!({
                        "sessionId": input.session_id,
                        "options": [{ "optionId": "ok", "name": "Allow", "kind": "allow_once" }, { "optionId": "no", "name": "Reject", "kind": "reject_once" }],
                        "toolCall": { "toolCallId": id, "name": name },
                    });
                    permitted.push(fake.request("session/request_permission", params, None).await?);
                }
                let gates = GateHooks::shared();
                gated.push(gate_answer(&gates, run_id, AgentKind::Claude, value!({ "tool_name": "Bash", "tool_input": { "command": "ls" } })));
                gated.push(gate_answer(&gates, run_id, AgentKind::Claude, value!({ "tool_name": "mcp__result__submit_result", "tool_input": {} })));
                let judge = launched.spec.gate.clone().unwrap();
                for name in ["Bash", "mcp__result__submit_result"] {
                    gated.push(value!(judge(&GateCall { tool_name: name.into(), ..Default::default() })));
                }
                let submit = async |args: Value| call_http_tool(launched.spec.mcp_servers.first(), "submit_result", args, Some(endpoints.clone())).await;
                replied.push(submit(value!({ "points": [] })).await?);
                replied.push(submit(value!({ "title": 3 })).await?);
                replied.push(submit(value!({ "title": "결제 회의", "points": ["환불"] })).await?);
                replied.push(submit(value!({ "title": "늦은 제출" })).await?);
                fake.say(&input.session_id, "제출했습니다.");
                Ok(None)
            }
        });
        let asked = AgentRunPlan { builtin_tools: Some(Vec::new()), append_system_prompt: Some("앱과의 계약".into()), ..submitting_plan() };
        let result = harness.runner.run(request(run_id, asked)).await.unwrap();

        assert_eq!(
            value!(result),
            value!({ "text": "제출했습니다.", "structured": { "title": "결제 회의", "points": ["환불"] }, "exitCode": 0, "stderr": "" })
        );
        let replies = replies.all();
        assert_eq!(replies.iter().map(|reply| reply.is_error).collect::<Vec<_>>(), [true, true, false, false]);
        assert_eq!(replies[0].text, "필수 칸이 없습니다: title 고쳐서 다시 제출하십시오.");
        assert_eq!(replies[1].text, "title 는 글이어야 합니다. 고쳐서 다시 제출하십시오.");
        assert_eq!(
            permissions.all(),
            [value!({ "outcome": { "outcome": "selected", "optionId": "ok" } }), value!({ "outcome": { "outcome": "selected", "optionId": "no" } })]
        );
        let gate = gate.all();
        assert_eq!(gate[0]["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(gate[1], value!({}));

        let Launched { spec, agent } = harness.launched.all().remove(0);
        assert_eq!((spec.agent, spec.cwd.as_str(), spec.executable.as_str(), spec.no_builtin_tools), (AgentKind::Claude, "/tmp", "/login/bin/claude", true));
        assert_eq!((spec.env.get("PATH").map(String::as_str), spec.env.get(GATE_ENV).map(String::as_str)), (Some("/login/bin"), Some(run_id)));
        let appended = spec.system_prompt_append.clone().unwrap();
        assert!(appended.starts_with("앱과의 계약\n\n"));
        assert!(appended.contains("call the submit_result tool exactly once"));
        assert_eq!(spec.mcp_servers.iter().map(|server| server.name.as_str()).collect::<Vec<_>>(), ["result"]);
        assert_eq!(gate[2]["kind"], GateKind::Deny.as_str());
        assert_eq!(gate[3], Value::Null);
        assert_eq!(*agent.config_changes.borrow(), [FakeConfigChange { config_id: "model".into(), value: "haiku".into() }]);
        assert_eq!(agent.prompts.borrow().iter().map(|prompt| prompt.text.clone()).collect::<Vec<_>>(), ["요약해 주십시오"]);
        assert!(agent.calls.borrow().contains(&"close".to_string()));

        let ping = value!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        let options = McpRequestOptions { endpoints: Some(harness.endpoints.clone()), ..Default::default() };
        assert_eq!(mcp_request(&spec.mcp_servers[0], &ping, options).await.unwrap().status, 404);
        assert!(gate_answer(&GateHooks::shared(), run_id, AgentKind::Claude, value!({ "tool_name": "Bash" })).to_string().contains("찾지 못해"));
    });
}

#[test]
fn 스키마가_없으면_마지막_답의_글이_결과다_도구도_관문의_제한도_없다() {
    run(async {
        let run_id = "run-test-2";
        let gate = Seen::new();
        let gated = gate.clone();
        let harness = harness(move |fake, input, _, _| {
            gated.push(gate_answer(&GateHooks::shared(), run_id, AgentKind::Claude, value!({ "tool_name": "Bash", "tool_input": { "command": "ls" } })));
            fake.say(&input.session_id, "글로 ");
            fake.say(&input.session_id, "답합니다");
            async { Ok(None) }
        });
        let result = harness.runner.run(request(run_id, AgentRunPlan { model: "sonnet".into(), ..plan() })).await.unwrap();
        assert_eq!(value!(result), value!({ "text": "글로 답합니다", "exitCode": 0, "stderr": "" }));
        let launched = harness.launched.all().remove(0);
        assert!(launched.spec.mcp_servers.is_empty());
        assert_eq!(launched.spec.system_prompt_append, None);
        assert_eq!(gate.all(), [value!({})]);
        assert!(launched.agent.config_changes.borrow().is_empty());
    });
}

#[test]
fn 턴이_오류로_끝나면_실패의_까닭과_0_아닌_종료_코드다() {
    run(async {
        let harness = harness(|_, _, _, _| async { bail!("API 오류") });
        let result = harness.runner.run(request("run-test-3", submitting_plan())).await.unwrap();
        assert_ne!(result.exit_code, 0);
        assert_eq!(result.failure.as_deref(), Some("API 오류"));
        assert_eq!(result.structured, None);
    });
}

#[test]
fn 제출하지_않고_end_turn_밖으로_끝나면_실패다() {
    run(async {
        let harness = harness(|_, _, _, _| async { Ok(Some("max_tokens".to_string())) });
        let result = harness.runner.run(request("run-test-4", submitting_plan())).await.unwrap();
        assert_eq!(result.failure.as_deref(), Some("런이 max_tokens 로 끝났습니다."));
    });
}

#[test]
fn 한도를_넘기면_프로세스를_내리고_timedout_으로_던진다() {
    run(async {
        let harness = harness(|_, _, _, _| std::future::pending::<Result<Option<String>>>());
        let failure = harness.runner.run(AgentRunRequest { timeout: 0.05, ..request("run-test-5", plan()) }).await.unwrap_err();
        assert_eq!(failure.find::<AgentRunError>().unwrap().kind, AgentRunErrorKind::TimedOut);
        assert!(!harness.launched.all()[0].agent.is_running());
    });
}

#[test]
fn 띄우지_못하면_launchfailed_로_던진다() {
    run(async {
        let broken = FakeAgent::new(FakeAgentInit::default());
        broken.on_start.replace(Some(Rc::new(|| bail!("no such file"))));
        let mut init = HeadlessRunnerInit::new(agents());
        init.endpoints = Some(endpoints());
        init.connection = Some(Rc::new(move |_| broken.clone()));
        init.resolve_executable = Some(Rc::new(|_, _| Some("/bin/claude".into())));
        let asked = AgentRunRequest { cwd: None, timeout: 5.0, ..request("run-broken", plan()) };
        let failure = HeadlessRunner::new(init).run(asked).await.unwrap_err();
        let failure = failure.find::<AgentRunError>().unwrap();
        assert_eq!((failure.kind, failure.detail.as_str()), (AgentRunErrorKind::LaunchFailed, "no such file"));
    });
}

#[test]
fn 폴더를_주지_않은_런은_호스트의_기본_폴더에서_돈다_그_폴더가_없으면_임시_폴더다() {
    run(async {
        let specs: Rc<RefCell<Vec<String>>> = Rc::default();
        let runs = Cell::new(0);
        let run_at = async |default_cwd: Option<&str>, cwd: Option<&str>| {
            let seen = specs.clone();
            let mut init = HeadlessRunnerInit::new(agents());
            init.endpoints = Some(endpoints());
            init.resolve_executable = Some(Rc::new(|_, _| Some("/bin/claude".into())));
            init.default_cwd = default_cwd.map(String::from);
            init.connection = Some(Rc::new(move |spec| {
                seen.borrow_mut().push(spec.cwd.clone());
                let agent = FakeAgent::new(FakeAgentInit { spec: Some(spec.clone()), ..Default::default() });
                agent.set_script(|fake, input| async move {
                    fake.say(&input.session_id, "네");
                    Ok(Some("end_turn".to_string()))
                });
                agent
            }));
            runs.set(runs.get() + 1);
            let asked = AgentRunRequest { cwd: cwd.map(String::from), timeout: 5.0, ..request(&format!("cwd-{}", runs.get()), plan()) };
            HeadlessRunner::new(init).run(asked).await.unwrap();
        };
        let temp = std::env::temp_dir().to_string_lossy().trim_end_matches('/').to_string();
        run_at(Some(&temp), None).await;
        run_at(Some("/nonexistent/acme-data"), None).await;
        run_at(None, None).await;
        run_at(Some(&temp), Some("/nonexistent/asked")).await;
        assert_eq!(*specs.borrow(), [temp.as_str(), temp.as_str(), temp.as_str(), "/nonexistent/asked"]);
    });
}

#[test]
fn 결과_봉투의_칸은_정해진_다섯뿐이다() {
    let result = agent_session::AgentRunResult {
        text: "글".into(),
        structured: Some(Default::default()),
        failure: Some("까닭".into()),
        exit_code: 1,
        stderr: "오류".into(),
    };
    let envelope = value!(result);
    assert_eq!(envelope.as_object().unwrap().keys().collect::<Vec<_>>(), ["text", "structured", "failure", "exitCode", "stderr"]);
    assert!(matches(&envelope, &value!({ "exitCode": 1 })));
}
