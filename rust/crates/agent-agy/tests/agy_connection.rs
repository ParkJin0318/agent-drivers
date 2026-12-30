mod support;

use std::cell::{Cell, RefCell};
use std::fs;
use std::rc::Rc;

use agent_agy::{
    AgyAgentOptions, AgyBlanks, AgyConnection, AgyConnectionInit, AgyFlow, AgyFlowOptions, AgyFlowSink, AgyLanguageServer, AgyLanguageServerInit, AgyServer,
    AgyToolResult, EnvelopeReader, FlowReader, FlowServer, agy_agent, agy_plan_usage, agy_result_text, agy_step_result, context_usage_from_flow,
    decode_permission_request, decode_session_update, revert_preview, stdio_prompt_blocks,
};
use agent_core::{
    AgentConnection, AgentErrorCode, AgentLaunchCommand, AgentMcpServer, ForkPoint, NO_SESSION_ABILITIES, PromptFile, PromptInput, SessionAbilities,
    SessionClose, SessionOpen, SteerOutcome, agent_error_code,
};
use agent_protocol::{BackgroundTaskUpdate, ImageAttachment, McpAction, SessionUpdate, config_by_category};
use agent_session::{AgentSession, AgentSessionInit, SessionClaims, SessionEvent};
use futures::StreamExt;
use futures::stream::{self, LocalBoxStream};
use indexmap::IndexMap;
use jskit::rt::{self, AbortController, AbortSignal, Deferred, LocalFuture};
use jskit::{Result, err};
use serde_json::{Value, json};
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type OnDisk = dyn Fn(&str) -> IndexMap<String, AgyToolResult>;

const DISCARD: SessionClose = SessionClose { discard: true };
const CLOSE: SessionClose = SessionClose { discard: false };

fn decoded(update: Value) -> Value {
    value(decode_session_update(Some(&update)))
}

fn asked(params: Value) -> Value {
    value(decode_permission_request(Some(&params)).unwrap())
}

fn mode_ids(modes: &[agent_protocol::SessionMode]) -> Vec<&str> {
    modes.iter().map(|mode| mode.id.as_str()).collect()
}

mod 기동과_재생 {
    use super::*;

    #[test]
    fn 새_세션은_앱_도구를_http_mcp_로_싣고_그_에이전트의_값을_얹는다_서버에_붙지_못하면_그_능력만_꺼진다() {
        run(async {
            let harness = harness(Options {
                spec: Some(spec_with(|spec| {
                    spec.mcp_servers = vec![
                        serde_json::from_value::<AgentMcpServer>(json!({
                            "name": "turn", "url": "http://127.0.0.1:1/mcp/k/turn", "headers": [{ "name": "Authorization", "value": "Bearer t" }],
                        }))
                        .unwrap(),
                    ];
                })),
                session_params: Some(json!({ "_meta": { "antigravity": { "systemPrompt": { "append": "앱의 계약" } } } })),
                ..Options::default()
            });
            let opened = harness.connection.open().await.unwrap();
            assert_eq!(
                harness.fake.session_params.borrow()[0],
                json!({
                    "method": "session/new",
                    "params": {
                        "cwd": "/tmp/repo", "_meta": { "antigravity": { "systemPrompt": { "append": "앱의 계약" } } },
                        "mcpServers": [{ "type": "http", "name": "turn", "url": "http://127.0.0.1:1/mcp/k/turn", "headers": [{ "name": "Authorization", "value": "Bearer t" }] }],
                    },
                })
            );
            assert_eq!(opened.session_id, "fake-session-1");
            let categories: Vec<_> = opened.config_options.iter().flatten().map(|option| option.category.as_deref()).collect();
            assert_eq!(categories, [Some("model"), Some("thought_level"), Some("mode")]);
            assert_eq!(opened.abilities, NO_SESSION_ABILITIES);
            assert!(harness.connection.mcp().is_none());
        });
    }

    #[test]
    fn 이어_열기는_기록을_다시_흘려_받는다_파일_폴더_블록은_칩으로_옮긴다() {
        run(async {
            let harness = harness(Options { open: resume("past", true), ..Options::default() });
            *harness.fake.replay.borrow_mut() = vec![
                json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": "이 파일 봐 줘" } }),
                json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "resource_link", "uri": "file:///w/a%20b.txt", "name": "a b.txt" } }),
                json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "resource_link", "uri": "file:///w/src", "name": "src/" } }),
                json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "name": "mcp_turn_update_plan", "kind": "other", "status": "completed", "rawInput": {} }),
                json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "봤습니다" } }),
            ];
            let opened = harness.connection.open().await.unwrap();
            assert_eq!(opened.session_id, "past");
            has(&harness.fake.session_params.borrow()[0], json!({ "method": "session/load", "params": { "sessionId": "past", "cwd": "/tmp/repo" } }));
            assert_eq!(
                harness.updates(),
                json!([
                    { "kind": "userText", "text": "이 파일 봐 줘" },
                    { "kind": "userFile", "path": "/w/a b.txt", "directory": false },
                    { "kind": "userFile", "path": "/w/src", "directory": true },
                    { "kind": "toolCall", "created": true, "update": { "toolCallId": "t1", "name": "mcp__turn__update_plan", "kind": "other", "status": "completed", "rawInput": {} } },
                    { "kind": "agentText", "text": "봤습니다" },
                ])
            );
            assert_eq!(
                decoded(json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "resource_link", "uri": "https://example.com/x", "name": "x" } })),
                json!({ "kind": "userText", "text": "@x" })
            );
        });
    }

    #[test]
    fn 포장_도구_call_mcp_tool_로_부른_mcp_도구는_포장을_풀어_제_이름과_제_인자로_싣는다_세션이_제_도구_호출로_알아본다() {
        assert_eq!(
            decoded(json!({
                "sessionUpdate": "tool_call", "toolCallId": "w1", "name": "call_mcp_tool", "kind": "execute", "status": "in_progress", "title": "MCP Tool links",
                "rawInput": { "ServerName": "knowledge", "ToolName": "links", "Arguments": {} },
            })),
            json!({
                "kind": "toolCall", "created": true,
                "update": { "toolCallId": "w1", "name": "mcp__knowledge__links", "title": "MCP Tool links", "kind": "other", "status": "in_progress", "rawInput": {} },
            })
        );
        let called = decoded(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "w2", "name": "call_mcp_tool", "kind": "execute",
            "rawInput": { "ServerName": "knowledge", "ToolName": "search", "Arguments": { "query": "벡터" } },
        }));
        has(called, json!({ "kind": "toolCall", "update": { "name": "mcp__knowledge__search", "rawInput": { "query": "벡터" } } }));
        let early = decoded(
            json!({ "sessionUpdate": "tool_call", "toolCallId": "w3", "name": "call_mcp_tool", "kind": "execute", "status": "pending", "title": "MCP Tool" }),
        );
        assert_eq!(early["kind"], "toolCall");
        assert!(early["update"].get("name").is_none());
        let asked = asked(json!({
            "toolCall": { "toolCallId": "w4", "name": "call_mcp_tool", "rawInput": { "ServerName": "knowledge", "ToolName": "links", "Arguments": {} } },
            "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }],
        }));
        has(asked, json!({ "toolUseID": "w4", "toolName": "mcp__knowledge__links", "input": {} }));
    }

    #[test]
    fn 도구_결과의_그림_블록은_갱신의_그림으로_옮긴다() {
        assert_eq!(
            decoded(json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
                "content": [
                    { "type": "content", "content": { "type": "text", "text": "찍었습니다" } },
                    { "type": "content", "content": { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" } },
                ],
            })),
            json!({
                "kind": "toolCall", "created": false,
                "update": { "toolCallId": "t1", "status": "completed", "text": "찍었습니다", "images": [{ "mediaType": "image/png", "data": "iVBORw0KGgo=" }] },
            })
        );
    }

    #[test]
    fn 로그인_전이면_agent_auth_required_를_던진다() {
        run(async {
            let harness = harness(Options {
                stdio: FakeAgyInit { new_session_error: fault(-32000, "Authentication required"), ..FakeAgyInit::default() },
                ..Options::default()
            });
            let error = harness.connection.open().await.unwrap_err();
            assert_eq!(agent_error_code(&error), Some(AgentErrorCode::AuthRequired));
        });
    }

    #[test]
    fn 세션_없이_묻기는_세션을_만들어_답을_읽고_그_세션을_지운_뒤_닫는다_닫기만_하면_빈_대화가_agy_에_남는다() {
        run(async {
            let wire: Rc<RefCell<Option<Rc<FakeAgy>>>> = Rc::default();
            let closed_at_delete: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
            let (seen, noted) = (wire.clone(), closed_at_delete.clone());
            let server = Rc::new(fake_server(json!({})).on("DeleteCascadeTrajectory", move |_| {
                noted.borrow_mut().push(seen.borrow().as_ref().unwrap().closed());
                Ok(json!({}))
            }));
            let harness = harness(Options { stdio: named("probe-1"), spec: Some(spec_with(|spec| spec.bare = true)), ..served(&server) });
            *wire.borrow_mut() = Some(harness.fake.clone());
            let options = harness.connection.options().await.unwrap();
            assert!(mode_ids(&options.modes).contains(&"plan"));
            assert_eq!(harness.fake.session_methods(), ["session/new"]);
            assert_eq!(server.calls(), json!([{ "method": "DeleteCascadeTrajectory", "body": { "cascadeId": "probe-1" } }]));
            assert_eq!(*closed_at_delete.borrow(), [Vec::<String>::new()]);
            assert_eq!(harness.fake.closed(), ["probe-1"]);
            assert!(harness.fake.prompts.borrow().is_empty());
        });
    }

    #[test]
    fn 세션_없이_물은_답은_그_세션을_지우지_못해도_간다_서버에_붙지_못하면_닫기만_한다() {
        run(async {
            let unreachable = Rc::new(fake_server(json!({})).unreachable());
            let apart = harness(Options { stdio: named("probe-1"), ..served(&unreachable) });
            assert!(apart.connection.options().await.unwrap().config_options.iter().any(|option| option.id == "model"));
            assert_eq!(unreachable.calls(), json!([]));
            assert_eq!(apart.fake.closed(), ["probe-1"]);
            let failing = Rc::new(fake_server(json!({})).failing("DeleteCascadeTrajectory", "대화가 없습니다"));
            let refused = harness(Options { stdio: named("probe-2"), ..served(&failing) });
            assert!(refused.connection.options().await.unwrap().config_options.iter().any(|option| option.id == "model"));
            assert_eq!(failing.methods(), ["DeleteCascadeTrajectory"]);
            assert_eq!(refused.fake.closed(), ["probe-2"]);
            let bare = harness(Options { stdio: named("probe-3"), ..Options::default() });
            assert!(mode_ids(&bare.connection.options().await.unwrap().modes).contains(&"plan"));
            assert_eq!(bare.fake.closed(), ["probe-3"]);
        });
    }
}

mod 턴 {
    use super::*;

    #[test]
    fn 사람_턴은_프롬프트_블록으로_간다_그림은_image_파일은_resource_link() {
        let blocks = stdio_prompt_blocks(&PromptInput {
            text: "봐 줘".to_owned(),
            images: vec![ImageAttachment { id: "i".to_owned(), media_type: "image/png".to_owned(), data: vec![1, 2] }],
            files: vec![PromptFile { path: "/tmp/a.ts".to_owned(), directory: false }, PromptFile { path: "/tmp/dir".to_owned(), directory: true }],
            origin: None,
        });
        assert_eq!(
            Value::Array(blocks),
            json!([
                { "type": "image", "mimeType": "image/png", "data": "AQI=" },
                { "type": "text", "text": "봐 줘" },
                { "type": "resource_link", "uri": "file:///tmp/a.ts", "name": "a.ts" },
                { "type": "resource_link", "uri": "file:///tmp/dir", "name": "dir/" },
            ])
        );
    }

    #[test]
    fn 프롬프트의_답이_턴의_끝이다_흐름_권한_질문을_중립_꼴로_옮기고_오류는_그_줄로_던진다() {
        run(async {
            let harness = harness(Options::default());
            let (fake, connection) = (&harness.fake, &harness.connection);
            connection.open().await.unwrap();
            let answers: Rc<RefCell<Vec<Value>>> = Rc::default();
            let heard = answers.clone();
            fake.script(move |wire, turn| {
                let heard = heard.clone();
                async move {
                    let outcome = wire
                        .request(
                            "session/request_permission",
                            json!({
                                "sessionId": turn.session_id, "toolCall": { "toolCallId": "t1", "name": "run_command", "kind": "execute", "rawInput": { "CommandLine": "ls" } },
                                "options": [{ "optionId": "allow-once", "name": "Allow", "kind": "allow_once" }, { "optionId": "reject", "name": "Reject", "kind": "reject_once" }],
                            }),
                        )
                        .await;
                    heard.borrow_mut().push(outcome);
                    let answer = wire
                        .request(
                            "elicitation/create",
                            json!({ "sessionId": turn.session_id, "mode": "form", "message": "색은?", "requestedSchema": { "type": "object", "properties": {} } }),
                        )
                        .await;
                    heard.borrow_mut().push(answer);
                    wire.say(&turn.session_id, "했습니다");
                    Ok(None)
                }
            });
            let result = connection.prompt(say("해 줘")).await.unwrap();
            assert_eq!(value(result), json!({ "stopReason": "end_turn", "usage": { "inputTokens": 10, "outputTokens": 5, "totalTokens": 15 } }));
            has(
                &harness.heard.permissions.borrow()[0],
                json!({ "toolUseID": "t1", "toolName": "run_command", "kind": "execute", "input": { "CommandLine": "ls" } }),
            );
            assert_eq!(answers.borrow()[0], json!({ "outcome": { "outcome": "selected", "optionId": "allow-once" } }));
            assert_eq!(answers.borrow()[1], json!({ "action": "accept", "content": { "color": "blue" } }));
            assert!(harness.has_update(&json!({ "kind": "agentText", "text": "했습니다" })));
            fake.script(|_, _| async { Err(err!("quota exceeded")) });
            fails(connection.prompt(say("또")).await, "quota exceeded");
            assert_eq!(connection.steer(PromptInput::default()).await.unwrap(), SteerOutcome::Idle);
            connection.cancel();
            assert_eq!(fake.cancelled.get(), 1);
        });
    }

    #[test]
    fn 설정은_그_설정으로_설정에_없는_모드는_session_set_mode_로_바꾸고_갱신으로_알린다() {
        run(async {
            let harness = harness(Options { stdio: FakeAgyInit { mode_only: true, ..FakeAgyInit::default() }, ..Options::default() });
            let (fake, connection) = (&harness.fake, &harness.connection);
            connection.open().await.unwrap();
            let options = connection.set_config("model", "haiku").await.unwrap().unwrap();
            assert_eq!(options.iter().find(|option| option.id == "model").unwrap().current_value, "haiku");
            assert_eq!(connection.set_config("mode", "plan").await.unwrap(), None);
            assert_eq!(fake.config_changes(), json!([{ "configId": "model", "value": "haiku" }, { "configId": "mode", "value": "plan" }]));
            let received = fake.received.borrow();
            let methods: Vec<&str> =
                received.iter().filter_map(|message| message["method"].as_str()).filter(|method| method.starts_with("session/set_")).collect();
            assert_eq!(methods, ["session/set_config_option", "session/set_mode"]);
            assert!(harness.has_update(&json!({ "kind": "mode", "modeID": "plan" })));
        });
    }

    #[test]
    fn 하위_대화는_같은_프로세스에서_다시_흘려_받는다_그_갱신은_본_대화에_섞이지_않는다() {
        run(async {
            let harness = harness(Options { children: vec!["child-1".into(), "child-2".into()], ..Options::default() });
            let (fake, connection) = (&harness.fake, &harness.connection);
            connection.open().await.unwrap();
            fake.replays.borrow_mut().extend([
                ("child-1".to_owned(), vec![json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "하위 답" } })]),
                ("child-2".to_owned(), vec![]),
            ]);
            harness.forget_updates();
            assert_eq!(connection.subagents().unwrap().tool(), "invoke_subagent");
            assert_eq!(value(connection.subagents().unwrap().transcripts().await.unwrap()), json!([[{ "kind": "agentText", "text": "하위 답" }], []]));
            assert_eq!(harness.updates(), json!([]));
            let loaded: Vec<Value> = fake.session_params.borrow().iter().skip(1).map(|entry| json!([entry["method"], entry["params"]["sessionId"]])).collect();
            assert_eq!(Value::Array(loaded), json!([["session/load", "child-1"], ["session/load", "child-2"]]));
        });
    }
}

fn steps() -> Value {
    json!({ "steps": [
        { "type": "CORTEX_STEP_TYPE_USER_INPUT" }, { "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE" }, { "type": "CORTEX_STEP_TYPE_CODE_ACTION" },
        { "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE" }, { "type": "CORTEX_STEP_TYPE_USER_INPUT" }, { "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE" },
    ] })
}

fn permission(session_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "toolCall": { "toolCallId": "call-1", "name": "run_command", "kind": "execute", "rawInput": { "CommandLine": "ls" } },
        "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }, { "optionId": "deny", "name": "Deny", "kind": "reject_once" }],
    })
}

fn envelope(message: Value, flags: u8) -> Vec<u8> {
    let text = message.to_string();
    let mut framed = vec![flags];
    framed.extend(u32::try_from(text.len()).unwrap().to_be_bytes());
    framed.extend(text.as_bytes());
    framed
}

mod language_server_로_하는_일 {
    use super::*;

    #[test]
    fn 갈래는_사람_턴의_바로_앞_단계까지_담아_만들고_새_대화를_이어_여는_길로_돌려준다() {
        run(async {
            let server = Rc::new(fake_server(json!({
                "GetCascadeTrajectorySteps": steps(), "ForkConversation": { "newCascadeId": "forked-1", "forkedAtStepIndex": 3 },
            })));
            let harness = harness(served(&server));
            let connection = &harness.connection;
            let opened = connection.open().await.unwrap();
            assert_eq!(
                opened.abilities,
                SessionAbilities {
                    fork: true,
                    mcp_control: true,
                    deny_feedback: true,
                    side_question: true,
                    file_rewind: true,
                    rename: true,
                    ..NO_SESSION_ABILITIES
                }
            );
            assert_eq!(connection.fork(Some(ForkPoint::Turn(1))).await.unwrap(), SessionOpen::Resume { session_id: "forked-1".to_owned(), replay: true });
            assert_eq!(
                server.last(),
                json!({
                    "method": "ForkConversation",
                    "body": { "sourceCascadeId": "fake-session-1", "forkAtStepIndex": 3, "targetForkWorkspace": "FORK_TARGET_CURRENT_WORKSPACE" },
                })
            );
            connection.fork(None).await.unwrap();
            assert_eq!(server.last()["body"]["forkAtStepIndex"], 5);
            fails(connection.fork(Some(ForkPoint::Turn(0))).await, "대화가 없습니다");
            fails(connection.fork(Some(ForkPoint::Turn(9))).await, "찾지 못했습니다");
            fails(connection.fork(Some(ForkPoint::Cursor("u-1".to_owned()))).await, "차례로만");
        });
    }

    #[test]
    fn mcp_서버의_상태를_앱의_꼴로_옮기고_켜고_끄기_다시_잇기를_그_자리에서_한다() {
        run(async {
            let server = Rc::new(fake_server(json!({ "GetMcpServerStates": { "states": [
                { "spec": { "serverName": "knowledge", "command": "acme", "args": ["knowledge", "mcp"] }, "status": "MCP_SERVER_STATUS_READY" },
                { "spec": { "serverName": "linear", "serverUrl": "https://mcp.linear.app" }, "status": "MCP_SERVER_STATUS_ERROR", "error": "401", "authUrl": "https://linear.app/oauth" },
                { "spec": { "serverName": "old", "command": "old-mcp", "disabled": true }, "status": "MCP_SERVER_STATUS_READY" },
                { "spec": { "serverName": "slow", "command": "slow-mcp" }, "status": "MCP_SERVER_STATUS_PENDING" },
            ] } })));
            let harness = harness(served(&server));
            let connection = &harness.connection;
            connection.open().await.unwrap();
            assert_eq!(
                value(connection.mcp().unwrap().status().await.unwrap()),
                json!([
                    { "name": "knowledge", "status": "connected", "detail": "acme knowledge mcp" },
                    { "name": "linear", "status": "needs-auth", "detail": "https://mcp.linear.app · 401" },
                    { "name": "old", "status": "disabled", "detail": "old-mcp" },
                    { "name": "slow", "status": "pending", "detail": "slow-mcp" },
                ])
            );
            connection.mcp().unwrap().act(McpAction::Disable, "knowledge").await.unwrap();
            connection.mcp().unwrap().act(McpAction::Reconnect, "linear").await.unwrap();
            assert_eq!(
                server.last_of(2),
                json!([
                    { "method": "ToggleMcpServer", "body": { "serverName": "knowledge", "enabled": false } },
                    { "method": "RefreshMcpServers", "body": { "serverName": "linear" } },
                ])
            );
        });
    }

    #[test]
    fn 거절에_적은_말은_권한을_기다리는_단계에_사유로_싣고_stdio_의_요청에는_거절로_답한다() {
        run(async {
            let server = Rc::new(fake_server(json!({ "GetCascadeTrajectorySteps": { "steps": [
                { "type": "CORTEX_STEP_TYPE_USER_INPUT" }, { "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE" },
                {
                    "type": "CORTEX_STEP_TYPE_GENERIC", "status": "CORTEX_STEP_STATUS_WAITING",
                    "metadata": { "toolCall": { "id": "call-1", "name": "run_command" }, "sourceTrajectoryStepInfo": { "trajectoryId": "traj-1", "stepIndex": 2, "cascadeId": "fake-session-1" } },
                    "requestedInteraction": { "permission": { "resource": { "action": "command", "target": "ls" } } },
                },
            ] } })));
            let harness = harness(Options { decide: Some(Rc::new(|_| deciding("deny", Some(" 빌드만 확인해 주세요 ")))), ..served(&server) });
            harness.connection.open().await.unwrap();
            let outcome: Rc<RefCell<Value>> = Rc::default();
            let noted = outcome.clone();
            harness.fake.script(move |wire, turn| {
                let noted = noted.clone();
                async move {
                    let answer = wire.request("session/request_permission", permission(&turn.session_id)).await;
                    *noted.borrow_mut() = answer;
                    Ok(None)
                }
            });
            harness.connection.prompt(say("해 줘")).await.unwrap();
            assert_eq!(
                server.last(),
                json!({
                    "method": "HandleCascadeUserInteraction",
                    "body": { "cascadeId": "fake-session-1", "interaction": { "trajectoryId": "traj-1", "stepIndex": 2, "permission": { "allow": false, "userDenyInstruction": "빌드만 확인해 주세요" } } },
                })
            );
            assert_eq!(*outcome.borrow(), json!({ "outcome": { "outcome": "selected", "optionId": "deny" } }));
            assert!(harness.heard.updates.borrow().iter().all(|update| update["kind"] != "notice"));
        });
    }

    #[test]
    fn 사유를_실을_단계를_찾지_못하면_거절만_가고_그_사실을_알린다_허용과_사유_없는_거절은_서버에_묻지_않는다() {
        run(async {
            let server = Rc::new(fake_server(json!({ "GetCascadeTrajectorySteps": { "steps": [{ "type": "CORTEX_STEP_TYPE_USER_INPUT" }] } })));
            let decision = Rc::new(RefCell::new(deciding("deny", Some("그만"))));
            let decide = decision.clone();
            let harness = harness(Options { decide: Some(Rc::new(move |_| decide.borrow().clone())), ..served(&server) });
            harness.connection.open().await.unwrap();
            harness.fake.script(|wire, turn| async move {
                wire.request("session/request_permission", permission(&turn.session_id)).await;
                Ok(None)
            });
            harness.connection.prompt(say("해 줘")).await.unwrap();
            assert!(!server.methods().contains(&"HandleCascadeUserInteraction".to_owned()));
            assert!(harness.has_update(&json!({
                "kind": "notice", "severity": "warning", "title": "거부 사유를 에이전트에 전하지 못했습니다", "description": "그만",
            })));
            let asked = server.calls.borrow().len();
            *decision.borrow_mut() = deciding("allow", Some("좋아"));
            harness.connection.prompt(say("또")).await.unwrap();
            *decision.borrow_mut() = deciding("deny", None);
            harness.connection.prompt(say("또")).await.unwrap();
            assert_eq!(server.calls.borrow().len(), asked);
        });
    }

    #[test]
    fn 곁가지_질문은_본_대화를_담은_곁가지_대화에_묻고_답을_읽은_뒤_지운다_도구_권한을_물으면_거절한다() {
        run(async {
            let denied = Rc::new(Cell::new(false));
            let (seen, refused) = (denied.clone(), denied.clone());
            let server = Rc::new(
                fake_server(json!({ "StartCascade": { "cascadeId": "side-1" } }))
                    .on("GetCascadeTrajectorySteps", move |body| {
                        if body.get("stepOffset").is_none() {
                            return Ok(json!({ "steps": [
                                { "type": "CORTEX_STEP_TYPE_USER_INPUT" }, { "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE" }, { "type": "CORTEX_STEP_TYPE_SYSTEM_MESSAGE" },
                            ] }));
                        }
                        let mut steps = vec![
                            json!({ "type": "CORTEX_STEP_TYPE_USER_INPUT" }),
                            json!({ "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE", "status": "CORTEX_STEP_STATUS_DONE", "plannerResponse": { "toolCalls": [{ "id": "side-call" }] } }),
                        ];
                        if seen.get() {
                            steps.push(json!({ "type": "CORTEX_STEP_TYPE_RUN_COMMAND", "status": "CORTEX_STEP_STATUS_ERROR" }));
                            steps.push(json!({ "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE", "status": "CORTEX_STEP_STATUS_DONE", "plannerResponse": { "response": "mango" } }));
                        } else {
                            steps.push(json!({
                                "type": "CORTEX_STEP_TYPE_GENERIC", "status": "CORTEX_STEP_STATUS_WAITING",
                                "metadata": { "toolCall": { "id": "side-call" }, "sourceTrajectoryStepInfo": { "trajectoryId": "side-traj", "stepIndex": 5 } },
                                "requestedInteraction": { "permission": { "resource": { "action": "command", "target": "ls" } } },
                            }));
                        }
                        Ok(json!({ "steps": steps }))
                    })
                    .on("HandleCascadeUserInteraction", move |_| {
                        refused.set(true);
                        Ok(json!({}))
                    }),
            );
            let harness = harness(served(&server));
            harness.connection.open().await.unwrap();
            harness.forget_updates();
            assert_eq!(harness.connection.side_question("비밀 낱말은?").unwrap().await.unwrap().as_deref(), Some("mango"));
            assert_eq!(
                server.body("StartCascade"),
                json!({
                    "baseTrajectoryIdentifier": { "cascadeId": "fake-session-1" }, "trajectoryType": "CORTEX_TRAJECTORY_TYPE_SIDE_QUESTION", "source": "CORTEX_TRAJECTORY_SOURCE_CLI",
                })
            );
            assert_eq!(server.body("SendUserCascadeMessage"), json!({ "cascadeId": "side-1", "items": [{ "text": "비밀 낱말은?" }] }));
            let read = server.calls.borrow().iter().rfind(|call| call["method"] == "GetCascadeTrajectorySteps").unwrap()["body"].clone();
            assert_eq!(read, json!({ "cascadeId": "side-1", "stepOffset": 3 }));
            has(
                server.body("HandleCascadeUserInteraction"),
                json!({ "cascadeId": "side-1", "interaction": { "trajectoryId": "side-traj", "stepIndex": 5, "permission": { "allow": false } } }),
            );
            assert_eq!(server.last(), json!({ "method": "DeleteCascadeTrajectory", "body": { "cascadeId": "side-1" } }));
            assert_eq!(harness.updates(), json!([]));
        });
    }

    #[test]
    fn 요금제_한도는_모델_묶음마다의_창을_쓴_몫으로_옮긴다_세션을_열지_않은_연결은_세션을_만들어_묻고_그_세션을_지운다() {
        run(async {
            let quota = json!({ "response": { "groups": [
                { "displayName": "Gemini Models", "buckets": [
                    { "bucketId": "gemini-weekly", "window": "weekly", "remainingFraction": 0.8038492, "resetTime": "2026-12-01T15:49:23Z" },
                    { "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.6, "resetTime": "2026-11-25T11:51:18Z" },
                ] },
                { "displayName": "Claude and GPT models", "buckets": [{ "bucketId": "3p-5h", "window": "5h", "remainingFraction": 1 }] },
            ] } });
            let usage = agy_plan_usage(&quota, 1);
            let limits: Vec<Value> = usage.limits.iter().map(|limit| json!([limit.label, value(limit)["utilization"]])).collect();
            assert_eq!(
                Value::Array(limits),
                json!([["5시간 한도 · Gemini Models", 40], ["주간 · Gemini Models", 19.6], ["5시간 한도 · Claude and GPT models", 0]])
            );
            assert!(usage.limits[0].resets_at.is_some());
            assert!(usage.limits[2].resets_at.is_none());
            assert_eq!(value(agy_plan_usage(&json!({}), 1)), json!({ "limits": [], "fetchedAt": 1, "note": "지금 걸린 한도가 없습니다." }));
            let bare = || Some(spec_with(|spec| spec.bare = true));
            let server = Rc::new(fake_server(json!({ "RetrieveUserQuotaSummary": quota })));
            let first = harness(Options { stdio: named("probe-1"), spec: bare(), ..served(&server) });
            assert_eq!(first.connection.plan_usage().unwrap().await.unwrap().limits.len(), 3);
            assert_eq!(first.fake.session_methods(), ["session/new"]);
            assert_eq!(
                server.calls(),
                json!([{ "method": "RetrieveUserQuotaSummary", "body": {} }, { "method": "DeleteCascadeTrajectory", "body": { "cascadeId": "probe-1" } }])
            );
            assert_eq!(first.fake.closed(), ["probe-1"]);
            assert!(first.fake.prompts.borrow().is_empty());
            let unreachable = Rc::new(fake_server(json!({})).unreachable());
            let apart = harness(Options { stdio: named("probe-2"), spec: bare(), ..served(&unreachable) });
            fails(apart.connection.plan_usage().unwrap().await, "붙지 못했습니다");
            assert_eq!(unreachable.calls(), json!([]));
            assert_eq!(apart.fake.closed(), ["probe-2"]);
            let attached = Rc::new(fake_server(json!({ "RetrieveUserQuotaSummary": quota })));
            let live = harness(served(&attached));
            live.connection.open().await.unwrap();
            assert_eq!(live.connection.plan_usage().unwrap().await.unwrap().limits.len(), 3);
            assert_eq!(live.fake.session_methods(), ["session/new"]);
            assert_eq!(attached.methods(), ["RetrieveUserQuotaSummary"]);
            assert!(live.fake.closed().is_empty());
        });
    }

    #[test]
    fn 파일_되돌리기는_미리_보기로_달라질_것을_내고_되돌릴_때는_대화의_사본을_되돌려_본_대화를_건드리지_않는다() {
        run(async {
            let preview = json!({ "codeEditPreviews": [
                { "fileUri": "file:///w/a%20b.txt", "diff": { "lines": [{ "text": "two", "type": "UNIFIED_DIFF_LINE_TYPE_DELETE" }, { "text": "one", "type": "UNIFIED_DIFF_LINE_TYPE_INSERT" }] }, "actionType": "CODE_REVERT_ACTION_TYPE_MODIFY" },
                { "fileUri": "file:///w/d.txt", "diff": { "lines": [{ "text": "x", "type": "UNIFIED_DIFF_LINE_TYPE_DELETE" }] }, "actionType": "CODE_REVERT_ACTION_TYPE_DELETE" },
            ] });
            let previewed = json!({ "canRewind": true, "files": ["/w/a b.txt", "/w/d.txt"], "insertions": 1, "deletions": 2, "removed": ["/w/d.txt"] });
            assert_eq!(value(revert_preview(&preview)), previewed);
            let server = Rc::new(fake_server(json!({
                "GetCascadeTrajectorySteps": steps(), "GetRevertPreview": preview, "ForkConversation": { "newCascadeId": "copy-1" },
                "RevertToCascadeStep": { "metadata": { "revertedUris": ["file:///w/d.txt", "file:///w/a%20b.txt"] } },
            })));
            let harness = harness(served(&server));
            let connection = &harness.connection;
            connection.open().await.unwrap();
            assert_eq!(value(connection.rewind_files(ForkPoint::Turn(1), true).unwrap().await.unwrap()), previewed);
            assert_eq!(server.last(), json!({ "method": "GetRevertPreview", "body": { "cascadeId": "fake-session-1", "stepIndex": 4 } }));
            assert_eq!(
                value(connection.rewind_files(ForkPoint::Turn(1), false).unwrap().await.unwrap()),
                json!({ "canRewind": true, "files": ["/w/d.txt", "/w/a b.txt"], "insertions": 1, "deletions": 2, "removed": ["/w/d.txt"] })
            );
            assert_eq!(
                server.last_of(3),
                json!([
                    { "method": "ForkConversation", "body": { "sourceCascadeId": "fake-session-1", "forkAtStepIndex": 5, "targetForkWorkspace": "FORK_TARGET_CURRENT_WORKSPACE" } },
                    { "method": "RevertToCascadeStep", "body": { "cascadeId": "copy-1", "stepIndex": 4 } },
                    { "method": "DeleteCascadeTrajectory", "body": { "cascadeId": "copy-1" } },
                ])
            );
            assert_eq!(
                value(connection.rewind_files(ForkPoint::Turn(7), true).unwrap().await.unwrap()),
                json!({ "canRewind": false, "files": [], "error": "되돌릴 지점을 찾지 못했습니다." })
            );
            fails(connection.rewind_files(ForkPoint::Cursor("u-1".to_owned()), true).unwrap().await, "차례로만");
        });
    }

    #[test]
    fn 가르기를_거절하는_대화_하위_에이전트를_띄웠다_는_대화_전부의_사본을_만들어_그_단계로_대화만_자른다_갈래와_파일_되돌리기가_같은_길이다() {
        run(async {
            let server = Rc::new(
                fake_server(json!({
                    "GetCascadeTrajectorySteps": steps(), "StartCascade": { "cascadeId": "copy-1" },
                    "GetRevertPreview": { "codeEditPreviews": [{ "fileUri": "file:///w/a.txt", "diff": { "lines": [] }, "actionType": "CODE_REVERT_ACTION_TYPE_MODIFY" }] },
                    "RevertToCascadeStep": { "metadata": { "revertedUris": ["file:///w/a.txt"] } },
                }))
                .failing("ForkConversation", "forking is not supported for conversations that have invoked subagents"),
            );
            let harness = harness(served(&server));
            let connection = &harness.connection;
            connection.open().await.unwrap();
            assert_eq!(connection.fork(Some(ForkPoint::Turn(1))).await.unwrap(), SessionOpen::Resume { session_id: "copy-1".to_owned(), replay: true });
            let start = json!({
                "method": "StartCascade",
                "body": { "baseTrajectoryIdentifier": { "cascadeId": "fake-session-1" }, "source": "CORTEX_TRAJECTORY_SOURCE_CLI", "workspaceUris": ["file:///tmp/repo"] },
            });
            assert_eq!(
                server.last_of(3),
                json!([
                    { "method": "ForkConversation", "body": { "sourceCascadeId": "fake-session-1", "forkAtStepIndex": 3, "targetForkWorkspace": "FORK_TARGET_CURRENT_WORKSPACE" } },
                    start,
                    { "method": "RevertToCascadeStep", "body": { "cascadeId": "copy-1", "stepIndex": 3, "conversationOnly": true } },
                ])
            );
            connection.fork(None).await.unwrap();
            assert_eq!(server.last()["method"], "StartCascade");
            assert_eq!(connection.rewind_files(ForkPoint::Turn(1), false).unwrap().await.unwrap().files, ["/w/a.txt"]);
            assert_eq!(
                server.last_of(3),
                json!([
                    start,
                    { "method": "RevertToCascadeStep", "body": { "cascadeId": "copy-1", "stepIndex": 4 } },
                    { "method": "DeleteCascadeTrajectory", "body": { "cascadeId": "copy-1" } },
                ])
            );
        });
    }

    #[test]
    fn 사본도_만들지_못하면_가르기의_거절을_던지고_자르지_못한_사본은_남기지_않는다() {
        run(async {
            let none = Rc::new(
                fake_server(json!({ "GetCascadeTrajectorySteps": steps() }))
                    .failing("ForkConversation", "forking is not supported")
                    .failing("StartCascade", "no base"),
            );
            let first = harness(served(&none));
            first.connection.open().await.unwrap();
            fails(first.connection.fork(None).await, "forking is not supported");
            let uncut = Rc::new(
                fake_server(json!({ "GetCascadeTrajectorySteps": steps(), "StartCascade": { "cascadeId": "copy-2" } }))
                    .failing("ForkConversation", "forking is not supported")
                    .failing("RevertToCascadeStep", "cannot revert"),
            );
            let second = harness(served(&uncut));
            second.connection.open().await.unwrap();
            fails(second.connection.fork(Some(ForkPoint::Turn(1))).await, "forking is not supported");
            assert_eq!(uncut.last(), json!({ "method": "DeleteCascadeTrajectory", "body": { "cascadeId": "copy-2" } }));
        });
    }

    struct Seen {
        path: String,
        csrf: Option<String>,
        body: Value,
    }

    async fn serve(listener: TcpListener, seen: Rc<RefCell<Vec<Seen>>>) {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let head_end = loop {
                if let Some(at) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                    break at;
                }
                assert!(socket.read_buf(&mut raw).await.unwrap() > 0);
            };
            let head = String::from_utf8(raw[..head_end].to_vec()).unwrap();
            let header = |name: &str| {
                head.lines()
                    .skip(1)
                    .filter_map(|line| line.split_once(':'))
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.trim().to_owned())
            };
            let length: usize = header("content-length").unwrap().parse().unwrap();
            while raw.len() < head_end + 4 + length {
                assert!(socket.read_buf(&mut raw).await.unwrap() > 0);
            }
            let path = head.split(' ').nth(1).unwrap().to_owned();
            let streaming = header("content-type").as_deref() == Some("application/connect+json");
            let body = &raw[head_end + 4 + if streaming { 5 } else { 0 }..];
            seen.borrow_mut().push(Seen { path: path.clone(), csrf: header("x-codeium-csrf-token"), body: serde_json::from_slice(body).unwrap() });
            let (status, kind, answer) = if path.ends_with("/Broken") {
                (
                    "500 Internal Server Error",
                    "application/json",
                    json!({ "code": "internal", "message": "internal: 가를 수 없습니다 (error ID: abc123)" }).to_string().into_bytes(),
                )
            } else if path.ends_with("/StreamAgentStateUpdates") {
                let frames = [envelope(json!({ "update": { "n": 1 } }), 0), envelope(json!({ "update": { "n": 2 } }), 0), envelope(json!({}), 2)];
                ("200 OK", "application/octet-stream", frames.concat())
            } else if path.ends_with("/StreamBroken") {
                let frames =
                    [envelope(json!({ "update": { "n": 1 } }), 0), envelope(json!({ "error": { "code": "unavailable", "message": "대화가 없습니다" } }), 2)];
                ("200 OK", "application/octet-stream", frames.concat())
            } else {
                ("200 OK", "application/json", json!({ "ok": true }).to_string().into_bytes())
            };
            let head = format!("HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", answer.len());
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(&answer).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    }

    #[test]
    fn 서버의_포트는_그_프로세스의_로그에서_읽고_요청마다_csrf_머리를_싣는다_오류는_서버의_말로_던진다() {
        run(async {
            let home = tempfile::tempdir().unwrap();
            let seen: Rc<RefCell<Vec<Seen>>> = Rc::default();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let http = rt::spawn(serve(listener, seen.clone()));
            let logs = home.path().join(".gemini/antigravity-cli/log");
            fs::create_dir_all(&logs).unwrap();
            let server = AgyLanguageServer::new(AgyLanguageServerInit {
                csrf: "token-1".to_owned(),
                home: home.path().to_string_lossy().into_owned(),
                pid: Rc::new(|| Some(4242)),
                data_root: None,
            });
            assert!(!server.available(Some(50)).await);
            let listening = format!(
                "I1125 server.go:1328] Language server listening on random port at 1 for HTTPS (gRPC)\nI1125 server.go:1336] Language server listening on random port at {port} for HTTP\n"
            );
            fs::write(logs.join("acp-server-20261125_171757-4242.log"), listening).unwrap();
            fs::write(logs.join("acp-server-20261125_171757-9999.log"), "I1125 server.go:1336] Language server listening on random port at 2 for HTTP\n")
                .unwrap();
            assert!(server.available(None).await);
            assert_eq!(server.call("GetMcpServerStates", json!({ "a": 1 }), None).await.unwrap(), json!({ "ok": true }));
            {
                let seen = seen.borrow();
                assert_eq!(seen[0].path, "/exa.language_server_pb.LanguageServerService/GetMcpServerStates");
                assert_eq!(seen[0].csrf.as_deref(), Some("token-1"));
                assert_eq!(seen[0].body, json!({ "a": 1 }));
            }
            assert_eq!(server.call("Broken", json!({}), None).await.unwrap_err().message(), "가를 수 없습니다");
            let frames: Vec<Value> = server
                .stream("StreamAgentStateUpdates", json!({ "conversationId": "c-1" }), AbortController::new().signal.clone())
                .map(|frame| frame.unwrap())
                .collect()
                .await;
            assert_eq!(Value::Array(frames), json!([{ "update": { "n": 1 } }, { "update": { "n": 2 } }]));
            {
                let seen = seen.borrow();
                let sent = seen.iter().find(|entry| entry.path.ends_with("/StreamAgentStateUpdates")).unwrap();
                assert_eq!(sent.csrf.as_deref(), Some("token-1"));
                has(&sent.body, json!({ "conversationId": "c-1" }));
            }
            let broken: Vec<Result<Value>> = server.stream("StreamBroken", json!({}), AbortController::new().signal.clone()).collect().await;
            fails(broken.into_iter().collect::<Result<Vec<_>>>(), "대화가 없습니다");
            http.cancel();
        });
    }
}

fn step(kind: &str, status: &str, extra: Value) -> Value {
    let mut step = json!({ "type": format!("CORTEX_STEP_TYPE_{kind}"), "status": format!("CORTEX_STEP_STATUS_{status}") });
    step.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    step
}

fn steps_update(entries: &[(i64, Value)]) -> Value {
    let (indices, steps): (Vec<i64>, Vec<Value>) = entries.iter().cloned().unzip();
    json!({ "mainTrajectoryUpdate": { "stepsUpdate": { "indices": indices, "steps": steps } } })
}

fn merged(first: Value, second: Value) -> Value {
    let mut first = first;
    first.as_object_mut().unwrap().extend(second.as_object().unwrap().clone());
    first
}

fn calling(id: &str) -> Value {
    json!({ "metadata": { "toolCall": { "id": id } } })
}

fn invoking(id: &str) -> Value {
    json!({ "metadata": { "toolCall": { "id": id, "name": "invoke_subagent" } } })
}

fn invoked(children: &[&str]) -> Value {
    json!({ "invokeSubagent": { "results": children.iter().map(|child| json!({ "conversationId": child })).collect::<Vec<_>>() } })
}

fn idle() -> Value {
    json!({ "status": "CASCADE_RUN_STATUS_IDLE", "fullyIdle": true })
}

mod 상태_흐름 {
    use super::*;

    fn read(reader: &mut FlowReader, update: Value) -> agent_agy::FlowEvents {
        reader.read(&json!({ "update": update }))
    }

    fn children(events: &agent_agy::FlowEvents) -> Vec<(&str, i64, Option<&str>)> {
        events.children.iter().map(|child| (child.conversation_id.as_str(), child.step_index, child.tool_call_id.as_deref())).collect()
    }

    #[test]
    fn 봉투는_조각의_경계와_무관하게_떼어_낸다() {
        let mut reader = EnvelopeReader::default();
        let bytes = [envelope(json!({ "a": "가나다" }), 0), envelope(json!({ "b": 2 }), 0), envelope(json!({}), 2)].concat();
        let last = bytes.len() - 1;
        let frames: Vec<(bool, Value)> = [&bytes[..3], &bytes[3..9], &bytes[9..last], &bytes[last..]]
            .into_iter()
            .flat_map(|chunk| reader.push(chunk))
            .map(|frame| (frame.end, frame.message))
            .collect();
        assert_eq!(frames, [(false, json!({ "a": "가나다" })), (false, json!({ "b": 2 })), (true, json!({}))]);
    }

    #[test]
    fn 하위_대화는_띄운_호출과_짝지어_낸다_호출_id_는_같은_차례의_앞_단계에서_본_것이다() {
        let mut reader = FlowReader::new(true, false);
        let first = read(&mut reader, idle());
        assert_eq!((first.first, first.idle, first.running, first.children.len()), (true, true, false, 0));
        read(&mut reader, steps_update(&[(2, step("GENERIC", "RUNNING", invoking("call-1")))]));
        let launched = steps_update(&[(2, step("INVOKE_SUBAGENT", "DONE", invoked(&["child-1", "child-2"])))]);
        let events = read(&mut reader, merged(json!({ "status": "CASCADE_RUN_STATUS_RUNNING" }), launched.clone()));
        assert_eq!((events.running, events.first), (true, false));
        assert_eq!(children(&events), [("child-1", 2, Some("call-1")), ("child-2", 2, Some("call-1"))]);
        assert!(read(&mut reader, launched).children.is_empty());
        assert_eq!(reader.step_index("call-1"), Some(2));
    }

    #[test]
    fn 처음부터_있던_하위_대화는_다시_흘려_받은_대화에서만_낸다_호출_id_는_없다_단계를_따로_읽는다() {
        let past = steps_update(&[(2, step("INVOKE_SUBAGENT", "DONE", invoked(&["child-1"])))]);
        assert!(read(&mut FlowReader::new(true, false), past.clone()).children.is_empty());
        assert_eq!(children(&read(&mut FlowReader::new(true, true), past)), [("child-1", 2, None)]);
    }

    #[test]
    fn 뒤로_넘어간_명령은_그_호출의_작업으로_서고_단계가_끝나면_끝난다() {
        let mut reader = FlowReader::new(true, false);
        read(&mut reader, json!({}));
        let running = json!({ "backgroundTasksUpdate": { "indices": [0], "backgroundTasks": [{
            "taskSnapshot": { "taskId": "s/task-2", "description": "sleep 20; echo done", "stepIndex": 2, "logUri": "file:///brain/s/tasks/task%202.log" },
            "step": step("GENERIC", "RUNNING", calling("call-9")),
        }] } });
        assert_eq!(
            value(read(&mut reader, running.clone()).tasks),
            json!([{
                "id": "tool:call-9", "title": "sleep 20; echo done", "state": "running", "backgrounded": true, "toolUseID": "call-9", "outputFile": "/brain/s/tasks/task 2.log",
            }])
        );
        let failed = steps_update(&[(2, step("RUN_COMMAND", "DONE", json!({ "taskDetails": { "id": "s/task-2" }, "runCommand": { "exitCode": 1 } })))]);
        assert_eq!(value(read(&mut reader, failed).tasks), json!([{ "id": "tool:call-9", "state": "failed" }]));
        read(&mut reader, running.clone());
        assert_eq!(value(read(&mut reader, json!({ "backgroundTasksUpdate": {} })).tasks), json!([{ "id": "tool:call-9", "state": "completed" }]));
        assert_eq!(value(read(&mut FlowReader::new(false, true), running).tasks), json!([]));
    }

    #[test]
    fn 압축은_새로_선_것만_알리고_컨텍스트는_종류별로_나눠_낸다() {
        let mut reader = FlowReader::new(true, true);
        let checkpoint = |index: i64| steps_update(&[(index, step("CHECKPOINT", "DONE", json!({ "checkpoint": {} })))]);
        assert_eq!(value(read(&mut reader, checkpoint(3)).updates), json!([]));
        assert_eq!(value(read(&mut reader, checkpoint(7)).updates), json!([{ "kind": "compaction", "id": "checkpoint-7", "status": "completed" }]));
        assert_eq!(value(read(&mut reader, checkpoint(7)).updates), json!([]));
        let usage = json!({ "estimatedTokensUsed": 1500, "maxContextTokens": 2000, "tokenGroups": [
            { "name": "System Prompt", "type": "TOKEN_TYPE_SYSTEM_PROMPT", "numTokens": 1000 }, { "name": "Chat Messages", "type": "TOKEN_TYPE_CHAT_MESSAGES", "numTokens": 400 },
            { "name": "새 종류", "type": "TOKEN_TYPE_NEW", "numTokens": 100 },
        ] });
        let breakdown = json!({
            "categories": [
                { "name": "System prompt", "tokens": 1000, "kind": "used" }, { "name": "Messages", "tokens": 400, "kind": "used" }, { "name": "새 종류", "tokens": 100, "kind": "used" },
                { "name": "Free space", "tokens": 500, "kind": "free" },
            ],
            "totalTokens": 1500, "maxTokens": 2000, "isAutoCompactEnabled": false,
        });
        assert_eq!(value(context_usage_from_flow(Some(&usage))), breakdown);
        assert_eq!(
            value(read(&mut reader, json!({ "contextWindowUsage": usage })).updates),
            json!([{ "kind": "usage", "used": 1500, "size": 2000, "breakdown": breakdown }])
        );
        assert_eq!(context_usage_from_flow(Some(&json!({}))), None);
    }

    #[test]
    fn 흐름을_받는_연결은_하위_대화를_살아서_흘려_받아_띄운_호출_아래로_낸다_턴_끝에_다시_읽는_길은_없다() {
        run(async {
            let flow = fake_flow();
            let server = Rc::new(fake_server(json!({})).streaming(&flow));
            let harness = harness(served(&server));
            let (fake, connection) = (&harness.fake, &harness.connection);
            flow.push("fake-session-1", idle());
            connection.open().await.unwrap();
            assert!(connection.subagents().is_none());
            harness.forget_updates();
            fake.replays.borrow_mut().insert(
                "child-1".to_owned(),
                vec![
                    json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": "부모가 준 지시" } }),
                    json!({ "sessionUpdate": "usage_update", "used": 10, "size": 100 }),
                    json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "하위 답" } }),
                    json!({ "sessionUpdate": "tool_call", "toolCallId": "t-child", "name": "run_command", "kind": "execute", "status": "in_progress", "rawInput": {} }),
                ],
            );
            flow.push("fake-session-1", steps_update(&[(2, step("GENERIC", "RUNNING", invoking("call-1")))]));
            flow.push("fake-session-1", steps_update(&[(2, step("INVOKE_SUBAGENT", "DONE", invoked(&["child-1"])))]));
            until(|| harness.update_count() >= 2).await;
            assert_eq!(
                harness.updates(),
                json!([
                    { "kind": "agentText", "text": "하위 답", "parentToolUseID": "call-1" },
                    { "kind": "toolCall", "created": true, "update": { "toolCallId": "t-child", "name": "run_command", "kind": "execute", "status": "in_progress", "rawInput": {}, "parentToolUseID": "call-1" } },
                ])
            );
            has(fake.session_params.borrow().last().unwrap(), json!({ "method": "session/load", "params": { "sessionId": "child-1" } }));
            fake.update("child-1", json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t-child", "status": "completed" }));
            fake.update("stranger", json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "남의 말" } }));
            until(|| harness.update_count() >= 3).await;
            assert_eq!(
                harness.heard.updates.borrow()[2..],
                [json!({ "kind": "toolCall", "created": false, "update": { "toolCallId": "t-child", "status": "completed", "parentToolUseID": "call-1" } })]
            );
            until(|| flow.has_opened("child-1")).await;
            flow.push(
                "fake-session-1",
                json!({ "backgroundTasksUpdate": { "backgroundTasks": [{ "taskSnapshot": { "taskId": "s/task-4", "description": "sleep 9", "stepIndex": 4 }, "step": step("GENERIC", "RUNNING", calling("call-4")) }] } }),
            );
            flow.push("fake-session-1", steps_update(&[(5, step("CHECKPOINT", "DONE", json!({})))]));
            until(|| !harness.heard.tasks.borrow().is_empty() && harness.update_count() >= 4).await;
            assert_eq!(harness.tasks(), json!([{ "id": "tool:call-4", "title": "sleep 9", "state": "running", "backgrounded": true, "toolUseID": "call-4" }]));
            assert_eq!(harness.updates()[3], json!({ "kind": "compaction", "id": "checkpoint-5", "status": "completed" }));
            connection.close(CLOSE).await.unwrap();
        });
    }

    #[test]
    fn 다시_흘려_받은_대화는_처음부터_있던_하위_대화를_세션이_열리기_전에_흘려_받는다_띄운_호출은_단계를_읽어_안다() {
        run(async {
            let flow = fake_flow();
            let server = Rc::new(
                fake_server(json!({}))
                    .on("GetCascadeTrajectorySteps", |body| {
                        let steps = if body["stepOffset"] == 2 { json!([{ "metadata": { "toolCall": { "id": "call-old" } } }]) } else { json!([]) };
                        Ok(json!({ "steps": steps }))
                    })
                    .streaming(&flow),
            );
            let harness = harness(Options { open: resume("past", true), ..served(&server) });
            harness.fake.replays.borrow_mut().extend([
                ("past".to_owned(), vec![json!({ "sessionUpdate": "tool_call", "toolCallId": "call-old", "name": "invoke_subagent", "kind": "other", "status": "completed", "rawInput": {} })]),
                ("child-old".to_owned(), vec![json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "지난 하위 답" } })]),
            ]);
            flow.push("past", merged(json!({ "fullyIdle": true }), steps_update(&[(2, step("INVOKE_SUBAGENT", "DONE", invoked(&["child-old"])))])));
            flow.push("child-old", idle());
            harness.connection.open().await.unwrap();
            assert_eq!(*harness.heard.updates.borrow().last().unwrap(), json!({ "kind": "agentText", "text": "지난 하위 답", "parentToolUseID": "call-old" }));
            assert_eq!(server.body("GetCascadeTrajectorySteps"), json!({ "cascadeId": "past", "stepOffset": 2 }));
            harness.connection.close(CLOSE).await.unwrap();
        });
    }

    #[derive(Default)]
    struct Downs(Cell<u32>);

    impl AgyFlowSink for Downs {
        fn child(&self, _session_id: &str, _parent_tool_call_id: &str, _historical: bool) {}

        fn background_task(&self, _update: BackgroundTaskUpdate) {}

        fn update(&self, _update: SessionUpdate) {}

        fn down(&self) {
            self.0.set(self.0.get() + 1);
        }
    }

    type Streamed = dyn Fn(&Value, AbortSignal) -> LocalBoxStream<'static, Result<Value>>;

    struct FlowOnly(Rc<Streamed>);

    impl FlowServer for FlowOnly {
        fn call(&self, _method: &str, _body: Value, _timeout_ms: Option<u64>) -> LocalFuture<Result<Value>> {
            rt::ready(Ok(json!({})))
        }

        fn stream(&self, _method: &str, body: Value, signal: AbortSignal) -> LocalBoxStream<'static, Result<Value>> {
            (self.0)(&body, signal)
        }
    }

    #[test]
    fn 다_돈_하위_대화와_돌지_않는_하위_대화는_그만_듣는다_본_대화는_멈출_때까지_듣는다() {
        run(async {
            let flow = fake_flow();
            let downs = Rc::new(Downs::default());
            let source = flow.clone();
            let server = Rc::new(FlowOnly(Rc::new(move |body, signal| source.stream(body, signal))));
            let agy = AgyFlow::new(server, downs.clone(), AgyFlowOptions { past: false, child_idle_grace_ms: Some(20), ..AgyFlowOptions::default() });
            flow.push("main", json!({ "fullyIdle": true }));
            assert!(agy.start("main", 1_000).await);
            flow.push("idle-child", idle());
            agy.watch_child("idle-child", false);
            until(|| flow.has_closed("idle-child")).await;
            flow.push("ran-child", json!({ "status": "CASCADE_RUN_STATUS_RUNNING" }));
            flow.push("ran-child", idle());
            agy.watch_child("ran-child", false);
            until(|| flow.has_closed("ran-child")).await;
            assert!(agy.live());
            assert!(!flow.has_closed("main"));
            agy.stop();
            until(|| flow.has_closed("main")).await;
            assert!(!agy.live());
            assert_eq!(downs.0.get(), 0);
        });
    }

    #[test]
    fn 받던_흐름이_끊기면_다시_붙고_끝내_못_붙으면_끊겼다고_알린다() {
        run(async {
            let attempts = Rc::new(Cell::new(0));
            let downs = Rc::new(Downs::default());
            let counted = attempts.clone();
            let server = Rc::new(FlowOnly(Rc::new(move |_, _| {
                counted.set(counted.get() + 1);
                let first = (counted.get() == 1).then(|| Ok(json!({ "update": { "fullyIdle": true } })));
                stream::iter(first.into_iter().chain([Err(err!("끊겼습니다"))])).boxed_local()
            })));
            let agy = AgyFlow::new(server, downs.clone(), AgyFlowOptions { past: false, retry_delay_ms: Some(1), ..AgyFlowOptions::default() });
            assert!(agy.start("main", 1_000).await);
            until(|| downs.0.get() == 1).await;
            assert_eq!(attempts.get(), 4);
            assert!(!agy.live());
        });
    }

    #[test]
    fn 흐름의_첫_메시지가_오지_않으면_하위_대화를_턴_끝에_다시_읽는_길로_남는다() {
        run(async {
            let server = Rc::new(fake_server(json!({})).broken_stream("unimplemented"));
            let harness = harness(Options { children: vec!["child-1".into()], ..served(&server) });
            let opened = harness.connection.open().await.unwrap();
            assert!(opened.abilities.fork);
            assert_eq!(harness.connection.subagents().unwrap().tool(), "invoke_subagent");
        });
    }
}

mod 닫기_글을_받지_않은_세션 {
    use super::*;

    #[test]
    fn 새로_만들어_글을_한_번도_보내지_않은_세션을_버리며_닫으면_그_대화를_지운_뒤_닫는다_닫기만_하면_빈_대화가_agy_에_남는다() {
        run(async {
            let wire: Rc<RefCell<Option<Rc<FakeAgy>>>> = Rc::default();
            let closed_at_delete: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
            let (seen, noted) = (wire.clone(), closed_at_delete.clone());
            let server = Rc::new(fake_server(json!({})).on("DeleteCascadeTrajectory", move |_| {
                noted.borrow_mut().push(seen.borrow().as_ref().unwrap().closed());
                Ok(json!({}))
            }));
            let harness = harness(served(&server));
            *wire.borrow_mut() = Some(harness.fake.clone());
            harness.connection.open().await.unwrap();
            harness.connection.close(DISCARD).await.unwrap();
            assert_eq!(
                server.calls(),
                json!([
                    { "method": "GetCascadeTrajectorySteps", "body": { "cascadeId": "fake-session-1" } },
                    { "method": "DeleteCascadeTrajectory", "body": { "cascadeId": "fake-session-1" } },
                ])
            );
            assert_eq!(*closed_at_delete.borrow(), [Vec::<String>::new()]);
            assert_eq!(harness.fake.closed(), ["fake-session-1"]);
            assert!(harness.fake.prompts.borrow().is_empty());
        });
    }

    #[test]
    fn 버린다고_하지_않은_닫기는_지우지_않는다_목록에_남겨_이어_열_세션이다() {
        run(async {
            let server = Rc::new(fake_server(json!({})));
            let harness = harness(served(&server));
            harness.connection.open().await.unwrap();
            harness.connection.close(CLOSE).await.unwrap();
            assert_eq!(server.calls(), json!([]));
            assert_eq!(harness.fake.closed(), ["fake-session-1"]);
        });
    }

    #[test]
    fn 글을_보낸_세션은_버리며_닫아도_지우지_않는다_답이_오기_전에_닫혀도() {
        run(async {
            let answered = Rc::new(fake_server(json!({})));
            let done = harness(served(&answered));
            done.connection.open().await.unwrap();
            done.connection.prompt(say("안녕")).await.unwrap();
            done.connection.close(DISCARD).await.unwrap();
            assert_eq!(answered.calls(), json!([]));
            assert_eq!(done.fake.closed(), ["fake-session-1"]);
            let pending = Rc::new(fake_server(json!({})));
            let turning = harness(served(&pending));
            let release = Deferred::new();
            let held = release.clone();
            turning.fake.script(move |_, _| {
                let held = held.clone();
                async move {
                    held.wait().await;
                    Ok(None)
                }
            });
            turning.connection.open().await.unwrap();
            let turn = turning.connection.prompt(say("안녕"));
            turning.connection.close(DISCARD).await.unwrap();
            assert_eq!(pending.calls(), json!([]));
            release.resolve(());
            turn.await.unwrap();
        });
    }

    #[test]
    fn 이어_연_세션과_갈래는_버리며_닫아도_지우지_않는다_이_연결이_만든_대화가_아니다() {
        run(async {
            for replay in [true, false] {
                let server = Rc::new(fake_server(json!({})));
                let harness = harness(Options { open: resume("forked-1", replay), ..served(&server) });
                harness.connection.open().await.unwrap();
                harness.connection.close(DISCARD).await.unwrap();
                assert_eq!(server.calls(), json!([]));
                assert_eq!(harness.fake.closed(), ["forked-1"]);
            }
        });
    }

    #[test]
    fn 지우지_못해도_닫기는_간다_서버에_붙지_못했거나_단계가_있다고_답했거나_지우기가_실패했다() {
        run(async {
            let unreachable = Rc::new(fake_server(json!({})).unreachable());
            let apart = harness(served(&unreachable));
            apart.connection.open().await.unwrap();
            apart.connection.close(DISCARD).await.unwrap();
            assert_eq!(unreachable.calls(), json!([]));
            assert_eq!(apart.fake.closed(), ["fake-session-1"]);
            let stepped = Rc::new(fake_server(json!({ "GetCascadeTrajectorySteps": { "steps": [{ "type": "CORTEX_STEP_TYPE_USER_INPUT" }] } })));
            let written = harness(served(&stepped));
            written.connection.open().await.unwrap();
            written.connection.close(DISCARD).await.unwrap();
            assert_eq!(stepped.methods(), ["GetCascadeTrajectorySteps"]);
            assert_eq!(written.fake.closed(), ["fake-session-1"]);
            let failing = Rc::new(fake_server(json!({})).failing("DeleteCascadeTrajectory", "대화가 없습니다"));
            let refused = harness(served(&failing));
            refused.connection.open().await.unwrap();
            refused.connection.close(DISCARD).await.unwrap();
            assert_eq!(failing.methods(), ["GetCascadeTrajectorySteps", "DeleteCascadeTrajectory"]);
            assert_eq!(refused.fake.closed(), ["fake-session-1"]);
            let bare = harness(Options::default());
            bare.connection.open().await.unwrap();
            bare.connection.close(DISCARD).await.unwrap();
            assert_eq!(bare.fake.closed(), ["fake-session-1"]);
        });
    }

    #[test]
    fn 세션_id_를_받기_전의_닫기는_지울_것도_닫을_것도_없다() {
        run(async {
            let server = Rc::new(fake_server(json!({})));
            let harness = harness(served(&server));
            harness.connection.close(DISCARD).await.unwrap();
            assert_eq!(server.calls(), json!([]));
            assert!(harness.fake.closed().is_empty());
        });
    }

    #[test]
    fn 버린_빈_대화는_떠_있는_형제_프로세스에서도_지운다_제_프로세스가_먼저이고_형제가_다_답한_뒤에_닫는다() {
        run(async {
            let blanks = AgyBlanks::new();
            let order: Rc<RefCell<Vec<String>>> = Rc::default();
            let tracing = |name: &'static str| {
                let order = order.clone();
                Rc::new(fake_server(json!({})).on("DeleteCascadeTrajectory", move |body| {
                    order.borrow_mut().push(format!("{name}:{}", body["cascadeId"].as_str().unwrap()));
                    Ok(json!({}))
                }))
            };
            let mine = harness(Options { blanks: Some(blanks.clone()), stdio: named("blank-1"), ..served(&tracing("나")) });
            let tab = harness(Options { blanks: Some(blanks.clone()), stdio: named("tab-1"), ..served(&tracing("탭")) });
            let resumed = harness(Options { blanks: Some(blanks.clone()), open: resume("past", true), ..served(&tracing("이어 연")) });
            mine.connection.open().await.unwrap();
            tab.connection.open().await.unwrap();
            tab.connection.prompt(say("안녕")).await.unwrap();
            resumed.connection.open().await.unwrap();
            mine.connection.close(DISCARD).await.unwrap();
            assert_eq!(order.borrow()[0], "나:blank-1");
            let mut others = order.borrow()[1..].to_vec();
            others.sort();
            assert_eq!(others, ["이어 연:blank-1", "탭:blank-1"]);
            assert_eq!(mine.fake.closed(), ["blank-1"]);
            assert!(tab.fake.closed().is_empty());
            order.borrow_mut().clear();
            tab.connection.close(DISCARD).await.unwrap();
            assert!(order.borrow().is_empty());
        });
    }

    #[test]
    fn 서버에_아직_붙지_못한_형제는_붙은_뒤에_지운다_나간_형제는_부르지_않는다() {
        run(async {
            let blanks = AgyBlanks::new();
            let late = Rc::new(fake_server(json!({})).unreachable());
            let booting = harness(Options { blanks: Some(blanks.clone()), stdio: named("late-1"), ..served(&late) });
            let gone = Rc::new(fake_server(json!({})));
            let exited = harness(Options { blanks: Some(blanks.clone()), stdio: named("gone-1"), ..served(&gone) });
            exited.connection.open().await.unwrap();
            exited.fake.exit(0, "");
            until(|| !exited.connection.is_running()).await;
            rt::sleep(1).await;
            let blank = |id: &str| harness(Options { blanks: Some(blanks.clone()), stdio: named(id), ..served(&Rc::new(fake_server(json!({})))) });
            let mine = blank("blank-1");
            mine.connection.open().await.unwrap();
            mine.connection.close(DISCARD).await.unwrap();
            assert_eq!(late.calls(), json!([]));
            assert_eq!(gone.calls(), json!([]));
            late.set_available(true);
            booting.connection.open().await.unwrap();
            until(|| late.calls.borrow().len() == 1).await;
            assert_eq!(late.calls(), json!([{ "method": "DeleteCascadeTrajectory", "body": { "cascadeId": "blank-1" } }]));
            let next = blank("blank-2");
            next.connection.open().await.unwrap();
            next.connection.close(DISCARD).await.unwrap();
            let deleted: Vec<Value> = late.calls.borrow().iter().map(|call| call["body"]["cascadeId"].clone()).collect();
            assert_eq!(deleted, ["blank-1", "blank-2"]);
        });
    }

    #[test]
    fn 제_프로세스에서_지우지_못한_대화는_형제에게도_지우게_하지_않는다() {
        run(async {
            let blanks = AgyBlanks::new();
            let sibling = Rc::new(fake_server(json!({})));
            let other = harness(Options { blanks: Some(blanks.clone()), stdio: named("tab-1"), ..served(&sibling) });
            other.connection.open().await.unwrap();
            let written = Rc::new(fake_server(json!({ "GetCascadeTrajectorySteps": { "steps": [{ "type": "CORTEX_STEP_TYPE_USER_INPUT" }] } })));
            let stepped = harness(Options { blanks: Some(blanks.clone()), stdio: named("written-1"), ..served(&written) });
            stepped.connection.open().await.unwrap();
            stepped.connection.close(DISCARD).await.unwrap();
            let refused = Rc::new(fake_server(json!({})).failing("DeleteCascadeTrajectory", "대화가 없습니다"));
            let failing = harness(Options { blanks: Some(blanks.clone()), stdio: named("refused-1"), ..served(&refused) });
            failing.connection.open().await.unwrap();
            failing.connection.close(DISCARD).await.unwrap();
            assert_eq!(sibling.calls(), json!([]));
        });
    }
}

mod 어휘와_모드 {
    use super::*;

    const AGY_MODES: [&str; 4] = ["default", "accept-edits", "auto", "plan"];

    fn choices(options: Option<&[agent_protocol::SessionConfigOption]>) -> Vec<String> {
        config_by_category(options, "mode").unwrap().options.iter().map(|choice| choice.value.clone()).collect()
    }

    fn current(options: Option<&[agent_protocol::SessionConfigOption]>) -> String {
        config_by_category(options, "mode").unwrap().current_value.clone()
    }

    fn request(session_id: &str) -> Value {
        json!({
            "sessionId": session_id,
            "toolCall": { "toolCallId": "b1", "name": "run_command", "kind": "execute", "rawInput": { "CommandLine": "npm test" } },
            "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }, { "optionId": "deny", "name": "Deny", "kind": "reject_once" }],
        })
    }

    #[test]
    fn agy_의_모드_id_는_중립_id_로_내고_보낼_때는_agy_의_id_로_맞바꾼다() {
        run(async {
            let harness = harness(Options { stdio: with_modes(modes("default", &AGY_MODES)), ..Options::default() });
            let opened = harness.connection.open().await.unwrap();
            let neutral = ["default", "acceptEdits", "auto", "plan", "bypassPermissions"];
            assert_eq!(mode_ids(&opened.modes.unwrap().modes), neutral);
            assert_eq!(choices(opened.config_options.as_deref()), neutral);
            let options = harness.connection.set_config("mode", "acceptEdits").await.unwrap();
            assert_eq!(harness.fake.config_changes(), json!([{ "configId": "mode", "value": "accept-edits" }]));
            assert_eq!(current(options.as_deref()), "acceptEdits");
            assert_eq!(
                decoded(json!({ "sessionUpdate": "current_mode_update", "currentModeId": "accept-edits" })),
                json!({ "kind": "mode", "modeID": "acceptEdits" })
            );
        });
    }

    #[test]
    fn 권한_건너뛰기_다시_띄우지_않고_켜고_끈다_켜져_있는_동안의_요청에만_표를_단다() {
        run(async {
            let harness = harness(Options { stdio: with_modes(modes("plan", &AGY_MODES)), ..Options::default() });
            let (fake, connection) = (&harness.fake, &harness.connection);
            let opened = connection.open().await.unwrap().modes.unwrap();
            assert_eq!(opened.modes.last().unwrap().id, "bypassPermissions");
            assert_eq!(opened.current.as_deref(), Some("plan"));
            let on = connection.set_config("mode", "bypassPermissions").await.unwrap();
            assert_eq!(fake.config_changes(), json!([{ "configId": "mode", "value": "default" }]));
            assert_eq!(current(on.as_deref()), "bypassPermissions");
            fake.request("session/request_permission", request("fake-session-1")).await;
            assert_eq!(harness.last_permission()["autoApprove"], true);
            fake.request("session/request_permission", request("child-1")).await;
            assert_eq!(harness.last_permission()["autoApprove"], true);
            harness.forget_updates();
            fake.update("fake-session-1", json!({ "sessionUpdate": "current_mode_update", "currentModeId": "default" }));
            rt::sleep(5).await;
            assert_eq!(harness.updates(), json!([]));
            let off = connection.set_config("mode", "acceptEdits").await.unwrap();
            assert_eq!(*fake.config_changes.borrow().last().unwrap(), json!({ "configId": "mode", "value": "accept-edits" }));
            assert_eq!(current(off.as_deref()), "acceptEdits");
            fake.request("session/request_permission", request("fake-session-1")).await;
            assert!(harness.last_permission().get("autoApprove").is_none());
        });
    }

    #[test]
    fn 권한_건너뛰기로_띄운_세션은_처음부터_그_모드다_계획_모드로_이어_열렸으면_default_로_둔다_모델만_묻는_기동에는_더하지_않는다() {
        run(async {
            let skipped = harness(Options {
                spec: Some(spec_with(|spec| spec.skip_permissions = true)),
                open: resume("old", true),
                stdio: with_modes(modes("plan", &AGY_MODES)),
                ..Options::default()
            });
            let opened = skipped.connection.open().await.unwrap();
            assert_eq!(skipped.fake.config_changes(), json!([{ "configId": "mode", "value": "default" }]));
            assert_eq!(opened.modes.unwrap().current.as_deref(), Some("bypassPermissions"));
            assert_eq!(current(opened.config_options.as_deref()), "bypassPermissions");
            let bare = harness(Options {
                spec: Some(spec_with(|spec| {
                    spec.bare = true;
                    spec.skip_permissions = true;
                })),
                stdio: with_modes(modes("default", &AGY_MODES)),
                ..Options::default()
            });
            assert_eq!(mode_ids(&bare.connection.open().await.unwrap().modes.unwrap().modes), ["default", "acceptEdits", "auto", "plan"]);
            bare.fake.request("session/request_permission", request("fake-session-1")).await;
            assert!(bare.last_permission().get("autoApprove").is_none());
        });
    }

    #[test]
    fn agy_의_모드를_바꾸지_못하면_켜기는_켜지지_않고_끄기는_그래도_꺼진다() {
        run(async {
            let harness = harness(Options { stdio: with_modes(modes("plan", &AGY_MODES)), ..Options::default() });
            let (fake, connection) = (&harness.fake, &harness.connection);
            connection.open().await.unwrap();
            *fake.config_error.borrow_mut() = fault(-32603, "모드를 못 바꿈");
            fails(connection.set_config("mode", "bypassPermissions").await, "모드를 못 바꿈");
            fake.request("session/request_permission", request("fake-session-1")).await;
            assert!(harness.last_permission().get("autoApprove").is_none());
            *fake.config_error.borrow_mut() = None;
            connection.set_config("mode", "bypassPermissions").await.unwrap();
            *fake.config_error.borrow_mut() = fault(-32603, "모드를 못 바꿈");
            fails(connection.set_config("mode", "plan").await, "모드를 못 바꿈");
            assert_eq!(*harness.heard.updates.borrow().last().unwrap(), json!({ "kind": "mode", "modeID": "default" }));
            fake.request("session/request_permission", request("fake-session-1")).await;
            assert!(harness.last_permission().get("autoApprove").is_none());
        });
    }

    #[test]
    fn 세션_도는_턴에서_건너뛰기를_고르면_그_뒤의_요청을_앱이_허용한다_관문이_묻게_한_것과_판정하지_못한_것은_사람에게_남긴다() {
        run(async {
            let fake = FakeAgy::new(with_modes(modes("default", &AGY_MODES)));
            let spec = spec_with(|spec| spec.gate_command = Some(Rc::new(|_| "acme".to_owned())));
            let definition = agy_agent(AgyAgentOptions { workspace: "/tmp/unused".to_owned(), ..AgyAgentOptions::default() });
            let command = AgentLaunchCommand { cwd: spec.cwd.clone(), ..AgentLaunchCommand::default() };
            let mut wire = AgyConnectionInit::new(spec.clone(), SessionOpen::New, command);
            wire.transport = Some(fake.clone());
            let mut init = AgentSessionInit::new("bypass", definition, spec);
            init.claims = Some(SessionClaims::new(|_| Ok(false)));
            init.connection = Some(AgyConnection::new(wire));
            let session = AgentSession::new(init);
            let pending: Rc<RefCell<Vec<(String, Value)>>> = Rc::default();
            let open = pending.clone();
            session.listen(move |event| match event {
                SessionEvent::Permission { request_id, request } => open.borrow_mut().push((request_id.clone(), value(request))),
                SessionEvent::Answered { request_id, .. } | SessionEvent::Withdrawn { request_id, .. } => {
                    open.borrow_mut().retain(|(id, _)| id != request_id);
                }
                _ => {}
            });
            let set_mode = |mode: &str| {
                let options = session.config_options();
                let id = config_by_category(Some(&options), "mode").map_or("mode", |option| &option.id);
                let change = session.set_config(id, mode);
                rt::spawn(async move {
                    let _ = change.await;
                });
            };
            let ask = |id: &str, command: &str| {
                fake.request(
                    "session/request_permission",
                    merged(
                        request(&fake.session_id()),
                        json!({ "toolCall": { "toolCallId": id, "name": "run_command", "kind": "execute", "rawInput": { "CommandLine": command } } }),
                    ),
                )
            };
            let refuse = || {
                let id = pending.borrow()[0].0.clone();
                session.respond(&id, deciding("deny", None));
            };
            let finish = Deferred::new();
            let held = finish.clone();
            fake.script(move |_, _| {
                let held = held.clone();
                async move {
                    held.wait().await;
                    Ok(None)
                }
            });
            let first = session.clone();
            session.start_with(move || first.dispatch(say("해 줘"), None)).unwrap();
            until(|| fake.prompts.borrow().len() == 1).await;
            set_mode("bypassPermissions");
            until(|| session.mode().as_deref() == Some("bypassPermissions")).await;
            assert!(session.turn_active());
            session.note_passed("Bash", Some("npm test"));
            assert_eq!(ask("c1", "npm test").await, json!({ "outcome": { "outcome": "selected", "optionId": "allow" } }));
            assert!(pending.borrow().is_empty());
            drop(ask("c2", "npm test"));
            until(|| pending.borrow().len() == 1).await;
            refuse();
            until(|| pending.borrow().is_empty()).await;
            session.note_passed("Bash", Some("ls"));
            drop(ask("c3", "rm -rf build"));
            until(|| pending.borrow().len() == 1).await;
            refuse();
            until(|| pending.borrow().is_empty()).await;
            session.note_guard("Bash", Some("gh pr comment 1"), "관문이 물었습니다");
            drop(ask("c4", "gh pr comment 1"));
            until(|| pending.borrow().len() == 1).await;
            assert_eq!(pending.borrow()[0].1["guardReason"], "관문이 물었습니다");
            refuse();
            until(|| pending.borrow().is_empty()).await;
            set_mode("default");
            until(|| session.mode().as_deref() == Some("default")).await;
            session.note_passed("Bash", Some("npm test"));
            drop(ask("c5", "npm test"));
            until(|| pending.borrow().len() == 1).await;
            let id = pending.borrow()[0].0.clone();
            session.respond(&id, deciding("allow", None));
            finish.resolve(());
            session.close(CLOSE).await;
        });
    }

    #[test]
    fn 실행_인자_주_에이전트를_싣고_권한_건너뛰기는_연결이_한다_stdio_에_길이_없는_칸은_띄우기를_거절한다() {
        korean();
        let root = tempfile::tempdir().unwrap();
        let root = root.path().to_string_lossy().into_owned();
        let definition = agy_agent(AgyAgentOptions { workspace: root.clone(), ..AgyAgentOptions::default() });
        assert_eq!(definition.command(&base_spec()).unwrap().argv, ["/bin/agy", "acp", "--add-dir", &root]);
        let persona = spec_with(|spec| {
            spec.persona = Some("review-agent".to_owned());
            spec.skip_permissions = true;
        });
        assert_eq!(definition.command(&persona).unwrap().argv, ["/bin/agy", "acp", "--agent", "review-agent", "--add-dir", &root]);
        fails(definition.validate(&spec_with(|spec| spec.thinking_off = true)), "생각");
        fails(definition.validate(&spec_with(|spec| spec.denied_tools = Some(vec!["Bash".to_owned()]))), "관문");
        definition
            .validate(&spec_with(|spec| {
                spec.bare = true;
                spec.isolated = true;
            }))
            .unwrap();
    }

    #[test]
    fn 하위_에이전트를_띄우는_호출에는_중립_표식을_단다_관문의_말씨가_권한_요청의_셸_명령을_읽는다() {
        let launched = decoded(json!({
            "sessionUpdate": "tool_call", "toolCallId": "c1", "name": "invoke_subagent", "kind": "other", "status": "in_progress",
            "rawInput": { "Role": "Test Runner", "TypeName": "research", "Prompt": "테스트를 돌려라\n둘째 줄", "Model": "gemini-3.8-flash" },
        }));
        assert_eq!(launched["kind"], "toolCall");
        assert_eq!(
            launched["update"]["subagent"],
            json!({ "type": "research", "task": "Test Runner", "prompt": "테스트를 돌려라\n둘째 줄", "model": "gemini-3.8-flash" })
        );
        let other = decoded(json!({
            "sessionUpdate": "tool_call", "toolCallId": "c2", "name": "run_command", "kind": "execute", "status": "in_progress", "rawInput": { "CommandLine": "ls" },
        }));
        assert_eq!(other["kind"], "toolCall");
        assert!(other["update"].get("subagent").is_none());
        let definition = agy_agent(AgyAgentOptions { workspace: "/tmp/unused".to_owned(), ..AgyAgentOptions::default() });
        let command = |input: Value| definition.gate().command(&input);
        assert_eq!(command(json!({ "CommandLine": "npm test" })).as_deref(), Some("npm test"));
        assert_eq!(command(json!({ "Input": "y" })).as_deref(), Some("y"));
        assert_eq!(command(json!({ "Query": "x" })), None);
    }

    #[test]
    fn 입력에서_화면이_먼저_보는_것을_뽑아_싣는다_화면은_이_에이전트의_칸_이름을_모른다() {
        let facts = |input: Value| {
            let update = decoded(
                json!({ "sessionUpdate": "tool_call", "toolCallId": "c", "name": "tool", "kind": "other", "status": "in_progress", "rawInput": input }),
            );
            assert_eq!(update["kind"], "toolCall");
            update["update"].get("facts").cloned()
        };
        let cases = [
            (json!({ "CommandLine": "npm test", "Cwd": "/repo", "toolSummary": "테스트를 돌린다" }), json!({ "command": "npm test", "summary": "npm test" })),
            (json!({ "Path": "/repo/src/a.ts", "StartLine": 1 }), json!({ "path": "/repo/src/a.ts", "summary": "a.ts" })),
            (json!({ "AbsolutePath": "/repo/src/a.ts" }), json!({ "path": "/repo/src/a.ts", "summary": "a.ts" })),
            (json!({ "TargetFile": "/repo/b.ts", "CodeContent": "x" }), json!({ "path": "/repo/b.ts", "summary": "b.ts" })),
            (json!({ "Url": "https://example.com/a" }), json!({ "url": "https://example.com/a", "summary": "https://example.com/a" })),
            (json!({ "SearchPath": "/repo", "Query": "정렬" }), json!({ "summary": "/repo" })),
            (json!({ "zeta": "값", "toolSummary": "요약" }), json!({ "summary": "값" })),
            (json!({ "toolSummary": "요약", "count": 3 }), json!({ "summary": "요약" })),
            (json!({ "command": "ls", "description": "목록" }), json!({ "command": "ls", "summary": "목록" })),
        ];
        for (input, expected) in cases {
            assert_eq!(facts(input), Some(expected));
        }
        assert_eq!(facts(json!({})), None);
        has(
            asked(json!({ "toolCall": { "toolCallId": "p", "name": "run_command", "kind": "execute", "rawInput": { "CommandLine": "ls" } }, "options": [] })),
            json!({ "input": { "CommandLine": "ls" }, "facts": { "command": "ls", "summary": "ls" } }),
        );
    }
}

mod language_server_로_하는_일_작업_멈추기와_제목 {
    use super::*;

    #[test]
    fn 제목은_대화의_주석에_건다() {
        run(async {
            let server = Rc::new(fake_server(json!({})));
            let harness = harness(served(&server));
            assert!(harness.connection.open().await.unwrap().abilities.rename);
            harness.connection.rename("결제 리팩터링").unwrap().await.unwrap();
            assert_eq!(
                server.last(),
                json!({
                    "method": "UpdateConversationAnnotations",
                    "body": { "cascadeIds": ["fake-session-1"], "annotations": { "title": "결제 리팩터링" }, "mergeAnnotations": true },
                })
            );
        });
    }

    #[test]
    fn 뒤로_넘어간_명령은_그_단계를_취소해_멈춘다_단계는_상태_흐름이_안다() {
        run(async {
            let flow = fake_flow();
            let server = Rc::new(fake_server(json!({})).streaming(&flow));
            let harness = harness(served(&server));
            let connection = &harness.connection;
            flow.push("fake-session-1", idle());
            assert!(connection.open().await.unwrap().abilities.stop_task);
            flow.push(
                "fake-session-1",
                steps_update(&[(4, step("GENERIC", "RUNNING", json!({ "metadata": { "toolCall": { "id": "call-4", "name": "run_command" } } })))]),
            );
            flow.push(
                "fake-session-1",
                json!({ "backgroundTasksUpdate": { "backgroundTasks": [{ "taskSnapshot": { "taskId": "s/task-4", "description": "sleep 120", "stepIndex": 4 }, "step": step("GENERIC", "RUNNING", calling("call-4")) }] } }),
            );
            until(|| !harness.heard.tasks.borrow().is_empty()).await;
            let id = harness.heard.tasks.borrow()[0]["id"].as_str().unwrap().to_owned();
            connection.stop_task(&id).unwrap().await.unwrap();
            assert_eq!(server.last(), json!({ "method": "CancelCascadeSteps", "body": { "cascadeId": "fake-session-1", "stepIndices": [4] } }));
            let unknown = connection.stop_task("tool:모르는-호출").unwrap().await.unwrap_err();
            assert_eq!(agent_error_code(&unknown), Some(AgentErrorCode::NotFound));
            connection.close(CLOSE).await.unwrap();
        });
    }

    #[test]
    fn 상태_흐름에_붙지_못한_세션은_작업을_하나씩_멈추는_길이_없다() {
        run(async {
            let harness = harness(served(&Rc::new(fake_server(json!({})))));
            assert!(!harness.connection.open().await.unwrap().abilities.stop_task);
        });
    }
}

mod 세션에_실은_mcp_도구의_결과 {
    use super::*;

    const STAMPED: &str = "Created At: 2026-11-26T02:12:54+09:00\nCompleted At: 2026-11-26T02:12:54+09:00\n";

    fn call(id: &str, status: &str, extra: Value) -> Value {
        let kind = if status == "pending" { "tool_call" } else { "tool_call_update" };
        merged(json!({ "sessionUpdate": kind, "toolCallId": id, "status": status }), extra)
    }

    fn tool_step(id: &str, result: Option<Value>) -> Value {
        let mut generic = json!({ "args": {} });
        if let Some(result) = result {
            generic["result"] = result;
        }
        json!({
            "type": "CORTEX_STEP_TYPE_GENERIC", "status": "CORTEX_STEP_STATUS_DONE", "metadata": { "toolCall": { "id": id, "name": "mcp_turn_update_plan" } },
            "generic": generic,
        })
    }

    fn results(updates: &[Value]) -> Vec<Value> {
        updates
            .iter()
            .filter(|update| update["kind"] == "toolCall")
            .map(|update| update["update"].clone())
            .filter(|update| update.get("text").is_some() || update.get("images").is_some())
            .collect()
    }

    fn texts(updates: &[Value]) -> Value {
        results(updates).iter().map(|update| json!([update["toolCallId"], update["text"]])).collect()
    }

    #[test]
    fn 단계의_글에서_agy_가_붙인_시각_줄과_떼어_낸_그림의_자리를_뗀다() {
        assert_eq!(agy_result_text(Some(&format!("{STAMPED}echo:hi\nsecond line"))).as_deref(), Some("echo:hi\nsecond line"));
        assert_eq!(
            agy_result_text(Some(&format!("{STAMPED}shot ok\n[Resource offloaded to file:///h/brain/c/.system_generated/steps/6/media_0.png]"))).as_deref(),
            Some("shot ok")
        );
        assert_eq!(agy_result_text(Some(STAMPED)), None);
        assert_eq!(agy_result_text(Some("plain")).as_deref(), Some("plain"));
        let media = tool_step(
            "c",
            Some(
                json!({ "result": format!("{STAMPED}ok"), "media": [{ "mimeType": "image/png", "inlineData": "AAAA", "uri": "file:///x.png" }, { "mimeType": "audio/wav", "inlineData": "BBBB" }] }),
            ),
        );
        let result = agy_step_result(Some(&media)).unwrap();
        assert_eq!(result.text.as_deref(), Some("ok"));
        assert_eq!(value(result.images), json!([{ "mediaType": "image/png", "data": "AAAA" }]));
        assert!(agy_step_result(Some(&tool_step("c", None))).is_none());
    }

    #[test]
    fn 살아_있는_호출이_결과_없이_끝나면_서버의_단계에서_읽어_채운다_다른_도구와_결과를_실어_온_호출은_건드리지_않는다() {
        run(async {
            let server = Rc::new(fake_server(json!({ "GetCascadeTrajectorySteps": { "steps": [
                { "type": "CORTEX_STEP_TYPE_USER_INPUT" }, tool_step("call-1", Some(json!({ "result": format!("{STAMPED}Plan shown (3 steps).") }))),
                tool_step("call-3", Some(json!({ "result": format!("{STAMPED}ignored") }))),
            ] } })));
            let harness = harness(served(&server));
            harness.connection.open().await.unwrap();
            harness.fake.script(|wire, turn| async move {
                let sends = [
                    call("call-1", "pending", json!({ "name": "mcp_turn_update_plan", "title": "Run mcp_turn_update_plan", "rawInput": {} })),
                    call("call-1", "completed", json!({})),
                    call("call-2", "pending", json!({ "name": "run_command", "rawInput": { "CommandLine": "ls" } })),
                    call("call-2", "completed", json!({ "rawOutput": { "output": "a" } })),
                    call("call-3", "pending", json!({ "name": "mcp_turn_wrap_up", "rawInput": {} })),
                    call("call-3", "completed", json!({ "content": [{ "type": "content", "content": { "type": "text", "text": "제 글" } }] })),
                ];
                for update in sends {
                    wire.update(&turn.session_id, update);
                }
                Ok(Some("end_turn".to_owned()))
            });
            harness.connection.prompt(say("go")).await.unwrap();
            let heard = &harness.heard.updates;
            until(|| results(&heard.borrow()).iter().any(|update| update["text"] == "Plan shown (3 steps).")).await;
            let seen: Vec<Value> = results(&heard.borrow()).iter().map(|update| json!([update["toolCallId"], update["text"], update["status"]])).collect();
            assert_eq!(Value::Array(seen), json!([["call-3", "제 글", "completed"], ["call-1", "Plan shown (3 steps).", null]]));
            assert_eq!(server.methods().iter().filter(|method| *method == "GetCascadeTrajectorySteps").count(), 1);
        });
    }

    #[test]
    fn 다시_흘려_받은_대화는_디스크의_대화에서_읽어_채운다_맨몸으로_띄운_연결도_같다_거기_없는_것만_서버에_묻는다() {
        run(async {
            let replay = vec![
                call("call-1", "completed", json!({ "sessionUpdate": "tool_call", "name": "mcp_turn_update_plan", "rawInput": {} })),
                call("call-2", "completed", json!({ "sessionUpdate": "tool_call", "name": "mcp_preview_preview_screenshot", "rawInput": {} })),
                call("call-9", "completed", json!({ "sessionUpdate": "tool_call", "name": "read_file", "rawInput": { "Path": "/a" } })),
            ];
            let asked: Rc<RefCell<Vec<String>>> = Rc::default();
            let noted = asked.clone();
            let on_disk: Rc<OnDisk> = Rc::new(move |session_id| {
                noted.borrow_mut().push(session_id.to_owned());
                let text = |text: &str| AgyToolResult { text: Some(text.to_owned()), images: None };
                IndexMap::from([("call-1".to_owned(), text("Plan shown.")), ("call-9".to_owned(), text("읽기의 결과는 채우지 않는다"))])
            });
            let bare = harness(Options {
                spec: Some(spec_with(|spec| spec.bare = true)),
                open: resume("past", true),
                tool_results: Some(on_disk.clone()),
                ..Options::default()
            });
            *bare.fake.replay.borrow_mut() = replay.clone();
            bare.connection.open().await.unwrap();
            assert_eq!(texts(&bare.heard.updates.borrow()), json!([["call-1", "Plan shown."]]));
            assert_eq!(*asked.borrow(), ["past"]);
            let server = Rc::new(fake_server(json!({ "GetCascadeTrajectorySteps": { "steps": [
                tool_step("call-2", Some(json!({ "media": [{ "mimeType": "image/png", "inlineData": "AAAA" }] }))),
            ] } })));
            let live = harness(Options { open: resume("past", true), tool_results: Some(on_disk), ..served(&server) });
            *live.fake.replay.borrow_mut() = replay;
            live.connection.open().await.unwrap();
            let seen: Vec<Value> = results(&live.heard.updates.borrow())
                .iter()
                .map(|update| json!([update["toolCallId"], update["text"], update["images"].as_array().map(Vec::len)]))
                .collect();
            assert_eq!(Value::Array(seen), json!([["call-1", "Plan shown.", null], ["call-2", null, 1]]));
        });
    }

    #[test]
    fn 턴_끝에_다시_읽는_하위_대화의_호출에도_채운다() {
        run(async {
            let harness = harness(Options {
                children: vec!["child-1".into()],
                tool_results: Some(Rc::new(|id| {
                    let found = (id == "child-1").then(|| ("c-1".to_owned(), AgyToolResult { text: Some("하위 결과".to_owned()), images: None }));
                    found.into_iter().collect()
                })),
                ..Options::default()
            });
            harness.connection.open().await.unwrap();
            harness.fake.replays.borrow_mut().insert(
                "child-1".to_owned(),
                vec![call("c-1", "completed", json!({ "sessionUpdate": "tool_call", "name": "mcp_knowledge_search", "rawInput": {} }))],
            );
            let transcripts = value(harness.connection.subagents().unwrap().transcripts().await.unwrap());
            assert_eq!(texts(transcripts[0].as_array().unwrap()), json!([["c-1", "하위 결과"]]));
        });
    }
}
