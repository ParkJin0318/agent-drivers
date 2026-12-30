use std::mem::MaybeUninit;
use std::ptr::null;

use tokio::process::Command;

const LAST_SIGNAL: i32 = libc::SIGUSR2;

fn is_ignored(signal: i32) -> bool {
    let mut action = MaybeUninit::<libc::sigaction>::zeroed();
    unsafe { libc::sigaction(signal, null(), action.as_mut_ptr()) == 0 && action.assume_init().sa_sigaction == libc::SIG_IGN }
}

/// A signal this process ignores (a job started with `&` or `nohup`) stays ignored in its children, so they cannot be interrupted.
/// This gives every child the default handling; the standard library does it for `SIGPIPE` only.
pub fn heed_signals(command: &mut Command) -> &mut Command {
    let ignored: Vec<i32> = (1..=LAST_SIGNAL).filter(|signal| *signal != libc::SIGPIPE && is_ignored(*signal)).collect();
    if ignored.is_empty() {
        return command;
    }
    let reset = move || {
        for signal in &ignored {
            unsafe { libc::signal(*signal, libc::SIG_DFL) };
        }
        Ok(())
    };
    unsafe { command.pre_exec(reset) }
}
