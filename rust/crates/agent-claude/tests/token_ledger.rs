mod support;

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use agent_claude::{claude_token_event, claude_token_ledgers};
use agent_core::{RecordPlace, TokenEvent};
use jskit::time;
use serde_json::{Value, json};
use support::{merge, run};

fn assistant_with(id: &str, usage: Value, extra: Value) -> String {
    let mut line = json!({
        "type": "assistant", "requestId": format!("req-{id}"), "timestamp": "2026-11-20T05:00:05.000Z", "cwd": "/Users/me/app",
        "message": { "id": id, "role": "assistant", "model": "claude-fable-5-2", "content": [{ "type": "text", "text": "답" }], "usage": usage },
    });
    merge(&mut line, &extra);
    line.to_string()
}

fn assistant(id: &str, usage: Value) -> String {
    assistant_with(id, usage, json!({}))
}

fn usage() -> Value {
    json!({ "input_tokens": 10, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 200, "output_tokens": 30 })
}

mod claude_의_기록 {
    use super::*;

    #[test]
    fn 어시스턴트_줄의_usage_를_읽는다_열쇠는_응답_id_와_요청_id_다() {
        assert_eq!(
            claude_token_event(&assistant("msg_1", usage())),
            Some(TokenEvent {
                at: time::parse("2026-11-20T05:00:05.000Z").unwrap(),
                model: "claude-fable-5-2".to_owned(),
                project: Some("/Users/me/app".to_owned()),
                key: Some("msg_1:req-msg_1".to_owned()),
                input: 10.0,
                cache_read: 1000.0,
                cache_write: 200.0,
                output: 30.0,
            })
        );
    }

    #[test]
    fn 앱이_지어_넣은_응답_토큰이_없는_줄_어시스턴트가_아닌_줄은_뺀다() {
        let synthetic = json!({ "message": { "id": "msg_s", "model": "<synthetic>", "usage": usage() } });
        assert_eq!(claude_token_event(&assistant_with("msg_s", usage(), synthetic)), None);
        assert_eq!(claude_token_event(&assistant("msg_0", json!({ "input_tokens": 0, "output_tokens": 0 }))), None);
        let user = json!({ "type": "user", "message": { "role": "user", "content": "질문", "usage": usage() }, "timestamp": "2026-11-20T05:00:00.000Z" });
        assert_eq!(claude_token_event(&user.to_string()), None);
        assert_eq!(claude_token_event("깨진 줄 {"), None);
        let odd = claude_token_event(&assistant("msg_n", json!({ "input_tokens": "많이", "output_tokens": 7 }))).unwrap();
        assert_eq!((odd.input, odd.output), (0.0, 7.0));
    }

    #[test]
    fn 프로젝트_폴더의_기록과_서브에이전트의_기록을_같이_읽는다_같은_응답의_줄은_같은_열쇠로_온다() {
        run(async {
            let root = tempfile::tempdir().unwrap();
            let projects = root.path().join("projects");
            let project = projects.join("-Users-me-app");
            fs::create_dir_all(project.join("session-1/subagents")).unwrap();
            fs::create_dir_all(projects.join(".hidden")).unwrap();
            let mut fewer = usage();
            fewer["output_tokens"] = json!(5);
            let lines = [
                json!({ "type": "user", "message": { "role": "user", "content": "질문" }, "timestamp": "2026-11-20T05:00:00.000Z" }).to_string(),
                assistant("msg_a", usage()),
                assistant("msg_a", usage()),
                assistant("msg_a", usage()),
                json!({ "type": "user", "message": { "role": "user", "content": [{ "type": "tool_result", "content": assistant("msg_x", usage()) }] } })
                    .to_string(),
                assistant("msg_b", fewer),
            ];
            fs::write(project.join("session-1.jsonl"), lines.map(|line| format!("{line}\n")).concat()).unwrap();
            fs::write(project.join("session-1/subagents/agent-1.jsonl"), format!("{}\n", assistant_with("msg_sub", usage(), json!({ "isSidechain": true }))))
                .unwrap();
            fs::write(project.join("notes.txt"), "기록이 아니다").unwrap();

            let ledgers = claude_token_ledgers(&RecordPlace { home: "/nonexistent".to_owned(), root: Some(projects.to_string_lossy().into_owned()) });
            let files = ledgers.list().unwrap();
            let mut paths: Vec<String> = files.iter().map(|file| file.path[projects.to_string_lossy().len() + 1..].to_owned()).collect();
            paths.sort();
            assert_eq!(paths, ["-Users-me-app/session-1.jsonl", "-Users-me-app/session-1/subagents/agent-1.jsonl"]);
            let events: Rc<RefCell<Vec<TokenEvent>>> = Rc::default();
            for file in &files {
                let seen = events.clone();
                assert_eq!(ledgers.read(file, 0, Box::new(move |event| seen.borrow_mut().push(event))).await.unwrap(), file.size);
            }
            let mut keys: Vec<String> = events.borrow().iter().map(|event| event.key.clone().unwrap()).collect();
            keys.sort();
            assert_eq!(keys, ["msg_a:req-msg_a", "msg_a:req-msg_a", "msg_a:req-msg_a", "msg_b:req-msg_b", "msg_sub:req-msg_sub"]);
            assert!(claude_token_ledgers(&RecordPlace { home: "/nonexistent".to_owned(), root: None }).list().unwrap().is_empty());
        });
    }
}
