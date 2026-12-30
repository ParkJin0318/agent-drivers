mod support;

use agent_agy::testing::{
    FakeCall, FakeMedia, FakePayload, FakeStep, FakeSummary, FakeToolStep, FakeUserItem, bytes, checkpoint, error_message, file_edit, mcp_answer, message, num,
    planner, ran_command, tool_step, user_input, user_items, write_agy_conversation, write_agy_subagent, write_agy_summaries,
};
use agent_agy::{
    AgyReplayEntry, agy_conversation_path, agy_replay_entries, agy_session_store, agy_subagent_spawns, agy_tool_results, decode_session_update, proto_fields,
    proto_message, proto_messages, proto_number, proto_string_map, proto_text, proto_texts, proto_timestamp, read_agy_steps, read_agy_transcript,
};
use serde_json::{Value, json};
use support::{Temporary, has, temporary, value, write};

fn root_of(home: &Temporary) -> String {
    home.path(&[".gemini", "antigravity-cli"])
}

fn replay(steps: &[FakeStep]) -> Vec<Value> {
    let home = temporary();
    let rows = read_agy_steps(&write_agy_conversation(&root_of(&home), "c1", steps)).unwrap();
    agy_replay_entries(&rows, "/repo")
        .into_iter()
        .map(|entry| match entry {
            AgyReplayEntry::Checkpoint { .. } => json!("checkpoint"),
            AgyReplayEntry::Update { update, .. } => update,
        })
        .collect()
}

fn call(id: &str, name: &str, args: Value) -> FakeCall {
    FakeCall::new(id, name, args)
}

fn answered(result: &str) -> FakeToolStep {
    FakeToolStep { result: Some(result.to_owned()), ..FakeToolStep::default() }
}

fn with_payload(result: &str, payload: FakePayload) -> FakeToolStep {
    FakeToolStep { payload: Some(payload), ..answered(result) }
}

fn ended(status: i64) -> FakeToolStep {
    FakeToolStep { status: Some(status), ..FakeToolStep::default() }
}

fn failed(error: &str) -> FakeToolStep {
    FakeToolStep { error: Some(error.to_owned()), ..ended(7) }
}

fn chunk(kind: &str, text: &str) -> Value {
    json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } })
}

mod proto_의_선_풀이 {
    use super::*;

    #[test]
    fn 수_글_안쪽_메시지_되풀이_칸을_읽고_모르는_칸은_건너뛴다() {
        let encoded = message(&[
            num(1, 132),
            bytes(2, "글"),
            bytes(3, message(&[bytes(1, "안"), num(2, 300)])),
            bytes(4, "하나"),
            bytes(4, "둘"),
            bytes(7, message(&[bytes(1, "k"), bytes(2, "v")])),
            bytes(8, message(&[num(1, 1_795_592_702), num(2, 97_455_000)])),
        ]);
        let fields = proto_fields(&encoded);
        assert_eq!(proto_number(&fields, 1), Some(132.0));
        assert_eq!(proto_text(&fields, 2).as_deref(), Some("글"));
        assert_eq!(proto_text(&proto_message(&fields, 3), 1).as_deref(), Some("안"));
        assert_eq!(proto_number(&proto_message(&fields, 3), 2), Some(300.0));
        assert_eq!(proto_texts(&fields, 4), ["하나", "둘"]);
        assert_eq!(proto_messages(&fields, 4).len(), 2);
        assert_eq!(proto_string_map(&fields, 7), [("k".to_owned(), "v".to_owned())]);
        assert_eq!(proto_timestamp(&fields, 8), Some(1_795_592_702_097.0));
        assert_eq!(proto_text(&fields, 99), None);
        assert_eq!(proto_number(&fields, 99), None);
        assert!(proto_message(&fields, 99).is_empty());
    }

    #[test]
    fn 깨진_바이트는_던지지_않고_거기까지_읽은_것을_낸다() {
        let whole = message(&[num(1, 5), bytes(2, "온전한 글")]);
        assert_eq!(proto_fields(&whole[..whole.len() - 3]).iter().map(|field| field.number).collect::<Vec<_>>(), [1]);
        assert!(proto_fields(&[0xff, 0xff, 0xff]).is_empty());
        assert!(proto_fields(&[]).is_empty());
        let fixed = [(1 << 3) | 1, 1, 0, 0, 0, 0, 0, 0, 0, (2 << 3) | 5, 2, 0, 0, 0];
        assert_eq!(proto_fields(&fixed).iter().map(|field| (field.number, field.value.unwrap())).collect::<Vec<_>>(), [(1, 1), (2, 2)]);
    }
}

mod 단계를_다시_흘려_받는_갱신으로 {
    use super::*;

    #[test]
    fn 사람_턴_생각_답_한_턴의_둘째_답부터는_앞에_빈_줄을_둔다() {
        assert_eq!(
            replay(&[
                user_input("정렬을 고쳐 줘"),
                planner(Some("먼저 읽는다"), Some("읽어 보겠습니다")),
                planner(Some("고친다"), None),
                planner(None, Some("고쳤습니다")),
                user_input("고마워"),
                planner(None, Some("네")),
            ]),
            [
                chunk("user_message_chunk", "정렬을 고쳐 줘"),
                chunk("agent_thought_chunk", "먼저 읽는다"),
                chunk("agent_message_chunk", "읽어 보겠습니다"),
                chunk("agent_thought_chunk", "고친다"),
                chunk("agent_message_chunk", "\n\n고쳤습니다"),
                chunk("user_message_chunk", "고마워"),
                chunk("agent_message_chunk", "네"),
            ]
        );
    }

    #[test]
    fn 사람_턴의_조각_글은_글로_첨부한_파일_폴더는_링크로_슬래시_명령은_이름_으로_낸다_끼워_넣은_글은_내지_않는다() {
        let text = |text: &str| FakeUserItem::Text(text.to_owned());
        assert_eq!(
            replay(&[
                user_items(
                    "이 파일을 봐 줘@[/repo/note.txt]@[/repo/src]",
                    &[
                        text("이 파일을 봐 줘"),
                        FakeUserItem::File("file:///repo/note.txt".to_owned()),
                        FakeUserItem::Directory("file:///repo/src".to_owned()),
                        FakeUserItem::Embedded("편집기의 내용".to_owned()),
                    ],
                ),
                user_items("/plan 계획부터", &[FakeUserItem::Command("plan".to_owned()), text(" 계획부터")]),
                user_input("통째의 글"),
            ]),
            [
                chunk("user_message_chunk", "이 파일을 봐 줘"),
                json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "resource_link", "uri": "file:///repo/note.txt", "name": "note.txt" } }),
                json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "resource_link", "uri": "file:///repo/src", "name": "src/" } }),
                chunk("user_message_chunk", "/plan"),
                chunk("user_message_chunk", " 계획부터"),
                chunk("user_message_chunk", "통째의 글"),
            ]
        );
    }

    #[test]
    fn 명령_결과의_글이_출력이고_종료_코드는_값에서_읽는다_0_은_선에_적히지_않는다() {
        let args = json!({ "CommandLine": "bun test", "WaitMsBeforeAsync": 5000, "toolSummary": "테스트" });
        let updates = replay(&[
            tool_step(&call("call-1", "run_command", args.clone()), with_payload("3 pass", ran_command(0))),
            tool_step(&call("call-2", "run_command", args.clone()), with_payload("1 fail", ran_command(2))),
        ]);
        assert_eq!(
            updates[0],
            json!({
                "sessionUpdate": "tool_call", "toolCallId": "call-1", "name": "run_command", "args": args, "rawInput": args, "status": "completed", "kind": "execute", "title": "bun test",
                "rawOutput": { "output": "3 pass", "exit_code": 0 }, "content": [{ "type": "content", "content": { "type": "text", "text": "3 pass" } }],
            })
        );
        has(&updates[1], json!({ "toolCallId": "call-2", "status": "completed", "rawOutput": { "output": "1 fail", "exit_code": 2 } }));
    }

    #[test]
    fn 끊긴_명령은_빈_출력이고_오류로_끝난_호출은_오류의_글이_결과다_앞뒤_빈칸은_뗀다() {
        let updates = replay(&[
            tool_step(&call("call-1", "run_command", json!({ "CommandLine": "sleep 40" })), ended(6)),
            tool_step(&call("call-2", "run_command", json!({ "CommandLine": "gh pr comment 1" })), failed("tool call denied by pre-tool hook: ")),
            tool_step(&call("call-3", "read_file", json!({ "Path": "/repo/none.ts" })), failed("file does not exist")),
            tool_step(&call("call-4", "search_web", json!({ "query": "멈춘 검색" })), ended(1)),
            tool_step(&call("call-5", "run_command", json!({ "CommandLine": "bun test" })), ended(2)),
        ]);
        let [cancelled, denied, missing, pending, running] = &updates[..] else { panic!("{updates:?}") };
        has(pending, json!({ "status": "failed", "kind": "search" }));
        assert!(pending.get("content").is_none());
        has(running, json!({ "status": "failed", "rawOutput": { "output": "" } }));
        has(
            cancelled,
            json!({ "status": "failed", "rawOutput": { "output": "" }, "content": [{ "type": "content", "content": { "type": "text", "text": "" } }] }),
        );
        assert_eq!(cancelled["rawOutput"], json!({ "output": "" }));
        has(
            denied,
            json!({
                "status": "failed", "rawOutput": "tool call denied by pre-tool hook:",
                "content": [{ "type": "content", "content": { "type": "text", "text": "tool call denied by pre-tool hook:" } }],
            }),
        );
        has(missing, json!({ "kind": "read", "status": "failed", "rawOutput": "file does not exist", "locations": [{ "path": "/repo/none.ts" }] }));
    }

    #[test]
    fn 파일_도구_제목은_작업_폴더에서_본_길이고_위치를_싣는다_읽기의_본문은_싣지_않는다() {
        let updates = replay(&[
            tool_step(&call("call-1", "read_file", json!({ "Path": "/repo/src/sort.ts" })), answered("본문")),
            tool_step(&call("call-2", "read_file", json!({ "Path": "/etc/hosts" })), answered("본문")),
            tool_step(&call("call-3", "view_file", json!({ "AbsolutePath": "./sample.py" })), failed("invalid tool call")),
        ]);
        assert_eq!(
            updates[0],
            json!({
                "sessionUpdate": "tool_call", "toolCallId": "call-1", "name": "read_file", "args": { "Path": "/repo/src/sort.ts" }, "rawInput": { "Path": "/repo/src/sort.ts" },
                "status": "completed", "kind": "read", "title": "File src/sort.ts", "locations": [{ "path": "/repo/src/sort.ts" }],
            })
        );
        has(&updates[1], json!({ "title": "File ../etc/hosts", "locations": [{ "path": "/etc/hosts" }] }));
        has(&updates[2], json!({ "kind": "read", "title": "File ../sample.py", "locations": [{ "path": "/./sample.py" }] }));
    }

    #[test]
    fn 파일_고침_바뀐_줄에서_앞뒤_글을_짓는다_새로_쓴_파일은_앞_글이_없다() {
        let updates = replay(&[
            tool_step(
                &call("call-1", "edit_file", json!({ "Path": "/repo/a.ts", "Target": "old", "Replacement": "new" })),
                with_payload("Made 1 replacement", file_edit("/repo/a.ts", &[" keep", "-old", "+new", " tail"], false)),
            ),
            tool_step(
                &call("call-2", "write_file", json!({ "Path": "/repo/b.ts", "Content": "x\ny" })),
                with_payload("Created file", file_edit("/repo/b.ts", &["+x", "+y"], true)),
            ),
        ]);
        has(
            &updates[0],
            json!({
                "kind": "edit", "title": "File a.ts", "locations": [{ "path": "/repo/a.ts" }], "rawOutput": {},
                "content": [{ "type": "diff", "path": "/repo/a.ts", "oldText": "keep\nold\ntail", "newText": "keep\nnew\ntail" }],
            }),
        );
        has(&updates[1], json!({ "kind": "edit", "content": [{ "type": "diff", "path": "/repo/b.ts", "newText": "x\ny" }] }));
        assert!(updates[1]["content"][0].get("oldText").is_none());
    }

    #[test]
    fn 그_밖의_도구_종류와_제목은_agy_가_내는_꼴이고_모르는_도구는_이름으로_선다() {
        let updates = replay(&[
            tool_step(&call("call-1", "mcp_turn_update_plan", json!({ "items": [] })), answered("ok")),
            tool_step(&call("c2", "search_web", json!({ "query": "\"a b\" OR c" })), answered("결과")),
            tool_step(&call("c3", "list_dir", json!({ "DirectoryPath": "/repo/src" })), answered("a.ts")),
            tool_step(&call("c4", "find_by_name", json!({ "Pattern": "*.py", "SearchDirectory": "/repo" })), answered("a.py")),
            tool_step(&call("c5", "grep_search", json!({ "Query": "sort", "SearchPath": "/repo/src/a.ts" })), answered("1")),
            tool_step(
                &call("c6", "call_mcp_tool", json!({ "ServerName": "s", "ToolName": "secret_word" })),
                with_payload("Created At: 2026-11-25\nbanana", mcp_answer("s", "banana")),
            ),
            tool_step(&call("c7", "manage_task", json!({ "Action": "list" })), answered("없음")),
        ]);
        let [mcp, web, list, find, grep, external, unknown] = &updates[..] else { panic!("{updates:?}") };
        assert_eq!(
            *mcp,
            json!({
                "sessionUpdate": "tool_call", "toolCallId": "call-1", "name": "mcp_turn_update_plan", "args": { "items": [] }, "rawInput": { "items": [] },
                "status": "completed", "kind": "other", "title": "Run mcp_turn_update_plan",
                "rawOutput": "ok", "content": [{ "type": "content", "content": { "type": "text", "text": "ok" } }],
            })
        );
        has(web, json!({ "kind": "search", "title": "\"\\\"a b\\\" OR c\" on Web" }));
        has(list, json!({ "kind": "read", "title": "Directory src/", "locations": [{ "path": "/repo/src" }] }));
        has(find, json!({ "kind": "search", "title": "Files named \"*.py\" in ./" }));
        assert!(find.get("locations").is_none());
        has(grep, json!({ "kind": "search", "title": "Grep \"sort\" in src/a.ts" }));
        has(
            external,
            json!({ "kind": "execute", "title": "MCP Tool secret_word", "rawOutput": "banana", "content": [{ "type": "content", "content": { "type": "text", "text": "banana" } }] }),
        );
        has(unknown, json!({ "kind": "other", "title": "Run manage_task" }));
        assert!(unknown.get("content").is_none());
    }

    #[test]
    fn 앱의_도구_단계의_글에서_agy_가_붙인_시각_줄과_떼어_낸_그림의_자리를_떼고_그림은_결과에_싣는다() {
        const STAMPED: &str = "Created At: 2026-11-26T02:23:31+09:00\nCompleted At: 2026-11-26T02:23:31+09:00\n";
        const PNG: &str = "iVBORw==";
        let shown = FakeToolStep {
            media: Some(vec![FakeMedia { mime_type: "image/png".to_owned(), data: vec![0x89, 0x50, 0x4e, 0x47] }]),
            ..answered(&format!("{STAMPED}shot ok\n[Resource offloaded to file:///h/brain/c/.system_generated/steps/6/media_0.png]"))
        };
        let mut steps = vec![
            tool_step(&call("k1", "mcp_knowledge_search", json!({ "query": "q" })), answered(&format!("{STAMPED}첫 줄\n둘째 줄"))),
            tool_step(&call("k2", "mcp_preview_preview_screenshot", json!({})), shown),
            tool_step(&call("k3", "mcp_turn_wrap_up", json!({})), answered(STAMPED)),
            tool_step(&call("k4", "mcp_turn_update_plan", json!({})), FakeToolStep { status: Some(2), ..answered(&format!("{STAMPED}가는 중")) }),
        ];
        let updates = replay(&steps);
        let [search, shot, empty, cut] = &updates[..] else { panic!("{updates:?}") };
        has(search, json!({ "rawOutput": "첫 줄\n둘째 줄", "content": [{ "type": "content", "content": { "type": "text", "text": "첫 줄\n둘째 줄" } }] }));
        has(
            shot,
            json!({
                "rawOutput": "shot ok",
                "content": [
                    { "type": "content", "content": { "type": "text", "text": "shot ok" } },
                    { "type": "content", "content": { "type": "image", "mimeType": "image/png", "data": PNG } },
                ],
            }),
        );
        assert!(empty.get("content").is_none());
        has(cut, json!({ "status": "failed" }));
        assert!(cut.get("content").is_none());
        has(
            decode_session_update(Some(shot)),
            json!({ "kind": "toolCall", "update": { "name": "mcp__preview__preview_screenshot", "text": "shot ok", "images": [{ "mediaType": "image/png" }] } }),
        );
        let home = temporary();
        let root = root_of(&home);
        steps.push(tool_step(&call("k5", "run_command", json!({ "CommandLine": "ls" })), answered("a")));
        write_agy_conversation(&root, "conv-results", &steps);
        let results: Vec<Value> =
            agy_tool_results(&root, "conv-results").into_iter().map(|(id, result)| json!([id, result.text, value(result.images)])).collect();
        assert_eq!(Value::Array(results), json!([["k1", "첫 줄\n둘째 줄", null], ["k2", "shot ok", [{ "mediaType": "image/png", "data": PNG }]]]));
        assert!(agy_tool_results(&root, "none").is_empty());
        assert!(agy_tool_results(&root, "../outside").is_empty());
    }

    #[test]
    fn 턴을_끊은_오류는_답의_글로_서고_압축은_제자리에_선다() {
        assert_eq!(
            replay(&[
                user_input("hi"),
                error_message("agent executor error: 400", true),
                error_message("모델에게만", false),
                checkpoint(),
                planner(None, Some("이어서")),
            ]),
            [
                chunk("user_message_chunk", "hi"),
                chunk("agent_message_chunk", "\n⚠ agent executor error: 400\n"),
                json!("checkpoint"),
                chunk("agent_message_chunk", "\n\n이어서"),
            ]
        );
    }

    #[test]
    fn 옛_판의_명령_결과_결과에_옛_꼴의_단계가_통째로_들었으면_출력과_종료_코드는_그_본문의_것이다() {
        let nested =
            message(&[num(1, 21), num(4, 3), bytes(28, message(&[bytes(2, "/repo"), num(6, 0), bytes(21, message(&[bytes(1, "a.ts\n")])), bytes(23, "ls")]))]);
        let payload = FakePayload { r#type: "gemini_coder.Step".to_owned(), value: nested };
        let updates =
            replay(&[tool_step(&call("call-1", "run_command", json!({ "CommandLine": "ls" })), with_payload("\nThe command exited with code 0.\n", payload))]);
        has(
            &updates[0],
            json!({ "rawOutput": { "output": "a.ts\n", "exit_code": 0 }, "content": [{ "type": "content", "content": { "type": "text", "text": "a.ts\n" } }] }),
        );
    }
}

mod 저장소의_지난_대화_읽기 {
    use super::*;

    fn conversation() -> Temporary {
        let home = temporary();
        let root = root_of(&home);
        write_agy_summaries(
            &root,
            &[
                FakeSummary::new("main-1", "정렬 고치기", "/repo"),
                FakeSummary { parent: Some("main-1".to_owned()), ..FakeSummary::new("child-1", "", "/repo") },
            ],
        );
        write_agy_conversation(
            &root,
            "main-1",
            &[
                user_input("정렬을 고쳐 줘"),
                planner(Some("먼저 읽는다"), Some("읽어 보겠습니다")),
                tool_step(&call("c1", "read_file", json!({ "Path": "/repo/src/sort.ts" })), answered("본문")),
                tool_step(&call("c2", "run_command", json!({ "CommandLine": "bun test", "toolSummary": "테스트" })), with_payload("3 pass", ran_command(0))),
                tool_step(&call("c3", "mcp_turn_update_plan", json!({ "items": [] })), answered("ok")),
                checkpoint(),
                tool_step(&call("c4", "invoke_subagent", json!({ "Role": "Explorer", "TypeName": "research", "Prompt": "찾아라" })), answered("ok")),
                planner(None, Some("고쳤습니다")),
            ],
        );
        write_agy_conversation(
            &root,
            "child-1",
            &[
                user_input("찾아라"),
                planner(Some("찾는 중"), Some("찾았습니다")),
                tool_step(&call("k1", "run_command", json!({ "CommandLine": "rg sort" })), with_payload("x", ran_command(1))),
            ],
        );
        write_agy_subagent(&root, "main-1", "child-1", 6);
        home
    }

    #[test]
    fn 살아_있는_재생과_같은_해석기를_거친_갱신을_낸다_본_대화_압축의_구분선_띄운_호출_아래의_하위_대화_제목() {
        let home = conversation();
        let updates: Vec<Value> = agy_session_store(&home.path(&[])).read("main-1", "/repo").unwrap().unwrap().into_iter().map(value).collect();
        assert_eq!(
            updates.iter().map(|update| update["kind"].as_str().unwrap()).collect::<Vec<_>>(),
            [
                "userText",
                "thought",
                "agentText",
                "toolCall",
                "toolCall",
                "toolCall",
                "compaction",
                "toolCall",
                "agentText",
                "thought",
                "agentText",
                "toolCall",
                "sessionInfo",
            ]
        );
        has(
            &updates[3],
            json!({ "kind": "toolCall", "created": true, "update": { "name": "read_file", "kind": "read", "facts": { "path": "/repo/src/sort.ts", "summary": "sort.ts" } } }),
        );
        has(
            &updates[4],
            json!({ "update": { "toolCallId": "c2", "kind": "execute", "status": "completed", "facts": { "command": "bun test" }, "text": "3 pass" } }),
        );
        has(&updates[5], json!({ "update": { "name": "mcp__turn__update_plan" } }));
        assert_eq!(updates[6], json!({ "kind": "compaction", "id": "checkpoint-5", "status": "completed" }));
        has(&updates[7], json!({ "update": { "toolCallId": "c4", "subagent": { "type": "research", "task": "Explorer", "prompt": "찾아라" } } }));
        assert_eq!(updates[9], json!({ "kind": "thought", "text": "찾는 중", "parentToolUseID": "c4" }));
        assert_eq!(updates[10], json!({ "kind": "agentText", "text": "찾았습니다", "parentToolUseID": "c4" }));
        has(&updates[11], json!({ "kind": "toolCall", "update": { "toolCallId": "k1", "parentToolUseID": "c4" } }));
        assert_eq!(updates[12], json!({ "kind": "sessionInfo", "title": "정렬 고치기" }));
    }

    #[test]
    fn 읽지_못하면_undefined_부르는_쪽이_맨몸으로_이어_열어_읽는다() {
        let home = temporary();
        let (path, root) = (home.path(&[]), root_of(&home));
        let store = agy_session_store(&path);
        assert_eq!(store.read("없는-대화", "/repo").unwrap(), None);
        assert_eq!(store.read("../../etc/passwd", "/repo").unwrap(), None);
        assert_eq!(agy_conversation_path(&root, "a/b"), None);
        write(&home.path(&[".gemini", "antigravity-cli", "conversations", "broken.db"]), "sqlite 가 아닌 파일");
        assert_eq!(store.read("broken", "/repo").unwrap(), None);
        write_agy_conversation(
            &root,
            "alien",
            &[FakeStep { r#type: 999, status: 3, payload: num(1, 999) }, FakeStep { r#type: 132, status: 3, payload: num(1, 132) }],
        );
        assert_eq!(read_agy_transcript(&path, "alien", "/repo"), None);
        write_agy_conversation(&root, "empty", &[]);
        assert_eq!(read_agy_transcript(&path, "empty", "/repo"), Some(Vec::new()));
    }

    #[test]
    fn 하위_대화의_표식은_띄운_차례로_읽고_띄운_호출을_찾지_못한_하위_대화는_싣지_않는다() {
        let home = temporary();
        let root = root_of(&home);
        let launch =
            |id: &str, role: &str, prompt: &str| tool_step(&call(id, "invoke_subagent", json!({ "Role": role, "Prompt": prompt })), FakeToolStep::default());
        write_agy_conversation(&root, "main-2", &[user_input("해 줘"), launch("p1", "A", "가"), launch("p2", "B", "나")]);
        write_agy_conversation(&root, "kid-b", &[planner(None, Some("B 의 답"))]);
        write_agy_conversation(&root, "kid-a", &[planner(None, Some("A 의 답"))]);
        write_agy_conversation(&root, "kid-lost", &[planner(None, Some("주인 없는 답"))]);
        write_agy_subagent(&root, "main-2", "kid-b", 2);
        write_agy_subagent(&root, "main-2", "kid-a", 1);
        write_agy_subagent(&root, "main-2", "kid-lost", 40);
        let spawns: Vec<(String, f64)> = agy_subagent_spawns(&root, "main-2").into_iter().map(|spawn| (spawn.id, spawn.step)).collect();
        assert_eq!(spawns, [("kid-a".to_owned(), 1.0), ("kid-b".to_owned(), 2.0), ("kid-lost".to_owned(), 40.0)]);
        assert!(agy_subagent_spawns(&root, "../main-2").is_empty());
        let updates = read_agy_transcript(&home.path(&[]), "main-2", "/repo").unwrap().into_iter().map(value);
        assert_eq!(
            updates.filter(|update| update["kind"] == "agentText").collect::<Vec<_>>(),
            [
                json!({ "kind": "agentText", "text": "A 의 답", "parentToolUseID": "p1" }),
                json!({ "kind": "agentText", "text": "B 의 답", "parentToolUseID": "p2" }),
            ]
        );
    }
}
