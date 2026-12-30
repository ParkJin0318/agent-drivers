#[path = "../../agent-agy/tests/support/mod.rs"]
mod agy;
#[path = "../../agent-claude/tests/support/mod.rs"]
mod claude;
#[path = "../../agent-local/tests/support/fake_openai.rs"]
mod openai;

use std::cell::RefCell;
use std::rc::Rc;

use agent_agy::{AgyConnection, AgyConnectionInit};
use agent_drivers::testing::until;
use agent_drivers::{
    AgentConnection, AgentDefinition, AgentKind, AgentLaunchCommand, AgentSession, AgentSessionInit, AgentSessionSpec, AgyAgentOptions, ClaudeAgentOptions,
    LocalAgentOptions, LocalModelServers, LocalModelServersInit, ObservedAnswer, ObservedTool, ObservedTurn, PermissionDecision, PermissionOptionKind,
    PromptInput, SESSION_MODE, SessionClaims, SessionEvent, SessionHooks, SessionOpen, SessionOpened, SessionUpdate, SubagentLaunch, ToolInputFacts,
    TurnOrigin, agy_agent, claude_agent, jget, jstring, local_agent, observe_session,
};
use agy::FakeAgy;
use claude::{FakeClaude, run, stream_text, stream_tool, tool_result};
use jskit::{Result, rt};
use openai::{FakeOpenAI, FakeTurn};
use serde_json::{Value, json};

fn shown_command(input: &Value, facts: Option<&ToolInputFacts>) -> Option<String> {
    facts.and_then(|facts| facts.command.clone()).or_else(|| jstring(jget(input, &["command"])))
}

#[derive(Clone)]
enum Step {
    Say(&'static str),
    Shell { id: &'static str, command: &'static str, result: &'static str, ask: bool },
    Subagent { id: &'static str, kind: &'static str, task: &'static str },
}

struct Rig {
    agent: AgentKind,
    definition: Rc<dyn AgentDefinition>,
    connection: Option<Rc<dyn AgentConnection>>,
    script: Box<dyn Fn(Vec<Step>)>,
}

fn spec(agent: AgentKind) -> AgentSessionSpec {
    AgentSessionSpec {
        env: [("HOME".to_owned(), "/tmp/no-home".to_owned())].into_iter().collect(),
        ..AgentSessionSpec::new(agent, "/tmp/repo", format!("/bin/{}", agent.as_str()))
    }
}

async fn play_claude(claude: Rc<FakeClaude>, steps: Vec<Step>) {
    for (index, step) in steps.into_iter().enumerate() {
        let message = format!("msg_{index}");
        match step {
            Step::Say(text) => stream_text(&claude, &message, text, None),
            Step::Shell { id, command, result, ask } => {
                stream_tool(&claude, &message, id, "Bash", json!({ "command": command }));
                if ask {
                    claude.ask(json!({ "subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": id, "input": { "command": command } })).await;
                }
                tool_result(&claude, id, result, json!({}));
            }
            Step::Subagent { id, kind, task } => {
                let input = json!({ "subagent_type": kind, "description": task, "prompt": task });
                claude.emit(json!({
                    "type": "assistant", "parent_tool_use_id": null,
                    "message": { "id": message, "content": [{ "type": "tool_use", "id": id, "name": "Agent", "input": input }] },
                }));
                tool_result(&claude, id, "끝", json!({}));
            }
        }
    }
    claude.result(json!({}));
}

fn claude_rig() -> Rig {
    let fake = FakeClaude::new();
    let definition = claude_agent(ClaudeAgentOptions::default());
    let connection = definition.connect(spec(AgentKind::Claude), SessionOpen::New, Some(fake.clone())).unwrap();
    let script = move |steps: Vec<Step>| fake.script_with(move |claude, _| play_claude(claude, steps.clone()));
    Rig { agent: AgentKind::Claude, definition, connection: Some(connection), script: Box::new(script) }
}

async fn play_agy(wire: Rc<FakeAgy>, session: String, steps: Vec<Step>) -> Result<Option<String>> {
    for step in steps {
        match step {
            Step::Say(text) => wire.say(&session, text),
            Step::Shell { id, command, result, ask } => {
                let call = json!({ "toolCallId": id, "name": "run_command", "kind": "execute", "rawInput": { "CommandLine": command } });
                let mut started = json!({ "sessionUpdate": "tool_call", "status": "in_progress" });
                started.as_object_mut().unwrap().extend(call.as_object().unwrap().clone());
                wire.update(&session, started);
                if ask {
                    let options =
                        json!([{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }, { "optionId": "deny", "name": "Deny", "kind": "reject_once" }]);
                    wire.request("session/request_permission", json!({ "sessionId": session, "options": options, "toolCall": call })).await;
                }
                let content = json!([{ "type": "content", "content": { "type": "text", "text": result } }]);
                wire.update(&session, json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed", "content": content }));
            }
            Step::Subagent { id, kind, task } => {
                let input = json!({ "TypeName": kind, "Role": task, "Prompt": task });
                wire.update(
                    &session,
                    json!({ "sessionUpdate": "tool_call", "toolCallId": id, "name": "invoke_subagent", "kind": "other", "status": "in_progress", "rawInput": input }),
                );
                wire.update(&session, json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed" }));
            }
        }
    }
    Ok(None)
}

fn agy_rig() -> Rig {
    let fake = FakeAgy::new(agy::with_modes(agy::modes("default", &["default", "accept-edits", "auto", "plan"])));
    let definition = agy_agent(AgyAgentOptions { workspace: "/tmp/acme-conformance-agy".to_owned(), ..AgyAgentOptions::default() });
    let command = AgentLaunchCommand { argv: vec!["/bin/agy".to_owned(), "acp".to_owned()], cwd: "/tmp/repo".to_owned(), ..AgentLaunchCommand::default() };
    let mut init = AgyConnectionInit::new(spec(AgentKind::Agy), SessionOpen::New, command);
    init.transport = Some(fake.clone());
    let script = move |steps: Vec<Step>| fake.script(move |wire, turn| play_agy(wire, turn.session_id, steps.clone()));
    Rig { agent: AgentKind::Agy, definition, connection: Some(AgyConnection::new(init)), script: Box::new(script) }
}

fn local_rig() -> Rig {
    let fake = FakeOpenAI::new();
    let base = fake.base.clone();
    let definition = local_agent(LocalAgentOptions {
        data_directory: "/tmp/acme-conformance-local".to_owned(),
        endpoint: Some(Rc::new(move || Some(base.clone()))),
        fetcher: Some(fake.fetcher()),
        servers: Some(LocalModelServers::new(LocalModelServersInit::default())),
    });
    let script = move |steps: Vec<Step>| {
        let said = steps.iter().map(|step| match step {
            Step::Say(text) => *text,
            _ => panic!("로컬 드라이버는 도구를 정말로 실행하므로 이 대본은 local_connection.rs 에서 본다"),
        });
        fake.script(vec![FakeTurn::text(&said.collect::<String>())]);
    };
    Rig { agent: AgentKind::Local, definition, connection: None, script: Box::new(script) }
}

const RIGS: [fn() -> Rig; 3] = [claude_rig, agy_rig, local_rig];

fn session_of(rig: &Rig, id: &str) -> Rc<AgentSession> {
    AgentSession::new(AgentSessionInit {
        claims: Some(SessionClaims::new(|_| Ok(false))),
        connection: rig.connection.clone(),
        ..AgentSessionInit::new(format!("{id}-{}", rig.agent.as_str()), rig.definition.clone(), spec(rig.agent))
    })
}

type Lines = Rc<RefCell<Vec<String>>>;

struct Observed(Lines);

impl Observed {
    fn push(&self, line: String) -> Result<()> {
        self.0.borrow_mut().push(line);
        Ok(())
    }
}

impl SessionHooks for Observed {
    fn session_started(&self, _: &SessionOpened) -> Result<()> {
        self.push("sessionStarted".to_owned())
    }

    fn turn_started(&self, origin: TurnOrigin) -> Result<()> {
        self.push(format!("turnStarted:{}", origin.as_str()))
    }

    fn turn_ended(&self, turn: ObservedTurn) -> Result<()> {
        self.push(format!("turnEnded:{}", turn.stop_reason.or(turn.failure).unwrap()))
    }

    fn tool_ended(&self, tool: ObservedTool) -> Result<()> {
        self.push(format!("toolEnded:{}:{}:{}", tool.kind.unwrap().as_str(), tool.failed, tool.result.unwrap_or_default()))
    }

    fn subagent_started(&self, _: &str, launch: &SubagentLaunch) -> Result<()> {
        self.push(format!("subagentStarted:{}:{}", launch.kind.as_deref().unwrap(), launch.task.as_deref().unwrap()))
    }

    fn subagent_ended(&self, _: &str, _: &SubagentLaunch, failed: bool) -> Result<()> {
        self.push(format!("subagentEnded:{failed}"))
    }

    fn answered(&self, answer: ObservedAnswer) -> Result<()> {
        self.push(format!("answered:{}:{}", answer.kind.as_str(), answer.withdrawn))
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Trace {
    lines: Vec<String>,
    text: String,
    stop_reason: String,
}

impl Trace {
    fn subagents(&self) -> Vec<&String> {
        self.lines.iter().filter(|line| line.starts_with("subagent")).collect()
    }
}

async fn trace(rig: Rig, steps: Vec<Step>) -> Trace {
    let session = session_of(&rig, "conformance");
    let lines: Lines = Rc::default();
    let text: Rc<RefCell<String>> = Rc::default();
    let (weak, heard, said, definition) = (Rc::downgrade(&session), lines.clone(), text.clone(), rig.definition.clone());
    let _listening = session.listen(move |event| match event {
        SessionEvent::Update { update: SessionUpdate::AgentText { text, parent_tool_use_id: None, .. } } => said.borrow_mut().push_str(text),
        SessionEvent::Update { update: SessionUpdate::ToolCall { update, .. } } => {
            let shown = update.raw_input.as_ref().and_then(|input| shown_command(input, update.facts.as_ref())).map(|shown| format!("shown:{shown}"));
            if let Some(shown) = shown.filter(|shown| !heard.borrow().contains(shown)) {
                heard.borrow_mut().push(shown);
            }
        }
        SessionEvent::Permission { request_id, request } => {
            let command = definition.gate().command(&request.input);
            assert_eq!(shown_command(&request.input, request.facts.as_ref()), command);
            let mut kinds: Vec<&str> = request.options.iter().map(|option| option.kind.as_str()).collect();
            kinds.sort_unstable();
            heard.borrow_mut().push(format!("asked:{}:{}:{}", request.kind.unwrap().as_str(), command.unwrap(), kinds.join("+")));
            let option = request.options.iter().find(|option| option.kind == PermissionOptionKind::AllowOnce).unwrap();
            weak.upgrade().unwrap().respond(request_id, PermissionDecision::Selected { option_id: option.option_id.clone(), feedback: None });
        }
        _ => {}
    });
    let _observing = observe_session(&session, Rc::new(Observed(lines.clone())));
    (rig.script)(steps);
    session.start().unwrap();
    let result = session.prompt(PromptInput::text("해 줘")).await.unwrap();
    until(|| !session.turn_active()).await.unwrap();
    session.terminate_now();
    Trace { lines: lines.take(), text: text.take(), stop_reason: result.stop_reason }
}

async fn both(steps: Vec<Step>) -> (Trace, Trace) {
    let claude = rt::start(trace(claude_rig(), steps.clone()));
    let agy = trace(agy_rig(), steps).await;
    (claude.wait().await, agy)
}

mod 적합성_드라이버들이_같은_면을_낸다 {
    use super::*;

    #[test]
    fn 글로만_답하는_턴() {
        run(async {
            let steps = vec![Step::Say("안녕"), Step::Say("하세요")];
            let expected = Trace {
                lines: ["sessionStarted", "turnStarted:prompt", "turnEnded:end_turn"].map(str::to_owned).to_vec(),
                text: "안녕하세요".to_owned(),
                stop_reason: "end_turn".to_owned(),
            };
            let (claude, agy) = both(steps.clone()).await;
            assert_eq!(claude, expected);
            assert_eq!(agy, expected);
            assert_eq!(trace(local_rig(), steps).await, expected);
        });
    }

    #[test]
    fn 권한을_묻는_셸_명령_묻는_모양과_답_도구의_끝이_같다() {
        run(async {
            let shell = Step::Shell { id: "call-1", command: "npm test", result: "3 passed", ask: true };
            let (claude, agy) = both(vec![shell, Step::Say("통과했습니다")]).await;
            assert_eq!(
                claude.lines,
                [
                    "sessionStarted",
                    "turnStarted:prompt",
                    "shown:npm test",
                    "asked:execute:npm test:allow_once+reject_once",
                    "answered:permission:false",
                    "toolEnded:execute:false:3 passed",
                    "turnEnded:end_turn",
                ]
            );
            assert_eq!(agy.lines, claude.lines);
            assert_eq!(agy.text, claude.text);
        });
    }

    #[test]
    fn 하위_에이전트를_띄우는_호출_도구의_이름이_달라도_같은_표식으로_선다() {
        run(async {
            let launch = Step::Subagent { id: "call-2", kind: "Explore", task: "정렬이 정해지는 곳 찾기" };
            let (claude, agy) = both(vec![launch, Step::Say("찾았습니다")]).await;
            assert_eq!(claude.subagents(), ["subagentStarted:Explore:정렬이 정해지는 곳 찾기", "subagentEnded:false"]);
            assert_eq!(agy.subagents(), claude.subagents());
        });
    }

    #[test]
    fn 모드의_어휘_같은_뜻의_모드는_같은_id_로_서고_같은_id_로_바꾼다() {
        run(async {
            for make in RIGS {
                let rig = make();
                let agent = rig.agent;
                let session = session_of(&rig, "modes");
                session.start().unwrap();
                session.opened().await.unwrap();
                until(|| session.is_ready()).await.unwrap();
                let ids: Vec<String> = session.modes().into_iter().map(|mode| mode.id).collect();
                for mode in [SESSION_MODE.default, SESSION_MODE.accept_edits, SESSION_MODE.plan, SESSION_MODE.bypass] {
                    assert!(ids.iter().any(|id| id == mode), "{agent}: {mode}");
                }
                assert_eq!(session.mode().as_deref(), Some(SESSION_MODE.default), "{agent}");
                session.set_config("mode", SESSION_MODE.accept_edits).await.unwrap();
                assert_eq!(session.mode().as_deref(), Some(SESSION_MODE.accept_edits), "{agent}");
                session.terminate_now();
            }
        });
    }
}
