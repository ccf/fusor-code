//! The model provider layer: the `Provider` trait and its Anthropic, OpenAI and
//! OpenRouter implementations.

pub mod anthropic;
pub mod cache;
pub mod catalogue;
pub mod destination;
pub mod errors;
pub mod models;
pub mod openai;
pub mod openrouter;
pub mod pairing;
pub mod prefix;
pub mod pricing;
mod provider;
mod providers;
pub mod retry;
mod view;

pub use destination::Destination;
#[cfg(feature = "test-util")]
pub use provider::probe::{PlanBody, PlanFacts, PlanInvalid, observe_plan};
pub use provider::{Access, ModelRequest, Provider, ProviderError, StreamEvent, SystemBlock};
pub use providers::{MissingProvider, Providers};
