//! This process and the ones it starts, as Linux has them: priorities, memory, whether a process
//! is still running, and waiting for one to end. Linux has no console to attach or hide, and
//! nothing like a job object: what a helper does with its window is its own.

use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// How far below the others a background process (or thread) is scheduled: five steps of `nice`.
const BACKGROUND_NICE: libc::c_int = 5;

/// Sets the nice value of this process (`who` 0) or of its thread `who`, as `nice` has it: the
/// kernel's call, which is safe to make from a forked child before its `exec` too.
fn set_nice(priority: libc::c_int, who: libc::id_t) -> libc::c_int {
    // SAFETY: plain integers: raises the process's or the thread's own nice value only.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, who, priority) }
}

/// [`set_nice`] for this process, and a debug line when it fails.
fn renice(priority: libc::c_int) {
    if set_nice(priority, 0) != 0 {
        log::debug!(
            "could not set the nice value: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// This process at background priority (or back to normal): scheduled after the programs the
/// user is working with. Memory priority is the kernel's own business here.
pub fn set_background_priority(background: bool) {
    renice(if background { BACKGROUND_NICE } else { 0 });
}

/// Memory priority low (or normal): nothing to set on Linux, where the kernel reclaiming pages
/// doesn't look at who owns them.
pub fn set_memory_priority_low(_low: bool) {}

/// This thread at background priority: CPU and, with it, the disk queue it feeds.
pub fn set_thread_background_priority() -> Result<(), impl std::fmt::Display> {
    // The thread's id by the kernel's own call: the C library's `gettid` is newer than some
    // systems Arke runs on.
    // SAFETY: `gettid` takes no arguments and only returns the calling thread's id.
    let tid = unsafe { libc::syscall(libc::SYS_gettid) };
    let Ok(tid) = libc::id_t::try_from(tid) else {
        return Err(std::io::Error::other("no thread id"));
    };
    if set_nice(BACKGROUND_NICE, tid) == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Gives memory back that this process doesn't use. Linux takes a process's unused pages by
/// itself when memory is short, so there is nothing to give back here: `false`.
pub fn trim_working_set() -> bool {
    false
}

/// A GUI program's output already reaches the terminal it was started from: nothing to attach.
pub fn attach_parent_console() -> bool {
    false
}

/// Whether this process has a window the desktop shows. Arke's own windows are GPUI's, which
/// keeps no such count; the helpers of Windows (a file dialog, a progress window) have no Linux
/// counterpart yet. `false`.
pub fn has_visible_window() -> bool {
    false
}

/// Whether the process `pid` still runs (another user's process counts: it does).
pub fn process_running(pid: u32) -> bool {
    let pid = libc::pid_t::try_from(pid).unwrap_or(i32::MAX);
    // SAFETY: signal 0 checks for the process and is never sent.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Waits up to `timeout` for the process `pid` to end; returns at once when there is no such
/// process. Linux waits only for children, so another process is watched.
pub fn wait_for_process(pid: u32, timeout: Duration) {
    let started = Instant::now();
    while process_running(pid) {
        if started.elapsed() >= timeout {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// This process's memory in bytes: its peak resident size, resident size, and both again (Linux
/// keeps no private count apart from the resident one).
pub fn memory_use() -> Option<(u64, u64, u64, u64)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb = |name: &str| -> Option<u64> {
        let line = status.lines().find(|line| line.starts_with(name))?;
        let value = line.split_whitespace().nth(1)?;
        value.parse::<u64>().ok().map(|kb| kb * 1024)
    };
    let (peak, resident) = (kb("VmHWM:")?, kb("VmRSS:")?);
    Some((peak, resident, peak, resident))
}

/// A fault about to end the process (a segmentation fault, a bus error, an abort) is left to
/// the system's own reporting (core dumps, `coredumpctl`, the distribution's crash handler).
/// `handler` is not called yet: logging from a faulting process takes a signal handler with a
/// pipe to a thread, which Linux gets later.
pub fn on_crash(_handler: fn(u32, usize, &str)) {}

/// Arke's console streams are the terminal's already: nothing to hide for a helper.
pub fn without_console(command: &mut Command) -> &mut Command {
    command
}

/// See [`without_console`].
pub fn without_any_console(command: &mut Command) -> &mut Command {
    command
}

/// A helper that works in the background: below normal priority.
pub fn as_background_helper(command: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: `setpriority` is async-signal-safe: it is all the child runs before `exec`.
    unsafe {
        command.pre_exec(|| {
            set_nice(BACKGROUND_NICE, 0);
            Ok(())
        });
    }
    command
}

/// Nothing to let on Linux: which window is in front is the compositor's or the window
/// manager's decision.
pub fn allow_foreground(_pid: u32) {}

/// Linux has no job object: a helper Arke started lives on until it exits by itself (it gets
/// `SIGTERM` when its terminal closes, with Arke).
pub fn end_with_arke(_child: &Child) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_runs_and_a_vanished_one_does_not() {
        assert!(process_running(std::process::id()));
        // Pid 1 is there on every Linux; a pid far beyond `pid_max` can't be.
        assert!(process_running(1));
        assert!(!process_running(u32::MAX));
    }

    #[test]
    fn memory_is_read_from_the_kernel() {
        let (peak, resident, peak_again, resident_again) = memory_use().unwrap();
        assert!(resident > 0 && peak >= resident);
        assert_eq!((peak, resident), (peak_again, resident_again));
    }

    #[test]
    fn priorities_are_set_and_the_rest_is_harmless() {
        set_background_priority(true);
        set_memory_priority_low(true);
        assert!(set_thread_background_priority().is_ok());
        set_background_priority(false);
        set_memory_priority_low(false);
        assert!(!trim_working_set());
        assert!(!attach_parent_console());
        assert!(!has_visible_window());
        allow_foreground(0);
        end_with_arke(&std::process::Command::new("true").spawn().unwrap());
        on_crash(|_, _, _| {});
        let mut command = std::process::Command::new("true");
        assert!(without_console(&mut command).get_args().next().is_none());
        let mut child = as_background_helper(&mut command).spawn().unwrap();
        assert!(child.wait().unwrap().success());
        wait_for_process(child.id(), Duration::from_millis(1));
    }
}

/// Why a program couldn't be started with the administrator's rights.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ElevateError {
    /// Nothing was started: Linux has no prompt of its own that a program could raise for
    /// another (each desktop has its own, and `sudo` asks on a terminal).
    #[error("starting a program as administrator isn't available here")]
    Unavailable,
}

/// Starts `exe` with `args` as the administrator: never ([`ElevateError::Unavailable`]).
pub fn run_elevated(_exe: &Path, _args: &str) -> Result<u32, ElevateError> {
    Err(ElevateError::Unavailable)
}

/// What a starting Arke does about rights the desktop's programs haven't: nothing, as a Linux
/// desktop starts its programs as the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// As the user: start as usual.
    Normal,
}

/// [`Plan`] for this process: always the one.
pub const fn plan() -> Plan {
    Plan::Normal
}

/// Starts Arke again through the desktop shell, as the user: nothing to do, so `false` (Arke
/// runs on).
pub const fn start_unelevated(_plan: Plan) -> bool {
    false
}

/// Linux manages a process's memory itself, taking pages when memory is short: no limit is put
/// on the working set, so there are no limits to give back.
pub fn cap_working_set(_cap: usize) -> Option<(usize, usize)> {
    None
}

/// Nothing to take off ([`cap_working_set`]).
pub fn lift_working_set_cap(_min: usize, _max: usize) -> Result<(), std::convert::Infallible> {
    Ok(())
}
