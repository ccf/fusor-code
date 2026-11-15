//! A capped log that cannot be written fails the run (Ruling S30). The failure comes from a
//! file-size limit on this process, so this test has a binary of its own: no other test
//! shares the limit.

use std::collections::BTreeMap;
use std::fs;
use std::time::Duration;

use fusor_tools::{Exec, ExecOutcome, ExecSpec, LocalExec, ProcessGroups};

/// The most bytes this process (and the log pumps in it) may write to one file.
const LIMIT: u64 = 4096;

/// Sets this process's file-size limit to `bytes`, with SIGXFSZ ignored so a write past it
/// fails with `EFBIG` instead of killing the process. Returns the limit it replaced.
fn limit_file_size(bytes: u64) -> libc::rlimit {
    let mut old = std::mem::MaybeUninit::<libc::rlimit>::zeroed();
    // SAFETY: getrlimit fills the struct it is given; setrlimit and signal take plain values.
    unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, old.as_mut_ptr()), 0);
        let old = old.assume_init();
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let new = libc::rlimit {
            rlim_cur: bytes as libc::rlim_t,
            rlim_max: old.rlim_max,
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &new), 0);
        old
    }
}

#[tokio::test]
async fn a_log_that_cannot_be_written_fails_the_run() {
    let t = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(t.path()).unwrap();
    let log = dir.join("out.log");
    let spec = ExecSpec {
        // Well under the cap, well over the limit: the log write fails, the command does not
        // (it writes to a pipe), and it exits 0.
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "head -c 100000 /dev/zero".into(),
        ],
        cwd: dir.clone(),
        env: std::env::vars().collect::<BTreeMap<_, _>>(),
        timeout: Duration::from_secs(30),
        stdout: log.clone(),
        stderr: log.clone(),
        mark: None,
        log_cap: Some(1 << 20),
        scanner: None,
    };
    let old = limit_file_size(LIMIT);
    let outcome = LocalExec.run(spec, &ProcessGroups::new()).await;
    // SAFETY: as above.
    unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &old) };
    assert!(fs::metadata(&log).unwrap().len() <= LIMIT);
    assert!(
        matches!(&outcome, ExecOutcome::LogFailed(e) if e.contains("log: ")),
        "{outcome:?}"
    );
}
