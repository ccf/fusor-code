//! A stage can disappear before the supervisor journals its terminal record.
//! Keep the IDs of verified deletion slots in the private session, keyed by
//! the intent's nonce. No file names or contents go into this record.

use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::Path;

use super::{
    Dir, Found, LandingLock, MAX_ENTRIES, ObjectFormat, Stage, Stat, create_excl, entry, fsync,
    renameat, slot_name, unlinkat,
};

// Each slot_name is 32 ASCII hex digits.
const SLOT_BYTES: usize = 32;

pub(super) struct DeletionProof<'a> {
    session: Option<&'a Dir>,
    name: String,
    slots: HashSet<[u8; SLOT_BYTES]>,
    pending: Vec<Original>,
    unreadable: bool,
}

struct Original {
    slot: [u8; SLOT_BYTES],
    stat: Stat,
    mode: u32,
    id: String,
}

impl<'a> DeletionProof<'a> {
    pub(super) fn new(lock: &'a LandingLock, stage: &Stage) -> Self {
        // Never use a journal string directly as a path component.
        let key = slot_name(Path::new(&stage.nonce));
        Self {
            session: lock.session.as_ref(),
            name: format!("landing-{key}.deletions"),
            slots: HashSet::new(),
            pending: Vec::new(),
            unreadable: false,
        }
    }

    pub(super) fn load(&mut self) {
        let Some(dir) = self.session else { return };
        let file = match dir.open_file(self.name.as_bytes()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            result => result,
        };
        // With no readable record only the remaining originals count.
        // Never overwrite evidence that another recovery may still read.
        self.unreadable = true;
        let Ok(file) = file else { return };
        let Ok(meta) = file.metadata() else { return };
        let size = meta.len();
        if !meta.is_file()
            || size == 0
            || size > (MAX_ENTRIES * SLOT_BYTES) as u64
            || !size.is_multiple_of(SLOT_BYTES as u64)
        {
            return;
        }
        let mut bytes = Vec::with_capacity(size as usize);
        if file.take(size + 1).read_to_end(&mut bytes).is_ok()
            && bytes.len() == size as usize
            && bytes.iter().all(u8::is_ascii_hexdigit)
        {
            self.slots.extend(bytes.as_chunks::<SLOT_BYTES>().0);
            self.unreadable = false;
        }
    }

    pub(super) fn contains(&self, path: &Path) -> bool {
        self.slots.contains(slot_name(path).as_bytes())
    }

    pub(super) fn confirm(
        &mut self,
        slot: &[u8],
        stat: Stat,
        mode: u32,
        id: String,
    ) -> io::Result<()> {
        let slot = slot
            .try_into()
            .map_err(|_| io::Error::other("invalid deletion slot"))?;
        self.slots.insert(slot);
        self.pending.push(Original {
            slot,
            stat,
            mode,
            id,
        });
        Ok(())
    }

    /// Both apply and recovery reach this point with the original slots
    /// intact. Publish the entire batch before unlinking even the first one.
    pub(super) fn finish(&self, stage: &Dir, format: ObjectFormat) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        if self.unreadable {
            return Err(io::Error::other("cannot read the earlier deletion record"));
        }
        if let Some(dir) = self.session {
            let tmp = format!(".deletions-{:032x}", fastrand::u128(..));
            let mut file = create_excl(dir, tmp.as_bytes(), 0o600)?;
            let mut publish = || -> io::Result<()> {
                let mut contents = Vec::with_capacity(self.slots.len() * SLOT_BYTES);
                for slot in &self.slots {
                    contents.extend_from_slice(slot);
                }
                file.write_all(&contents)?;
                file.sync_all()?;
                renameat(dir, tmp.as_bytes(), dir, self.name.as_bytes())?;
                fsync(dir)
            };
            if let Err(e) = publish() {
                let _ = unlinkat(dir, tmp.as_bytes(), false);
                return Err(e);
            }
        }
        for original in &self.pending {
            let slot = &original.slot;
            // Unlinking one of two names for the same file changes ctime.
            // Recheck the bytes and mode before removing the other name.
            if !stage.lstat(slot)?.unchanged(&original.stat)
                && !matches!(
                    entry(stage, slot, format)?,
                    Found::Entry { mode, id, stat }
                        if stat.same_file(&original.stat) && mode == original.mode && id == original.id
                )
            {
                return Err(io::Error::other("a staged original changed during cleanup"));
            }
            unlinkat(stage, slot, false)?;
        }
        Ok(())
    }
}
