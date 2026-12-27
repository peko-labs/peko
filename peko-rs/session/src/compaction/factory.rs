//! `BackgroundCompactorFactory` — how the agentic loop gets its compactor.
//!
//! The loop builds a fresh compactor for every run and swaps in that run's
//! quota meters, so it takes a factory rather than a ready
//! `Box<dyn CompactorBackend>`. [`BackgroundCompactorFactoryAdapter`]
//! builds the real [`BackgroundCompactor`]; tests may supply a fake.

use super::background::BackgroundCompactor;
use crate::compaction::CompactorBackend;
use peko_providers::ProviderView;
use std::sync::Arc;

/// Wraps the compactor's provider so its calls are counted like the run's
/// own: the engine's metered wrapper, which this crate cannot name.
pub type MeterProvider<'a> = &'a dyn Fn(Arc<dyn ProviderView>) -> Arc<dyn ProviderView>;

/// Builds the loop's compactor, once per run.
pub trait BackgroundCompactorFactory: Send + Sync + 'static {
    /// Build a fresh `CompactorBackend` whose model calls go through
    /// `meter`.
    fn build(&self, meter: MeterProvider<'_>) -> Box<dyn CompactorBackend>;
}

/// Builds a [`BackgroundCompactor`] over one provider on every `build`.
pub struct BackgroundCompactorFactoryAdapter {
    provider: Arc<dyn ProviderView>,
}

impl BackgroundCompactorFactoryAdapter {
    /// Capture the provider the compactors will call.
    #[must_use]
    pub fn new(provider: Arc<dyn ProviderView>) -> Self {
        Self { provider }
    }
}

impl BackgroundCompactorFactory for BackgroundCompactorFactoryAdapter {
    fn build(&self, meter: MeterProvider<'_>) -> Box<dyn CompactorBackend> {
        Box::new(BackgroundCompactor::new(meter(Arc::clone(&self.provider))))
    }
}
