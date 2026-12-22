//! Changing the critic while a session runs. A review keeps the client it began
//! with once anything is sent. Every later review reads the choice again.

use std::sync::Arc;

use fusor_protocol::{Access, LogEvent, ModelRef};
use fusor_provider::Provider;
use fusor_store::StoreError;

use super::{Client, Rounds};

#[derive(Debug)]
pub enum CriticRefused {
    /// The model in use as the lead, which can differ from the one on screen.
    IsLead,
    Store(StoreError),
}

/// A handle for a UI that does not own the running session. Task reviews read the
/// same choice, since they share the session's rounds.
#[derive(Clone)]
pub struct CriticSwitch(pub(crate) Arc<Rounds>);

impl CriticSwitch {
    /// Record the choice, then use it. A choice that cannot be recorded changes nothing.
    pub fn set(&self, client: Option<Arc<Client>>, event: LogEvent) -> Result<(), CriticRefused> {
        self.0.choose(client, event)
    }

    /// The critic the next review would use.
    pub fn model(&self) -> Option<ModelRef> {
        self.0.client().map(|c| c.model.clone())
    }

    /// Who pays for the next review.
    pub fn access(&self) -> Option<Access> {
        self.0.client().map(|c| c.provider.access())
    }

    /// The person moved this provider to their API key. Later reviews use `provider`,
    /// with the same model and controls. `event` records the new payer. Nothing happens
    /// without a critic there on other access.
    pub fn use_key(
        &self,
        provider: Arc<dyn Provider>,
        event: LogEvent,
    ) -> Result<bool, StoreError> {
        self.0.use_key(provider, event)
    }

    /// The critics of reviews already sent. Those finish as they began.
    pub fn in_flight(&self) -> Vec<ModelRef> {
        self.0.in_flight()
    }

    /// Why reviews stopped for this run, until the next choice.
    pub fn stopped(&self) -> Option<&'static str> {
        self.0.disabled()
    }

    /// Whether the request in progress has a starting point to review from.
    pub fn covers_request(&self) -> bool {
        self.0.covers_request()
    }
}
