//! A changing file can be withheld without losing the rest of the snapshot.
mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::mpsc::{self, TrySendError};
use std::thread;
use std::time::Duration;

use common::Fixture;
use fusor_config::{ConfigPaths, StdFs, TrustState};
use fusor_git::snapshot::{Omission, SnapshotSource};
use fusor_git::{Caps, UserEnv};
use fusor_secrets::Scanner;

const CHUNK: usize = 1 << 20;

fn during_saves(
    names: &[&str],
    takes: usize,
    interval: Duration,
    mut save: impl FnMut(&Path, u64) + Send,
) {
    let fx = Fixture::new();
    let root = fx.root.join("project");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("stable"), "keep").unwrap();
    for name in names {
        fs::write(root.join(name), vec![b'a'; CHUNK]).unwrap();
    }
    let env = BTreeMap::from([
        ("HOME".into(), fx.home.display().to_string()),
        ("FUSOR_HOME".into(), fx.fusor.display().to_string()),
    ]);
    let paths = ConfigPaths::from_env(&env, &root, &StdFs::new(&env));
    let mut source = SnapshotSource::new_with_env(
        &paths,
        TrustState::Trusted,
        "churn",
        &Scanner::empty(),
        UserEnv::isolated(&fx.home),
    )
    .unwrap();

    thread::scope(|scope| {
        // Dropping the receiver stops the writer, including on a failed assertion.
        let (saved, ticks) = mpsc::sync_channel(0);
        scope.spawn(move || {
            for n in 1.. {
                save(&root, n);
                if matches!(saved.try_send(()), Err(TrySendError::Disconnected(_))) {
                    break;
                }
                thread::sleep(interval);
            }
        });
        for i in 0..takes {
            let mut chunks = 0;
            let snap = source
                .take(Caps::default(), |p| {
                    if p.bytes_read / CHUNK as u64 > chunks {
                        chunks += 1;
                        // One tick could already be in flight. The second
                        // guarantees a save while the file is open even on fast disks.
                        for _ in 0..2 {
                            ticks.recv_timeout(Duration::from_secs(5)).unwrap();
                        }
                    }
                    true
                })
                .unwrap_or_else(|e| panic!("take {i}: {e}"));
            for name in names {
                assert_eq!(
                    snap.omissions.get(Path::new(name)),
                    Some(&Omission::Changed),
                    "take {i}, {name}"
                );
            }
            assert!(!snap.protects(Path::new("stable")));
            let repo = source.repo().unwrap();
            let entries = repo.ls_tree(&snap.tree).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].path, Path::new("stable"));
            assert_eq!(repo.read_blob(&entries[0].sha).unwrap(), b"keep");
        }
    });
}

#[test]
fn ten_snapshots_during_editor_saves_every_fifty_milliseconds() {
    let mut document = vec![b'x'; CHUNK];
    during_saves(&["draft"], 10, Duration::from_millis(50), |root, n| {
        document[..8].copy_from_slice(&n.to_le_bytes());
        let tmp = root.with_file_name("draft.tmp");
        fs::write(&tmp, &document).unwrap();
        fs::rename(tmp, root.join("draft")).unwrap();
    });
}

#[test]
fn twenty_snapshots_while_two_files_are_rewritten_in_place() {
    let names = ["one", "two"];
    during_saves(&names, 20, Duration::from_millis(2), |root, n| {
        for name in names {
            let file = fs::File::options()
                .write(true)
                .open(root.join(name))
                .unwrap();
            file.write_all_at(&n.to_le_bytes(), 0).unwrap();
        }
    });
}
