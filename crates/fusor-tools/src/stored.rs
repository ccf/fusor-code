//! The blobs a session's tool results point to, which ReadStored may read (Ruling 69).
//!
//! A blob remembered with a source label holds sidekick text: ReadStored returns it only
//! inside the untrusted-data envelope, so no blob made from an enveloped result is ever
//! readable unwrapped.

use std::collections::HashMap;
use std::sync::Mutex;

use fusor_protocol::BlobRef;

use crate::envelope::{EnvelopeError, check_attr_value};
use crate::lock;

/// The blobs this session's tool results pointed to, by SHA-256, each with its source label
/// if it holds untrusted text.
#[derive(Default)]
pub struct StoredBlobs {
    blobs: Mutex<HashMap<String, (BlobRef, Option<String>)>>,
}

impl StoredBlobs {
    /// Records that a tool result pointed to `r`. A label already recorded for the same
    /// bytes stays: the same content reached through a plain result is still untrusted.
    pub fn remember(&self, r: &BlobRef) {
        lock(&self.blobs)
            .entry(r.sha256.clone())
            .or_insert_with(|| (r.clone(), None));
    }

    /// Records that `r` holds untrusted text from `source`, so ReadStored wraps every read.
    /// A label the envelope would refuse as its `source` is refused here, so the blob is not
    /// recorded and cannot become unreadable later.
    pub fn remember_labelled(&self, r: &BlobRef, source: &str) -> Result<(), EnvelopeError> {
        check_attr_value("source", source)?;
        lock(&self.blobs).insert(r.sha256.clone(), (r.clone(), Some(source.to_string())));
        Ok(())
    }

    /// The blob recorded under `sha256` and its label.
    pub fn get(&self, sha256: &str) -> Option<(BlobRef, Option<String>)> {
        lock(&self.blobs).get(sha256).cloned()
    }
}
