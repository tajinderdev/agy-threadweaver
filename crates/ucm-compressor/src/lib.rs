pub mod fts_recall;

pub use fts_recall::{FtsRecallEngine, RecallResult};

pub const PRUNE_MINIMUM_TOKENS: usize = 25_000;
pub const PRUNE_PROTECT_TOKENS: usize = 40_000;
