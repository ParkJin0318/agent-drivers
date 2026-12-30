mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use agent_claude::{ClaudeAgentOptions, ClaudeLaunchSession, claude_agent, claude_arguments, claude_command, claude_content, parse_partial_json};
use agent_core::{
    AgentErrorCode, AgentInspectTopic, AgentMcpServer, AgentSessionSpec, ForkPoint, GateDecision, McpHeader, PromptFile, PromptInput, SessionOpen,
    SteerOutcome, SubagentDefinition, agent_error_code, set_app_name,
};
use agent_protocol::{ImageAttachment, McpAction, PermissionDecision, PromptOrigin};
use jskit::rt::{self, Deferred};
use serde_json::{Value, json};
use support::*;

fn flag<'a>(argv: &'a [String], name: &str) -> Option<&'a str> {
    argv.iter().position(|arg| arg == name).and_then(|at| argv.get(at + 1)).map(String::as_str)
}

fn holds(argv: &[String], name: &str) -> bool {
    argv.iter().any(|arg| arg == name)
}

fn arguments(spec: &AgentSessionSpec, session_id: &str, open: SessionOpen) -> Vec<String> {
    claude_arguments(spec, &ClaudeAgentOptions::default(), Some(&ClaudeLaunchSession { session_id: session_id.to_owned(), open }))
}

fn plain(spec: &AgentSessionSpec) -> Vec<String> {
    claude_arguments(spec, &ClaudeAgentOptions::default(), None)
}

fn env_of(spec: &AgentSessionSpec, key: &str) -> Option<String> {
    claude_command(spec, &ClaudeAgentOptions::default(), None).env.get(key).cloned()
}

fn resume(session_id: &str, replay: bool) -> SessionOpen {
    SessionOpen::Resume { session_id: session_id.to_owned(), replay }
}

fn fork(session_id: &str, at: Option<&str>) -> SessionOpen {
    SessionOpen::Fork { session_id: session_id.to_owned(), at: at.map(str::to_owned) }
}

fn selected(option_id: &str, feedback: Option<&str>) -> PermissionDecision {
    PermissionDecision::Selected { option_id: option_id.to_owned(), feedback: feedback.map(str::to_owned) }
}

fn pick(values: &[Value], keys: &[&str]) -> Value {
    values.iter().map(|value| keys.iter().map(|key| value[*key].clone()).collect::<Value>()).collect()
}

fn texts(updates: &[Value], kind: &str) -> Value {
    of_kind(updates, kind).iter().map(|update| update["text"].clone()).collect()
}

fn tool_states(updates: &[Value]) -> Value {
    let mut states = json!({});
    for update in of_kind(updates, "toolCall") {
        states[update["update"]["toolCallId"].as_str().unwrap()] = update["update"]["status"].clone();
    }
    states
}

mod 실행_인자 {
    use super::*;

    #[test]
    fn stream_json_으로_띄우고_조각_되울림_stdio_권한을_켠다_세션_id_는_띄우는_쪽이_정한다() {
        let argv = arguments(&base_spec(), "new-1", SessionOpen::New);
        assert_eq!(
            argv[..8],
            [
                "--output-format",
                "stream-json",
                "--verbose",
                "--input-format",
                "stream-json",
                "--include-partial-messages",
                "--replay-user-messages",
                "--permission-prompt-tool=stdio"
            ]
        );
        assert!(["--thinking=adaptive", "--thinking-display", "summarized"].iter().all(|name| holds(&argv, name)));
        assert_eq!(flag(&argv, "--session-id"), Some("new-1"));
        assert!(!holds(&argv, "--resume"));
    }

    #[test]
    fn 도는지_한가한지_알리게_env_를_준다_없으면_cli_는_상태를_알리지_않는다() {
        assert_eq!(env_of(&base_spec(), "CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS").as_deref(), Some("1"));
    }

    #[test]
    fn cli_의_헤드리스_이름_sdk_cli_으로_띄우고_요청에는_앱_이름을_붙인다_공식_sdk_이름_sdk_ts_은_쓰지_않는다() {
        assert_eq!(env_of(&base_spec(), "CLAUDE_CODE_ENTRYPOINT").as_deref(), Some("sdk-cli"));
        assert_eq!(env_of(&base_spec(), "CLAUDE_AGENT_SDK_CLIENT_APP").as_deref(), Some("agent-drivers"));
        set_app_name("acme").unwrap();
        let named = env_of(&base_spec(), "CLAUDE_AGENT_SDK_CLIENT_APP");
        set_app_name("agent-drivers").unwrap();
        assert_eq!(named.as_deref(), Some("acme"));
    }

    #[test]
    fn 사람이_쓰는_세션은_터미널처럼_artifact_도구를_켠다_헤드리스_온보딩_설정_프로브는_sdk_기본_끔_사람이_env_로_준_값은_그대로() {
        assert_eq!(env_of(&base_spec(), "CLAUDE_CODE_ARTIFACT").as_deref(), Some("1"));
        let patched = [
            AgentSessionSpec { bare: true, ..base_spec() },
            AgentSessionSpec { isolated: true, ..base_spec() },
            AgentSessionSpec { no_builtin_tools: true, ..base_spec() },
        ];
        for spec in patched {
            assert_eq!(env_of(&spec, "CLAUDE_CODE_ARTIFACT"), None);
        }
        let mut given = base_spec();
        given.env.insert("CLAUDE_CODE_ARTIFACT".to_owned(), "0".to_owned());
        assert_eq!(env_of(&given, "CLAUDE_CODE_ARTIFACT").as_deref(), Some("0"));
    }

    #[test]
    fn 이어_열기는_resume_갈래는_원본을_지점까지_담아_새_id_로_연다() {
        let resumed = arguments(&base_spec(), "old", resume("old", true));
        assert_eq!(flag(&resumed, "--resume"), Some("old"));
        assert!(!holds(&resumed, "--session-id"));
        let forked = arguments(&base_spec(), "new-2", fork("old", Some("uuid-9")));
        assert_eq!(flag(&forked, "--resume"), Some("old"));
        assert!(holds(&forked, "--fork-session"));
        assert_eq!(flag(&forked, "--session-id"), Some("new-2"));
        assert_eq!(flag(&forked, "--resume-session-at"), Some("uuid-9"));
    }

    #[test]
    fn 팩은_플러그인_폴더_앱_도구는_http_mcp_앱의_값은_플래그_층_떨어진_런은_사람의_설정을_싣지_않는다() {
        let header = McpHeader { name: "Authorization".to_owned(), value: "Bearer t".to_owned() };
        let spec = AgentSessionSpec {
            packs: vec!["/packs/a".to_owned(), "/packs/b".to_owned()],
            additional_directories: vec!["/extra".to_owned()],
            isolated: true,
            no_builtin_tools: true,
            thinking_off: true,
            mcp_servers: vec![AgentMcpServer { name: "turn".to_owned(), url: "http://127.0.0.1:1/mcp/k/turn".to_owned(), headers: vec![header] }],
            ..base_spec()
        };
        let options =
            ClaudeAgentOptions { flag_settings: Some(Rc::new(|| json!({ "enabledPlugins": { "acme@skills-dir": false } }).as_object().unwrap().clone())) };
        let argv = claude_arguments(&spec, &options, None);
        let packs: Vec<&String> = argv.iter().zip(argv.iter().skip(1)).filter(|(name, _)| *name == "--plugin-dir").map(|(_, value)| value).collect();
        assert_eq!(packs, ["/packs/a", "/packs/b"]);
        assert_eq!(flag(&argv, "--add-dir"), Some("/extra"));
        assert_eq!(flag(&argv, "--setting-sources"), Some(""));
        assert_eq!(flag(&argv, "--tools"), Some(""));
        assert!(holds(&argv, "--thinking=disabled"));
        assert_eq!(flag(&argv, "--settings"), Some(r#"{"enabledPlugins":{"acme@skills-dir":false},"disableClaudeAiConnectors":true}"#));
        assert_eq!(
            flag(&argv, "--mcp-config"),
            Some(r#"{"mcpServers":{"turn":{"type":"http","url":"http://127.0.0.1:1/mcp/k/turn","headers":{"Authorization":"Bearer t"}}}}"#)
        );
    }

    #[test]
    fn 사람_턴의_그림은_image_블록_파일은_링크_글_블록_하나씩이다() {
        let input = PromptInput {
            text: "봐 줘".to_owned(),
            images: vec![ImageAttachment { id: "i".to_owned(), media_type: "image/png".to_owned(), data: vec![1, 2] }],
            files: vec![PromptFile { path: "/w/a b.txt".to_owned(), directory: false }, PromptFile { path: "/w/src".to_owned(), directory: true }],
            origin: None,
        };
        assert_eq!(
            Value::Array(claude_content(&input)),
            json!([
                { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AQI=" } },
                { "type": "text", "text": "봐 줘" },
                { "type": "text", "text": "[@a b.txt](file:///w/a%20b.txt)" },
                { "type": "text", "text": "[@src/](file:///w/src)" },
            ])
        );
    }
}

mod 기동 {
    use super::*;

    #[test]
    fn initialize_에_프롬프트_끝과_관문_훅을_싣고_답에서_모델_노력도_모드를_설정으로_짓는다() {
        run(async {
            let spec = AgentSessionSpec { system_prompt_append: Some("앱의 계약".to_owned()), gate: Some(Rc::new(|_| None)), ..base_spec() };
            let made = harness_with(spec, SessionOpen::New);
            let opened = made.connection.open().await.unwrap();
            let initialize = &made.fake.asked("initialize")[0];
            has(initialize, json!({ "appendSystemPrompt": "앱의 계약", "promptSuggestions": true, "perTaskStopAffordance": true }));
            assert_eq!(
                initialize["hooks"],
                json!({
                    "PreToolUse": [{ "matcher": "Bash|Monitor|Grep|Glob|mcp__.*", "hookCallbackIds": ["drivers_gate"], "timeout": 60 }],
                    "PreSkillShellCommand": [{ "hookCallbackIds": ["drivers_gate_skill_shell"], "timeout": 60 }],
                })
            );
            assert_eq!(
                value(opened.abilities),
                json!({
                    "fork": true, "steering": true, "denyFeedback": true, "sideQuestion": true, "stopTask": true, "mcpControl": true,
                    "taskOutput": true, "fileRewind": true, "reload": true, "inspect": true, "background": true, "rename": true,
                })
            );
            let options = value(opened.config_options.unwrap());
            let options = options.as_array().unwrap();
            assert_eq!(
                pick(options, &["id", "category", "currentValue"]),
                json!([["model", "model", "sonnet"], ["effort", "thought_level", "default"], ["mode", "mode", "default"]])
            );
            assert_eq!(pick(options[0]["options"].as_array().unwrap(), &["value"]), json!([["default"], ["sonnet"], ["haiku"]]));
            assert_eq!(pick(options[1]["options"].as_array().unwrap(), &["value"]), json!([["default"], ["low"], ["medium"], ["high"]]));
            let modes: Vec<String> = opened.modes.unwrap().modes.into_iter().map(|mode| mode.id).collect();
            assert_eq!(modes, ["default", "acceptEdits", "plan", "auto", "bypassPermissions"]);
            assert_eq!(
                of_kind(&made.updates(), "commands")[0],
                json!({ "kind": "commands", "commands": [{ "name": "compact", "description": "Compact the conversation", "hint": "[instructions]" }] })
            );
            until(|| !of_kind(&made.updates(), "usage").is_empty()).await;
            assert_eq!(of_kind(&made.updates(), "usage")[0], json!({ "kind": "usage", "used": 1200, "size": 200_000 }));
        });
    }

    #[test]
    fn 관문이_없는_세션은_훅을_걸지_않는다() {
        run(async {
            let made = opened().await;
            assert_eq!(made.fake.asked("initialize")[0].get("hooks"), None);
        });
    }

    #[test]
    fn 로그인_전이면_agentauthrequired_를_던진다() {
        run(async {
            let made = harness();
            *made.fake.initialize.borrow_mut() = json!({ "account": { "apiProvider": "firstParty", "apiKeySource": "none", "tokenSource": "none" } });
            let error = made.connection.open().await.unwrap_err();
            assert_eq!(agent_error_code(&error), Some(AgentErrorCode::AuthRequired));
        });
    }

    #[test]
    fn 세션_없이_묻기는_initialize_만_보낸다() {
        run(async {
            let made = harness_with(AgentSessionSpec { bare: true, ..base_spec() }, SessionOpen::New);
            let options = made.connection.options().await.unwrap();
            assert_eq!(options.config_options.iter().find(|option| option.id == "model").unwrap().options.len(), 3);
            assert_eq!(made.fake.asked("initialize"), [json!({ "subtype": "initialize" })]);
            assert!(made.fake.users.borrow().is_empty());
        });
    }

    #[test]
    fn 묻는_순서는_initialize_설정과_판_맥락과_mcp_다() {
        run(async {
            let made = opened().await;
            let sent: Vec<String> = made.fake.requests.borrow().iter().map(|request| request["subtype"].as_str().unwrap().to_owned()).collect();
            assert_eq!(sent, ["initialize", "get_settings", "get_binary_version", "get_context_usage", "mcp_status"]);
        });
    }

    #[test]
    fn 프로세스가_끝나면_열린_프롬프트를_거절하고_끝을_알린다() {
        run(async {
            let made = opened().await;
            made.fake.script(|_, _| {});
            let turn = made.say("오래");
            made.fake.exit(1, " 죽었다 ");
            fails(turn.await, "Claude 프로세스가 끝났습니다.");
            until(|| !made.seen.exits.borrow().is_empty()).await;
            assert_eq!(*made.seen.exits.borrow(), [(1, " 죽었다 ".to_owned())]);
            assert!(!made.connection.is_running());
            fails(made.connection.set_config("fast", "on").await, "죽었다");
        });
    }
}

mod 턴 {
    use super::*;

    #[test]
    fn 조각으로_온_글은_한_번만_내고_도구_호출은_카드로_열고_결과로_닫는다_턴의_끝은_result_다() {
        run(async {
            let made = opened().await;
            made.clear();
            made.fake.script(|claude, _| {
                stream_tool(claude, "msg_1", "toolu_1", "Bash", json!({ "command": "echo hi" }));
                tool_result(claude, "toolu_1", "hi", json!({ "tool_use_result": { "stdout": "hi", "stderr": "" } }));
                stream_text(claude, "msg_2", "했습니다", None);
                claude.result(json!({}));
            });
            let result = made.say("해 줘").await.unwrap();
            assert_eq!(
                value(result),
                json!({ "stopReason": "end_turn", "usage": { "inputTokens": 10, "outputTokens": 5, "cachedReadTokens": 100, "totalTokens": 115 } })
            );
            let user = made.fake.users.borrow()[0].clone();
            has(&user, json!({ "type": "user", "parent_tool_use_id": null, "message": { "role": "user", "content": [{ "type": "text", "text": "해 줘" }] } }));
            let updates = made.updates();
            assert_eq!(of_kind(&updates, "userRecorded")[0], json!({ "kind": "userRecorded", "messageID": user["uuid"] }));
            let tools = of_kind(&updates, "toolCall");
            let states: Vec<Value> = tools.iter().map(|tool| json!([tool["created"], tool["update"]["status"]])).collect();
            assert_eq!(states, [json!([true, "pending"]), json!([false, "in_progress"]), json!([false, "completed"])]);
            has(
                &tools[1]["update"],
                json!({ "toolCallId": "toolu_1", "name": "Bash", "kind": "execute", "title": "echo hi", "rawInput": { "command": "echo hi" } }),
            );
            assert_eq!(tools[2]["update"]["text"], "hi");
            assert_eq!(of_kind(&updates, "agentText"), [json!({ "kind": "agentText", "text": "했습니다", "messageID": "msg_2" })]);
            has(of_kind(&updates, "usage").last().unwrap(), json!({ "kind": "usage", "size": 200_000, "cost": { "amount": 0.25, "currency": "USD" } }));
        });
    }

    #[test]
    fn 그림을_돌려준_도구_결과는_그림을_갱신에_싣고_구조화_값에서_본문을_뗀다() {
        run(async {
            let made = opened().await;
            made.clear();
            made.fake.script(|claude, _| {
                let image = json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } });
                stream_tool(claude, "msg_1", "toolu_1", "Read", json!({ "file_path": "/tmp/repo/shot.png" }));
                claude.emit(json!({
                    "type": "user", "parent_tool_use_id": null,
                    "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": [image, { "type": "text", "text": "8x8" }] }] },
                    "tool_use_result": { "type": "image", "file": { "base64": "iVBORw0KGgo=", "type": "image/png", "originalSize": 75 } },
                }));
                stream_tool(claude, "msg_2", "toolu_2", "Bash", json!({ "command": "echo hi" }));
                tool_result(claude, "toolu_2", "hi", json!({ "tool_use_result": { "stdout": "hi", "stderr": "" } }));
                claude.result(json!({}));
            });
            made.say("이 그림 봐 줘").await.unwrap();
            let done: Vec<Value> =
                of_kind(&made.updates(), "toolCall").iter().map(|update| update["update"].clone()).filter(|update| update["status"] == "completed").collect();
            has(&done[0], json!({ "toolCallId": "toolu_1", "text": "8x8", "images": [{ "mediaType": "image/png", "data": "iVBORw0KGgo=" }] }));
            assert_eq!(done[0]["rawOutput"], json!({ "type": "image", "file": { "type": "image/png", "originalSize": 75 } }));
            assert_eq!(done[1].get("images"), None);
            assert_eq!(done[1]["rawOutput"], json!({ "stdout": "hi", "stderr": "" }));
        });
    }

    #[test]
    fn 하위_에이전트의_메시지는_띄운_호출_아래에_단다() {
        run(async {
            let made = opened().await;
            made.clear();
            made.fake.script(|claude, _| {
                stream_text(claude, "msg_sub", "하위 답", Some("toolu_agent"));
                claude.result(json!({}));
            });
            made.say("찾아 줘").await.unwrap();
            assert_eq!(
                of_kind(&made.updates(), "agentText")[0],
                json!({ "kind": "agentText", "text": "하위 답", "messageID": "msg_sub", "parentToolUseID": "toolu_agent" })
            );
            assert!(of_kind(&made.updates(), "usage").iter().all(|update| update["used"] != 1000));
        });
    }

    #[test]
    fn 오류로_끝난_턴은_던지고_요청_수_한도는_그_까닭으로_끝난다() {
        run(async {
            let made = opened().await;
            made.fake.script(|claude, _| claude.result(json!({ "subtype": "success", "is_error": true, "result": "API Error: overloaded" })));
            fails(made.say("가").await, "API Error: overloaded");
            made.fake.script(|claude, _| claude.result(json!({ "subtype": "error_max_turns", "is_error": true })));
            assert_eq!(made.say("나").await.unwrap().stop_reason, "max_turn_requests");
            made.fake.script(|claude, _| claude.result(json!({ "subtype": "error_during_execution", "errors": ["하나", 2, "둘"] })));
            fails(made.say("다").await, "하나\n둘");
            made.fake.script(|claude, _| claude.result(json!({ "subtype": "error_during_execution" })));
            fails(made.say("라").await, "error_during_execution");
        });
    }

    #[test]
    fn 끼워_넣기는_도는_턴에_priority_next_로_쓴다_도는_턴이_없으면_넣지_않는다() {
        run(async {
            let made = opened().await;
            assert_eq!(made.connection.steer(PromptInput::text("혼자")).await.unwrap(), SteerOutcome::Idle);
            let finish = Deferred::new();
            let gate = finish.clone();
            made.fake.script_with(move |claude, message| {
                let gate = gate.clone();
                async move {
                    if message.get("priority").is_none() {
                        gate.wait().await;
                        claude.result(json!({}));
                    }
                }
            });
            let turn = made.connection.prompt(PromptInput::text("첫"));
            until(|| made.fake.users.borrow().len() == 1).await;
            assert_eq!(made.connection.steer(PromptInput::text("끼움")).await.unwrap(), SteerOutcome::Injected);
            until(|| made.fake.users.borrow().len() == 2).await;
            has(&made.fake.users.borrow()[1], json!({ "priority": "next", "message": { "content": [{ "type": "text", "text": "끼움" }] } }));
            finish.resolve(());
            assert_eq!(turn.await.unwrap().stop_reason, "end_turn");
        });
    }

    #[test]
    fn 줄_선_프롬프트가_앞_턴에_합쳐지면_한가해질_때_함께_끝난다() {
        run(async {
            let made = opened().await;
            let count = Cell::new(0);
            made.fake.script(move |claude, _| {
                count.set(count.get() + 1);
                if count.get() == 2 {
                    claude.result(json!({}));
                }
            });
            let first = made.connection.prompt(PromptInput::text("하나"));
            let second = made.connection.prompt(PromptInput::text("둘"));
            assert_eq!(first.await.unwrap().stop_reason, "end_turn");
            assert_eq!(second.await.unwrap().stop_reason, "end_turn");
        });
    }

    fn interrupted(made: &Harness, before: Option<Value>, patch: Value) {
        let fake = Rc::downgrade(&made.fake);
        made.fake.reply_with("interrupt", move |_| {
            let fake = fake.upgrade().unwrap();
            if let Some(before) = &before {
                fake.emit(before.clone());
            }
            fake.result(patch.clone());
            Ok(json!({}))
        });
    }

    #[test]
    fn 멈추면_interrupt_를_보내고_그_턴은_cancelled_로_끝난다() {
        run(async {
            let made = opened().await;
            made.fake.script(|_, _| {});
            interrupted(&made, None, json!({ "subtype": "error_during_execution", "is_error": true, "stop_reason": null }));
            let turn = made.connection.prompt(PromptInput::text("길게"));
            until(|| made.fake.users.borrow().len() == 1).await;
            made.connection.cancel();
            assert_eq!(turn.await.unwrap().stop_reason, "cancelled");
            assert_eq!(made.fake.asked("interrupt").len(), 1);
        });
    }

    #[test]
    fn 입력을_쓰는_도중에_멈춘_도구_호출은_턴이_끝날_때_닫는다_cli_는_그_호출의_결과를_보내지_않는다() {
        run(async {
            let made = opened().await;
            let fake = &made.fake;
            fake.script(|_, _| {});
            interrupted(
                &made,
                Some(
                    json!({ "type": "user", "parent_tool_use_id": null, "message": { "role": "user", "content": [{ "type": "text", "text": "[Request interrupted by user]" }] } }),
                ),
                json!({ "subtype": "error_during_execution", "is_error": true, "stop_reason": null, "terminal_reason": "aborted_streaming" }),
            );
            let turn = made.connection.prompt(PromptInput::text("긴 파일을 써 줘"));
            until(|| fake.users.borrow().len() == 1).await;
            stream_tool(fake, "m1", "toolu_done", "Read", json!({ "file_path": "/w/a.ts" }));
            tool_result(fake, "toolu_done", "본문", json!({}));
            let tool = |id: &str, name: &str| json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} } });
            stream_event(fake, json!({ "type": "message_start", "message": { "id": "m2" } }), None);
            stream_event(fake, tool("toolu_writing", "Write"), None);
            stream_event(fake, json!({ "type": "message_start", "message": { "id": "m3" } }), Some("toolu_agent"));
            stream_event(fake, tool("toolu_child", "Grep"), Some("toolu_agent"));
            until(|| made.updates().iter().any(|update| update["update"]["toolCallId"] == "toolu_child")).await;
            made.connection.cancel();
            assert_eq!(turn.await.unwrap().stop_reason, "cancelled");
            assert_eq!(tool_states(&made.updates()), json!({ "toolu_done": "completed", "toolu_writing": "failed", "toolu_child": "pending" }));
        });
    }

    #[test]
    fn 할일_도구는_카드가_아니라_할일_목록으로_낸다() {
        run(async {
            let made = opened().await;
            made.clear();
            made.fake.script(|claude, _| {
                let todos = json!({ "todos": [{ "content": "살피기", "status": "completed" }, { "content": "고치기", "status": "in_progress", "activeForm": "고치는 중" }] });
                stream_tool(claude, "msg_1", "toolu_todo", "TodoWrite", todos);
                tool_result(claude, "toolu_todo", "ok", json!({}));
                stream_tool(claude, "msg_2", "toolu_create", "TaskCreate", json!({ "subject": "테스트", "activeForm": "테스트하는 중" }));
                tool_result(claude, "toolu_create", "Task #7 created successfully: 테스트", json!({}));
                stream_tool(claude, "msg_3", "toolu_update", "TaskUpdate", json!({ "taskId": "7", "status": "in_progress" }));
                claude.result(json!({}));
            });
            made.say("계획").await.unwrap();
            assert!(of_kind(&made.updates(), "toolCall").is_empty());
            assert_eq!(
                of_kind(&made.updates(), "plan"),
                [
                    json!({ "kind": "plan", "entries": [{ "content": "살피기", "status": "completed" }, { "content": "고치는 중", "status": "in_progress" }] }),
                    json!({ "kind": "plan", "entries": [{ "content": "테스트", "status": "pending" }] }),
                    json!({ "kind": "plan", "entries": [{ "content": "테스트하는 중", "status": "in_progress" }] }),
                ]
            );
        });
    }

    #[test]
    fn 사람이_보낸_턴만_origin_에_사람이라고_밝힌다_앱이_넣은_턴과_밝히지_않은_턴은_싣지_않는다_cli_가_stdin_에서_받지_않는다() {
        run(async {
            let made = opened().await;
            let origins = [
                Some(PromptOrigin::Human),
                Some(PromptOrigin::AutoContinuation),
                Some(PromptOrigin::Peer { from: "s2".to_owned(), name: Some("옆 세션".to_owned()) }),
                None,
            ];
            for origin in origins {
                made.connection.prompt(PromptInput { origin, ..PromptInput::text("글") }).await.unwrap();
            }
            let sent: Vec<Option<Value>> = made.fake.users.borrow().iter().map(|message| message.get("origin").cloned()).collect();
            assert_eq!(sent, [Some(json!({ "kind": "human" })), None, None, None]);
        });
    }

    #[test]
    fn 턴의_끝과_한가함_사이에_보낸_다음_프롬프트는_앞_턴의_늦은_한가함에_풀리지_않는다() {
        run(async {
            let made = opened().await;
            made.fake.script_with(|claude, message| async move {
                if message["message"]["content"][0]["text"] == "첫" {
                    claude.result_only(json!({}));
                    until(|| claude.users.borrow().len() == 2).await;
                    claude.idle();
                    return;
                }
                rt::sleep(20).await;
                stream_text(&claude, "m2", "둘째의 답", None);
                claude.result(json!({ "stop_reason": "max_tokens" }));
            });
            assert_eq!(made.say("첫").await.unwrap().stop_reason, "end_turn");
            assert_eq!(made.say("둘째").await.unwrap().stop_reason, "max_tokens");
        });
    }

    #[test]
    fn cli_가_스스로_연_턴의_시작과_끝을_알린다_그_사이_보낸_프롬프트는_제_턴의_끝으로_끝난다() {
        run(async {
            let made = opened().await;
            let fake = &made.fake;
            fake.script(|_, _| {});
            fake.emit(json!({ "type": "system", "subtype": "task_notification", "task_id": "bg1", "status": "completed", "summary": "끝" }));
            fake.state("running");
            stream_text(fake, "m1", "빌드가 끝났습니다", None);
            until(|| made.turns().len() == 1).await;
            assert_eq!(made.turns(), [json!({ "kind": "began" })]);

            let settled = rt::start(made.connection.prompt(PromptInput::text("다음 일")));
            until(|| fake.users.borrow().len() == 1).await;
            fake.result_only(json!({ "origin": { "kind": "task-notification", "producer": "session-task" }, "user_message_uuids": [] }));
            until(|| made.turns().len() == 2).await;
            has(&made.turns()[1], json!({ "kind": "ended", "result": { "stopReason": "end_turn" } }));
            assert!(!settled.settled());

            stream_text(fake, "m2", "다음 일의 답", None);
            let uuid = fake.users.borrow()[0]["uuid"].clone();
            fake.result(json!({ "origin": { "kind": "human" }, "user_message_uuids": [uuid], "stop_reason": "max_tokens" }));
            assert_eq!(settled.wait().await.unwrap().stop_reason, "max_tokens");
            assert_eq!(made.turns().len(), 2);
            assert_eq!(texts(&made.updates(), "agentText"), json!(["빌드가 끝났습니다", "다음 일의 답"]));
        });
    }

    #[test]
    fn 스스로_연_턴도_멈출_수_있다_열린_프롬프트가_없어도_interrupt_를_보낸다() {
        run(async {
            let made = opened().await;
            made.connection.cancel();
            assert!(made.fake.asked("interrupt").is_empty());
            let patch = json!({ "subtype": "error_during_execution", "is_error": true, "stop_reason": null, "origin": { "kind": "task-notification" }, "user_message_uuids": [] });
            interrupted(&made, None, patch);
            made.fake.state("running");
            until(|| made.turns().len() == 1).await;
            made.connection.cancel();
            until(|| made.turns().len() == 2).await;
            assert_eq!(
                made.turns()[1],
                json!({ "kind": "ended", "result": { "stopReason": "cancelled", "usage": { "inputTokens": 10, "outputTokens": 5, "cachedReadTokens": 100, "totalTokens": 115 } } })
            );
        });
    }

    #[test]
    fn 끝을_알리지_않고_한가해진_제_턴은_한가함에_닫는다_프롬프트의_턴은_스스로_연_턴으로_알리지_않는다() {
        run(async {
            let made = opened().await;
            made.fake.state("running");
            made.fake.state("idle");
            until(|| made.turns().len() == 2).await;
            assert_eq!(made.turns(), [json!({ "kind": "began" }), json!({ "kind": "ended", "result": { "stopReason": "end_turn" } })]);
            made.say("안녕").await.unwrap();
            assert_eq!(made.turns().len(), 2);
        });
    }

    #[test]
    fn 명령의_출력이_사람_줄로_되울려도_보낸_턴의_기록_id_로_세지_않는다() {
        run(async {
            let made = opened().await;
            made.fake.script(|claude, message| {
                let line = |uuid: String, content: &str| json!({ "type": "user", "isReplay": true, "uuid": uuid, "parent_tool_use_id": null, "message": { "role": "user", "content": content } });
                claude.emit(line("stdout-line".to_owned(), "<local-command-stdout>Compacted </local-command-stdout>"));
                claude.emit(line(
                    format!("{}-command", message["uuid"].as_str().unwrap()),
                    "<command-name>/compact</command-name>\n<command-message>compact</command-message>\n<command-args></command-args>",
                ));
                claude.result(json!({}));
            });
            made.connection.prompt(PromptInput { origin: Some(PromptOrigin::Human), ..PromptInput::text("/compact") }).await.unwrap();
            let sent = made.fake.users.borrow()[0]["uuid"].as_str().unwrap().to_owned();
            assert_eq!(pick(&of_kind(&made.updates(), "userRecorded"), &["messageID"]), json!([[sent], [format!("{sent}-command")]]));
        });
    }

    #[test]
    fn 답이_늦거나_호출이_조용히_막힌_까닭을_안내로_낸다_api_재시도_묻지_않은_거절_로그인_실패() {
        run(async {
            let made = opened().await;
            made.clear();
            let fake = &made.fake;
            for (attempt, delay) in [(1, 500), (2, 1000), (3, 2000)] {
                fake.emit(
                    json!({ "type": "system", "subtype": "api_retry", "attempt": attempt, "max_retries": 10, "retry_delay_ms": delay, "error_status": 529 }),
                );
            }
            stream_text(fake, "m1", "답", None);
            fake.emit(json!({ "type": "system", "subtype": "api_retry", "attempt": 1, "max_retries": 1, "retry_delay_ms": 0, "error_status": null, "no_response": { "waited_ms": 60000, "retry_wait_ms": 120000 } }));
            fake.emit(json!({ "type": "system", "subtype": "permission_denied", "tool_name": "Bash", "tool_use_id": "t1", "decision_reason_type": "classifier", "decision_reason": "원격 저장소를 지웁니다", "message": "denied" }));
            fake.emit(json!({ "type": "system", "subtype": "permission_denied", "tool_name": "Grep", "tool_use_id": "t2", "decision_reason_type": "hook", "message": "검색을 먼저 하십시오" }));
            fake.emit(json!({ "type": "auth_status", "isAuthenticating": false, "output": [], "error": "OAuth token expired" }));
            until(|| of_kind(&made.updates(), "notice").len() >= 4).await;
            assert_eq!(
                pick(&of_kind(&made.updates(), "notice"), &["title", "description"]),
                json!([
                    ["API 가 서버가 붐벼 다시 시도하는 중입니다", "2/10번째"],
                    ["API 가 응답이 없어 다시 시도하는 중입니다", "1/1번째"],
                    ["auto 모드의 판정이 Bash 호출을 거절했습니다", "원격 저장소를 지웁니다"],
                    ["로그인을 확인하지 못했습니다", "OAuth token expired"],
                ])
            );
        });
    }

    #[test]
    fn 컨텍스트_창을_종류별로_나눈_것은_턴_사이에_물은_갱신에만_싣는다() {
        run(async {
            let made = harness();
            let categories = json!([{ "name": "System prompt", "tokens": 900, "kind": "used" }, { "name": "Messages", "tokens": 300, "kind": "used" }, { "name": "Free space", "tokens": 198_800, "kind": "free" }]);
            let answer = json!({ "totalTokens": 1200, "maxTokens": 200_000, "isAutoCompactEnabled": true, "categories": categories });
            made.fake.reply("get_context_usage", answer.clone());
            made.connection.open().await.unwrap();
            until(|| !of_kind(&made.updates(), "usage").is_empty()).await;
            has(&of_kind(&made.updates(), "usage")[0], json!({ "used": 1200, "size": 200_000, "breakdown": answer }));
            made.clear();
            made.fake.emit(json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "allowed", "rateLimitType": "five_hour" } }));
            until(|| !of_kind(&made.updates(), "usage").is_empty()).await;
            assert_eq!(of_kind(&made.updates(), "usage")[0].get("breakdown"), None);
        });
    }

    #[test]
    fn 압축_백그라운드_작업_한도_제안_mcp_서버_cli_가_바꾼_모드를_옮긴다() {
        run(async {
            let made = opened().await;
            made.clear();
            let messages = [
                json!({ "type": "system", "subtype": "init", "permissionMode": "default", "mcp_servers": [{ "name": "knowledge", "status": "connected", "source": "user" }] }),
                json!({ "type": "system", "subtype": "status", "status": "compacting" }),
                json!({ "type": "system", "subtype": "status", "status": null, "compact_result": "success" }),
                json!({ "type": "system", "subtype": "task_started", "task_id": "bg1", "description": "dev 서버", "task_type": "local_bash", "tool_use_id": "t1" }),
                json!({ "type": "system", "subtype": "task_started", "task_id": "sub1", "description": "찾기", "task_type": "local_agent" }),
                json!({ "type": "system", "subtype": "task_notification", "task_id": "bg1", "status": "failed", "output_file": "/tmp/bg1.output", "summary": "exit 1" }),
                json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "allowed_warning", "resetsAt": 1790000000, "rateLimitType": "five_hour", "unifiedWindows": { "five_hour": { "utilization": 0.91 } } } }),
                json!({ "type": "prompt_suggestion", "suggestion": "테스트도 돌려 줘" }),
                json!({ "type": "system", "subtype": "status", "status": null, "permissionMode": "acceptEdits" }),
            ];
            for message in messages {
                made.fake.emit(message);
            }
            until(|| !of_kind(&made.updates(), "configOptions").is_empty()).await;
            let updates = made.updates();
            assert_eq!(*made.seen.mcp.borrow().last().unwrap(), json!([{ "name": "knowledge", "status": "connected", "detail": "user" }]));
            assert_eq!(pick(&of_kind(&updates, "compaction"), &["status"]), json!([["in_progress"], ["completed"]]));
            assert_eq!(
                *made.seen.tasks.borrow(),
                [
                    json!({ "id": "bg1", "title": "dev 서버", "state": "running", "backgrounded": true, "toolUseID": "t1" }),
                    json!({ "id": "bg1", "state": "failed", "outputFile": "/tmp/bg1.output", "summary": "exit 1" }),
                ]
            );
            let limited = of_kind(&updates, "usage").into_iter().find(|update| update.get("rateLimit").is_some()).unwrap();
            has(limited, json!({ "rateLimit": { "status": "allowed_warning", "resetsAt": 1790000000, "window": "five_hour", "utilization": 0.91 } }));
            assert!(updates.contains(&json!({ "kind": "suggestions", "prompts": ["테스트도 돌려 줘"] })));
            let config = of_kind(&updates, "configOptions").pop().unwrap();
            let mode = config["options"].as_array().unwrap().iter().find(|option| option["id"] == "mode").unwrap().clone();
            assert_eq!(mode["currentValue"], "acceptEdits");
        });
    }
}

mod 권한_질문_관문 {
    use super::*;

    async fn ask(made: &Harness, request: Value) -> Value {
        let mut asked = json!({ "subtype": "can_use_tool", "tool_use_id": "toolu_1" });
        merge(&mut asked, &request);
        made.fake.ask(asked).await
    }

    #[test]
    fn 권한_요청은_카드가_되고_허용_다시_묻지_않기_사유를_단_거부를_cli_의_답으로_옮긴다() {
        run(async {
            let made = opened().await;
            let suggestions = json!([{ "type": "addRules", "behavior": "allow", "destination": "localSettings", "rules": [{ "toolName": "Bash", "ruleContent": "npm test:*" }] }]);
            let request = json!({ "tool_name": "Bash", "input": { "command": "npm test" }, "permission_suggestions": suggestions, "decision_reason": "외부 발신입니다", "decision_reason_type": "hook" });
            assert_eq!(ask(&made, request.clone()).await, json!({ "behavior": "allow", "updatedInput": { "command": "npm test" }, "toolUseID": "toolu_1" }));
            let shown = made.seen.permissions.borrow()[0].clone();
            has(
                &shown,
                json!({ "toolUseID": "toolu_1", "toolName": "Bash", "kind": "execute", "title": "npm test", "input": { "command": "npm test" }, "guardReason": "외부 발신입니다" }),
            );
            assert_eq!(
                shown["options"],
                json!([
                    { "optionId": "allow-once", "name": "허용", "kind": "allow_once" },
                    { "optionId": "allow-with-updates", "name": "다시 묻지 않기 · Bash(npm test:*)", "kind": "allow_always" },
                    { "optionId": "reject", "name": "거부", "kind": "reject_once" },
                ])
            );
            made.decide(selected("allow-with-updates", None));
            has(ask(&made, request.clone()).await, json!({ "behavior": "allow", "updatedPermissions": suggestions }));
            made.decide(selected("reject", Some("dist 만 지워 주십시오")));
            let denied = ask(&made, request.clone()).await;
            assert_eq!(denied["behavior"], "deny");
            assert!(denied["message"].as_str().unwrap().ends_with("the user said:\ndist 만 지워 주십시오"));
            assert_eq!(denied.get("interrupt"), None);
            made.decide(PermissionDecision::Cancelled);
            has(ask(&made, request).await, json!({ "behavior": "deny", "interrupt": true }));
        });
    }

    #[test]
    fn cli_가_거둔_권한_요청은_그_신호를_앱에_넘긴다_거둔_요청에는_답하지_않는다() {
        run(async {
            let made = opened().await;
            let decided = Deferred::new();
            let waits = decided.clone();
            made.decide_with(move |_| {
                let waits = waits.clone();
                rt::boxed(async move { waits.wait().await })
            });
            let fake = made.fake.clone();
            rt::spawn(async move {
                fake.ask(json!({ "subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "toolu_9", "input": { "command": "ls" } })).await;
            });
            until(|| made.seen.withdrawn.borrow().len() == 1).await;
            assert!(!made.seen.withdrawn.borrow()[0].aborted());
            made.fake.emit(json!({ "type": "control_cancel_request", "request_id": "cli_1" }));
            until(|| made.seen.withdrawn.borrow()[0].aborted()).await;
            decided.resolve(PermissionDecision::Cancelled);
            rt::sleep(5).await;
            assert!(made.fake.sent.borrow().iter().all(|message| message["type"] != "control_response"));
        });
    }

    #[test]
    fn 계획_승인은_모드를_바꾸는_갈래다_고른_모드로_넘어간다() {
        run(async {
            let made = opened().await;
            made.decide(selected("exit-plan-auto", None));
            let answer = ask(&made, json!({ "tool_name": "ExitPlanMode", "input": { "plan": "1. 고친다" } })).await;
            let shown = made.seen.permissions.borrow()[0].clone();
            has(&shown, json!({ "kind": "switch_mode", "input": { "plan": "1. 고친다" } }));
            assert_eq!(
                pick(shown["options"].as_array().unwrap(), &["optionId", "kind"]),
                json!([
                    ["exit-plan-auto", "allow_always"],
                    ["exit-plan-bypassPermissions", "allow_always"],
                    ["exit-plan-default", "allow_once"],
                    ["reject", "reject_once"]
                ])
            );
            has(answer, json!({ "behavior": "allow", "updatedPermissions": [{ "type": "setMode", "mode": "auto", "destination": "session" }] }));
        });
    }

    #[test]
    fn 질문_도구는_양식으로_묻고_답을_updatedinput_answers_로_돌려준다() {
        run(async {
            let made = opened().await;
            let input = json!({ "questions": [
                { "question": "어느 색입니까?", "header": "색", "multiSelect": false, "options": [{ "label": "빨강", "description": "따뜻함" }, { "label": "파랑" }] },
                { "question": "무엇을 넣습니까?", "header": "재료", "multiSelect": true, "options": [{ "label": "소금" }, { "label": "설탕" }] },
            ] });
            made.answer(json!({ "action": "accept", "content": { "question_0": "파랑", "question_0_custom": "진하게", "question_1": ["소금"], "question_1_custom": "후추" } }));
            let answer = ask(&made, json!({ "tool_name": "AskUserQuestion", "input": input })).await;
            assert!(made.seen.permissions.borrow().is_empty());
            let shown = made.seen.questions.borrow()[0].clone();
            has(&shown, json!({ "mode": "form", "message": "아래 질문에 답해 주십시오." }));
            let properties = &shown["requestedSchema"]["properties"];
            let names: Vec<&String> = properties.as_object().unwrap().keys().collect();
            assert_eq!(names, ["question_0", "question_0_custom", "question_1", "question_1_custom"]);
            assert_eq!(
                properties["question_0"],
                json!({ "type": "string", "title": "색", "description": "어느 색입니까?", "oneOf": [{ "const": "빨강", "title": "빨강", "description": "따뜻함" }, { "const": "파랑", "title": "파랑" }] })
            );
            has(
                &properties["question_1"],
                json!({ "type": "array", "items": { "anyOf": [{ "const": "소금", "title": "소금" }, { "const": "설탕", "title": "설탕" }] } }),
            );
            let mut updated = input.clone();
            updated["answers"] = json!({ "어느 색입니까?": "파랑", "무엇을 넣습니까?": "소금, 후추" });
            updated["annotations"] = json!({ "어느 색입니까?": { "notes": "진하게" } });
            assert_eq!(answer, json!({ "behavior": "allow", "toolUseID": "toolu_1", "updatedInput": updated }));
            made.answer(json!({ "action": "cancel" }));
            has(ask(&made, json!({ "tool_name": "AskUserQuestion", "input": input })).await, json!({ "behavior": "deny", "interrupt": true }));
        });
    }

    #[test]
    fn 관문은_훅_콜백으로_묻는다_판정을_훅_출력으로_끼어들지_않으면_빈_답으로() {
        run(async {
            let calls: Rc<RefCell<Vec<Value>>> = Rc::default();
            let seen = calls.clone();
            let gate = move |call: &agent_core::GateCall| {
                seen.borrow_mut().push(json!({ "toolName": call.tool_name, "input": call.input, "cwd": call.cwd, "mode": call.mode }));
                if call.tool_name == "Bash" && call.input["command"].as_str().unwrap().starts_with("gh ") {
                    return Some(GateDecision::ask("외부 발신입니다"));
                }
                assert!(call.tool_name != "Grep", "판정 중 오류");
                None
            };
            let made = harness_with(AgentSessionSpec { gate: Some(Rc::new(gate)), ..base_spec() }, SessionOpen::New);
            made.connection.open().await.unwrap();
            let hook = |tool: &str, input: Value| {
                let request = json!({
                    "subtype": "hook_callback", "callback_id": "drivers_gate",
                    "input": { "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input, "cwd": "/tmp/repo", "permission_mode": "default" },
                });
                let fake = made.fake.clone();
                async move { fake.ask(request).await }
            };
            assert_eq!(
                hook("Bash", json!({ "command": "gh pr comment 1" })).await,
                json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "ask", "permissionDecisionReason": "외부 발신입니다" } })
            );
            assert_eq!(hook("Bash", json!({ "command": "ls" })).await, json!({}));
            has(hook("Grep", json!({ "pattern": "x" })).await, json!({ "hookSpecificOutput": { "permissionDecision": "ask" } }));
            assert_eq!(calls.borrow()[0], json!({ "toolName": "Bash", "input": { "command": "gh pr comment 1" }, "cwd": "/tmp/repo", "mode": "default" }));
            let unread = made.fake.ask(json!({ "subtype": "hook_callback", "callback_id": "drivers_gate", "input": {} })).await;
            assert_eq!(unread["hookSpecificOutput"]["permissionDecisionReason"], "도구 호출을 읽지 못해 묻습니다.");
        });
    }

    #[test]
    fn 너무_깊어_읽지_못한_요청에도_답한다_관문은_묻고_다른_요청은_거절한다() {
        run(async {
            let gate = |_: &agent_core::GateCall| None;
            let made = harness_with(AgentSessionSpec { gate: Some(Rc::new(gate)), ..base_spec() }, SessionOpen::New);
            made.connection.open().await.unwrap();
            let deep = (0..200).fold(json!("끝"), |inner, _| json!([inner]));
            let input = json!({ "tool_name": "mcp__chat__send", "tool_input": { "body": deep } });
            for (callback, event) in [("drivers_gate", "PreToolUse"), ("drivers_gate_skill_shell", "PreSkillShellCommand")] {
                assert_eq!(
                    made.fake.ask(json!({ "subtype": "hook_callback", "callback_id": callback, "input": input })).await,
                    json!({ "hookSpecificOutput": { "hookEventName": event, "permissionDecision": "ask", "permissionDecisionReason": "도구 호출을 읽지 못해 묻습니다." } })
                );
            }
            let permission = made.fake.ask(json!({ "subtype": "can_use_tool", "tool_name": "mcp__chat__send", "input": input })).await;
            assert_eq!(permission, json!({ "error": "이 앱은 unreadable can_use_tool 요청을 받지 않습니다." }));
        });
    }

    #[test]
    fn 스킬_명령의_글에_박힌_셸_명령도_같은_관문을_지난다_도구_호출이_아니라_제_훅_preskillshellcommand_으로_묻고_그_이름으로_답한다() {
        run(async {
            let calls: Rc<RefCell<Vec<Value>>> = Rc::default();
            let seen = calls.clone();
            let gate = move |call: &agent_core::GateCall| {
                seen.borrow_mut().push(json!({ "toolName": call.tool_name, "input": call.input, "cwd": call.cwd, "mode": call.mode }));
                call.input["command"].as_str().unwrap().starts_with("gh ").then(|| GateDecision::ask("외부 발신입니다"))
            };
            let made = harness_with(AgentSessionSpec { gate: Some(Rc::new(gate)), ..base_spec() }, SessionOpen::New);
            made.connection.open().await.unwrap();
            let initialize = made.fake.asked("initialize").remove(0);
            let hooks: Vec<&String> = initialize["hooks"].as_object().unwrap().keys().collect();
            assert_eq!(hooks, ["PreToolUse", "PreSkillShellCommand"]);
            let hook = |command: &str| {
                let request = json!({
                    "subtype": "hook_callback", "callback_id": "drivers_gate_skill_shell",
                    "input": {
                        "hook_event_name": "PreSkillShellCommand", "tool_name": "Bash", "tool_input": { "command": command }, "tool_use_id": "skill-1", "command_name": "release:notes", "invoked_by": "claude",
                        "cwd": "/tmp/repo", "permission_mode": "default",
                    },
                });
                let fake = made.fake.clone();
                async move { fake.ask(request).await }
            };
            assert_eq!(
                hook("gh pr comment 1 --body hi").await,
                json!({ "hookSpecificOutput": { "hookEventName": "PreSkillShellCommand", "permissionDecision": "ask", "permissionDecisionReason": "외부 발신입니다" } })
            );
            assert_eq!(hook("git status").await, json!({}));
            assert_eq!(
                calls.borrow()[0],
                json!({ "toolName": "Bash", "input": { "command": "gh pr comment 1 --body hi" }, "cwd": "/tmp/repo", "mode": "default" })
            );
            let other = json!({ "subtype": "hook_callback", "callback_id": "someone_else", "input": { "tool_name": "Bash", "tool_input": { "command": "gh pr comment 1" } } });
            assert_eq!(made.fake.ask(other).await, json!({}));
        });
    }

    #[test]
    fn 모르는_요청은_받지_않는다고_답한다() {
        run(async {
            let made = opened().await;
            assert_eq!(made.fake.ask(json!({ "subtype": "oauth_refresh" })).await, json!({ "error": "이 앱은 oauth_refresh 요청을 받지 않습니다." }));
            assert_eq!(made.fake.ask(json!({})).await, json!({ "error": "이 앱은 undefined 요청을 받지 않습니다." }));
        });
    }
}

mod 설정과_곁의_요청 {
    use super::*;

    #[test]
    fn 모델_노력도_fast_모드를_제어_요청으로_바꾼다_새_모델이_받지_않는_값은_내린다() {
        run(async {
            let made = opened().await;
            let connection = &made.connection;
            made.fake.requests.borrow_mut().clear();
            connection.set_config("effort", "high").await.unwrap();
            let options = value(connection.set_config("model", "default").await.unwrap().unwrap());
            connection.set_config("fast", "on").await.unwrap();
            connection.set_config("mode", "auto").await.unwrap();
            assert_eq!(
                *made.fake.requests.borrow(),
                [
                    json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "high" } }),
                    json!({ "subtype": "set_model", "model": "default" }),
                    json!({ "subtype": "apply_flag_settings", "settings": { "fastMode": false } }),
                    json!({ "subtype": "apply_flag_settings", "settings": { "fastMode": true } }),
                    json!({ "subtype": "set_permission_mode", "mode": "auto" }),
                ]
            );
            assert_eq!(pick(options.as_array().unwrap(), &["id"]), json!([["model"], ["effort"], ["fast"], ["ultracode"], ["mode"]]));
            made.fake.requests.borrow_mut().clear();
            let options = value(connection.set_config("model", "haiku").await.unwrap().unwrap());
            assert_eq!(
                *made.fake.requests.borrow(),
                [json!({ "subtype": "set_model", "model": "haiku" }), json!({ "subtype": "set_permission_mode", "mode": "acceptEdits" })]
            );
            assert_eq!(pick(options.as_array().unwrap(), &["id", "currentValue"]), json!([["model", "haiku"], ["mode", "acceptEdits"]]));
            fails(connection.set_config("effort", "max").await, "그 설정이나 값이 없습니다");
        });
    }

    #[test]
    fn 출력_스타일은_고를_것을_알리는_판에서만_설정으로_서고_세션의_설정으로_바꾼다() {
        run(async {
            let made = harness();
            *made.fake.initialize.borrow_mut() = json!({ "output_style": "Concise", "available_output_styles": ["default", "Concise", "Mind-sized"] });
            let opened = made.connection.open().await.unwrap();
            let style = opened.config_options.unwrap().into_iter().find(|option| option.id == "output_style").unwrap();
            assert_eq!(
                value(style),
                json!({
                    "id": "output_style", "name": "Output style", "category": "output_style", "currentValue": "Concise",
                    "options": [{ "value": "default", "name": "Default" }, { "value": "Concise", "name": "Concise" }, { "value": "Mind-sized", "name": "Mind-sized" }],
                })
            );
            made.fake.requests.borrow_mut().clear();
            let options = made.connection.set_config("output_style", "Mind-sized").await.unwrap().unwrap();
            assert_eq!(*made.fake.requests.borrow(), [json!({ "subtype": "apply_flag_settings", "settings": { "outputStyle": "Mind-sized" } })]);
            assert_eq!(options.iter().find(|option| option.id == "output_style").unwrap().current_value, "Mind-sized");
            fails(made.connection.set_config("output_style", "없는 스타일").await, "그 설정이나 값이 없습니다");
        });
    }

    #[test]
    fn 곁가지_질문_작업_멈추기_mcp_요금제_한도는_제어_요청이다() {
        run(async {
            let made = opened().await;
            let connection = &made.connection;
            made.fake.reply("side_question", json!({ "response": "목요일입니다.", "synthetic": false }));
            made.fake.reply(
                "get_usage",
                json!({ "subscription_type": "max", "rate_limits_available": true, "rate_limits": { "five_hour": null, "seven_day": { "utilization": 5, "resets_at": "2026-12-01T22:59:59Z" } } }),
            );
            assert_eq!(connection.side_question("배포가 언제였지?").unwrap().await.unwrap().as_deref(), Some("목요일입니다."));
            connection.stop_task("bg1").unwrap().await.unwrap();
            let mcp = connection.mcp().unwrap();
            mcp.act(McpAction::Reconnect, "knowledge").await.unwrap();
            mcp.act(McpAction::Disable, "knowledge").await.unwrap();
            let usage = value(connection.plan_usage().unwrap().await.unwrap());
            has(&usage, json!({ "subscription": "max", "limits": [{ "label": "주간 · 전체 모델", "utilization": 5 }] }));
            let resets = usage["limits"][0]["resetsAt"].as_str().unwrap();
            assert!(resets.contains("12월 ") && resets.contains("일 ") && resets.contains(':'), "{resets}");
            assert_eq!(usage.get("note"), None);
            let requests = made.fake.requests.borrow().clone();
            for expected in [
                json!({ "subtype": "side_question", "question": "배포가 언제였지?" }),
                json!({ "subtype": "stop_task", "task_id": "bg1" }),
                json!({ "subtype": "mcp_reconnect", "serverName": "knowledge" }),
                json!({ "subtype": "mcp_toggle", "serverName": "knowledge", "enabled": false }),
            ] {
                assert!(requests.contains(&expected), "{expected}");
            }
            assert_eq!(*made.seen.mcp.borrow().last().unwrap(), json!([{ "name": "knowledge", "status": "connected", "detail": "user" }]));
        });
    }

    #[test]
    fn 요금제만_묻는_연결은_initialize_를_한_번만_보낸다() {
        run(async {
            let made = harness();
            let usage = value(made.connection.plan_usage().unwrap().await.unwrap());
            made.connection.plan_usage().unwrap().await.unwrap();
            assert_eq!(usage["limits"], json!([]));
            assert_eq!(usage["note"], "지금 걸린 한도가 없습니다.");
            let sent: Vec<Value> = made.fake.requests.borrow().clone();
            let ask = json!({ "subtype": "get_usage", "skip_behaviors": true });
            assert_eq!(sent, [json!({ "subtype": "initialize" }), ask.clone(), ask]);
        });
    }

    #[test]
    fn mcp_로그인은_mcp_authenticate_다_주소를_돌려주고_되돌아옴을_기다리는_로그인만_스스로_다시_붙는다() {
        run(async {
            let made = opened().await;
            let mcp = made.connection.mcp().unwrap();
            assert!(mcp.can_sign_in());
            let sign_in = |server: &'static str| value_of(mcp.sign_in(server).unwrap());
            made.fake.reply(
                "mcp_authenticate",
                json!({ "authUrl": "https://mcp.example.com/authorize?state=s", "requiresUserAction": true, "callbackExpected": true, "redirectScheme": "localhost", "callbackPort": 50894 }),
            );
            assert_eq!(sign_in("plugin:cf:cf").await, json!({ "url": "https://mcp.example.com/authorize?state=s", "reconnects": true }));
            assert_eq!(*made.fake.requests.borrow().last().unwrap(), json!({ "subtype": "mcp_authenticate", "serverName": "plugin:cf:cf" }));
            made.fake.reply(
                "mcp_authenticate",
                json!({ "authUrl": "https://claude.ai/settings/connectors", "requiresUserAction": true, "callbackExpected": false }),
            );
            assert_eq!(sign_in("claude.ai Linear").await, json!({ "url": "https://claude.ai/settings/connectors", "reconnects": false }));
            made.fake.reply("mcp_authenticate", json!({ "requiresUserAction": false, "callbackExpected": false }));
            assert_eq!(sign_in("plugin:cf:cf").await, json!({ "reconnects": true }));
            made.fake.reply_with("mcp_authenticate", |_| Err("Server type \"stdio\" does not support OAuth authentication".to_owned()));
            fails(mcp.sign_in("knowledge").unwrap().await, "does not support OAuth");
        });
    }

    async fn value_of(asked: jskit::rt::LocalFuture<jskit::Result<agent_core::McpSignIn>>) -> Value {
        value(asked.await.unwrap())
    }

    #[test]
    fn 인증이_필요한_서버를_다시_이으면_cli_의_글_대신_풀_길을_말한다() {
        run(async {
            let made = opened().await;
            let mcp = made.connection.mcp().unwrap();
            made.fake.reply_with("mcp_reconnect", |_| Err("Server status: needs-auth".to_owned()));
            fails(mcp.act(McpAction::Reconnect, "plugin:cf:cf").await, "인증이 필요한 서버입니다. 로그인한 뒤 다시 연결하세요.");
            made.fake.reply_with("mcp_reconnect", |_| Err("Connection failed".to_owned()));
            fails(mcp.act(McpAction::Reconnect, "plugin:cf:cf").await, "Connection failed");
        });
    }
}

mod 세션_중의_요청 {
    use super::*;

    #[test]
    fn 파일_지점은_띄울_때_env_로_켠다_설정만_묻는_기동에는_켜지_않는다() {
        let definition = claude_agent(ClaudeAgentOptions::default());
        let checkpoint = |spec: &AgentSessionSpec| definition.command(spec).unwrap().env.get("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING").cloned();
        assert_eq!(checkpoint(&base_spec()).as_deref(), Some("true"));
        assert_eq!(checkpoint(&AgentSessionSpec { bare: true, ..base_spec() }), None);
    }

    #[test]
    fn 백그라운드_작업의_출력_끝을_묻는다_모르는_작업이면_답이_없다() {
        run(async {
            let made = opened().await;
            made.fake.reply_with("get_task_output", |request| match request["task_id"] == "b1" {
                true => Ok(json!({ "output": "tick 1\ntick 2\n", "total_bytes": 14, "truncated": false })),
                false => Err("get_task_output: no shell or Monitor task with that task_id in this session".to_owned()),
            });
            let output = made.connection.task_output("b1").unwrap().await.unwrap();
            assert_eq!(value(output), json!({ "text": "tick 1\ntick 2\n", "truncated": false }));
            assert_eq!(made.connection.task_output("nope").unwrap().await.unwrap(), None);
        });
    }

    #[test]
    fn 파일_되감기는_미리_보기를_먼저_묻는다_되돌린_답에는_파일이_실리지_않는다() {
        run(async {
            let made = opened().await;
            made.fake.reply_with("rewind_files", |request| {
                Ok(if request["user_message_id"] != "u1" {
                    json!({ "canRewind": false, "error": "No file checkpoint found for this message." })
                } else if request["dry_run"] == true {
                    json!({ "canRewind": true, "filesChanged": ["/tmp/repo/a.txt"], "insertions": 1, "deletions": 2 })
                } else {
                    json!({ "canRewind": true, "skippedLinks": 0 })
                })
            });
            let rewind = |point: ForkPoint, dry_run: bool| {
                let asked = made.connection.rewind_files(point, dry_run).unwrap();
                async move { value(asked.await.unwrap()) }
            };
            let cursor = |id: &str| ForkPoint::Cursor(id.to_owned());
            let calls = || made.fake.asked("rewind_files");
            let done = json!({ "canRewind": true, "files": ["/tmp/repo/a.txt"], "insertions": 1, "deletions": 2 });
            assert_eq!(rewind(cursor("u1"), true).await, done);
            assert_eq!(calls().len(), 1);
            assert_eq!(rewind(cursor("u1"), false).await, done);
            assert_eq!(calls().iter().map(|request| request["dry_run"] == true).collect::<Vec<_>>(), [true, true, false]);
            assert_eq!(
                rewind(cursor("u9"), false).await,
                json!({ "canRewind": false, "files": [], "error": "이 메시지에는 에이전트가 남긴 파일 지점이 없습니다." })
            );
            assert_eq!(calls().len(), 4);
            assert_eq!(rewind(ForkPoint::Message("msg_1".to_owned()), true).await["canRewind"], false);
        });
    }

    #[test]
    fn 다시_읽기는_스킬과_플러그인을_다시_읽고_명령_mcp_서버를_갱신한다_턴이_도는_중에는_하지_않는다() {
        run(async {
            let made = opened().await;
            made.fake.reply("reload_skills", json!({ "skills": [{ "name": "one" }, { "name": "two" }] }));
            made.fake.reply(
                "reload_plugins",
                json!({
                    "commands": [{ "name": "one", "description": "첫째" }, { "name": "plug:run", "description": "돌린다" }, { "name": "compact", "description": "" }],
                    "agents": [], "plugins": [{ "name": "plug" }], "mcpServers": [{ "name": "plugin:plug:srv", "status": "connected", "scope": "dynamic" }], "error_count": 1,
                }),
            );
            made.clear();
            let outcome = made.connection.reload().unwrap().await.unwrap();
            assert_eq!(outcome.summary, "플러그인 1개 · 스킬 2개 · 명령 3개를 다시 읽었습니다 · 오류 1건");
            has(&made.fake.asked("reload_plugins")[0], json!({ "refuse_if_busy": true }));
            let commands = of_kind(&made.updates(), "commands");
            assert_eq!(commands.len(), 1);
            assert_eq!(pick(commands[0]["commands"].as_array().unwrap(), &["name"]), json!([["one"], ["plug:run"], ["compact"]]));
            assert_eq!(*made.seen.mcp.borrow().last().unwrap(), json!([{ "name": "plugin:plug:srv", "status": "connected", "detail": "dynamic" }]));
            made.fake.script(|_, _| {});
            let _turn = made.connection.prompt(PromptInput::text("오래 도는 일"));
            until(|| made.fake.users.borrow().len() == 1).await;
            fails(made.connection.reload().unwrap().await, "턴이 도는 중에는 다시 읽지 못합니다");
        });
    }

    #[test]
    fn 세션이_아는_것을_줄로_옮긴다_앱의_패널이_이미_보이는_줄과_설정_파일의_것은_뺀다() {
        run(async {
            let made = opened().await;
            let inspect = |topic| {
                let asked = made.connection.inspect(topic).unwrap();
                async move { value(asked.await.unwrap()) }
            };
            made.fake.reply(
                "get_status",
                json!({ "sections": [
                    { "title": "Session", "rows": [{ "label": "Version", "value": "2.1.332" }, { "label": "Session ID", "value": "s1" }, { "label": "Login method", "value": "Claude Max account" }, { "label": "Email", "value": "dev@example.com" }] },
                    { "title": "Environment", "rows": [{ "label": "Model", "value": "claude-sonnet-5-5" }, { "label": "Setting sources", "value": "User settings" }, { "label": "Sandbox", "value": "Off" }] },
                ] }),
            );
            made.fake.reply("get_binary_version", json!({ "version": "2.1.332", "buildTime": "2026-11-24T19:09:44Z" }));
            assert_eq!(
                inspect(AgentInspectTopic::Status).await,
                json!([{ "title": "에이전트가 알린 것", "rows": [
                    { "title": "CLI 판", "trailing": "2.1.332 · 2026-11-24" }, { "title": "로그인", "trailing": "Claude Max account" }, { "title": "계정", "trailing": "dev@example.com" },
                    { "title": "설정 출처", "trailing": "User settings" }, { "title": "Sandbox", "trailing": "Off" },
                ] }])
            );
            made.fake.reply(
                "list_permission_rules",
                json!({ "state": {
                    "rules": [
                        { "behavior": "allow", "source": "userSettings", "rule": "Bash(ls:*)" }, { "behavior": "allow", "source": "session", "rule": "Bash(git push:*)" },
                        { "behavior": "deny", "source": "cliArg", "rule": "WebFetch" },
                    ],
                    "workspaceDirectories": [{ "path": "/tmp/repo", "source": "session" }, { "path": "/tmp/other", "source": "session" }],
                } }),
            );
            assert_eq!(
                inspect(AgentInspectTopic::Permissions).await,
                json!([
                    { "title": "설정 파일 밖의 규칙", "rows": [{ "title": "허용 · Bash(git push:*)", "trailing": "이 세션" }, { "title": "거부 · WebFetch", "trailing": "실행 인자" }] },
                    { "title": "더한 작업 폴더", "rows": [{ "title": "작업 폴더 · /tmp/other", "trailing": "이 세션" }] },
                ])
            );
            made.fake.reply(
                "get_hooks_listing",
                json!({
                    "hooks": [
                        { "event": "PreToolUse", "matcher": "Bash", "source": "userSettings", "sourceLabel": "User settings", "displayText": "gate.sh" },
                        { "event": "PostToolUse", "matcher": "Edit|Write", "source": "pluginHook", "sourceLabel": "Plugin hooks", "pluginName": "acme-knowledge@inline", "displayText": "위키 쪽 검증" },
                        { "event": "SessionStart", "matcher": "", "source": "sessionHook", "sourceLabel": "Session hooks", "commandText": "echo hi", "disabled": true },
                    ],
                    "policy": { "disabledByPolicy": false, "managedOnly": true },
                }),
            );
            assert_eq!(
                inspect(AgentInspectTopic::Hooks).await,
                json!([
                    { "title": "정책", "rows": [{ "title": "관리 설정의 훅만 돕니다" }] },
                    { "title": "플러그인과 세션의 훅", "rows": [
                        { "title": "PostToolUse (Edit|Write)", "detail": "위키 쪽 검증", "trailing": "acme-knowledge@inline" },
                        { "title": "SessionStart", "detail": "echo hi", "trailing": "Session hooks · 꺼짐" },
                    ] },
                ])
            );
            made.fake.reply_with("get_hooks_listing", |_| Err("unknown request".to_owned()));
            assert_eq!(inspect(AgentInspectTopic::Hooks).await, json!([]));
        });
    }

    #[test]
    fn 하위_에이전트의_진행은_띄운_호출의_줄에_단다_호출을_모르는_작업의_진행은_넘긴다() {
        run(async {
            let made = opened().await;
            made.fake.script(|cli, _| {
                stream_tool(cli, "msg_1", "toolu_agent", "Agent", json!({ "description": "조사", "prompt": "찾아라" }));
                cli.emit(json!({ "type": "system", "subtype": "task_progress", "task_id": "a1", "tool_use_id": "toolu_agent", "description": "Running tests", "usage": { "total_tokens": 22212, "tool_uses": 3, "duration_ms": 1800 }, "last_tool_name": "Bash" }));
                cli.emit(json!({ "type": "system", "subtype": "task_progress", "task_id": "b1", "tool_use_id": "toolu_unknown", "description": "elsewhere", "usage": { "total_tokens": 1, "tool_uses": 1, "duration_ms": 1 } }));
                cli.result(json!({}));
            });
            made.say("조사해").await.unwrap();
            let progress: Vec<Value> =
                of_kind(&made.updates(), "toolCall").iter().map(|update| update["update"].clone()).filter(|update| update.get("progress").is_some()).collect();
            assert_eq!(progress, [json!({ "toolCallId": "toolu_agent", "progress": { "activity": "Running tests", "toolUses": 3, "tokens": 22212 } })]);
        });
    }

    fn states_of(updates: &[Value], tool_id: &str) -> Vec<Value> {
        of_kind(updates, "toolCall")
            .iter()
            .map(|update| &update["update"])
            .filter(|update| update["toolCallId"] == tool_id && update.get("status").is_some())
            .map(|update| json!([update["status"], update["text"]]))
            .collect()
    }

    fn launch(cli: &FakeClaude, tool_id: &str, task_id: &str) {
        stream_tool(cli, &format!("msg_{tool_id}"), tool_id, "Agent", json!({ "description": "조사", "prompt": "찾아라", "run_in_background": true }));
        cli.emit(json!({ "type": "system", "subtype": "task_started", "task_id": task_id, "tool_use_id": tool_id, "description": "조사", "subagent_type": "general-purpose", "is_backgrounded": true, "task_type": "local_agent" }));
        tool_result(
            cli,
            tool_id,
            "Async agent launched successfully.",
            json!({ "tool_use_result": { "isAsync": true, "status": "async_launched", "agentId": task_id } }),
        );
    }

    #[test]
    fn 뒤에서_도는_하위_에이전트의_호출은_띄운_답이_아니라_작업의_끝에_닫는다_알림의_보고가_그_호출의_결과다() {
        run(async {
            let made = opened().await;
            made.fake.script(|cli, _| {
                launch(cli, "toolu_bg", "a1");
                cli.result(json!({}));
            });
            made.say("조사해").await.unwrap();
            assert_eq!(states_of(&made.updates(), "toolu_bg"), [json!(["pending", null]), json!(["in_progress", null])]);
            made.fake.emit(
                json!({ "type": "system", "subtype": "task_updated", "task_id": "a1", "patch": { "status": "completed", "end_time": 1795613682989i64 } }),
            );
            made.fake.emit(json!({ "type": "system", "subtype": "task_notification", "task_id": "a1", "tool_use_id": "toolu_bg", "status": "completed", "output_file": "/tmp/a1.output", "summary": "찾았습니다" }));
            made.fake.emit(json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
            until(|| states_of(&made.updates(), "toolu_bg").len() == 4).await;
            assert_eq!(states_of(&made.updates(), "toolu_bg")[2..], [json!(["completed", null]), json!(["completed", "찾았습니다"])]);
            assert!(made.seen.tasks.borrow().iter().all(|task| task.get("title").is_none()));
        });
    }

    #[test]
    fn 멈춘_하위_에이전트는_실패로_닫고_끝의_알림_없이_도는_목록에서_빠진_것도_닫는다() {
        run(async {
            let made = opened().await;
            made.fake.script(|cli, _| {
                launch(cli, "toolu_stop", "a1");
                launch(cli, "toolu_lost", "a2");
                cli.result(json!({}));
            });
            made.say("조사해").await.unwrap();
            made.fake.emit(json!({ "type": "system", "subtype": "task_notification", "task_id": "a1", "tool_use_id": "toolu_stop", "status": "killed", "output_file": "", "summary": "" }));
            made.fake.emit(json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [{ "task_id": "a2", "task_type": "local_agent" }] }));
            made.fake.emit(json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": [] }));
            until(|| states_of(&made.updates(), "toolu_lost").len() == 3).await;
            assert_eq!(*states_of(&made.updates(), "toolu_stop").last().unwrap(), json!(["failed", null]));
            assert_eq!(states_of(&made.updates(), "toolu_lost")[2..], [json!(["completed", null])]);
        });
    }
}

mod 기록_재생과_갈래 {
    use super::*;

    fn entries() -> Vec<Value> {
        vec![
            json!({ "type": "user", "uuid": "u1", "message": { "role": "user", "content": [{ "type": "text", "text": "첫 요청" }, { "type": "text", "text": "[@a.ts](file:///w/a.ts)" }] } }),
            json!({ "type": "attachment", "uuid": "x1", "attachment": { "type": "hook_additional_context" } }),
            json!({ "type": "assistant", "uuid": "a1", "message": { "id": "msg_1", "content": [{ "type": "tool_use", "id": "toolu_1", "name": "Read", "input": { "file_path": "/w/a.ts" } }] } }),
            json!({ "type": "user", "uuid": "r1", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "1\tconst a = 1;" }] } }),
            json!({ "type": "assistant", "uuid": "a2", "message": { "id": "msg_2", "content": [{ "type": "text", "text": "읽었습니다" }] } }),
            json!({ "type": "ai-title", "aiTitle": "첫 요청 처리" }),
            json!({ "type": "user", "uuid": "u2", "message": { "role": "user", "content": "둘째 요청" } }),
            json!({ "type": "attachment", "uuid": "x2", "attachment": { "type": "queued_command", "commandMode": "prompt", "source_uuid": "u3", "prompt": [{ "type": "text", "text": "끼워 넣은 말" }] } }),
            json!({ "type": "assistant", "uuid": "a3", "message": { "id": "msg_3", "content": [{ "type": "text", "text": "둘째 답" }] } }),
        ]
    }

    fn without(updates: &[Value], kinds: &[&str]) -> Vec<Value> {
        updates.iter().filter(|update| !kinds.iter().any(|kind| kind_is(update, kind))).cloned().collect()
    }

    #[test]
    fn 이어_연_세션은_기록_파일의_본_대화를_다시_낸다_사람_턴의_기록_id_파일_칩_끼워_넣은_턴까지() {
        run(async {
            let Transcript { root: _root, home, cwd } = transcript("past", &entries());
            let made = harness_with(spec_in(&home, &cwd), resume("past", true));
            let opened = made.connection.open().await.unwrap();
            assert_eq!(opened.session_id, "past");
            assert_eq!(
                without(&made.updates(), &["commands", "usage"]),
                [
                    json!({ "kind": "userText", "text": "첫 요청", "messageID": "u1" }),
                    json!({ "kind": "userFile", "path": "/w/a.ts", "directory": false }),
                    json!({ "kind": "toolCall", "created": true, "update": { "toolCallId": "toolu_1", "name": "Read", "kind": "read", "title": "Read /w/a.ts", "status": "in_progress", "rawInput": { "file_path": "/w/a.ts" }, "locations": [{ "path": "/w/a.ts", "line": 1 }] } }),
                    json!({ "kind": "toolCall", "created": false, "update": { "toolCallId": "toolu_1", "status": "completed", "text": "1\tconst a = 1;" } }),
                    json!({ "kind": "agentText", "text": "읽었습니다", "messageID": "msg_2" }),
                    json!({ "kind": "userText", "text": "둘째 요청", "messageID": "u2" }),
                    json!({ "kind": "userText", "text": "끼워 넣은 말", "messageID": "u3" }),
                    json!({ "kind": "agentText", "text": "둘째 답", "messageID": "msg_3" }),
                    json!({ "kind": "sessionInfo", "title": "첫 요청 처리" }),
                ]
            );
            has(made.connection.list_sessions(&cwd).await.unwrap(), json!([{ "sessionID": "past", "title": "첫 요청 처리", "cwd": cwd }]));
        });
    }

    async fn replay_of(session_id: &str, entries: &[Value]) -> Vec<Value> {
        let Transcript { root: _root, home, cwd } = transcript(session_id, entries);
        let made = harness_with(spec_in(&home, &cwd), resume(session_id, true));
        made.connection.open().await.unwrap();
        without(&made.updates(), &["commands", "usage", "sessionInfo"])
    }

    fn call(uuid: &str, parent: &str, message: &str, tool_id: &str) -> Value {
        json!({ "type": "assistant", "uuid": uuid, "parentUuid": parent, "message": { "id": message, "content": [{ "type": "tool_use", "id": tool_id, "name": "Read", "input": { "file_path": format!("/w/{tool_id}.ts") } }] } })
    }

    fn result(uuid: &str, parent: &str, tool_id: &str) -> Value {
        json!({ "type": "user", "uuid": uuid, "parentUuid": parent, "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": tool_id, "content": format!("{tool_id} 의 결과") }] } })
    }

    #[test]
    fn 나란히_부른_도구의_결과_줄은_사슬_밖에_있어도_되살려_낸다_결과_없이_도는_호출로_남기지_않는다() {
        run(async {
            let updates = replay_of(
                "parallel",
                &[
                    json!({ "type": "user", "uuid": "u1", "parentUuid": null, "message": { "role": "user", "content": "셋을 읽어 줘" } }),
                    call("a1", "u1", "msg_1", "toolu_1"),
                    call("a2", "a1", "msg_1", "toolu_2"),
                    call("a3", "a2", "msg_1", "toolu_3"),
                    json!({ "type": "attachment", "uuid": "h3", "parentUuid": "a3", "attachment": { "type": "hook_success" } }),
                    result("r1", "a1", "toolu_1"),
                    result("r2", "a2", "toolu_2"),
                    result("r3", "a3", "toolu_3"),
                    json!({ "type": "assistant", "uuid": "a4", "parentUuid": "r3", "message": { "id": "msg_2", "content": [{ "type": "text", "text": "셋 다 읽었습니다" }] } }),
                ],
            )
            .await;
            assert_eq!(tool_states(&updates), json!({ "toolu_1": "completed", "toolu_2": "completed", "toolu_3": "completed" }));
            let steps: Vec<Value> =
                of_kind(&updates, "toolCall").iter().map(|update| json!([update["update"]["toolCallId"], update["update"]["status"]])).collect();
            assert_eq!(
                Value::Array(steps),
                json!([
                    ["toolu_1", "in_progress"],
                    ["toolu_2", "in_progress"],
                    ["toolu_3", "in_progress"],
                    ["toolu_1", "completed"],
                    ["toolu_2", "completed"],
                    ["toolu_3", "completed"]
                ])
            );
            assert_eq!(*updates.last().unwrap(), json!({ "kind": "agentText", "text": "셋 다 읽었습니다", "messageID": "msg_2" }));
        });
    }

    #[test]
    fn 기록_속_뒤에서_돌던_하위_에이전트의_호출은_띄운_답으로_닫는다_재생에는_작업의_끝을_알릴_메시지가_없다() {
        run(async {
            let updates = replay_of(
                "launched",
                &[
                    json!({ "type": "user", "uuid": "u1", "parentUuid": null, "message": { "role": "user", "content": "조사해" } }),
                    json!({ "type": "assistant", "uuid": "a1", "parentUuid": "u1", "message": { "id": "msg_1", "content": [{ "type": "tool_use", "id": "toolu_bg", "name": "Agent", "input": { "description": "조사", "prompt": "찾아라", "run_in_background": true } }] } }),
                    json!({ "type": "user", "uuid": "r1", "parentUuid": "a1", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_bg", "content": "Async agent launched successfully." }] }, "toolUseResult": { "isAsync": true, "status": "async_launched", "agentId": "t1" } }),
                    json!({ "type": "assistant", "uuid": "a2", "parentUuid": "r1", "message": { "id": "msg_2", "content": [{ "type": "text", "text": "띄웠습니다" }] } }),
                ],
            )
            .await;
            assert_eq!(tool_states(&updates), json!({ "toolu_bg": "completed" }));
        });
    }

    #[test]
    fn 사슬이_앞쪽_호출의_결과로_이어지면_사슬_밖의_형제_호출_줄과_그_결과도_되살린다() {
        run(async {
            let updates = replay_of(
                "siblings",
                &[
                    json!({ "type": "user", "uuid": "u1", "parentUuid": null, "message": { "role": "user", "content": "셋을 읽어 줘" } }),
                    call("a1", "u1", "msg_1", "toolu_1"),
                    call("a2", "a1", "msg_1", "toolu_2"),
                    call("a3", "a2", "msg_1", "toolu_3"),
                    result("r2", "a2", "toolu_2"),
                    result("r3", "a3", "toolu_3"),
                    result("r1", "a1", "toolu_1"),
                    json!({ "type": "assistant", "uuid": "a4", "parentUuid": "r1", "message": { "id": "msg_2", "content": [{ "type": "text", "text": "끝" }] } }),
                ],
            )
            .await;
            assert_eq!(tool_states(&updates), json!({ "toolu_1": "completed", "toolu_2": "completed", "toolu_3": "completed" }));
            let names: Vec<Value> =
                of_kind(&updates, "toolCall").iter().filter(|update| update["created"] == true).map(|update| update["update"]["name"].clone()).collect();
            assert_eq!(names, ["Read", "Read", "Read"]);
        });
    }

    #[test]
    fn 되감아_버린_가지의_줄은_되살리지_않는다_사슬_위_메시지의_호출만이다() {
        run(async {
            let updates = replay_of(
                "rewound",
                &[
                    json!({ "type": "user", "uuid": "u1", "parentUuid": null, "message": { "role": "user", "content": "첫 요청" } }),
                    call("x1", "u1", "msg_old", "toolu_old"),
                    result("xr", "x1", "toolu_old"),
                    call("a1", "u1", "msg_1", "toolu_1"),
                    result("r1", "a1", "toolu_1"),
                ],
            )
            .await;
            assert_eq!(tool_states(&updates), json!({ "toolu_1": "completed" }));
        });
    }

    #[test]
    fn 사람이_치지_않은_사람_줄은_사람_말로_내지_않는다_작업_알림_명령의_출력_심은_줄_슬래시_명령은_친_꼴로_멈춤은_멈췄다는_줄로_낸다() {
        run(async {
            let updates = replay_of(
                "machine",
                &[
                    json!({ "type": "user", "uuid": "u1", "message": { "role": "user", "content": "빌드를 뒤에서 돌려 줘" }, "origin": { "kind": "human" } }),
                    json!({ "type": "assistant", "uuid": "a1", "message": { "id": "msg_1", "content": [{ "type": "text", "text": "돌렸습니다" }] } }),
                    json!({ "type": "user", "uuid": "n1", "origin": { "kind": "task-notification", "producer": "session-task" }, "message": { "role": "user", "content": "<task-notification>\n<task-id>bg1</task-id>\n<status>completed</status>\n</task-notification>" } }),
                    json!({ "type": "attachment", "uuid": "n2", "attachment": { "type": "queued_command", "commandMode": "task-notification", "prompt": "<task-notification>\n<task-id>bg2</task-id>\n</task-notification>", "origin": { "kind": "task-notification" } } }),
                    json!({ "type": "attachment", "uuid": "n3", "attachment": { "type": "queued_command", "commandMode": "prompt", "source_uuid": "p1", "prompt": "<agent-message from=\"a9\">다른 세션의 말</agent-message>", "origin": { "kind": "peer" } } }),
                    json!({ "type": "assistant", "uuid": "a2", "message": { "id": "msg_2", "content": [{ "type": "text", "text": "빌드가 끝났습니다" }] } }),
                    json!({ "type": "user", "uuid": "c0", "isMeta": true, "message": { "role": "user", "content": "<local-command-caveat>Caveat: …</local-command-caveat>" } }),
                    json!({ "type": "user", "uuid": "c1", "message": { "role": "user", "content": "<command-name>/usage</command-name>\n            <command-message>usage</command-message>\n            <command-args></command-args>" } }),
                    json!({ "type": "system", "uuid": "c2", "subtype": "local_command", "content": "<local-command-stdout>이번 주 12% 사용</local-command-stdout>", "level": "info" }),
                    json!({ "type": "user", "uuid": "c3", "message": { "role": "user", "content": "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>PR 12</command-args>" }, "origin": { "kind": "human" } }),
                    json!({ "type": "assistant", "uuid": "a3", "message": { "id": "msg_3", "model": "<synthetic>", "content": [{ "type": "text", "text": "No response requested." }] } }),
                    json!({ "type": "assistant", "uuid": "a4", "message": { "id": "msg_4", "content": [{ "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "sleep 60" } }] } }),
                    json!({ "type": "user", "uuid": "r1", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "The user doesn't want to proceed", "is_error": true }] } }),
                    json!({ "type": "user", "uuid": "i1", "message": { "role": "user", "content": [{ "type": "text", "text": "[Request interrupted by user for tool use]" }] } }),
                    json!({ "type": "user", "uuid": "s1", "message": { "role": "user", "content": "<bash-stdout>터미널 셸의 출력</bash-stdout><bash-stderr></bash-stderr>" } }),
                ],
            )
            .await;
            assert_eq!(
                without(&updates, &["toolCall"]),
                [
                    json!({ "kind": "userText", "text": "빌드를 뒤에서 돌려 줘", "messageID": "u1" }),
                    json!({ "kind": "agentText", "text": "돌렸습니다", "messageID": "msg_1" }),
                    json!({ "kind": "agentText", "text": "빌드가 끝났습니다", "messageID": "msg_2" }),
                    json!({ "kind": "userText", "text": "/usage", "messageID": "c1" }),
                    json!({ "kind": "agentText", "text": "이번 주 12% 사용\n" }),
                    json!({ "kind": "userText", "text": "/review PR 12", "messageID": "c3" }),
                    json!({ "kind": "interrupted" }),
                ]
            );
            assert_eq!(tool_states(&updates), json!({ "toolu_1": "failed" }));
        });
    }

    #[test]
    fn 압축한_기록은_압축을_시킨_명령이_먼저_서고_구분선이_그_뒤다_자동_압축은_다음_줄_앞에_구분선만_선다() {
        run(async {
            let updates = replay_of(
                "compacted",
                &[
                    json!({ "type": "user", "uuid": "u1", "message": { "role": "user", "content": "길게 얘기하자" } }),
                    json!({ "type": "assistant", "uuid": "a1", "message": { "id": "msg_1", "content": [{ "type": "text", "text": "네" }] } }),
                    json!({ "type": "system", "uuid": "b1", "parentUuid": null, "logicalParentUuid": "a1", "subtype": "compact_boundary", "content": "Conversation compacted" }),
                    json!({ "type": "user", "uuid": "s1", "isCompactSummary": true, "isVisibleInTranscriptOnly": true, "message": { "role": "user", "content": "This session is being continued from a previous conversation…" } }),
                    json!({ "type": "user", "uuid": "c0", "isMeta": true, "message": { "role": "user", "content": "<local-command-caveat>Caveat: …</local-command-caveat>" } }),
                    json!({ "type": "user", "uuid": "c1", "message": { "role": "user", "content": "<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args>짧게</command-args>" } }),
                    json!({ "type": "user", "uuid": "c2", "message": { "role": "user", "content": "<local-command-stdout>Compacted </local-command-stdout>" } }),
                    json!({ "type": "user", "uuid": "u2", "message": { "role": "user", "content": "이어서" } }),
                    json!({ "type": "assistant", "uuid": "a2", "message": { "id": "msg_2", "content": [{ "type": "text", "text": "이어 갑니다" }] } }),
                    json!({ "type": "system", "uuid": "b2", "parentUuid": null, "logicalParentUuid": "a2", "subtype": "compact_boundary", "content": "Conversation compacted" }),
                    json!({ "type": "user", "uuid": "s2", "isCompactSummary": true, "message": { "role": "user", "content": "This session is being continued from a previous conversation…" } }),
                    json!({ "type": "assistant", "uuid": "a3", "message": { "id": "msg_3", "content": [{ "type": "text", "text": "계속합니다" }] } }),
                    json!({ "type": "system", "uuid": "b3", "parentUuid": null, "logicalParentUuid": "a3", "subtype": "compact_boundary", "content": "Conversation compacted" }),
                ],
            )
            .await;
            assert_eq!(
                updates,
                [
                    json!({ "kind": "userText", "text": "길게 얘기하자", "messageID": "u1" }),
                    json!({ "kind": "agentText", "text": "네", "messageID": "msg_1" }),
                    json!({ "kind": "userText", "text": "/compact 짧게", "messageID": "c1" }),
                    json!({ "kind": "compaction", "id": "compaction-1", "status": "completed" }),
                    json!({ "kind": "userText", "text": "이어서", "messageID": "u2" }),
                    json!({ "kind": "agentText", "text": "이어 갑니다", "messageID": "msg_2" }),
                    json!({ "kind": "compaction", "id": "compaction-2", "status": "completed" }),
                    json!({ "kind": "agentText", "text": "계속합니다", "messageID": "msg_3" }),
                    json!({ "kind": "compaction", "id": "compaction-3", "status": "completed" }),
                ]
            );
        });
    }

    #[test]
    fn 가를_지점의_사람_턴은_재생이_사람_줄로_그리는_줄과_같다_작업_알림_멈춤_표시는_사람_턴이_아니고_지점은_사슬_위의_답이다() {
        run(async {
            let Transcript { root: _root, home, cwd } = transcript(
                "points",
                &[
                    json!({ "type": "user", "uuid": "u1", "parentUuid": null, "message": { "role": "user", "content": "첫 요청" } }),
                    call("a1", "u1", "msg_1", "toolu_1"),
                    call("a2", "a1", "msg_1", "toolu_2"),
                    result("r1", "a1", "toolu_1"),
                    result("r2", "a2", "toolu_2"),
                    json!({ "type": "user", "uuid": "i1", "parentUuid": "r2", "message": { "role": "user", "content": "[Request interrupted by user for tool use]" } }),
                    json!({ "type": "user", "uuid": "n1", "parentUuid": "i1", "origin": { "kind": "task-notification" }, "message": { "role": "user", "content": "<task-notification>끝</task-notification>" } }),
                    json!({ "type": "user", "uuid": "u2", "parentUuid": "n1", "message": { "role": "user", "content": "<command-name>/usage</command-name>\n<command-message>usage</command-message>\n<command-args></command-args>" } }),
                ],
            );
            let made = harness_with(spec_in(&home, &cwd), resume("points", false));
            made.connection.open().await.unwrap();
            let at = |point| made.connection.fork(Some(point));
            assert_eq!(at(ForkPoint::Turn(1)).await.unwrap(), fork("points", Some("a2")));
            assert_eq!(at(ForkPoint::Cursor("u2".to_owned())).await.unwrap(), fork("points", Some("a2")));
            fails(at(ForkPoint::Turn(2)).await, "가를 지점을 찾지 못했습니다");
            fails(at(ForkPoint::Cursor("n1".to_owned())).await, "가를 지점을 찾지 못했습니다");
        });
    }

    #[test]
    fn 갈래는_지점_앞의_마지막_답까지_담아_여는_길이다_기록_id_끼워_넣은_턴의_id_사람_턴의_차례로_가리킨다() {
        run(async {
            let Transcript { root: _root, home, cwd } = transcript("past", &entries());
            let made = harness_with(spec_in(&home, &cwd), resume("past", false));
            made.connection.open().await.unwrap();
            assert_eq!(made.connection.fork(None).await.unwrap(), fork("past", None));
            let cursor = |id: &str| ForkPoint::Cursor(id.to_owned());
            for point in [cursor("u2"), cursor("u3"), ForkPoint::Turn(1), ForkPoint::Message("msg_2".to_owned())] {
                assert_eq!(made.connection.fork(Some(point)).await.unwrap(), fork("past", Some("a2")));
            }
            fails(made.connection.fork(Some(cursor("u1"))).await, "가를 지점을 찾지 못했습니다");
        });
    }

    #[test]
    fn 갈래로_연_세션은_원본의_기록을_지점까지만_낸다() {
        run(async {
            let Transcript { root: _root, home, cwd } = transcript("past", &entries());
            let made = harness_with(spec_in(&home, &cwd), fork("past", Some("a2")));
            let opened = made.connection.open().await.unwrap();
            assert_ne!(opened.session_id, "past");
            assert_eq!(texts(&made.updates(), "userText"), json!(["첫 요청"]));
            assert_eq!(texts(&made.updates(), "agentText"), json!(["읽었습니다"]));
        });
    }
}

#[test]
fn 덜_온_입력을_닫아_읽는다_열린_글_오브젝트_값_없는_열쇠() {
    assert_eq!(parse_partial_json(r#"{"html": "<div>안녕"#), Some(json!({ "html": "<div>안녕" })));
    assert_eq!(parse_partial_json(r#"{"a": {"b": [1, 2"#), Some(json!({ "a": { "b": [1, 2] } })));
    assert_eq!(parse_partial_json(r#"{"a": 1, "b":"#), Some(json!({ "a": 1 })));
    assert_eq!(parse_partial_json(r#"{"a": 1, "b"#), Some(json!({ "a": 1 })));
    assert_eq!(parse_partial_json(""), None);
}

mod 명세의_칸과_새_요청 {
    use super::*;

    #[test]
    fn 도구의_정책_주_에이전트_하위_에이전트_정의는_실행_인자다_떨어진_런은_사람의_mcp_서버도_싣지_않는다() {
        let finder = SubagentDefinition {
            description: "코드를 찾는다".to_owned(),
            prompt: "찾아라".to_owned(),
            tools: Some(vec!["Grep".to_owned(), "Read".to_owned()]),
            model: None,
        };
        let argv = plain(&AgentSessionSpec {
            allowed_tools: Some(vec!["Read".to_owned(), "mcp__turn__update_plan".to_owned()]),
            denied_tools: Some(vec!["WebFetch".to_owned()]),
            persona: Some("reviewer".to_owned()),
            isolated: true,
            skip_permissions: true,
            subagents: Some([("finder".to_owned(), finder)].into_iter().collect()),
            ..base_spec()
        });
        assert_eq!(flag(&argv, "--allowedTools"), Some("Read,mcp__turn__update_plan"));
        assert_eq!(flag(&argv, "--disallowedTools"), Some("WebFetch"));
        assert_eq!(flag(&argv, "--agent"), Some("reviewer"));
        assert_eq!(flag(&argv, "--agents"), Some(r#"{"finder":{"description":"코드를 찾는다","prompt":"찾아라","tools":["Grep","Read"]}}"#));
        assert!(holds(&argv, "--strict-mcp-config"));
        assert_eq!(flag(&argv, "--permission-mode"), Some("bypassPermissions"));
        assert!(holds(&argv, "--forward-subagent-text"));
        let bare = plain(&base_spec());
        for absent in ["--allowedTools", "--disallowedTools", "--agent", "--agents", "--strict-mcp-config", "--permission-mode"] {
            assert!(!holds(&bare, absent), "{absent}");
        }
        assert!(!holds(&plain(&AgentSessionSpec { bare: true, persona: Some("reviewer".to_owned()), ..base_spec() }), "--agent"));
    }

    #[test]
    fn 도는_명령을_뒤로_보내고_제목을_걸고_다시_읽을_때_출력_스타일도_읽는다() {
        run(async {
            let made = harness();
            made.fake.reply("reload_plugins", json!({ "commands": [], "plugins": [], "mcpServers": [], "error_count": 0 }));
            let opened = made.connection.open().await.unwrap();
            assert!(opened.abilities.background && opened.abilities.rename);
            made.connection.send_to_background(Some("toolu_1")).unwrap().await.unwrap();
            made.connection.send_to_background(None).unwrap().await.unwrap();
            made.connection.rename("결제 리팩터링").unwrap().await.unwrap();
            made.connection.reload().unwrap().await.unwrap();
            assert_eq!(
                made.fake.asked("background_tasks"),
                [json!({ "subtype": "background_tasks", "tool_use_id": "toolu_1" }), json!({ "subtype": "background_tasks" })]
            );
            assert_eq!(
                made.fake.asked("rename_session"),
                [json!({ "subtype": "rename_session", "title": "결제 리팩터링", "source": "host", "session_id": opened.session_id })]
            );
            assert_eq!(made.fake.asked("reload_output_styles").len(), 1);
            let unknown = made.connection.stop_task("tool:call-1").unwrap().await.unwrap_err();
            assert_eq!(agent_error_code(&unknown), Some(AgentErrorCode::NotFound));
            assert!(made.fake.asked("stop_task").is_empty());
        });
    }

    #[test]
    fn cli_의_판을_읽어_연_세션에_싣는다_못_읽어도_세션은_뜬다() {
        run(async {
            let made = harness();
            made.fake.reply("get_binary_version", json!({ "version": "2.1.332", "buildTime": "2026-11-20" }));
            assert_eq!(made.connection.open().await.unwrap().agent_version.as_deref(), Some("2.1.332"));
            let silent = harness();
            silent.fake.reply_with("get_binary_version", |_| Err("모르는 요청".to_owned()));
            assert_eq!(silent.connection.open().await.unwrap().agent_version, None);
        });
    }

    #[test]
    fn 금액_한도에_닿아_끝난_턴은_오류가_아니라_그_까닭의_끝이다() {
        run(async {
            let made = opened().await;
            made.fake.script(|claude, _| claude.result(json!({ "subtype": "error_max_budget_usd", "is_error": true })));
            assert_eq!(made.say("해 줘").await.unwrap().stop_reason, "max_budget");
        });
    }
}

mod 안내로_옮기는_메시지 {
    use super::*;

    #[test]
    fn 메모리_불러오기_모델의_거절_알림_플러그인_설치_실패_기록_유실을_안내로_보인다() {
        run(async {
            let made = opened().await;
            made.clear();
            let messages = [
                json!({ "type": "system", "subtype": "memory_recall", "mode": "select", "memories": [{ "path": "/Users/me/.claude/memory/acme-repos.md", "scope": "personal" }, { "path": "<synthesis:/x>", "scope": "personal", "content": "…" }] }),
                json!({ "type": "system", "subtype": "model_refusal_no_fallback", "original_model": "claude-fable-5-2", "content": "이 요청은 처리할 수 없습니다." }),
                json!({ "type": "system", "subtype": "notification", "key": "tip", "text": "팁입니다", "priority": "low" }),
                json!({ "type": "system", "subtype": "notification", "key": "mcp", "text": "MCP 서버 1개가 인증을 기다립니다", "priority": "medium" }),
                json!({ "type": "system", "subtype": "notification", "key": "limit", "text": "한도에 가까워졌습니다", "priority": "immediate" }),
                json!({ "type": "system", "subtype": "plugin_install", "status": "installed", "name": "ok-plugin" }),
                json!({ "type": "system", "subtype": "plugin_install", "status": "failed", "name": "bad-plugin", "error": "404" }),
                json!({ "type": "system", "subtype": "session_writes_lost", "error_code": "ENOSPC", "lost": ["transcript"] }),
            ];
            for message in messages {
                made.fake.emit(message);
            }
            rt::sleep(1).await;
            assert_eq!(
                pick(&of_kind(&made.updates(), "notice"), &["severity", "title", "description"]),
                json!([
                    ["info", "메모리 2건을 불러왔습니다.", "acme-repos.md"],
                    ["warning", "claude-fable-5-2 이 이 요청을 거절했습니다.", "이 요청은 처리할 수 없습니다."],
                    ["info", "MCP 서버 1개가 인증을 기다립니다", null],
                    ["warning", "한도에 가까워졌습니다", null],
                    ["warning", "플러그인을 설치하지 못했습니다 · bad-plugin", "404"],
                    [
                        "error",
                        "디스크가 가득 차 대화 기록을 저장하지 못했습니다.",
                        "이 대화를 이어 열면 일부가 빠질 수 있습니다. 디스크를 비운 뒤 다시 하십시오."
                    ],
                ])
            );
        });
    }

    #[test]
    fn 맥락을_비우고_새_대화로_넘어가면_세션_id_가_바뀐다_그_뒤의_사람_턴과_제목은_새_id_로_간다() {
        run(async {
            let made = harness();
            let opened = made.connection.open().await.unwrap();
            made.fake.emit(json!({ "type": "conversation_reset", "new_conversation_id": "next-session", "trigger": "plan_mode_exit" }));
            rt::sleep(1).await;
            assert!(made.updates().contains(&json!({ "kind": "conversationReset", "sessionID": "next-session" })));
            made.say("이어서").await.unwrap();
            assert_eq!(made.fake.users.borrow().last().unwrap()["session_id"], "next-session");
            made.connection.rename("새 대화").unwrap().await.unwrap();
            assert_eq!(made.fake.asked("rename_session").last().unwrap()["session_id"], "next-session");
            assert_ne!(opened.session_id, "next-session");
        });
    }

    #[test]
    fn 하위_에이전트를_띄우는_호출에는_중립_표식을_달고_그_에이전트의_글은_띄운_호출_아래로_온다() {
        run(async {
            let made = opened().await;
            made.clear();
            made.fake.emit(json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "id": "msg_1", "content": [{ "type": "tool_use", "id": "toolu_a", "name": "Agent", "input": { "description": "코드 찾기", "subagent_type": "Explore", "prompt": "찾아라", "model": "haiku" } }] } }));
            made.fake.emit(json!({ "type": "assistant", "parent_tool_use_id": "toolu_a", "message": { "id": "msg_s", "content": [{ "type": "thinking", "thinking": "어디 있을까" }, { "type": "text", "text": "찾았습니다" }] } }));
            rt::sleep(1).await;
            let updates = made.updates();
            assert_eq!(
                of_kind(&updates, "toolCall")[0]["update"]["subagent"],
                json!({ "type": "Explore", "task": "코드 찾기", "prompt": "찾아라", "model": "haiku" })
            );
            let said: Vec<Value> = updates.iter().filter(|update| kind_is(update, "thought") || kind_is(update, "agentText")).cloned().collect();
            assert_eq!(
                said,
                [
                    json!({ "kind": "thought", "text": "어디 있을까", "parentToolUseID": "toolu_a" }),
                    json!({ "kind": "agentText", "text": "찾았습니다", "messageID": "msg_s", "parentToolUseID": "toolu_a" }),
                ]
            );
        });
    }
}
