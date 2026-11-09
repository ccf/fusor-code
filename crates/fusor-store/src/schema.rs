//! The store's schema version and its forward migrations.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{StoreError, write_atomic};

/// The schema this build reads and writes, recorded in `store.json` and in every log record.
pub const SCHEMA_VERSION: u32 = 1;

/// One migration step over the store root. `steps[v]` migrates schema `v` to `v + 1`.
pub type Migration = fn(&Path) -> io::Result<()>;

/// The production migrations, indexed by source version. Empty in M0.
const MIGRATIONS: &[Migration] = &[];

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

/// Writes `store.json` for a new store, or checks it and migrates an older one forward.
pub(crate) fn init(root: &Path) -> Result<(), StoreError> {
    let path = root.join("store.json");
    let found = match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice::<StoreFile>(&bytes)
                .map_err(|e| StoreError::Corrupt(format!("{}: {e}", path.display())))?
                .schema
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            write_store_file(root, SCHEMA_VERSION)?;
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    if found > SCHEMA_VERSION {
        return Err(StoreError::NewerSchema {
            found,
            supported: SCHEMA_VERSION,
        });
    }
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
