//! Checks of the computer that Dustterm runs on.

pub(crate) mod gpu;

#[cfg(test)]
#[path = "../tests/support/diagnostics_health.rs"]
mod gpu_tests;
