mod support;

use std::fs;
use std::time::{Duration, SystemTime};

use agent_claude::{ClaudeRecordReader, claude_human_text, claude_session_records};
use agent_core::{RecordPlace, SessionRecordHead, SessionRecordTranscript, SessionRecordTurn};
use jskit::time;
use serde_json::{Value, json};
use support::{merge, run};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn user_with(content: Value, extra: Value) -> String {
    let mut line =
        json!({ "type": "user", "message": { "role": "user", "content": content }, "timestamp": "2026-11-20T05:00:00.000Z", "cwd": "/Users/me/app" });
    merge(&mut line, &extra);
    line.to_string()
}

fn user(content: &str) -> String {
    user_with(json!(content), json!({}))
}

fn assistant(content: Value) -> String {
    json!({ "type": "assistant", "message": { "role": "assistant", "model": "claude", "content": content }, "timestamp": "2026-11-20T05:00:05.000Z" })
        .to_string()
}

fn transcript(lines: &[String]) -> SessionRecordTranscript {
    let mut reader = ClaudeRecordReader::new();
    for line in lines {
        reader.line(line);
    }
    reader.transcript()
}

fn turn(at: &str, human: &str, reply: &str) -> SessionRecordTurn {
    SessionRecordTurn { at: Some(at.to_owned()), human: human.to_owned(), reply: reply.to_owned() }
}

mod 사람_턴 {
    use super::*;

    #[test]
    fn 슬래시_명령은_이름과_인자만_system_reminder_와_그림_자리_표시는_떼고_기계가_쓴_턴은_뺀다() {
        let text = |content: Value| claude_human_text(Some(&content));
        assert_eq!(
            text(json!("<command-message>pr</command-message>\n<command-name>/pr-review-android</command-name>\n<command-args>123 꼼꼼히</command-args>"))
                .as_deref(),
            Some("/pr-review-android 123 꼼꼼히")
        );
        assert_eq!(
            text(json!([{ "type": "text", "text": "<system-reminder>무시</system-reminder>\n업로드 실패 원인 찾아줘" }, { "type": "text", "text": "[Image #1]" }])).as_deref(),
            Some("업로드 실패 원인 찾아줘")
        );
        assert_eq!(text(json!("<system-reminder>하나뿐</system-reminder>")), None);
        assert_eq!(text(json!("<bash-input>git status</bash-input>")).as_deref(), Some("! git status"));
        for machine in [
            "<local-command-stdout>ok</local-command-stdout>",
            "<task-notification>끝</task-notification>",
            "This session is being continued from a previous conversation that ran out",
            "[Request interrupted by user]",
        ] {
            assert_eq!(text(json!(machine)), None, "{machine}");
        }
    }

    #[test]
    fn 본_대화만_사이드체인_ismeta_압축_요약_도구_결과_앱이_넣은_턴은_빼고_답은_글_블록만_그_턴에_잇는다() {
        let value = transcript(&[
            json!({ "type": "ai-title", "aiTitle": "업로드 실패 조사" }).to_string(),
            user("업로드가 왜 실패해?"),
            assistant(json!([{ "type": "thinking", "thinking": "생각" }, { "type": "text", "text": "로그를 봅니다." }])),
            assistant(json!([{ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } }])),
            user_with(json!([{ "type": "tool_result", "tool_use_id": "t1", "content": "파일 목록" }]), json!({})),
            assistant(json!([{ "type": "text", "text": "토큰이 만료됐습니다." }])),
            user_with(json!("서브에이전트의 말"), json!({ "isSidechain": true })),
            user_with(json!("스킬 본문"), json!({ "isMeta": true })),
            user_with(json!("이전 대화 요약"), json!({ "isCompactSummary": true })),
            user_with(json!("자동으로 이어 갑니다"), json!({ "origin": { "kind": "auto-continuation" } })),
            user_with(json!("고쳐 줘"), json!({ "origin": { "kind": "human" }, "timestamp": "2026-11-20T06:00:00.000Z" })),
            json!({ "type": "relocated", "relocatedCwd": "/Users/me/app-moved" }).to_string(),
        ]);
        assert_eq!(value.title.as_deref(), Some("업로드 실패 조사"));
        assert_eq!(value.cwd.as_deref(), Some("/Users/me/app-moved"));
        assert_eq!(
            value.turns,
            [
                turn("2026-11-20T05:00:00.000Z", "업로드가 왜 실패해?", "로그를 봅니다.\n\n토큰이 만료됐습니다."),
                turn("2026-11-20T06:00:00.000Z", "고쳐 줘", ""),
            ]
        );
    }

    #[test]
    fn 제목은_사람이_붙인_것_없으면_ai_title_없으면_첫_사람_턴() {
        let titled = transcript(&[
            user("첫 요청입니다"),
            json!({ "type": "ai-title", "aiTitle": "AI" }).to_string(),
            json!({ "type": "custom-title", "customTitle": "내 제목" }).to_string(),
        ]);
        assert_eq!(titled.title.as_deref(), Some("내 제목"));
        assert_eq!(transcript(&[user("첫 요청입니다\n둘째 줄")]).title.as_deref(), Some("첫 요청입니다"));
    }
}

mod 기록_훑기 {
    use super::*;

    #[test]
    fn 최근에_바뀐_기록만_내고_평가_임시_폴더는_빼며_머리는_파일_앞뒤만_읽어_낸다() {
        run(async {
            let root = tempfile::tempdir().unwrap();
            let write = |directory: &str, id: &str, lines: &[String], days: u64| {
                let folder = root.path().join(directory);
                fs::create_dir_all(&folder).unwrap();
                let path = folder.join(format!("{id}.jsonl"));
                fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
                let at = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
                fs::File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
            };
            write(
                "-Users-me-app",
                "recent",
                &[
                    json!({ "type": "ai-title", "aiTitle": "결제 개편" }).to_string(),
                    user("uid 로 사용자 찾는 법"),
                    assistant(json!([{ "type": "text", "text": "users 표의 열쇠입니다." }])),
                ],
                1,
            );
            write("-Users-me-app", "old", &[user("오래된 요청")], 30);
            write("-private-var-folders-hx-abc-T-eval-cwd", "eval", &[user("평가 질문")], 1);
            let place = root.path().to_string_lossy().into_owned();
            let records = claude_session_records(&RecordPlace { home: place.clone(), root: Some(place) });
            let listed = records.list((time::now_ms() - 7 * DAY_MS) as f64).unwrap();
            assert_eq!(listed.iter().map(|record| record.reference.as_str()).collect::<Vec<_>>(), ["recent"]);
            let record = &listed[0];
            assert_eq!(record.directory, "-Users-me-app");
            assert_eq!(records.head(record).unwrap(), SessionRecordHead { title: Some("결제 개편".to_owned()), cwd: Some("/Users/me/app".to_owned()) });
            let transcript = records.read(record).await.unwrap();
            assert_eq!(transcript.turns, [turn("2026-11-20T05:00:00.000Z", "uid 로 사용자 찾는 법", "users 표의 열쇠입니다.")]);
        });
    }
}
