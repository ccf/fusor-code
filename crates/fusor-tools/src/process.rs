//! The process groups a session's commands run in, so every one can be stopped.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};

use crate::lock;

/// How long a process group has to exit after SIGTERM before it gets SIGKILL.
pub(crate) const GRACE: Duration = Duration::from_secs(2);
/// How often a group is checked while it is given time to exit.
pub(crate) const POLL: Duration = Duration::from_millis(20);

/// Every process group the session has started and not yet seen end.
///
/// A command's group is registered from its spawn until the group is gone, so `kill_all`
/// reaches everything still running. Session end, cancel and signal handling must call
/// `kill_all`; dropping the last reference signals the groups too, without blocking, but
/// only as a best-effort fallback.
///
/// Only the group is signalled. A process that leaves it with `setsid` or `setpgid` is not
/// reached; the OS sandbox, not this, is what contains such a process.
#[derive(Debug, Default)]
pub struct ProcessGroups {
    groups: Mutex<HashSet<Pid>>,
}

impl ProcessGroups {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, pgid: Pid) {
        lock(&self.groups).insert(pgid);
    }

    pub fn unregister(&self, pgid: Pid) {
        lock(&self.groups).remove(&pgid);
    }

    /// How many groups are registered.
    pub fn len(&self) -> usize {
        lock(&self.groups).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Stops every registered group: SIGTERM, up to 2 seconds for the groups to exit, then
    /// SIGKILL to any left. Blocks until done. Session end and signal handling must call
    /// this; dropping the set is only a fallback.
    pub fn kill_all(&self) {
        let groups: Vec<Pid> = lock(&self.groups).drain().collect();
        if groups.is_empty() {
            return;
        }
        terminate(&groups);
        wait_then_kill(groups);
    }
}

impl Drop for ProcessGroups {
    /// A fallback for when [`ProcessGroups::kill_all`] was not called. It sends SIGTERM now
    /// and leaves the wait and the SIGKILL to a detached thread, so dropping never blocks an
    /// async worker. The SIGKILL is best-effort: the thread dies with the process if the
    /// process exits within the grace period, so a group that ignores SIGTERM survives.
    fn drop(&mut self) {
        let groups: Vec<Pid> = lock(&self.groups).drain().collect();
        if groups.is_empty() {
            return;
        }
        terminate(&groups);
        std::thread::spawn(move || wait_then_kill(groups));
    }
}

/// Waits up to [`GRACE`] for `groups` to exit, checking every [`POLL`], then sends SIGKILL to
/// those left. Checking often keeps short the window in which an emptied group's id could be
/// reused by an unrelated group and then signalled.
pub(crate) fn wait_then_kill(mut groups: Vec<Pid>) {
    let end = Instant::now() + GRACE;
    loop {
        groups.retain(|&g| alive(g));
        if groups.is_empty() || Instant::now() >= end {
            break;
        }
        std::thread::sleep(POLL);
    }
    for g in groups {
        let _ = kill_process_group(g, Signal::KILL);
    }
}

/// SIGTERM to each group, then SIGCONT, so a stopped process receives the SIGTERM now rather
/// than only the SIGKILL after the grace period.
pub(crate) fn terminate(groups: &[Pid]) {
    for &g in groups {
        let _ = kill_process_group(g, Signal::TERM);
        let _ = kill_process_group(g, Signal::CONT);
    }
}

/// Whether any process is still in group `pgid`. A group whose leader is an unreaped zombie
/// counts as alive.
pub(crate) fn alive(pgid: Pid) -> bool {
    !matches!(test_kill_process_group(pgid), Err(Errno::SRCH))
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::*;

    /// A group whose only member is an orphaned `sleep`, so init reaps it once it dies.
    fn orphan_group() -> Pid {
        let sh = Command::new("/bin/sh")
            .args(["-c", "sleep 100 >/dev/null 2>&1 & echo $!"])
            .process_group(0)
            .output()
            .unwrap();
        let sleeper: i32 = String::from_utf8_lossy(&sh.stdout).trim().parse().unwrap();
        rustix::process::getpgid(Some(Pid::from_raw(sleeper).unwrap())).unwrap()
    }

    #[test]
    fn grace_period_ends_as_soon_as_the_groups_exit() {
        let g = orphan_group();
        terminate(&[g]);
        let start = Instant::now();
        wait_then_kill(vec![g]);
        // The group exits on SIGTERM, so the wait ends long before the grace period.
        assert!(start.elapsed() < GRACE / 2, "{:?}", start.elapsed());
        assert!(!alive(g));
    }
}
