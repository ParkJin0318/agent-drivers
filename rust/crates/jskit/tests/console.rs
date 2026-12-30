use std::io::Read;
use std::process::{Command, Stdio};

const CHILD: &str = "JSKIT_CONSOLE_CHILD";

#[test]
fn 로그를_쓸_수_없어도_부른_쪽은_이어진다() {
    if std::env::var_os(CHILD).is_some() {
        std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
        jskit::console_log!("받는 쪽이 없는 {}", "표준 출력");
        jskit::console_error!("받는 쪽이 없는 {}", "표준 오류");
        std::process::exit(7);
    }
    let (reader, gone) = std::io::pipe().unwrap();
    drop(reader);
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "로그를_쓸_수_없어도_부른_쪽은_이어진다", "--nocapture", "--quiet"]).env(CHILD, "1");
    let mut child = child.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(gone).spawn().unwrap();
    let mut heading = [0; 16];
    child.stdout.take().unwrap().read_exact(&mut heading).unwrap();
    drop(child.stdin.take());
    assert_eq!(child.wait().unwrap().code(), Some(7));
}
