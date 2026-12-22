use std::path::Path;
use std::{fs, io};

use fusor_tools::cgroup;

/// An unjournalled mark can leave an empty cgroup blocking its replacement.
pub(super) fn remove_empty(mark: &str) -> io::Result<()> {
    if let Ok(root) = cgroup::session() {
        remove_at(root.dir(), mark)?;
    }
    Ok(())
}

fn remove_at(root: &Path, mark: &str) -> io::Result<()> {
    // On cgroup v2, rmdir atomically refuses a group with members or
    // subgroups. Never adopt, kill or recurse into an unrecorded group.
    match fs::remove_dir(root.join(cgroup::name_for(mark))) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_removes_only_the_empty_mark_cgroup_and_can_run_twice() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let group = root.join("fusor-session-t1");
        let sibling = root.join("fusor-other-t1");
        fs::create_dir(&group).unwrap();
        fs::create_dir(&sibling).unwrap();
        remove_at(root, "session/t1").unwrap();
        assert!(!group.exists());
        remove_at(root, "session/t1").unwrap();
        assert!(sibling.is_dir());

        fs::create_dir(&group).unwrap();
        fs::create_dir(group.join("child")).unwrap();
        assert!(remove_at(root, "session/t1").is_err());
        assert!(group.join("child").is_dir());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_task_cgroup_with_a_member_survives_cleanup() {
        use std::process::{Command, Stdio};

        let root = match cgroup::session() {
            Ok(root) => root,
            Err(reason) => {
                assert_ne!(
                    std::env::var("FUSOR_CGROUP_REQUIRED").as_deref(),
                    Ok("1"),
                    "no cgroup can be made: {reason}"
                );
                println!("SKIP: {reason}");
                return;
            }
        };
        let mark = format!("setup-{}/t1", std::process::id());
        let name = cgroup::name_for(&mark);
        let empty = root.create(&name).unwrap();
        remove_empty(&mark).unwrap();
        assert!(!empty.dir().exists());
        drop(empty);

        let group = root.create(&name).unwrap();
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        fs::write(group.dir().join("cgroup.procs"), child.id().to_string()).unwrap();
        let removal = remove_empty(&mark);
        // wait closes the pipe so the child exits.
        assert!(child.wait().unwrap().success());
        assert!(removal.is_err());
        assert!(group.dir().is_dir());
        group.remove().unwrap();
    }
}
