//! The providers a run can send to, one per `ProviderId`: the lead and each sidekick get
//! the one their model names.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use fusor_protocol::ProviderId;

use crate::Provider;

/// No provider was built for a model's `ProviderId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingProvider {
    pub provider: ProviderId,
}

impl fmt::Display for MissingProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "provider {} is not available yet", self.provider)
    }
}

impl std::error::Error for MissingProvider {}

/// A provider per `ProviderId`.
#[derive(Clone, Default)]
pub struct Providers {
    map: HashMap<ProviderId, Arc<dyn Provider>>,
}

impl fmt::Debug for Providers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.map.keys()).finish()
    }
}

impl Providers {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `provider` under its own `id()`, replacing any provider already there.
    pub fn with(mut self, provider: Arc<dyn Provider>) -> Self {
        self.map.insert(provider.id(), provider);
        self
    }

    /// The provider for `id`.
    pub fn get(&self, id: ProviderId) -> Result<Arc<dyn Provider>, MissingProvider> {
        self.map
            .get(&id)
            .cloned()
            .ok_or(MissingProvider { provider: id })
    }

    /// Every provider with `f` applied, under the same id: a wrapper such as the scanning
    /// backstop must keep its inner provider's `id()`.
    pub fn map(self, f: impl Fn(Arc<dyn Provider>) -> Arc<dyn Provider>) -> Self {
        Self {
            map: self.map.into_iter().map(|(id, p)| (id, f(p))).collect(),
        }
    }
}
