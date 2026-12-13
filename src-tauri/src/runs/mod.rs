//! Agent runs: each a session on the harness, which the app opens, follows, answers, stops and cleans up.
#![allow(dead_code)]

pub mod answer;
pub mod archive;
pub mod cleanup;
pub mod cli;
pub mod consumer;
pub mod control;
pub mod failure;
pub mod guard;
pub mod message;
mod finder;
pub mod launcher;
pub mod limits;
pub mod link;
pub mod on_harness;
pub mod notices;
pub mod pr;
pub mod redact;
pub mod report;
pub mod shell;
pub mod result;
pub mod service;
mod terminal_open;
pub mod toolchain;
pub mod tracker;
pub mod wave_host;
mod wave_landing;
pub mod waves;

/// Clones, git, the shell environment and the provider logins belong to the harness; the app reaches them by these paths.
pub use harness::{ask, binary, codex_models, env, fresh, provider_env, provider_folder, repo};

#[cfg(test)]
mod harness_real_tests;
#[cfg(test)]
pub(crate) mod rig;
#[cfg(test)]
mod testing;
