//! Bounded fixture-backed coordination authority. Never a native executor.
mod authority;
pub mod codec;
mod model;
pub mod native;
pub mod wire;
pub use authority::{
    LocalOperator, MutationReport, TrustedLocalCaller, apply, command, lookup, progress,
    progress_with_guard,
};

#[cfg(test)]
mod tests;
