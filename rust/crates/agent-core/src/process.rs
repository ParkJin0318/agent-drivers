use std::cell::{Cell, RefCell};
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::rc::Rc;

use indexmap::IndexMap;
use jskit::child::heed_signals;
use jskit::lines::{LineBuffer, Utf8Stream};
use jskit::{Error, Result, err, rt, text};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::mpsc;

pub type Env = IndexMap<String, String>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentLaunchCommand {
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: Env,
}

pub trait AgentTransportEvents {
    fn line(&self, line: &str);
    fn exited(&self, code: i32, stderr_tail: String);
}

pub trait AgentTransport {
    fn start(&self, events: Rc<dyn AgentTransportEvents>) -> Result<Option<u32>>;
    fn write(&self, line: &str);
    fn close_input(&self);
    fn signal(&self, signal: i32);
    fn is_running(&self) -> bool;
}

const STDERR_TAIL: i64 = 4096;

fn spawn_error(program: &str, cwd: &str, error: &io::Error) -> Error {
    let reason = match error.raw_os_error() {
        Some(libc::ENOENT | libc::EACCES) if !program.contains('/') && Path::new(cwd).is_dir() => {
            return err!("Executable not found in $PATH: \"{program}\"");
        }
        Some(libc::ENOENT) => "ENOENT: no such file or directory",
        Some(libc::EACCES) => "EACCES: permission denied",
        Some(libc::ENOTDIR) => "ENOTDIR: not a directory",
        Some(libc::E2BIG) => "E2BIG: argument list too long",
        Some(libc::EMFILE) => "EMFILE: too many open files",
        Some(libc::EAGAIN) => "EAGAIN: resource temporarily unavailable",
        _ => return err!("{error}, posix_spawn '{program}'"),
    };
    err!("{reason}, posix_spawn '{program}'")
}

fn decoded(bytes: &[u8]) -> String {
    let mut decoder = Utf8Stream::default();
    decoder.push(bytes) + &decoder.finish()
}

pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.code().or_else(|| status.signal().map(|signal| 128 + signal)).unwrap_or(-1)
}

pub struct AgentProcess {
    command: AgentLaunchCommand,
    state: Rc<ProcessState>,
}

#[derive(Default)]
struct ProcessState {
    running: Cell<bool>,
    pid: Cell<Option<u32>>,
    stdin: RefCell<Option<mpsc::UnboundedSender<String>>>,
    stderr_tail: RefCell<String>,
}

impl AgentProcess {
    pub fn new(command: AgentLaunchCommand) -> Self {
        AgentProcess { command, state: Rc::default() }
    }
}

impl AgentTransport for AgentProcess {
    fn is_running(&self) -> bool {
        self.state.running.get()
    }

    fn start(&self, events: Rc<dyn AgentTransportEvents>) -> Result<Option<u32>> {
        let (program, args) = self.command.argv.split_first().ok_or_else(|| err!("cmd must not be empty"))?;
        let mut command = Command::new(program);
        command.args(args).current_dir(&self.command.cwd).env_clear().envs(&self.command.env);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = heed_signals(&mut command).spawn().map_err(|error| spawn_error(program, &self.command.cwd, &error))?;
        let pid = child.id();
        let state = self.state.clone();
        state.pid.set(pid);
        state.running.set(true);
        if let Some(stdin) = child.stdin.take() {
            let (sender, receiver) = mpsc::unbounded_channel();
            *state.stdin.borrow_mut() = Some(sender);
            rt::spawn(feed_stdin(stdin, receiver));
        }
        let on_line = events.clone();
        let stdout = child.stdout.take().map(|stream| rt::start(pump_lines(stream, move |line| on_line.line(line))));
        let tail = state.clone();
        let stderr = child.stderr.take().map(|stream| {
            rt::start(pump_text(stream, move |chunk| {
                let mut tail = tail.stderr_tail.borrow_mut();
                tail.push_str(chunk);
                let kept = text::slice_from(&tail, -STDERR_TAIL).to_owned();
                *tail = kept;
            }))
        });
        rt::spawn(async move {
            let code = child.wait().await.map(exit_code).unwrap_or(-1);
            state.pid.set(None);
            for pump in [stdout, stderr].into_iter().flatten() {
                pump.ended().await;
            }
            state.running.set(false);
            state.stdin.borrow_mut().take();
            let tail = state.stderr_tail.borrow().clone();
            events.exited(code, tail);
        });
        Ok(pid)
    }

    fn write(&self, line: &str) {
        if !self.state.running.get() {
            return;
        }
        if let Some(stdin) = &*self.state.stdin.borrow() {
            let _ = stdin.send(format!("{line}\n"));
        }
    }

    fn close_input(&self) {
        self.state.stdin.borrow_mut().take();
    }

    fn signal(&self, signal: i32) {
        if let Some(pid) = self.state.pid.get() {
            unsafe { libc::kill(pid as libc::pid_t, signal) };
        }
    }
}

async fn feed_stdin(mut stdin: ChildStdin, mut lines: mpsc::UnboundedReceiver<String>) {
    while let Some(line) = lines.recv().await {
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
    }
}

pub async fn pump_lines(mut stream: impl AsyncRead + Unpin, on_line: impl Fn(&str)) {
    let mut lines = LineBuffer::new();
    let mut chunk = vec![0; 64 * 1024];
    while let Ok(read) = stream.read(&mut chunk).await {
        if read == 0 {
            break;
        }
        for line in lines.push(&chunk[..read]) {
            if !text::trim(&line).is_empty() {
                let _ = rt::attempt(|| on_line(&line));
            }
        }
    }
    let rest = lines.rest();
    if !text::trim(&rest).is_empty() {
        let _ = rt::attempt(|| on_line(&rest));
    }
}

pub async fn pump_text(mut stream: impl AsyncRead + Unpin, on_text: impl Fn(&str)) {
    let mut decoder = Utf8Stream::default();
    let mut chunk = vec![0; 16 * 1024];
    while let Ok(read) = stream.read(&mut chunk).await {
        if read == 0 {
            break;
        }
        let _ = rt::attempt(|| on_text(&decoder.push(&chunk[..read])));
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuickOutput {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub async fn run_quick(executable: &str, args: &[&str], cwd: &str, env: &Env, timeout_ms: u64) -> Result<QuickOutput> {
    let mut command = Command::new(executable);
    command.args(args).current_dir(cwd).env_clear().envs(env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = heed_signals(&mut command).spawn().map_err(|error| spawn_error(executable, cwd, &error))?;
    let pid = Rc::new(Cell::new(child.id()));
    let target = pid.clone();
    let timer = rt::set_timeout(timeout_ms, move || {
        if let Some(pid) = target.get() {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
    });
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let (_, _, status) = futures::join!(
        async {
            if let Some(stream) = &mut out {
                let _ = stream.read_to_end(&mut stdout).await;
            }
        },
        async {
            if let Some(stream) = &mut err {
                let _ = stream.read_to_end(&mut stderr).await;
            }
        },
        async {
            let status = child.wait().await;
            pid.set(None);
            status
        }
    );
    timer.clear();
    let Ok(status) = status else { return Ok(QuickOutput::default()) };
    Ok(QuickOutput { ok: status.success(), code: Some(exit_code(status)), stdout: decoded(&stdout), stderr: decoded(&stderr) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jskit::rt::Deferred;

    struct Seen {
        lines: RefCell<Vec<String>>,
        exit: Deferred<(i32, String)>,
    }

    impl AgentTransportEvents for Seen {
        fn line(&self, line: &str) {
            self.lines.borrow_mut().push(line.to_owned());
        }
        fn exited(&self, code: i32, stderr_tail: String) {
            self.exit.resolve((code, stderr_tail));
        }
    }

    fn process(argv: &[&str], cwd: &str) -> AgentProcess {
        let argv = argv.iter().copied().map(str::to_owned).collect();
        AgentProcess::new(AgentLaunchCommand { argv, cwd: cwd.to_owned(), env: env() })
    }

    fn env() -> Env {
        Env::from([("PATH".into(), "/bin:/usr/bin".into())])
    }

    fn shell(script: &str) -> (AgentProcess, Rc<Seen>) {
        (process(&["/bin/sh", "-c", script], "/"), Rc::new(Seen { lines: RefCell::default(), exit: Deferred::new() }))
    }

    async fn ran(script: &str) -> (Vec<String>, i32, String) {
        let (process, seen) = shell(script);
        process.start(seen.clone()).unwrap();
        process.close_input();
        let (code, tail) = seen.exit.wait().await;
        (seen.lines.take(), code, tail)
    }

    #[test]
    fn 줄마다_알리고_끝난_뒤에_종료를_알린다() {
        rt::run(async {
            let (process, seen) = shell("while read line; do echo \"got $line\"; echo; done; printf tail; echo oops >&2; exit 3");
            process.start(seen.clone()).unwrap();
            process.write("가");
            process.write("b");
            process.close_input();
            process.write("닫힌 뒤");
            process.close_input();
            assert_eq!(seen.exit.wait().await, (3, "oops\n".to_owned()));
            assert_eq!(*seen.lines.borrow(), ["got 가", "got b", "tail"]);
            assert!(!process.is_running());
        });
    }

    #[test]
    fn 줄은_깨진_글자를_갈음하고_빈_줄을_건너뛰며_풀린다() {
        rt::run(async {
            let lines = |script| async move { ran(script).await.0 };
            assert_eq!(lines("printf '\\357\\273\\277{\"a\":1}\\nb\\n'").await, ["{\"a\":1}", "b"]);
            assert_eq!(lines("printf 'a\\377b\\n\\303'").await, ["a\u{fffd}b", "\u{fffd}"]);
            assert_eq!(lines("printf 'a\\n\\n  \\nb'").await, ["a", "b"]);
            assert_eq!(lines("printf 'a\\r\\nb\\r\\n'").await, ["a\r", "b\r"]);
            assert_eq!(lines("printf 'a\\000b\\n'").await, ["a\0b"]);
        });
    }

    #[test]
    fn 표준_오류는_꼬리만_남긴다() {
        rt::run(async {
            assert_eq!(ran("printf '\\357\\273\\277err' >&2; printf '\\303' >&2").await.2, "err");
            let tail = ran("i=0; while [ $i -lt 600 ]; do printf '0123456789' >&2; i=$((i+1)); done; printf END >&2").await.2;
            assert_eq!((tail.len(), &tail[..10], &tail[4086..]), (4096, "7890123456", "3456789END"));
        });
    }

    #[test]
    fn 신호로_끝나면_128을_더한_코드다() {
        rt::run(async {
            for (signal, code) in [(libc::SIGTERM, 143), (libc::SIGKILL, 137), (libc::SIGINT, 130)] {
                let (process, seen) = shell("sleep 5");
                process.start(seen.clone()).unwrap();
                process.signal(signal);
                assert_eq!(seen.exit.wait().await.0, code);
            }
        });
    }

    #[test]
    fn 손자가_관을_쥐고_있으면_그_말까지_듣고_끝난다() {
        rt::run(async {
            let (lines, code, _) = ran("(sleep 0.3; echo late) & echo early; exit 3").await;
            assert_eq!((lines, code), (vec!["early".to_owned(), "late".to_owned()], 3));
        });
    }

    #[test]
    fn 입력을_닫은_프로그램에_써도_종료를_알린다() {
        rt::run(async {
            let (process, seen) = shell("exec 0<&-; sleep 0.2; exit 4");
            process.start(seen.clone()).unwrap();
            rt::sleep(100).await;
            process.write("x");
            process.write(&"y".repeat(200_000));
            assert_eq!(seen.exit.wait().await.0, 4);
        });
    }

    #[test]
    fn 띄우지_못하면_까닭을_말한다() {
        rt::run(async {
            let folder = tempfile::tempdir().unwrap();
            let file = folder.path().join("plain").to_string_lossy().into_owned();
            std::fs::write(&file, "x").unwrap();
            let started = |argv: &[&str], cwd: &str| {
                let seen = Rc::new(Seen { lines: RefCell::default(), exit: Deferred::new() });
                process(argv, cwd).start(seen).unwrap_err().to_string()
            };
            assert_eq!(started(&["no-such-program"], "/"), "Executable not found in $PATH: \"no-such-program\"");
            assert_eq!(started(&["/no/such/program"], "/"), "ENOENT: no such file or directory, posix_spawn '/no/such/program'");
            assert_eq!(started(&["/bin/echo", "a"], "/no/such/dir"), "ENOENT: no such file or directory, posix_spawn '/bin/echo'");
            assert_eq!(started(&["echo", "a"], "/no/such/dir"), "ENOENT: no such file or directory, posix_spawn 'echo'");
            assert_eq!(started(&[&file], "/"), format!("EACCES: permission denied, posix_spawn '{file}'"));
            assert_eq!(started(&[], "/"), "cmd must not be empty");
            let quick = run_quick("없는명령", &[], "/", &env(), 30).await.unwrap_err();
            assert_eq!(quick.to_string(), "Executable not found in $PATH: \"없는명령\"");
        });
    }

    #[test]
    fn 짧은_명령은_시간이_지나면_끊는다() {
        rt::run(async {
            let quick = |script: &'static str, limit| async move { run_quick("/bin/sh", &["-c", script], "/", &env(), limit).await.unwrap() };
            assert_eq!(quick("echo a", 1000).await, QuickOutput { ok: true, code: Some(0), stdout: "a\n".into(), stderr: String::new() });
            let marked = quick("printf '\\357\\273\\277hello\\377'; printf x >&2; exit 2", 1000).await;
            assert_eq!(marked, QuickOutput { ok: false, code: Some(2), stdout: "hello\u{fffd}".into(), stderr: "x".into() });
            let late = quick("echo out; exec sleep 5", 100).await;
            assert_eq!((late.ok, late.code, late.stdout.as_str()), (false, Some(143), "out\n"));
        });
    }
}
