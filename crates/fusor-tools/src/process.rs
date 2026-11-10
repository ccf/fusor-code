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
/// reaches everything still running: it is called at session end, on cancel and on signal,
/// and when the last reference is dropped.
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
    /// SIGKILL to any left. Blocks until done.
    pub fn kill_all(&self) {
        let groups: Vec<Pid> = lock(&self.groups).drain().collect();
        if groups.is_empty() {
            return;
        }
        for &g in &groups {
            let _ = kill_process_group(g, Signal::TERM);
        }
        let end = Instant::now() + GRACE;
        let mut left = groups;
        loop {
            left.retain(|&g| alive(g));
            if left.is_empty() || Instant::now() >= end {
                break;
            }
            std::thread::sleep(POLL);
        }
        for g in left {
            let _ = kill_process_group(g, Signal::KILL);
        }
    }
}

impl Drop for ProcessGroups {
    fn drop(&mut self) {
        self.kill_all();
    }
}

/// Whether any process is still in group `pgid`. A group whose leader is an unreaped zombie
/// counts as alive.
pub(crate) fn alive(pgid: Pid) -> bool {
    !matches!(test_kill_process_group(pgid), Err(Errno::SRCH))
}
