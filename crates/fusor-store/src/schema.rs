//! The store's schema version and its forward migrations.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{StoreError, write_atomic};

/// The store root's schema and the highest record version this build can read.
/// Each log and journal line records the minimum version its body needs.
pub const SCHEMA_VERSION: u32 = 10;

/// One migration step over the store root. `steps[v]` migrates schema `v` to `v + 1`.
pub type Migration = fn(&Path) -> io::Result<()>;

/// The production migrations, indexed by source version.
const MIGRATIONS: &[Migration] = &[
    no_store_has_v0,
    v1_to_v2,
    v2_to_v3,
    v3_to_v4,
    v4_to_v5,
    v5_to_v6,
    v6_to_v7,
    v7_to_v8,
    v8_to_v9,
    v9_to_v10,
];

/// Index 0 is never run: a new store is written at the current schema directly, so no store
/// is at schema 0. A `store.json` that says 0 was not written by Fusor.
fn no_store_has_v0(root: &Path) -> io::Result<()> {
    Err(io::Error::other(format!(
        "{}: no Fusor store has schema 0",
        root.join("store.json").display()
    )))
}

/// Schema 2 adds `journal.jsonl` and `SessionMeta.parent`, both absent from M0 sessions, which
/// read as having no journal and no parent. Only the recorded version changes.
fn v1_to_v2(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// Older binaries must refuse the store before they could use a key after sign-in.
/// Existing sessions need no conversion.
fn v2_to_v3(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// Earlier readers infer summary turns from message counts. Refuse them
/// before linked compactions can be written. Existing records stay as-is.
fn v3_to_v4(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// Older readers require a commit for every claim and result and cannot replay
/// scout observations. Leave their records intact.
fn v4_to_v5(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// Earlier readers cannot check a saved folder identity or replay a landing
/// without a branch. Existing journals retain their original record versions.
fn v5_to_v6(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// Older readers cannot recover critic rounds or recognise delivered findings.
/// Sessions without a critic keep their original records.
fn v6_to_v7(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// Older readers do not know a role that was left without a model. Sessions that never did
/// that keep their original records.
fn v7_to_v8(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// Older readers would restart a task without the skills its brief names. Claims without
/// any keep their original records.
fn v8_to_v9(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// Older readers would restart a task without the limits of its role. Claims without a role
/// keep their original records.
fn v9_to_v10(_root: &Path) -> io::Result<()> {
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct StoreFile {
    schema: u32,
}

/// Runs `steps[from..]` in order. After each step `store.json` records the version reached,
/// so a migration interrupted by a crash resumes from the step that did not finish.
pub fn migrate(root: &Path, from: u32, steps: &[Migration]) -> Result<(), StoreError> {
    for (v, step) in steps.iter().enumerate().skip(from as usize) {
        step(root)?;
        write_store_file(root, v as u32 + 1)?;
    }
    Ok(())
}

/// Reads the schema in `store.json`, or `None` for a new store. A newer schema is refused
/// here, before `open` changes anything on disk.
pub(crate) fn check(root: &Path, supported: u32) -> Result<Option<u32>, StoreError> {
    let path = root.join("store.json");
    let found = match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice::<StoreFile>(&bytes)
                .map_err(|e| StoreError::Corrupt(format!("{}: {e}", path.display())))?
                .schema
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if found > supported {
        return Err(StoreError::NewerSchema { found, supported });
    }
    Ok(Some(found))
}

/// Writes `store.json` for a new store, or migrates an older one forward.
pub(crate) fn init(root: &Path, found: Option<u32>) -> Result<(), StoreError> {
    let Some(found) = found else {
        write_store_file(root, SCHEMA_VERSION)?;
        return Ok(());
    };
    if found < SCHEMA_VERSION {
        if MIGRATIONS.len() < SCHEMA_VERSION as usize {
            return Err(StoreError::Corrupt(format!(
                "no migration from store schema {found} to {SCHEMA_VERSION}"
            )));
        }
        migrate(root, found, &MIGRATIONS[..SCHEMA_VERSION as usize])?;
    }
    Ok(())
}

fn write_store_file(root: &Path, schema: u32) -> io::Result<()> {
    let json = serde_json::to_vec(&StoreFile { schema }).map_err(io::Error::other)?;
    write_atomic(&root.join("store.json"), &json)
}
