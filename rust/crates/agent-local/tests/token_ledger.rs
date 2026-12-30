use std::fs;
use std::io::Write;
use std::path::Path;

use agent_core::each_line_from;
use jskit::{rt, text};

async fn read_all(path: &Path, from: u64) -> (Vec<String>, u64) {
    let mut lines = Vec::new();
    let offset = each_line_from(path, from, |line| lines.push(String::from_utf8(line.to_vec()).unwrap())).await.unwrap();
    (lines, offset)
}

#[test]
fn 줄바꿈으로_끝난_줄만_주고_그_뒤의_자리를_돌려준다_쓰는_중인_꼬리는_다음에_읽는다() {
    rt::run(async {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("tail.jsonl");
        fs::write(&path, "첫 줄\n둘째 줄\n쓰는 중").unwrap();
        let (lines, offset) = read_all(&path, 0).await;
        assert_eq!(lines, ["첫 줄", "둘째 줄"]);
        assert_eq!(offset, "첫 줄\n둘째 줄\n".len() as u64);

        fs::OpenOptions::new().append(true).open(&path).unwrap().write_all("이던 줄\n넷째 줄\n".as_bytes()).unwrap();
        let (lines, offset) = read_all(&path, offset).await;
        assert_eq!(lines, ["쓰는 중이던 줄", "넷째 줄"]);
        assert!(read_all(&path, offset).await.0.is_empty());
    });
}

#[test]
fn 흐름의_조각보다_긴_줄도_한_줄로_온다() {
    rt::run(async {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("long.jsonl");
        let source = format!("짧은 줄\n{}\n끝\n", "가".repeat(400_000));
        fs::write(&path, &source).unwrap();
        let (lines, offset) = read_all(&path, 0).await;
        assert_eq!(lines.iter().map(|line| text::len(line)).collect::<Vec<_>>(), [4, 400_000, 1]);
        assert_eq!(offset, source.len() as u64);
    });
}
