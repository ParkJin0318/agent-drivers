mod support;

use std::cell::RefCell;
use std::rc::Rc;

use agent_agy::{AgyAgentOptions, AgyConnection, AgyConnectionInit, agy_agent};
use agent_core::{AgentConnection, AgentDefinition, AgentLaunchCommand, PromptInput, SessionOpen, SessionOpened};
use agent_protocol::{PermissionDecision, PermissionOptionKind, SESSION_MODE, SessionUpdate, SubagentLaunch, ToolInputFacts, jget, jstring};
use agent_session::{
    AgentSession, AgentSessionInit, ObservedAnswer, ObservedTool, ObservedTurn, SessionClaims, SessionEvent, SessionHooks, TurnOrigin, observe_session,
};
use jskit::Result;
use serde_json::{Value, json};
use support::{FakeAgy, base_spec, modes, run, until, with_modes};

#[derive(Clone)]
enum Step {
    Say(&'static str),
    Shell { id: &'static str, command: &'static str, result: &'static str, ask: bool },
    Subagent { id: &'static str, kind: &'static str, task: &'static str },
}

fn shown_command(input: &Value, facts: Option<&ToolInputFacts>) -> Option<String> {
    facts.and_then(|facts| facts.command.clone()).or_else(|| jstring(jget(input, &["command"])))
}

struct Rig {
    definition: Rc<dyn AgentDefinition>,
    connection: Rc<dyn AgentConnection>,
    fake: Rc<FakeAgy>,
}

fn agy_rig() -> Rig {
    let fake = FakeAgy::new(with_modes(modes("default", &["default", "accept-edits", "auto", "plan"])));
    let definition = agy_agent(AgyAgentOptions { workspace: "/tmp/acme-conformance-agy".to_owned(), ..AgyAgentOptions::default() });
    let command = AgentLaunchCommand { argv: vec!["/bin/agy".to_owned(), "acp".to_owned()], cwd: "/tmp/repo".to_owned(), ..AgentLaunchCommand::default() };
    let mut init = AgyConnectionInit::new(base_spec(), SessionOpen::New, command);
    init.subagent_sessions = Rc::new(|_| Vec::new());
    init.transport = Some(fake.clone());
    Rig { definition, connection: AgyConnection::new(init), fake }
}

fn play(rig: &Rig, steps: Vec<Step>) {
    rig.fake.script(move |wire, turn| {
        let steps = steps.clone();
        async move {
            let session = turn.session_id;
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
                        wire.update(
                            &session,
                            json!({
                                "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed",
                                "content": [{ "type": "content", "content": { "type": "text", "text": result } }],
                            }),
                        );
                    }
                    Step::Subagent { id, kind, task } => {
                        wire.update(
                            &session,
                            json!({
                                "sessionUpdate": "tool_call", "toolCallId": id, "name": "invoke_subagent", "kind": "other", "status": "in_progress",
                                "rawInput": { "TypeName": kind, "Role": task, "Prompt": task },
                            }),
                        );
                        wire.update(&session, json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed" }));
                    }
                }
            }
            Ok(None)
        }
    });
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

struct Trace {
    lines: Vec<String>,
    text: String,
    stop_reason: String,
}

fn session_of(rig: &Rig, id: &str) -> Rc<AgentSession> {
    AgentSession::new(AgentSessionInit {
        claims: Some(SessionClaims::new(|_| Ok(false))),
        connection: Some(rig.connection.clone()),
        ..AgentSessionInit::new(id, rig.definition.clone(), base_spec())
    })
}

async fn trace(steps: Vec<Step>) -> Trace {
    let rig = agy_rig();
    let session = session_of(&rig, "conformance-agy");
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
            kinds.sort();
            heard.borrow_mut().push(format!("asked:{}:{}:{}", request.kind.map_or("undefined", |kind| kind.as_str()), command.unwrap(), kinds.join("+")));
            let option = request.options.iter().find(|option| option.kind == PermissionOptionKind::AllowOnce).unwrap();
            weak.upgrade().unwrap().respond(request_id, PermissionDecision::Selected { option_id: option.option_id.clone(), feedback: None });
        }
        _ => {}
    });
    let _observing = observe_session(&session, Rc::new(Observed(lines.clone())));
    play(&rig, steps);
    session.start().unwrap();
    let result = session.prompt(PromptInput::text("해 줘")).await.unwrap();
    until(|| !session.turn_active()).await;
    session.terminate_now();
    let (lines, text) = (lines.take(), text.take());
    Trace { lines, text, stop_reason: result.stop_reason }
}

mod 적합성_드라이버들이_같은_면을_낸다 {
    use super::*;

    #[test]
    fn 글로만_답하는_턴() {
        run(async {
            let agy = trace(vec![Step::Say("안녕"), Step::Say("하세요")]).await;
            assert_eq!(agy.lines, ["sessionStarted", "turnStarted:prompt", "turnEnded:end_turn"]);
            assert_eq!(agy.text, "안녕하세요");
            assert_eq!(agy.stop_reason, "end_turn");
        });
    }

    #[test]
    fn 권한을_묻는_셸_명령_묻는_모양과_답_도구의_끝이_같다() {
        run(async {
            let agy = trace(vec![Step::Shell { id: "call-1", command: "npm test", result: "3 passed", ask: true }, Step::Say("통과했습니다")]).await;
            assert_eq!(
                agy.lines,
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
            assert_eq!(agy.text, "통과했습니다");
        });
    }

    #[test]
    fn 하위_에이전트를_띄우는_호출_도구의_이름이_달라도_같은_표식으로_선다() {
        run(async {
            let agy = trace(vec![Step::Subagent { id: "call-2", kind: "Explore", task: "정렬이 정해지는 곳 찾기" }, Step::Say("찾았습니다")]).await;
            let marked: Vec<&String> = agy.lines.iter().filter(|line| line.starts_with("subagent")).collect();
            assert_eq!(marked, ["subagentStarted:Explore:정렬이 정해지는 곳 찾기", "subagentEnded:false"]);
        });
    }

    #[test]
    fn 모드의_어휘_같은_뜻의_모드는_같은_id_로_서고_같은_id_로_바꾼다() {
        run(async {
            let rig = agy_rig();
            let session = session_of(&rig, "modes-agy");
            session.start().unwrap();
            session.opened().await.unwrap();
            until(|| session.is_ready()).await;
            let ids: Vec<String> = session.modes().into_iter().map(|mode| mode.id).collect();
            for mode in [SESSION_MODE.default, SESSION_MODE.accept_edits, SESSION_MODE.plan, SESSION_MODE.bypass] {
                assert!(ids.iter().any(|id| id == mode), "{mode}");
            }
            assert_eq!(session.mode().as_deref(), Some(SESSION_MODE.default));
            session.set_config("mode", SESSION_MODE.accept_edits).await.unwrap();
            assert_eq!(session.mode().as_deref(), Some(SESSION_MODE.accept_edits));
            session.terminate_now();
        });
    }
}
