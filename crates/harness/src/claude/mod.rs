//! Claude Code, which `driver` runs for the harness: a normal session, or a locked one for Pip. `stream` reads what a
//! turn's `result` says it used, and `role` finds and passes on the agent definition a workflow role runs as.

pub mod driver;
pub mod role;
pub mod stream;
