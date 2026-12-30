mod support;

use std::fs;
use std::path::Path;
use std::rc::Rc;

use agent_agy::{AgyAgentOptions, agy_agent};
use agent_core::{AgentErrorCode, AgentSessionSpec, AgentTurnEvent, PromptInput, SessionOpen, SessionOpened, SubagentDefinition, TurnResult, agent_error_code};
use agent_protocol::{
    AgentKind, CompactionStatus, NoticeSeverity, PermissionDecision, SessionConfigOption, SessionUpdate, SubagentLaunch, ToolCallUpdate, ToolStatus,
};
use agent_session::testing::{FakeAgent, FakeAgentInit, FakeConfigChange, FakeSessionError, until};
use agent_session::{
    AgentSession, AgentSessionInit, AgentVersionStatus, ObservedCompaction, ObservedNotice, ObservedTool, ObservedTurn, PromptOutcome, PromptSettle,
    SessionClaims, SessionEvent, SessionHooks, SessionPolicy, SessionPreferences, TESTED_VERSIONS, TurnOrigin, VersionDrift, observe_session,
};
use indexmap::IndexMap;
use jskit::rt::{self, AbortController, Deferred, ready};
use jskit::{Result, bail, value};
use support::{Seen, claude, event_kind, run};

fn spec() -> AgentSessionSpec {
    AgentSessionSpec::new(AgentKind::Claude, "/tmp/repo", "/bin/claude")
}

struct Live {
    session: Rc<AgentSession>,
    events: Seen<SessionEvent>,
}

impl Live {
    fn kinds(&self) -> Vec<&'static str> {
        self.events.all().iter().map(event_kind).collect()
    }

    fn saw(&self, kind: &str) -> usize {
        self.kinds().iter().filter(|seen| **seen == kind).count()
    }

    async fn ready(&self) {
        until(|| self.session.is_ready()).await.unwrap();
    }
}

fn session(agent: &Rc<FakeAgent>, extra: impl FnOnce(&mut AgentSessionInit)) -> Live {
    let mut init = AgentSessionInit::new("s1", claude(), spec());
    init.connection = Some(agent.clone());
    init.claims = Some(SessionClaims::new(|_| Ok(false)));
    extra(&mut init);
    if let Some(open) = &init.open {
        agent.opening.replace(open.clone());
    }
    let session = AgentSession::new(init);
    let events = Seen::new();
    let seen = events.clone();
    session.listen(move |event| seen.push(event.clone()));
    Live { session, events }
}

fn input(text: &str) -> PromptInput {
    PromptInput::text(text)
}

fn change(config_id: &str, value: &str) -> FakeConfigChange {
    FakeConfigChange { config_id: config_id.into(), value: value.into() }
}

fn permission_ask(id: &str, name: &str) -> serde_json::Value {
    value!({
        "sessionId": "fake-session-1",
        "options": [{ "optionId": "ok", "name": "Allow", "kind": "allow_once" }, { "optionId": "no", "name": "Reject", "kind": "reject_once" }],
        "toolCall": { "toolCallId": id, "name": name },
    })
}

#[test]
fn 띄우고_열고_설정을_맞춘_뒤에야_준비가_된다_뜨기_전에_보낸_글은_뜬_뒤_보낸_차례대로_나간다() {
    run(async {
        let tested = TESTED_VERSIONS[&AgentKind::Claude].clone();
        let agent = FakeAgent::new(FakeAgentInit { open_delay_ms: Some(5), agent_version: Some(tested.clone()), ..Default::default() });
        let live = session(&agent, |init| {
            init.preferences = Some(SessionPreferences { model: Some("haiku".into()), mode: Some("plan".into()), effort: Some("nope".into()) })
        });
        let outcomes = Seen::new();
        let settle = |name: &'static str| {
            let outcomes = outcomes.clone();
            Box::new(move |outcome: PromptOutcome| outcomes.push(format!("{name}:{}", outcome.as_str()))) as PromptSettle
        };
        live.session.start_with(|| live.session.dispatch(input("첫째"), Some(settle("첫째")))).unwrap();
        live.session.dispatch(input("둘째"), Some(settle("둘째")));
        assert!(!live.session.is_ready());
        let opened = live.session.opened().await.unwrap();
        assert_eq!(opened.session_id, "fake-session-1");
        until(|| outcomes.len() == 2).await.unwrap();
        assert_eq!(outcomes.all(), ["첫째:accepted", "둘째:accepted"]);
        assert_eq!(agent.prompts.borrow().iter().map(|prompt| prompt.text.clone()).collect::<Vec<_>>(), ["첫째", "둘째"]);
        assert_eq!(*agent.config_changes.borrow(), [change("model", "haiku"), change("mode", "plan")]);
        assert_eq!(live.session.mode().as_deref(), Some("plan"));
        let order = live.kinds();
        let at = |kind: &str| order.iter().position(|seen| *seen == kind).unwrap();
        assert!(at("opened") < at("ready"));
        assert_eq!(live.saw("turnOpened"), 1);
        assert_eq!(order.last(), Some(&"turnEnded"));
        assert_eq!(live.session.version(), Some(AgentVersionStatus { running: Some(tested.clone()), tested, drift: VersionDrift::Same }));
    });
}

#[test]
fn 저장해_둔_옛_모드_id_는_중립_id_로_맞춰_싣는다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        let live = session(&agent, |init| init.preferences = Some(SessionPreferences { mode: Some("accept-edits".into()), ..Default::default() }));
        live.session.start().unwrap();
        live.ready().await;
        assert_eq!(*agent.config_changes.borrow(), [change("mode", "acceptEdits")]);
    });
}

#[test]
fn 로그인_전이면_그_에이전트의_로그인_안내로_실패를_알리고_기다리던_글을_버린다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit { new_session_error: Some(FakeSessionError { code: -32000, message: "auth".into() }), ..Default::default() });
        let live = session(&agent, |_| {});
        live.session.start().unwrap();
        let failed = live.session.prompt(input("안녕"));
        assert_eq!(agent_error_code(&live.session.opened().await.unwrap_err()), Some(AgentErrorCode::AuthRequired));
        assert_eq!(agent_error_code(&failed.await.unwrap_err()), Some(AgentErrorCode::AuthRequired));
        let failure = live.events.all().into_iter().find_map(|event| match event {
            SessionEvent::Failed { message, .. } => Some(message),
            _ => None,
        });
        assert_eq!(failure, Some(claude().login_hint()));
        assert!(agent.prompts.borrow().is_empty());
    });
}

#[test]
fn 다른_세션이_쥔_세션은_이어_열지_않는다() {
    run(async {
        let claims = SessionClaims::new(|_| Ok(false));
        claims.claim("past", "other").unwrap();
        let live = session(&FakeAgent::new(FakeAgentInit::default()), |init| {
            init.open = Some(SessionOpen::Resume { session_id: "past".into(), replay: true });
            init.claims = Some(claims);
        });
        assert!(live.session.start().unwrap_err().message().contains("다른 곳에서 열려 있습니다"));
    });
}

#[test]
fn 명세가_청한_것을_지키지_못하는_에이전트는_띄우지_않는다_조용히_무시하지_않는다() {
    run(async {
        let definition = agy_agent(AgyAgentOptions { workspace: "/tmp/acme-test-agy-workspace".into(), ..Default::default() });
        let agy_spec = || AgentSessionSpec { agent: AgentKind::Agy, ..spec() };
        let mut init = AgentSessionInit::new("s2", definition.clone(), AgentSessionSpec { isolated: true, ..agy_spec() });
        init.connection = Some(FakeAgent::new(FakeAgentInit::default()));
        init.claims = Some(SessionClaims::new(|_| Ok(false)));
        let thrown = AgentSession::new(init).start().unwrap_err();
        assert_eq!(agent_error_code(&thrown), Some(AgentErrorCode::Unsupported));
        let refused = |spec: AgentSessionSpec| definition.validate(&spec).unwrap_err().message();
        assert!(refused(AgentSessionSpec { no_builtin_tools: true, ..agy_spec() }).contains("관문"));
        definition.validate(&AgentSessionSpec { no_builtin_tools: true, gate_command: Some(Rc::new(|_| "'acme'".into())), ..agy_spec() }).unwrap();
        let reviewer = SubagentDefinition { description: "d".into(), prompt: "p".into(), ..Default::default() };
        assert!(refused(AgentSessionSpec { subagents: Some(IndexMap::from([("reviewer".to_string(), reviewer)])), ..agy_spec() }).contains("하위 에이전트"));
        claude().validate(&AgentSessionSpec { isolated: true, no_builtin_tools: true, thinking_off: true, ..spec() }).unwrap();
    });
}

fn sources(krate: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(krate).join("src");
    let mut text = String::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|extension| extension == "rs") {
            text.push_str(&fs::read_to_string(path).unwrap());
        }
    }
    text
}

#[test]
fn 명세의_모든_칸을_그_에이전트의_드라이버나_세션의_층이_읽는다_화면에_보이는_꼴만_정하는_칸은_앱이_읽는다() {
    let core = sources("agent-core");
    let declared = core.split_once("pub struct AgentSessionSpec {").unwrap().1.split_once("\n}").unwrap().0;
    let host_applied = ["agent", "thinking_display"];
    let fields: Vec<&str> = declared
        .lines()
        .filter_map(|line| line.strip_prefix("    pub ")?.split_once(':').map(|(field, _)| field))
        .filter(|field| !host_applied.contains(field))
        .collect();
    assert!(fields.len() > 15);
    let reads = |text: &str, field: &str| {
        ["spec", "policy"].iter().any(|owner| {
            let wanted = format!("{owner}.{field}");
            text.match_indices(&wanted).any(|(at, _)| {
                let word = |found: Option<char>| found.is_some_and(|found| found.is_alphanumeric() || found == '_');
                !word(text[..at].chars().next_back()) && !word(text[at + wanted.len()..].chars().next())
            })
        })
    };
    let shared = sources("agent-session");
    let mut unread = Vec::new();
    for kind in AgentKind::ALL {
        let driver = sources(&format!("agent-{}", kind.as_str()));
        for field in &fields {
            let same: &[&str] = if ["gate", "gate_command"].contains(field) { &["gate", "gate_command"] } else { std::slice::from_ref(field) };
            if !same.iter().any(|name| reads(&driver, name) || reads(&shared, name)) {
                unread.push(format!("{}.{field}", kind.as_str()));
            }
        }
    }
    assert_eq!(unread, Vec::<String>::new());
}

#[test]
fn 열린_프롬프트가_모두_끝나야_턴이_끝난다_프롬프트마다_제_끝을_받는다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        let release: Deferred<()> = Deferred::new();
        let held = release.clone();
        agent.set_script(move |fake, input| {
            let held = held.clone();
            async move {
                if input.text == "긴 일" {
                    held.wait().await;
                }
                fake.say(&input.session_id, &format!("{} 끝", input.text));
                Ok(None)
            }
        });
        let live = session(&agent, |_| {});
        live.session.start().unwrap();
        live.ready().await;
        let first = live.session.prompt(input("긴 일"));
        let second = live.session.prompt(input("짧은 일"));
        assert_eq!(second.await.unwrap().stop_reason, "end_turn");
        assert!(live.session.turn_active());
        assert_eq!(live.saw("turnEnded"), 0);
        release.resolve(());
        first.await.unwrap();
        assert!(!live.session.turn_active());
        assert_eq!(live.saw("turnEnded"), 1);
        assert_eq!(live.saw("turnOpened"), 1);
    });
}

#[test]
fn 오류로_끝난_프롬프트는_던지고_턴은_실패로_닫힌다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        agent.set_script(|_, _| async { bail!("API 오류") });
        let live = session(&agent, |_| {});
        live.session.start().unwrap();
        assert_eq!(live.session.prompt(input("안녕")).await.unwrap_err().message(), "API 오류");
        assert!(matches!(live.events.last(), Some(SessionEvent::TurnFailed { message }) if message == "API 오류"));
    });
}

#[test]
fn 프롬프트가_패닉해도_턴은_실패로_닫히고_다음_턴이_돈다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        agent.set_script(|_, prompt| {
            assert_ne!(prompt.text, "곧바로", "곧바로 실패");
            async move {
                rt::sleep(1).await;
                assert_ne!(prompt.text, "나중에", "나중에 실패");
                Ok(None)
            }
        });
        let live = session(&agent, |_| {});
        live.session.start().unwrap();
        live.ready().await;
        for failing in ["곧바로", "나중에"] {
            let answered = rt::within(1_000, live.session.prompt(input(failing))).await.expect("답이 와야 한다");
            assert!(answered.unwrap_err().message().contains("실패"));
            assert!(!live.session.turn_active());
        }
        live.session.prompt(input("다음")).await.unwrap();
        assert_eq!((live.saw("turnFailed"), live.saw("turnEnded")), (2, 1));
    });
}

#[test]
fn 에이전트가_스스로_연_턴도_시작과_끝을_알린다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        let live = session(&agent, |_| {});
        live.session.start().unwrap();
        live.ready().await;
        agent.agent_turn(AgentTurnEvent::Began);
        rt::sleep(1).await;
        assert!(live.session.turn_active());
        agent.agent_turn(AgentTurnEvent::Ended { result: TurnResult::stopped("end_turn"), failure: None });
        rt::sleep(1).await;
        assert!(!live.session.turn_active());
        let kinds = live.kinds();
        assert_eq!(kinds[kinds.len() - 3..], ["turnStarted", "turnOpened", "turnEnded"]);
        let events = live.events.all();
        assert!(matches!(events[events.len() - 2], SessionEvent::TurnOpened { origin: TurnOrigin::Agent }));
    });
}

#[test]
fn 프로세스가_나가면_기다리던_요청을_거두고_끝을_알린다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        let live = session(&agent, |_| {});
        live.session.start().unwrap();
        live.ready().await;
        let asked = agent.request("session/request_permission", permission_ask("t1", "Bash"), None);
        until(|| live.saw("permission") == 1).await.unwrap();
        agent.exit(1, "죽었다");
        assert_eq!(asked.await.unwrap(), value!({ "outcome": { "outcome": "cancelled" } }));
        assert!(live.session.has_exited());
        assert!(matches!(live.events.last(), Some(SessionEvent::Exited { code: 1, stderr_tail }) if stderr_tail == "죽었다"));
        live.session.exited.wait().await;
        assert!(live.session.prompt(input("늦은 글")).await.is_err());
    });
}

#[test]
fn 사람_없는_세션은_규칙이_답하고_사건으로_내지_않는다_허용한_도구는_묻지_않는다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        let live = session(&agent, |init| {
            init.spec.allowed_tools = Some(vec!["mcp__result__submit_result".into()]);
            init.policy = SessionPolicy {
                permission: Some(Rc::new(|request| {
                    let option_id = if request.tool_name == "Read" { "ok" } else { "no" };
                    ready(Ok(PermissionDecision::Selected { option_id: option_id.into(), feedback: None }))
                })),
                elicitation: Some(Rc::new(|_| ready(Ok(value!({ "action": "decline" }))))),
            };
        });
        live.session.start().unwrap();
        live.ready().await;
        let ask = |name: &str| agent.request("session/request_permission", permission_ask(name, name), None);
        assert_eq!(ask("Read").await.unwrap(), value!({ "outcome": { "outcome": "selected", "optionId": "ok" } }));
        assert_eq!(ask("Bash").await.unwrap(), value!({ "outcome": { "outcome": "selected", "optionId": "no" } }));
        assert_eq!(ask("mcp__result__submit_result").await.unwrap(), value!({ "outcome": { "outcome": "selected", "optionId": "ok" } }));
        assert_eq!(live.saw("permission"), 0);
    });
}

#[test]
fn 사람에게_물은_요청은_답할_때까지_열려_있고_에이전트가_거두면_거둔_답으로_닫힌다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        let live = session(&agent, |_| {});
        live.session.start().unwrap();
        live.ready().await;
        let first = agent.request("session/request_permission", permission_ask("t1", "Bash"), None);
        until(|| live.saw("permission") == 1).await.unwrap();
        let request_id = live
            .events
            .all()
            .into_iter()
            .find_map(|event| match event {
                SessionEvent::Permission { request_id, .. } => Some(request_id),
                _ => None,
            })
            .unwrap();
        assert!(live.session.respond(&request_id, PermissionDecision::Selected { option_id: "ok".into(), feedback: None }));
        assert_eq!(first.await.unwrap(), value!({ "outcome": { "outcome": "selected", "optionId": "ok" } }));
        assert!(!live.session.respond(&request_id, PermissionDecision::Cancelled));

        let withdrawn = AbortController::new();
        let second = agent.request("session/request_permission", permission_ask("t2", "Bash"), Some(withdrawn.signal.clone()));
        until(|| live.saw("permission") == 2).await.unwrap();
        withdrawn.abort();
        assert_eq!(second.await.unwrap(), value!({ "outcome": { "outcome": "cancelled" } }));
        let answers: Vec<bool> = live
            .events
            .all()
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Answered { withdrawn, .. } => Some(*withdrawn),
                _ => None,
            })
            .collect();
        assert_eq!(answers, [false, true]);
    });
}

struct SeenHooks(Seen<String>);

impl SessionHooks for SeenHooks {
    fn session_started(&self, opened: &SessionOpened) -> Result<()> {
        self.0.push(format!("sessionStarted:{}", opened.session_id));
        Ok(())
    }

    fn session_ended(&self, code: i32, _stderr_tail: &str) -> Result<()> {
        self.0.push(format!("sessionEnded:{code}"));
        Ok(())
    }

    fn turn_started(&self, origin: TurnOrigin) -> Result<()> {
        self.0.push(format!("turnStarted:{}", origin.as_str()));
        Ok(())
    }

    fn turn_ended(&self, turn: ObservedTurn) -> Result<()> {
        self.0.push(format!("turnEnded:{}", turn.stop_reason.or(turn.failure).unwrap()));
        Ok(())
    }

    fn tool_ended(&self, tool: ObservedTool) -> Result<()> {
        self.0.push(format!("toolEnded:{}:{}:{}", tool.name.unwrap(), tool.failed, tool.result.unwrap_or_default()));
        Ok(())
    }

    fn subagent_started(&self, _tool_call_id: &str, launch: &SubagentLaunch) -> Result<()> {
        self.0.push(format!("subagentStarted:{}", launch.kind.as_deref().unwrap()));
        Ok(())
    }

    fn subagent_ended(&self, _tool_call_id: &str, launch: &SubagentLaunch, failed: bool) -> Result<()> {
        self.0.push(format!("subagentEnded:{}:{failed}", launch.task.as_deref().unwrap()));
        Ok(())
    }

    fn compaction(&self, compaction: ObservedCompaction) -> Result<()> {
        self.0.push(format!("compaction:{}", compaction.status.as_str()));
        Ok(())
    }

    fn notice(&self, notice: ObservedNotice) -> Result<()> {
        self.0.push(format!("notice:{}", notice.title));
        Ok(())
    }

    fn config_changed(&self, _options: &[SessionConfigOption]) -> Result<()> {
        bail!("훅의 오류")
    }
}

#[test]
fn 세션_턴_도구_하위_에이전트_물음의_때를_두_에이전트에_같은_모양으로_알린다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        agent.set_script(|fake, input| async move {
            let id = input.session_id;
            fake.update(&id, value!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "name": "Bash", "kind": "execute", "status": "in_progress", "rawInput": { "command": "ls" } }));
            fake.update(
                &id,
                value!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed", "content": [{ "type": "content", "content": { "type": "text", "text": "a.txt" } }] }),
            );
            fake.emit(SessionUpdate::ToolCall {
                created: true,
                update: Box::new(ToolCallUpdate {
                    tool_call_id: "s1".into(),
                    name: Some("Agent".into()),
                    status: Some(ToolStatus::InProgress),
                    subagent: Some(SubagentLaunch { kind: Some("Explore".into()), task: Some("찾기".into()), ..Default::default() }),
                    ..Default::default()
                }),
            });
            fake.emit(SessionUpdate::ToolCall {
                created: false,
                update: Box::new(ToolCallUpdate { tool_call_id: "s1".into(), status: Some(ToolStatus::Failed), ..Default::default() }),
            });
            fake.emit(SessionUpdate::Notice { severity: NoticeSeverity::Warning, title: "재시도".into(), description: None });
            fake.emit(SessionUpdate::Compaction { id: "c1".into(), status: CompactionStatus::Completed, summary: Some("요약".into()), error: None });
            fake.say(&id, "끝");
            Ok(None)
        });
        let live = session(&agent, |_| {});
        let seen = Seen::new();
        let stop = observe_session(&live.session, Rc::new(SeenHooks(seen.clone())));
        live.session.start().unwrap();
        live.session.prompt(input("해 줘")).await.unwrap();
        live.session.set_config("model", "haiku").await.unwrap();
        agent.exit(0, "");
        live.session.exited.wait().await;
        assert_eq!(
            seen.all(),
            [
                "sessionStarted:fake-session-1",
                "turnStarted:prompt",
                "toolEnded:Bash:false:a.txt",
                "subagentStarted:Explore",
                "toolEnded:Agent:true:",
                "subagentEnded:찾기:true",
                "notice:재시도",
                "compaction:completed",
                "turnEnded:end_turn",
                "sessionEnded:0",
            ]
        );
        stop();
    });
}

struct EndedTools(Seen<String>);

impl SessionHooks for EndedTools {
    fn tool_ended(&self, tool: ObservedTool) -> Result<()> {
        self.0.push(tool.tool_call_id);
        Ok(())
    }
}

#[test]
fn 재생한_기록의_호출은_끝을_알리지_않는다() {
    run(async {
        let agent = FakeAgent::new(FakeAgentInit::default());
        agent
            .replay
            .replace(vec![value!({ "sessionUpdate": "tool_call", "toolCallId": "old", "name": "Bash", "kind": "execute", "status": "completed" }).into()]);
        let live = session(&agent, |init| init.open = Some(SessionOpen::Resume { session_id: "past".into(), replay: true }));
        let ended = Seen::new();
        observe_session(&live.session, Rc::new(EndedTools(ended.clone())));
        live.session.start().unwrap();
        live.ready().await;
        assert_eq!(ended.all(), Vec::<String>::new());
    });
}
