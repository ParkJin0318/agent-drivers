use std::cell::RefCell;
use std::rc::Rc;

use agent_core::{AgentLaunchCommand, AgentProcess, AgentTransport, AgentTransportEvents};
use futures::future::join_all;
use jskit::{json as js, rt};
use serde_json::{Value, json};

const TOGETHER: usize = 12;

fn shown(line: &str) -> Value {
    let units: Vec<u16> = line.encode_utf16().collect();
    match units.len() {
        length if length > 200 => json!([length, String::from_utf16_lossy(&units[..20]), String::from_utf16_lossy(&units[length - 20..])]),
        _ => json!(line),
    }
}

struct Heard {
    process: Rc<AgentProcess>,
    lines: RefCell<Vec<Value>>,
    done: RefCell<Option<Value>>,
}

impl AgentTransportEvents for Heard {
    fn line(&self, line: &str) {
        self.lines.borrow_mut().push(shown(line));
    }

    fn exited(&self, code: i32, stderr_tail: String) {
        let lines = self.lines.take();
        let lines = if lines.len() > 100 { json!([lines.len(), lines[0], lines[lines.len() - 1]]) } else { Value::Array(lines) };
        let out = json!({ "code": code, "tail": shown(&stderr_tail), "running": self.process.is_running(), "lines": lines });
        assert!(self.done.replace(Some(out)).is_none(), "두 번 끝났다");
    }
}

fn act(process: &AgentProcess, act: &Value) {
    match act[1].as_str().unwrap() {
        "signal" => process.signal(act[2].as_i64().unwrap() as i32),
        "write" => process.write(&act[2].as_str().unwrap().repeat(act[3].as_u64().unwrap() as usize)),
        _ => process.close_input(),
    }
}

async fn run(case: &Value) -> Value {
    let command: AgentLaunchCommand = AgentLaunchCommand {
        argv: serde_json::from_value(case["argv"].clone()).unwrap(),
        cwd: case["cwd"].as_str().unwrap().to_owned(),
        env: serde_json::from_value(case["env"].clone()).unwrap(),
    };
    let process = Rc::new(AgentProcess::new(command));
    let heard = Rc::new(Heard { process: process.clone(), lines: RefCell::default(), done: RefCell::default() });
    if let Err(error) = process.start(heard.clone()) {
        return json!({ "refused": error.message(), "running": process.is_running() });
    }
    for one in case["acts"].as_array().unwrap() {
        match one[0].as_u64().unwrap() {
            0 => act(&process, one),
            ms => {
                let (process, one) = (process.clone(), one.clone());
                rt::set_timeout(ms, move || act(&process, &one));
            }
        }
    }
    for _ in 0..3_000 {
        if let Some(out) = heard.done.take() {
            return out;
        }
        rt::sleep(5).await;
    }
    json!("끝나지 않았다")
}

#[test]
fn 프로세스의_줄과_끝은_ts_와_같다() {
    let golden = js::parse(include_str!("golden/process.json")).unwrap();
    let mut wrong = Vec::new();
    rt::run(async {
        for batch in golden.as_array().unwrap().chunks(TOGETHER) {
            for (case, got) in batch.iter().zip(join_all(batch.iter().map(run)).await) {
                let got = js::parse(&js::stringify(&got)).unwrap();
                if got != case["out"] {
                    wrong.push(format!("[{}]\n  받음 {got}\n  바람 {}", case["name"], case["out"]));
                }
            }
        }
    });
    assert!(wrong.is_empty(), "{}개가 다르다\n{}", wrong.len(), wrong[..wrong.len().min(12)].join("\n"));
}
