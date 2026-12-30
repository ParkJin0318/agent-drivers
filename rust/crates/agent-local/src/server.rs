use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::{Mutex, Once, PoisonError};

use agent_core::{AgentError, AgentErrorCode, Env};
use agent_protocol::t;
use indexmap::IndexMap;
use jskit::child::heed_signals;
use jskit::rt::{self, Deferred, Timer};
use jskit::{Error, Result, text, time};
use tokio::process::Command;

use crate::endpoint::ModelEndpoint;
use crate::paths::failure_text;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelLaunch {
    pub executable: String,
    pub cwd: String,
    pub env: Env,
    pub log: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalModelServersInit {
    pub idle_ms: Option<u64>,
    pub ready_ms: Option<u64>,
    pub poll_ms: Option<u64>,
}

struct ModelProcess {
    pid: i32,
    exited: Cell<bool>,
}

#[derive(Default)]
struct Entry {
    users: Cell<usize>,
    child: RefCell<Option<Rc<ModelProcess>>>,
    starting: RefCell<Option<Deferred<Result<()>>>>,
    idle: RefCell<Option<Timer>>,
}

impl Entry {
    fn starting(&self) -> Option<Deferred<Result<()>>> {
        self.starting.borrow().clone()
    }
}

const IDLE_MS: u64 = 10 * 60_000;
const READY_MS: u64 = 5 * 60_000;
const POLL_MS: u64 = 500;
const LOG_TAIL: i64 = 2_000;

static RUNNING: Mutex<BTreeSet<i32>> = Mutex::new(BTreeSet::new());
static EXIT_HOOK: Once = Once::new();

fn with_running<T>(change: impl FnOnce(&mut BTreeSet<i32>) -> T) -> T {
    change(&mut RUNNING.lock().unwrap_or_else(PoisonError::into_inner))
}

extern "C" fn stop_running() {
    for pid in with_running(std::mem::take) {
        unsafe { libc::kill(-pid, libc::SIGTERM) };
    }
}

fn log_tail(path: &str) -> String {
    let bytes = fs::read(path).unwrap_or_default();
    text::trim(text::slice_from(&String::from_utf8_lossy(&bytes), -LOG_TAIL)).to_owned()
}

impl ModelProcess {
    fn spawn(launch: &ModelLaunch) -> Result<io::Result<Rc<Self>>> {
        if let Some(directory) = Path::new(&launch.log).parent() {
            fs::create_dir_all(directory).map_err(|error| Error::msg(failure_text(&error, "mkdir", &directory.to_string_lossy())))?;
        }
        let opened = OpenOptions::new().append(true).create(true).open(&launch.log);
        let log = opened.map_err(|error| Error::msg(failure_text(&error, "open", &launch.log)))?;
        let mut command = Command::new(&launch.executable);
        command.current_dir(&launch.cwd).env_clear().envs(&launch.env);
        command.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log).process_group(0);
        let mut child = match heed_signals(&mut command).spawn() {
            Ok(child) => child,
            Err(error) => return Ok(Err(error)),
        };
        let pid = child.id().map_or(0, |pid| pid as i32);
        let process = Rc::new(ModelProcess { pid, exited: Cell::new(false) });
        with_running(|running| running.insert(pid));
        EXIT_HOOK.call_once(|| {
            unsafe { libc::atexit(stop_running) };
        });
        let seen = process.clone();
        rt::spawn(async move {
            let _ = child.wait().await;
            seen.exited.set(true);
            with_running(|running| running.remove(&pid));
        });
        Ok(Ok(process))
    }

    fn stop(&self) {
        if !self.exited.get() {
            unsafe { libc::kill(-self.pid, libc::SIGTERM) };
        }
    }
}

pub type ReleaseServer = Rc<dyn Fn()>;

pub struct LocalModelServers {
    entries: RefCell<IndexMap<String, Rc<Entry>>>,
    idle_ms: u64,
    ready_ms: u64,
    poll_ms: u64,
}

thread_local!(static SHARED: Rc<LocalModelServers> = LocalModelServers::new(LocalModelServersInit::default()));

impl LocalModelServers {
    pub fn new(init: LocalModelServersInit) -> Rc<Self> {
        Rc::new(LocalModelServers {
            entries: RefCell::default(),
            idle_ms: init.idle_ms.unwrap_or(IDLE_MS),
            ready_ms: init.ready_ms.unwrap_or(READY_MS),
            poll_ms: init.poll_ms.unwrap_or(POLL_MS),
        })
    }

    pub fn shared() -> Rc<Self> {
        SHARED.with(Rc::clone)
    }

    pub fn started(&self, endpoint: &ModelEndpoint) -> bool {
        let entry = self.entries.borrow().get(&endpoint.base_url).cloned();
        entry.is_some_and(|entry| entry.child.borrow().as_ref().is_some_and(|child| !child.exited.get()))
    }

    pub async fn acquire(self: &Rc<Self>, endpoint: &ModelEndpoint, launch: Option<ModelLaunch>, on_launch: &dyn Fn()) -> Result<ReleaseServer> {
        let entry = self.entries.borrow_mut().entry(endpoint.base_url.clone()).or_default().clone();
        entry.users.set(entry.users.get() + 1);
        if let Some(idle) = entry.idle.take() {
            idle.clear();
        }
        let released = Cell::new(false);
        let servers = self.clone();
        let base_url = endpoint.base_url.clone();
        let release: ReleaseServer = Rc::new(move || {
            if !released.replace(true) {
                servers.release(&base_url);
            }
        });
        if let Err(error) = self.serve(endpoint, &entry, launch, on_launch).await {
            release();
            return Err(error);
        }
        Ok(release)
    }

    async fn serve(self: &Rc<Self>, endpoint: &ModelEndpoint, entry: &Rc<Entry>, launch: Option<ModelLaunch>, on_launch: &dyn Fn()) -> Result<()> {
        if let Some(starting) = entry.starting() {
            return starting.wait().await;
        }
        if endpoint.reachable(None).await {
            return Ok(());
        }
        if let Some(starting) = entry.starting() {
            return starting.wait().await;
        }
        let Some(launch) = launch.filter(|launch| !text::trim(&launch.executable).is_empty()) else {
            return Err(AgentError::new(
                AgentErrorCode::LaunchFailed,
                t!("The local model server at {url} isn't answering, and no launch command is set.", url = &endpoint.base_url),
            ));
        };
        on_launch();
        let (servers, endpoint, own) = (self.clone(), endpoint.clone(), entry.clone());
        let starting = rt::start(async move {
            let _started = rt::finally(|| drop(own.starting.take()));
            servers.launch(&endpoint, &own, &launch).await
        });
        *entry.starting.borrow_mut() = Some(starting.clone());
        starting.wait().await
    }

    pub fn stop_all(&self) {
        for entry in std::mem::take(&mut *self.entries.borrow_mut()).into_values() {
            if let Some(idle) = entry.idle.take() {
                idle.clear();
            }
            if let Some(child) = &*entry.child.borrow() {
                child.stop();
            }
        }
    }

    fn release(&self, base_url: &str) {
        let Some(entry) = self.entries.borrow().get(base_url).cloned() else { return };
        entry.users.set(entry.users.get().saturating_sub(1));
        if entry.users.get() > 0 || entry.child.borrow().is_none() {
            return;
        }
        let own = entry.clone();
        let idle = rt::set_timeout(self.idle_ms, move || {
            own.idle.take();
            if own.users.get() > 0 {
                return;
            }
            if let Some(child) = own.child.take() {
                child.stop();
            }
        });
        *entry.idle.borrow_mut() = Some(idle);
    }

    async fn launch(&self, endpoint: &ModelEndpoint, entry: &Entry, launch: &ModelLaunch) -> Result<()> {
        let child = match ModelProcess::spawn(launch)? {
            Ok(child) => child,
            Err(error) => {
                let error = failure_text(&error, "posix_spawn", &launch.executable);
                return Err(AgentError::new(AgentErrorCode::LaunchFailed, t!("Couldn't run the local model launch command: {error}", error = error)));
            }
        };
        *entry.child.borrow_mut() = Some(child.clone());
        let deadline = time::now_ms() + self.ready_ms as i64;
        loop {
            if child.exited.get() {
                entry.child.take();
                let tail = log_tail(&launch.log);
                let detail = tail.rsplit('\n').next().unwrap_or_default();
                return Err(AgentError::new(AgentErrorCode::LaunchFailed, t!("The local model server stopped while starting. {detail}", detail = detail)));
            }
            if endpoint.reachable(Some(1_000)).await {
                return Ok(());
            }
            if time::now_ms() > deadline {
                child.stop();
                entry.child.take();
                let seconds = (self.ready_ms as f64 / 1000.0).round();
                return Err(AgentError::new(AgentErrorCode::Timeout, t!("The local model server didn't come up within {seconds} seconds.", seconds = seconds)));
            }
            rt::sleep(self.poll_ms).await;
        }
    }
}
