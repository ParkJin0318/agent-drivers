mod support;

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use agent_agy::{agy_token_event, agy_token_ledgers};
use agent_core::{RecordPlace, TokenEvent};
use jskit::time;
use serde_json::{Value, json};
use support::{run, temporary, write};

fn planner(step: i64, extra: Value) -> String {
    let mut line = json!({
        "type": "PLANNER_RESPONSE", "step_index": step, "created_at": "2026-11-21T01:00:00Z", "model": "gemini-3-pro",
        "input_tokens": 100, "cache_read_tokens": 900, "output_tokens": 20,
    });
    line.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    line.to_string()
}

mod agy_의_전사_로그 {
    use super::*;

    #[test]
    fn 응답_줄의_토큰을_읽는다_폴더와_캐시에_쓴_입력은_알리지_않고_열쇠는_대화와_step_index_다() {
        assert_eq!(
            agy_token_event(&planner(3, json!({})), "conv-1", 0.0),
            Some(TokenEvent {
                at: time::parse("2026-11-21T01:00:00Z").unwrap(),
                model: "gemini-3-pro".to_owned(),
                project: None,
                key: Some("conv-1:3".to_owned()),
                input: 100.0,
                cache_read: 900.0,
                cache_write: 0.0,
                output: 20.0,
            })
        );
        let mut undated: Value = serde_json::from_str(&planner(4, json!({}))).unwrap();
        undated.as_object_mut().unwrap().shift_remove("created_at");
        assert_eq!(agy_token_event(&undated.to_string(), "conv-1", 1234.0).unwrap().at, 1234);
        let other = json!({ "type": "TOOL_CALL", "note": "PLANNER_RESPONSE 를 기다린다" });
        assert_eq!(agy_token_event(&other.to_string(), "conv-1", 0.0), None);
        let zero = json!({ "input_tokens": 0, "cache_read_tokens": 0, "output_tokens": 0 });
        assert_eq!(agy_token_event(&planner(5, zero), "conv-1", 0.0), None);
    }

    #[test]
    fn 대화마다의_전사_로그를_찾아_읽는다() {
        run(async {
            let root = temporary();
            fs::create_dir_all(root.path(&["brain", "conv-empty"])).unwrap();
            let lines = [planner(1, json!({})), json!({ "type": "USER_INPUT" }).to_string(), planner(2, json!({}))];
            write(&root.path(&["brain", "conv-9", ".system_generated", "logs", "transcript.jsonl"]), format!("{}\n", lines.join("\n")));
            let ledgers = agy_token_ledgers(&RecordPlace { home: "/nonexistent".to_owned(), root: Some(root.path(&["brain"])) });
            let files = ledgers.list().unwrap();
            assert_eq!(files.len(), 1);
            let keys: Rc<RefCell<Vec<String>>> = Rc::default();
            let heard = keys.clone();
            ledgers.read(&files[0], 0, Box::new(move |event| heard.borrow_mut().push(event.key.unwrap()))).await.unwrap();
            assert_eq!(*keys.borrow(), ["conv-9:1", "conv-9:2"]);
        });
    }
}
