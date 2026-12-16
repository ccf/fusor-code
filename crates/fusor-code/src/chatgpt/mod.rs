//! ChatGPT sign-in for the OpenAI provider.

pub(crate) mod store;

pub(crate) mod host;
pub(crate) mod issuer;
pub(crate) mod random;

#[cfg(test)]
mod fake;
