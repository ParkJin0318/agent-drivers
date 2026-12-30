mod support;

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use agent_claude::{ClaudeAgentOptions, claude_agent, claude_session_store, project_directory_name, read_claude_subagents};
use agent_core::{AgentConnection, AgentErrorCode, AgentOptions, AgentSessionSpec, HistoryLatest, SessionOpen, agent_error_code};
use agent_protocol::AgentKind;
use agent_session::testing::{FakeAgent, FakeAgentInit};
use agent_session::{AgentSession, AgentSessionInit, AskTimeout, BareInput, BareSpec, SessionClaims, SessionEvent, ask_bare};
use jskit::rt;
use serde_json::{Value, json};
use support::{has, merge, run, value};
use tempfile::TempDir;

mod 맨몸_기동 {
    use super::*;

    fn spec() -> BareSpec {
        BareSpec { cwd: "/tmp".to_owned(), executable: "/bin/claude".to_owned(), ..Default::default() }
    }

    fn late(ms: u64) -> AskTimeout {
        AskTimeout { ms, message: "늦다".to_owned() }
    }

    #[test]
    fn 훅_팩_도구_없이_띄워_묻고_내린다() {
        run(async {
            let fake = FakeAgent::new(FakeAgentInit::default());
            let specs: Rc<RefCell<Vec<AgentSessionSpec>>> = Rc::default();
            let (given, seen) = (fake.clone(), specs.clone());
            let connect = move |bare: &AgentSessionSpec, _: &SessionOpen| -> Rc<dyn AgentConnection> {
                seen.borrow_mut().push(bare.clone());
                given.clone()
            };
            let input =
                BareInput { definition: claude_agent(ClaudeAgentOptions::default()), spec: spec(), connection: Some(Rc::new(connect)), timeout_ms: None };
            let answer: AgentOptions = ask_bare(input, |connection| connection.options(), late(1_000)).await.unwrap();
            assert!(!answer.modes.is_empty());
            let specs = specs.borrow();
            assert!(specs[0].bare && specs[0].packs.is_empty() && specs[0].mcp_servers.is_empty());
            assert_eq!(specs[0].agent, AgentKind::Claude);
            assert!(!fake.is_running());
        });
    }

    #[test]
    fn 시한을_넘기면_그_갈래의_오류로_던지고_프로세스를_내린다() {
        run(async {
            let fake = FakeAgent::new(FakeAgentInit::default());
            let given = fake.clone();
            let connect = move |_: &AgentSessionSpec, _: &SessionOpen| -> Rc<dyn AgentConnection> { given.clone() };
            let input =
                BareInput { definition: claude_agent(ClaudeAgentOptions::default()), spec: spec(), connection: Some(Rc::new(connect)), timeout_ms: Some(20) };
            let failure = ask_bare::<()>(input, |_| rt::boxed(std::future::pending()), late(1_000)).await.unwrap_err();
            assert_eq!(agent_error_code(&failure), Some(AgentErrorCode::Timeout));
            assert!(!fake.is_running());
        });
    }

    #[test]
    fn 띄우는_자리는_세션의_코어다_세션을_열지_않고_묻고_한_번_띄운_세션에는_다시_묻지_못한다() {
        run(async {
            let fake = FakeAgent::new(FakeAgentInit::default());
            let spec = AgentSessionSpec { bare: true, ..AgentSessionSpec::new(AgentKind::Claude, "/tmp", "/bin/claude") };
            let connection: Rc<dyn AgentConnection> = fake.clone();
            let session = AgentSession::new(AgentSessionInit {
                claims: Some(SessionClaims::new(|_| Ok(false))),
                connection: Some(connection),
                ..AgentSessionInit::new("ask-1", claude_agent(ClaudeAgentOptions::default()), spec)
            });
            let opened: Rc<RefCell<usize>> = Rc::default();
            let seen = opened.clone();
            let _listening = session.listen(move |event| {
                if matches!(event, SessionEvent::Opened { .. }) {
                    *seen.borrow_mut() += 1;
                }
            });
            let options = session.ask(|connection| connection.options(), late(1_000)).await.unwrap();
            assert!(!options.modes.is_empty());
            assert_eq!(*opened.borrow(), 0);
            assert_eq!(session.session_id(), None);
            assert!(fake.opens.borrow().is_empty());
            assert!(!fake.is_running());
            let again = session.ask(|_| rt::ready(Ok(1)), late(100)).await.unwrap_err();
            assert_eq!(agent_error_code(&again), Some(AgentErrorCode::Busy));
        });
    }
}

mod 지난_세션_저장소 {
    use super::*;

    struct ClaudeHome {
        _root: TempDir,
        home: String,
        cwd: String,
        directory: std::path::PathBuf,
    }

    fn folders() -> ClaudeHome {
        let root = tempfile::tempdir().unwrap();
        let real = fs::canonicalize(root.path()).unwrap();
        let (home, cwd) = (real.join("home"), real.join("cwd"));
        fs::create_dir_all(&cwd).unwrap();
        let (home, cwd) = (home.to_string_lossy().into_owned(), cwd.to_string_lossy().into_owned());
        let directory = std::path::Path::new(&home).join(".claude/projects").join(project_directory_name(&cwd));
        fs::create_dir_all(&directory).unwrap();
        ClaudeHome { _root: root, home, cwd, directory }
    }

    fn lines(base: Value, entries: &[Value]) -> String {
        entries
            .iter()
            .map(|entry| {
                let mut line = base.clone();
                merge(&mut line, entry);
                format!("{line}\n")
            })
            .collect()
    }

    fn claude_home() -> (ClaudeHome, String) {
        let made = folders();
        let subagents = made.directory.join("sess-1/subagents");
        fs::create_dir_all(&subagents).unwrap();
        let path = made.directory.join("sess-1.jsonl");
        let main = [
            json!({ "type": "user", "uuid": "u1", "parentUuid": null, "message": { "role": "user", "content": "지난 질문" } }),
            json!({ "type": "assistant", "uuid": "a1", "parentUuid": "u1", "message": { "id": "msg_1", "role": "assistant", "content": [{ "type": "text", "text": "찾아볼게요" }] } }),
            json!({ "type": "assistant", "uuid": "a2", "parentUuid": "a1", "message": { "id": "msg_1", "role": "assistant", "content": [{ "type": "tool_use", "id": "toolu_agent", "name": "Agent", "input": { "description": "코드 찾기", "subagent_type": "Explore", "prompt": "찾아라" } }] } }),
            json!({ "type": "user", "uuid": "r1", "parentUuid": "a2", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_agent", "content": "찾았습니다" }] } }),
            json!({ "type": "assistant", "uuid": "a3", "parentUuid": "r1", "message": { "id": "msg_2", "role": "assistant", "content": [{ "type": "text", "text": "지난 답" }] } }),
            json!({ "type": "ai-title", "aiTitle": "코드 찾기" }),
        ];
        fs::write(&path, lines(json!({ "sessionId": "sess-1" }), &main)).unwrap();
        let side = [
            json!({ "type": "user", "uuid": "su1", "parentUuid": null, "message": { "role": "user", "content": "찾아라" } }),
            json!({ "type": "assistant", "uuid": "sa1", "parentUuid": "su1", "message": { "id": "msg_s1", "role": "assistant", "content": [{ "type": "tool_use", "id": "toolu_grep", "name": "Grep", "input": { "pattern": "byStart" } }] } }),
            json!({ "type": "user", "uuid": "sr1", "parentUuid": "sa1", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_grep", "content": "session-list.ts" }] } }),
            json!({ "type": "assistant", "uuid": "sa2", "parentUuid": "sr1", "message": { "id": "msg_s2", "role": "assistant", "content": [{ "type": "text", "text": "하위 에이전트의 보고" }] } }),
        ];
        fs::write(subagents.join("agent-abc.jsonl"), lines(json!({ "sessionId": "sess-1", "isSidechain": true, "agentId": "abc" }), &side)).unwrap();
        fs::write(subagents.join("agent-abc.meta.json"), json!({ "toolUseId": "toolu_agent", "agentType": "Explore" }).to_string()).unwrap();
        (made, path.to_string_lossy().into_owned())
    }

    fn under(update: &Value) -> String {
        update["parentToolUseID"].as_str().map(|parent| format!("<{parent}")).unwrap_or_default()
    }

    fn shape(update: &Value) -> String {
        match update["kind"].as_str().unwrap() {
            kind @ ("userText" | "agentText") => format!("{kind}:{}{}", update["text"].as_str().unwrap(), under(update)),
            "toolCall" => {
                let call = &update["update"];
                format!("tool:{}:{}{}", call["name"].as_str().unwrap_or(""), call["status"].as_str().unwrap_or(""), under(call))
            }
            kind => kind.to_owned(),
        }
    }

    #[test]
    fn claude_프로세스_없이_목록_정보_대화를_읽는다_하위_에이전트의_대화는_띄운_호출_아래에_선다() {
        support::korean();
        let (made, path) = claude_home();
        let (home, cwd) = (made.home.as_str(), made.cwd.as_str());
        let store = claude_session_store(home);
        let listed: Vec<_> = store.list(cwd, None).unwrap().into_iter().map(|entry| (entry.session_id, entry.title)).collect();
        assert_eq!(listed, [("sess-1".to_owned(), Some("코드 찾기".to_owned()))]);
        has(value(store.info("sess-1", cwd).unwrap()), json!({ "sessionID": "sess-1", "title": "코드 찾기", "cwd": cwd }));
        assert!(store.info("없는-세션", cwd).unwrap().is_none());
        assert!(store.read("없는-세션", cwd).unwrap().is_none());

        let subagents = read_claude_subagents(&path);
        let found: Vec<_> = subagents.iter().map(|subagent| (subagent.tool_use_id.as_str(), subagent.entries.len())).collect();
        assert_eq!(found, [("toolu_agent", 4)]);
        assert!(subagents[0].entries.iter().all(|entry| entry["parent_tool_use_id"] == "toolu_agent"));

        let updates: Vec<Value> = store.read("sess-1", cwd).unwrap().unwrap().into_iter().map(value).collect();
        assert_eq!(
            updates.iter().map(shape).collect::<Vec<_>>(),
            [
                "userText:지난 질문",
                "agentText:찾아볼게요",
                "tool:Agent:in_progress",
                "tool::completed",
                "agentText:지난 답",
                "tool:Grep:in_progress<toolu_agent",
                "tool::completed<toolu_agent",
                "agentText:하위 에이전트의 보고<toolu_agent",
                "sessionInfo",
            ]
        );
        let launch = updates.iter().find(|update| update["update"]["name"] == "Agent").unwrap();
        assert_eq!(launch["update"]["subagent"], json!({ "type": "Explore", "task": "코드 찾기", "prompt": "찾아라" }));
    }

    #[test]
    fn claude_첫_말이_블록_배열로_적힌_대화도_제목을_얻고_그_폴더의_지난_대화로_잡힌다() {
        support::korean();
        let made = folders();
        let base = json!({ "sessionId": "sess-2" });
        let result = |parent: Value| json!({ "type": "user", "uuid": "r1", "parentUuid": parent, "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "결과" }] } });
        let main = [
            json!({ "type": "queue-operation", "operation": "enqueue" }),
            json!({ "type": "user", "uuid": "u1", "parentUuid": null, "message": { "role": "user", "content": [
                { "type": "text", "text": "<system-reminder>곁들인 글</system-reminder>" },
                { "type": "text", "text": "  배우기를 시작하자.\n둘째 줄" },
            ] } }),
            json!({ "type": "assistant", "uuid": "a1", "parentUuid": "u1", "message": { "id": "msg_1", "role": "assistant", "content": [{ "type": "text", "text": "네" }] } }),
            result(json!("a1")),
        ];
        fs::write(made.directory.join("sess-2.jsonl"), lines(base.clone(), &main)).unwrap();
        fs::write(made.directory.join("sess-3.jsonl"), lines(base, &[result(Value::Null)])).unwrap();

        let title = |session_id: &str| claude_session_store(&made.home).info(session_id, &made.cwd).unwrap().and_then(|entry| entry.title);
        assert_eq!(title("sess-2").as_deref(), Some("배우기를 시작하자."));
        assert_eq!(title("sess-3"), None);
        let definition = claude_agent(ClaudeAgentOptions::default());
        let latest = |excluding: &[&str]| {
            let options = HistoryLatest { home: made.home.clone(), excluding: excluding.iter().map(|id| id.to_string()).collect(), projects_root: None };
            definition.history().unwrap().latest_in(&made.cwd, &options).unwrap()
        };
        has(value(latest(&[]).unwrap()), json!({ "sessionID": "sess-2", "title": "배우기를 시작하자.", "cwd": made.cwd }));
        assert!(latest(&["sess-2"]).is_none());
    }

    #[test]
    fn claude_제목은_cli_가_적는_줄_그대로_파일_끝에_더한다() {
        support::korean();
        let (made, path) = claude_home();
        let store = claude_session_store(&made.home);
        assert!(store.rename("sess-1", &made.cwd, "  결제 리팩터링 ").unwrap());
        let written = fs::read_to_string(&path).unwrap();
        let last: Value = serde_json::from_str(written.trim().lines().last().unwrap()).unwrap();
        has(&last, json!({ "type": "custom-title", "sessionId": "sess-1", "customTitle": "결제 리팩터링" }));
        assert!(last["uuid"].is_string());
        assert_eq!(store.info("sess-1", &made.cwd).unwrap().unwrap().title.as_deref(), Some("결제 리팩터링"));
        assert!(!store.rename("sess-1", &made.cwd, "  ").unwrap());
        assert!(!store.rename("없는-세션", &made.cwd, "제목").unwrap());
    }
}
