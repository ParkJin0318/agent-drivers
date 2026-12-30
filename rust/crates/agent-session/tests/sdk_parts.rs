mod support;

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

use agent_core::{
    AgentConnection, AgentDefinition, AgentErrorCode, AgentExtras, AgentGateDialect, AgentHistory, AgentHookDialect, AgentLaunchCommand, AgentMcp, AgentPlaces,
    AgentSessionSpec, AgentTerminal, AgentTransport, AgentUsage, AppToolServer, GateCall, GateDecision, GateEntry, GateKind, SessionClose, SessionOpen,
    SessionStore, agent_error_code, create_tool_server, tool, tool_text,
};
use agent_protocol::{AgentCapabilities, AgentKind, PlanUsage};
use agent_session::testing::{FakeAgent, FakeAgentInit, McpRequestOptions, mcp_request, until};
use agent_session::{
    AgentRunPlan, AgentRunRequest, AgentRunner, AgentSession, AgentSessionInit, Agents, AskTimeout, BareInput, BareSpec, GateHooks, HeadlessRunner,
    HeadlessRunnerInit, McpHttpEndpoints, SessionClaims, SessionWiringInput, TESTED_VERSIONS, ToolPolicy, VersionDrift, ask_bare, compare_versions,
    mcp_server_of, probe_agent_options, probe_plan_usage, tool_policy_decision, version_section, version_status, wire_session,
};
use jskit::regex::RegexExt;
use jskit::rt::ready;
use jskit::{Result, re, value};
use serde_json::Value;
use support::{Seen, agents, claude, event_kind, gate_answer, korean, matches, run};
use zodlite::Shape;

const BASE: &str = "http://agent-drivers-test.invalid";

fn ping_server() -> AppToolServer {
    create_tool_server("turn", vec![tool("ping", "ping", Shape::new(), |_: Value| async { Ok(tool_text("pong")) })])
}

fn call(tool_name: &str) -> GateCall {
    GateCall { tool_name: tool_name.into(), ..Default::default() }
}

fn command_call(tool_name: &str, command: &str) -> GateCall {
    GateCall { tool_name: tool_name.into(), input: value!({ "command": command }).as_object().cloned().unwrap(), ..Default::default() }
}

fn bare_spec() -> BareSpec {
    BareSpec { cwd: "/tmp".into(), env: Default::default(), executable: "/bin/claude".into() }
}

fn late() -> AskTimeout {
    AskTimeout { ms: 1_000, message: "늦다".into() }
}

#[test]
fn 앱_도구와_관문을_한_열쇠로_걸고_한_번에_거둔다() {
    run(async {
        let endpoints = McpHttpEndpoints::new(|| Some(BASE.into()));
        let gates = GateHooks::new();
        let asked = Seen::new();
        let heard = asked.clone();
        let gate = GateEntry {
            asked: Some(Rc::new(move |_, reason| heard.push(reason.to_string()))),
            ..GateEntry::new(|call| (call.tool_name == "Bash").then(|| GateDecision::ask("발신입니다")))
        };
        let wiring = wire_session(SessionWiringInput {
            servers: vec![ping_server()],
            gate_command: Some(Rc::new(|agent| format!("'/opt/acme' hook --agent {}", agent.as_str()))),
            endpoints: Some(endpoints.clone()),
            gates: Some(gates.clone()),
            ..SessionWiringInput::new("s1", gate)
        });
        assert_eq!(wiring.spec.mcp_servers.iter().map(|server| server.name.as_str()).collect::<Vec<_>>(), ["turn"]);
        assert_eq!(wiring.spec.gate_command.as_ref().unwrap()(AgentKind::Agy), "'/opt/acme' hook --agent agy");
        assert_eq!((wiring.spec.gate)(&command_call("Bash", "gh pr comment")), Some(GateDecision::ask("발신입니다")));
        let answered = gate_answer(&gates, "s1", AgentKind::Claude, value!({ "tool_name": "Bash", "tool_input": { "command": "gh pr comment" } }));
        assert!(matches(&answered, &value!({ "hookSpecificOutput": { "permissionDecision": "ask" } })), "{answered}");
        assert_eq!(asked.all(), ["발신입니다", "발신입니다"]);
        let options = McpRequestOptions { endpoints: Some(endpoints), ..Default::default() };
        let ping = |id: i64| value!({ "jsonrpc": "2.0", "id": id, "method": "ping" });
        assert_eq!(mcp_request(&wiring.spec.mcp_servers[0], &ping(1), options.clone()).await.unwrap().status, 200);
        wiring.release();
        wiring.release();
        assert_eq!(mcp_request(&wiring.spec.mcp_servers[0], &ping(2), options).await.unwrap().status, 404);
        assert!(gate_answer(&gates, "s1", AgentKind::Claude, value!({ "tool_name": "Bash" })).to_string().contains("찾지 못해"));
    });
}

#[test]
fn 명세의_도구_정책은_관문의_판정보다_먼저_막는다_실행_인자로_도구를_빼지_못하는_에이전트도_같은_답을_받는다() {
    korean();
    let wiring = wire_session(SessionWiringInput {
        tools: Some(ToolPolicy { denied_tools: vec!["mcp__linear__create_issue".into()], no_builtin_tools: true }),
        endpoints: Some(McpHttpEndpoints::new(|| None)),
        gates: Some(GateHooks::new()),
        ..SessionWiringInput::new("s2", GateEntry::new(|_| None))
    });
    let judged = |tool_name: &str| (wiring.spec.gate)(&call(tool_name)).map(|decision| decision.kind);
    assert_eq!(judged("Bash"), Some(GateKind::Deny));
    assert_eq!(judged("mcp__linear__create_issue"), Some(GateKind::Deny));
    assert_eq!(judged("mcp__result__submit_result"), None);
    assert!(wiring.spec.gate_command.is_none());
    assert_eq!(tool_policy_decision(&ToolPolicy::default(), "Bash"), None);
    wiring.release();
}

#[test]
fn 세션에_실은_앱_서버의_스위치_꺼_둔_서버의_호출은_관문이_먼저_거절하고_켜면_다시_지나간다() {
    run(async {
        let gates = GateHooks::new();
        let judged = Seen::new();
        let heard = judged.clone();
        let endpoints = McpHttpEndpoints::new(|| Some(BASE.into()));
        let wiring = wire_session(SessionWiringInput {
            servers: vec![ping_server()],
            endpoints: Some(endpoints.clone()),
            gates: Some(gates.clone()),
            ..SessionWiringInput::new(
                "s4",
                GateEntry::new(move |call| {
                    heard.push(call.tool_name.clone());
                    None
                }),
            )
        });
        let gate = |tool_name: &str| (wiring.spec.gate)(&call(tool_name));
        assert_eq!(wiring.servers.names(), ["turn"]);
        assert!(wiring.servers.enabled("turn"));
        assert!(!wiring.servers.reached("turn"));
        let initialize = value!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
        mcp_request(&wiring.spec.mcp_servers[0], &initialize, McpRequestOptions { endpoints: Some(endpoints), ..Default::default() }).await.unwrap();
        assert!(wiring.servers.reached("turn"));
        assert_eq!(gate("mcp__turn__ping"), None);
        assert!(wiring.servers.set("turn", false));
        assert!(!wiring.servers.enabled("turn"));
        let denied = gate("mcp__turn__ping").unwrap();
        assert_eq!(denied.kind, GateKind::Deny);
        assert!(denied.reason.contains("꺼져 있습니다"), "{}", denied.reason);
        let answered = gate_answer(&gates, "s4", AgentKind::Agy, value!({ "toolCall": { "name": "mcp_turn_ping", "args": {} } }));
        assert!(answered.to_string().contains("꺼져 있습니다"), "{answered}");
        assert_eq!(judged.all(), ["mcp__turn__ping"]);
        assert_eq!(gate("mcp__linear__create_issue"), None);
        assert_eq!(gate("Bash"), None);
        assert!(wiring.servers.set("turn", true));
        assert_eq!(gate("mcp__turn__ping"), None);
        assert!(!wiring.servers.set("linear", false));
        assert_eq!(mcp_server_of("mcp__my_server__do_it").as_deref(), Some("my_server"));
        assert_eq!(mcp_server_of("Bash"), None);
        wiring.release();
    });
}

#[test]
fn 훅_입력에_모드를_싣지_않는_에이전트의_호출에는_세션의_지금_모드를_채운다_권한_건너뛰기에서는_브라우저_도구도_묻지_않는다() {
    korean();
    let gates = GateHooks::new();
    let mode = Rc::new(RefCell::new("default".to_string()));
    let seen = Seen::new();
    let (heard, now) = (seen.clone(), mode.clone());
    let _entry = gates.register(
        "s3",
        GateEntry {
            mode: Some(Rc::new(move || Some(now.borrow().clone()))),
            ..GateEntry::new(move |call| {
                heard.push(call.mode.clone());
                None
            })
        },
    );
    gates.judge("s3", &call("Bash"));
    gates.judge("s3", &GateCall { mode: Some("plan".into()), ..call("Bash") });
    assert_eq!(seen.all(), [Some("default".to_string()), Some("plan".to_string())]);
    assert_eq!(gates.judge("s3", &call("AgyBrowser")).map(|decision| decision.kind), Some(GateKind::Ask));
    mode.replace("bypassPermissions".into());
    assert_eq!(gates.judge("s3", &call("AgyBrowser")), None);
}

#[test]
fn 판정해_끼어들지_않은_호출만_통과로_알린다_묻기_거절_던진_판정_읽지_못한_입력은_알리지_않는다() {
    korean();
    let gates = GateHooks::new();
    let passed = Seen::new();
    let heard = passed.clone();
    let _entry = gates.register(
        "s4",
        GateEntry {
            passed: Some(Rc::new(move |call| heard.push(call.tool_name.clone()))),
            ..GateEntry::new(|call| match call.tool_name.as_str() {
                "throws" => panic!("고장"),
                "ask" => Some(GateDecision::ask("까닭")),
                "deny" => Some(GateDecision { kind: GateKind::Deny, reason: "까닭".into() }),
                _ => None,
            })
        },
    );
    for tool_name in ["Bash", "ask", "deny", "throws"] {
        gates.judge("s4", &call(tool_name));
    }
    gate_answer(&gates, "s4", AgentKind::Agy, value!({ "hookEventName": "PreToolUse" }));
    gate_answer(&gates, "s4", AgentKind::Agy, value!({ "hookEventName": "PreToolUse", "toolCall": { "name": "write_file", "args": {} } }));
    assert_eq!(passed.all(), ["Bash", "write_file"]);
}

#[test]
fn 훅_팩_도구_없이_띄워_묻고_내린다() {
    run(async {
        let fake = FakeAgent::new(FakeAgentInit::default());
        let specs = Seen::new();
        let (seen, given) = (specs.clone(), fake.clone());
        let input = BareInput {
            definition: claude(),
            spec: bare_spec(),
            connection: Some(Rc::new(move |bare: &AgentSessionSpec, _: &SessionOpen| {
                seen.push(bare.clone());
                given.clone() as Rc<dyn AgentConnection>
            })),
            timeout_ms: None,
        };
        let answer = ask_bare(input, |connection| connection.options(), late()).await.unwrap();
        assert!(!answer.modes.is_empty());
        let spec = &specs.all()[0];
        assert!(spec.bare && spec.packs.is_empty() && spec.mcp_servers.is_empty());
        assert_eq!(spec.agent, AgentKind::Claude);
        assert!(!fake.is_running());
    });
}

#[test]
fn 시한을_넘기면_그_갈래의_오류로_던지고_프로세스를_내린다() {
    run(async {
        let fake = FakeAgent::new(FakeAgentInit::default());
        let given = fake.clone();
        let input = BareInput { definition: claude(), spec: bare_spec(), connection: Some(Rc::new(move |_, _| given.clone())), timeout_ms: Some(20) };
        let failure = ask_bare(input, |_| Box::pin(std::future::pending::<Result<()>>()), late()).await.unwrap_err();
        assert_eq!(agent_error_code(&failure), Some(AgentErrorCode::Timeout));
        assert!(!fake.is_running());
    });
}

#[test]
fn 띄우는_자리는_세션의_코어다_세션을_열지_않고_묻고_한_번_띄운_세션에는_다시_묻지_못한다() {
    run(async {
        let fake = FakeAgent::new(FakeAgentInit::default());
        let session = AgentSession::new(AgentSessionInit {
            connection: Some(fake.clone()),
            claims: Some(SessionClaims::new(|_| Ok(false))),
            ..AgentSessionInit::new("ask-1", claude(), AgentSessionSpec { bare: true, ..AgentSessionSpec::new(AgentKind::Claude, "/tmp", "/bin/claude") })
        });
        let events = Seen::new();
        let heard = events.clone();
        session.listen(move |event| heard.push(event_kind(event)));
        let options = session.ask(|connection| connection.options(), late()).await.unwrap();
        assert!(!options.modes.is_empty());
        assert!(!events.all().contains(&"opened"));
        assert_eq!(session.session_id(), None);
        assert!(fake.opens.borrow().is_empty());
        assert!(!fake.is_running());
        let again = session.ask(|_| ready(Ok(1)), AskTimeout { ms: 100, message: "늦다".into() }).await.unwrap_err();
        assert_eq!(agent_error_code(&again), Some(AgentErrorCode::Busy));
    });
}

#[test]
fn 검증한_판은_조사표의_것이고_도는_판과_견줘_같은지_새것인지_옛것인지_가른다() {
    let tested = |agent: AgentKind| TESTED_VERSIONS[&agent].as_str();
    assert_eq!(compare_versions("2.1.332", "2.1.332"), Some(Ordering::Equal));
    assert_eq!(compare_versions("2.2.0", "2.1.999"), Some(Ordering::Greater));
    assert_eq!(compare_versions("1.5.9", "1.5.17"), Some(Ordering::Less));
    assert_eq!(compare_versions("알 수 없음", "1.0.0"), None);
    assert!(re!(r"^\d+\.\d+\.\d+$").test(tested(AgentKind::Claude)));
    assert!(re!(r"^\d+\.\d+\.\d+$").test(tested(AgentKind::Agy)));
    assert_eq!(version_status(AgentKind::Claude, Some(tested(AgentKind::Claude))).drift, VersionDrift::Same);
    assert_eq!(
        value!(version_status(AgentKind::Claude, Some("99.0.0"))),
        value!({ "running": "99.0.0", "tested": tested(AgentKind::Claude), "drift": "newer" })
    );
    assert_eq!(version_status(AgentKind::Agy, Some("0.0.1")).drift, VersionDrift::Older);
    assert_eq!(value!(version_status(AgentKind::Agy, None)), value!({ "tested": tested(AgentKind::Agy), "drift": "unknown" }));
}

#[test]
fn 로컬_모델의_검증한_판은_드라이버가_적어_둔_판이다() {
    assert_eq!(TESTED_VERSIONS[&AgentKind::Local], agent_local::LOCAL_TESTED_BUILD);
}

#[test]
fn 판이_다르면_그_뜻을_한_줄_더_단다() {
    korean();
    let titles =
        |agent: AgentKind, running: &str| version_section(&version_status(agent, Some(running))).rows.into_iter().map(|row| row.title).collect::<Vec<_>>();
    assert_eq!(titles(AgentKind::Claude, &TESTED_VERSIONS[&AgentKind::Claude]), ["도는 판", "검증한 판"]);
    assert_eq!(titles(AgentKind::Claude, "99.0.0").last().unwrap(), "검증한 판보다 새 판입니다");
    assert_eq!(titles(AgentKind::Agy, "0.0.1").last().unwrap(), "검증한 판보다 옛 판입니다");
}

struct Spy {
    claude: Rc<dyn AgentDefinition>,
    built: Cell<usize>,
    started: Rc<Cell<usize>>,
}

impl AgentDefinition for Spy {
    fn kind(&self) -> AgentKind {
        self.claude.kind()
    }

    fn label(&self) -> String {
        self.claude.label()
    }

    fn capabilities(&self) -> AgentCapabilities {
        self.claude.capabilities()
    }

    fn gate(&self) -> &dyn AgentGateDialect {
        self.claude.gate()
    }

    fn login_hint(&self) -> String {
        self.claude.login_hint()
    }

    fn validate(&self, spec: &AgentSessionSpec) -> Result<()> {
        self.claude.validate(spec)
    }

    fn command(&self, spec: &AgentSessionSpec) -> Result<AgentLaunchCommand> {
        self.claude.command(spec)
    }

    fn connect(&self, spec: AgentSessionSpec, _: SessionOpen, _: Option<Rc<dyn AgentTransport>>) -> Result<Rc<dyn AgentConnection>> {
        self.built.set(self.built.get() + 1);
        let agent = FakeAgent::new(FakeAgentInit { spec: Some(spec), ..Default::default() });
        agent.set_script(|fake, input| async move {
            fake.say(&input.session_id, "답");
            Ok(None)
        });
        let started = self.started.clone();
        agent.on_start.replace(Some(Rc::new(move || {
            started.set(started.get() + 1);
            Ok(())
        })));
        agent.plan_usage.replace(Some(Ok(PlanUsage::default())));
        Ok(agent)
    }

    fn places(&self) -> &dyn AgentPlaces {
        self.claude.places()
    }

    fn mcp(&self) -> &dyn AgentMcp {
        self.claude.mcp()
    }

    fn history(&self) -> Option<&dyn AgentHistory> {
        self.claude.history()
    }

    fn sessions(&self, home: &str) -> Rc<dyn SessionStore> {
        self.claude.sessions(home)
    }

    fn usage(&self) -> Option<&dyn AgentUsage> {
        self.claude.usage()
    }

    fn extras(&self) -> Option<&dyn AgentExtras> {
        self.claude.extras()
    }

    fn hooks(&self) -> Option<&dyn AgentHookDialect> {
        self.claude.hooks()
    }

    fn terminal(&self) -> Option<&dyn AgentTerminal> {
        self.claude.terminal()
    }
}

#[test]
fn 세션_사람_없는_런_세션_없이_묻는_두_길이_모두_세션의_코어_한_자리에서_연결을_짓고_띄운다() {
    run(async {
        let started = Rc::new(Cell::new(0));
        let spy = Rc::new(Spy { claude: agents().get(AgentKind::Claude).unwrap(), built: Cell::new(0), started: started.clone() });
        let session = AgentSession::new(AgentSessionInit {
            claims: Some(SessionClaims::new(|_| Ok(false))),
            ..AgentSessionInit::new("one-place", spy.clone(), AgentSessionSpec::new(AgentKind::Claude, "/tmp/repo", "/bin/claude"))
        });
        session.start().unwrap();
        until(|| session.session_id().is_some() && session.is_ready()).await.unwrap();
        session.close(SessionClose::default()).await;
        assert_eq!((spy.built.get(), started.get()), (1, 1));

        let mut init = HeadlessRunnerInit::new(Agents::new([spy.clone() as Rc<dyn AgentDefinition>]));
        init.endpoints = Some(McpHttpEndpoints::new(|| Some(BASE.into())));
        init.resolve_executable = Some(Rc::new(|_, _| Some("/bin/claude".into())));
        init.environment = Some(Rc::new(|| ready(Ok(Default::default()))));
        let ran = HeadlessRunner::new(init)
            .run(AgentRunRequest {
                run_id: "one-place-run".into(),
                executable: "claude".into(),
                plan: AgentRunPlan { prompt: "요약".into(), model: "haiku".into(), ..Default::default() },
                cwd: None,
                timeout: 5.0,
                environment: None,
            })
            .await
            .unwrap();
        assert_eq!(ran.text, "답");
        assert_eq!((spy.built.get(), started.get()), (2, 2));

        let input = || BareInput { definition: spy.clone(), spec: BareSpec { cwd: "/tmp/repo".into(), ..bare_spec() }, connection: None, timeout_ms: None };
        probe_agent_options(input()).await.unwrap();
        assert_eq!((spy.built.get(), started.get()), (3, 3));
        probe_plan_usage(input()).await.unwrap();
        assert_eq!((spy.built.get(), started.get()), (4, 4));
    });
}
