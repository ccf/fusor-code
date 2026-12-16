use fusor_protocol::{ModelRef, ProviderId};

/// Where a model's requests are sent: its provider and, at OpenRouter, the upstream vendor.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Destination {
    pub provider: ProviderId,
    /// Empty except at OpenRouter.
    pub vendor: String,
}

impl Destination {
    pub fn of(model: &ModelRef) -> Self {
        Self::at(model.provider, &model.model)
    }

    /// At OpenRouter the first path component names the vendor. A leading `~`
    /// marks a latest alias, as in the cache tier lookup.
    pub fn at(provider: ProviderId, model: &str) -> Self {
        let vendor = if provider == ProviderId::OpenRouter {
            let model = model.strip_prefix('~').unwrap_or(model);
            model.split_once('/').map_or("", |(vendor, _)| vendor)
        } else {
            ""
        };
        Self {
            provider,
            vendor: vendor.to_owned(),
        }
    }
}
