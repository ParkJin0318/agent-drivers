mod support;

use std::fs;

use agent_agy::{agy_session_records, open_agy_summaries};
use agent_core::{RecordPlace, SessionRecordHead};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use support::{Temporary, exists, has, names, run, temporary, value, write};

struct Conversation {
    id: &'static str,
    title: &'static str,
    cwd: &'static str,
    parent: &'static str,
    lines: [Value; 2],
}

fn conversation(id: &'static str, title: &'static str, lines: [Value; 2]) -> Conversation {
    Conversation { id, title, cwd: "/Users/me/app", parent: "", lines }
}

fn agy_root(conversations: &[Conversation]) -> Temporary {
    let root = temporary();
    let file = root.path(&["conversation_summaries.db"]);
    let db = Connection::open(&file).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = WAL; CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT, workspace_uris TEXT, parent_conversation_id TEXT);",
    )
    .unwrap();
    for conversation in conversations {
        let uris = json!([format!("file://{}", conversation.cwd)]).to_string();
        db.execute("INSERT INTO conversation_summaries VALUES (?, ?, ?, ?)", params![conversation.id, conversation.title, uris, conversation.parent]).unwrap();
        let lines: String = conversation.lines.iter().map(|line| format!("{line}\n")).collect();
        write(&root.path(&["brain", conversation.id, ".system_generated", "logs", "transcript.jsonl"]), lines);
    }
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    db.close().unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = fs::remove_file(format!("{file}{suffix}"));
    }
    root
}

fn turn(human: &str, reply: &str) -> [Value; 2] {
    [
        json!({ "type": "USER_INPUT", "created_at": "2026-11-20T05:00:00Z", "content": format!("<USER_REQUEST>\n{human}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>cwd</ADDITIONAL_METADATA>") }),
        json!({ "type": "PLANNER_RESPONSE", "created_at": "2026-11-20T05:00:05Z", "content": reply }),
    ]
}

fn count(db: &Connection) -> i64 {
    db.query_row("SELECT count(*) AS n FROM conversation_summaries", [], |row| row.get(0)).unwrap()
}

mod agy_의_지난_세션_기록 {
    use super::*;

    #[test]
    fn agy_가_떠_있지_않아_곁_파일이_없는_wal_db_도_읽는다() {
        let root = agy_root(&[conversation("c1", "결제 개편", turn("uid 로 찾는 법", "users 표의 열쇠입니다."))]);
        let file = root.path(&["conversation_summaries.db"]);
        assert!(!exists(&format!("{file}-wal")));
        let before = names(&root.path(&[]));
        let db = open_agy_summaries(&file).unwrap();
        assert_eq!(count(&db), 1);
        assert_eq!(names(&root.path(&[])), before);
        db.close().unwrap();
        assert_eq!(names(&root.path(&[])), before);
        assert!(open_agy_summaries(&root.path(&["없는.db"])).is_none());
    }

    #[test]
    fn agy_가_떠_있으면_아직_본_파일에_옮기지_않은_줄까지_읽는다() {
        let root = agy_root(&[conversation("c1", "결제 개편", turn("물음", "답"))]);
        let file = root.path(&["conversation_summaries.db"]);
        let agy = Connection::open(&file).unwrap();
        agy.execute("INSERT INTO conversation_summaries VALUES ('c2', '', '[]', '')", []).unwrap();
        assert!(exists(&format!("{file}-wal")));
        assert_eq!(count(&open_agy_summaries(&file).unwrap()), 2);
        let link = root.path(&["link.db"]);
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(count(&open_agy_summaries(&link).unwrap()), 2);
    }

    #[test]
    fn 최상위_대화만_내고_평가_임시_폴더는_빼며_사람_턴은_요청_블록_안의_글이다() {
        run(async {
            let root = agy_root(&[
                conversation("c1", "결제 개편", turn("uid 로 찾는 법", "users 표의 열쇠입니다.")),
                conversation("c2", "", turn("제목 없는 대화의 첫 요청", "답")),
                Conversation { parent: "c1", ..conversation("sub", "하위 에이전트", turn("하위의 일", "끝")) },
                Conversation { cwd: "/private/var/folders/hx/abc/T/prompt-eval-1", ..conversation("eval", "평가", turn("평가 질문", "답")) },
            ]);
            let records = agy_session_records(&RecordPlace { home: root.path(&[]), root: Some(root.path(&[])) });
            let mut listed = records.list(0.0).unwrap();
            listed.sort_by(|lhs, rhs| lhs.reference.cmp(&rhs.reference));
            assert_eq!(listed.iter().map(|record| record.reference.as_str()).collect::<Vec<_>>(), ["c1", "c2"]);
            has(&listed[0], json!({ "title": "결제 개편", "cwd": "/Users/me/app", "directory": "app" }));
            assert_eq!(records.head(&listed[0]).unwrap(), SessionRecordHead { title: Some("결제 개편".to_owned()), cwd: Some("/Users/me/app".to_owned()) });
            assert_eq!(
                value(records.read(&listed[0]).await.unwrap()),
                json!({
                    "title": "결제 개편", "cwd": "/Users/me/app", "startedAt": "2026-11-20T05:00:00Z", "endedAt": "2026-11-20T05:00:05Z",
                    "turns": [{ "at": "2026-11-20T05:00:00Z", "human": "uid 로 찾는 법", "reply": "users 표의 열쇠입니다." }],
                })
            );
            assert_eq!(records.read(&listed[1]).await.unwrap().title.as_deref(), Some("제목 없는 대화의 첫 요청"));
        });
    }
}
