//! External CLI agent book and headless runner for Dias.
//!
//! This crate holds the agent book (which CLI agents the owner has
//! registered, how to invoke each one headless, and its timeout
//! bounds) plus the engine that runs one task on one agent: spawn,
//! prompt delivery, output parsing, timeout and capture bounds.
//!
//! # Architecture and safety boundary
//!
//! The external agent runs **outside Dias's policy layer**. Once the
//! runner spawns the agent's CLI, that process acts with the full
//! authority of its own login and tools — Dias's secret shield and
//! its payment-approval gate do not see, and cannot intercept, the
//! external agent's actions. Two consequences shape this crate:
//!
//! - **Per-bot enablement is the owner's decision, enforced by the
//!   Dias core glue.** This crate only stores the book-level
//!   `enabled` flag and exposes the pure [`authorize`] check; the
//!   glue resolves which agents the owner enabled for the calling
//!   bot and passes that list in. Nothing in this crate can grant a
//!   bot access to an agent on its own.
//! - **The working directory is the glue's decision.** The glue
//!   picks (and jails) the directory a run starts in and passes it
//!   to [`run_agent`]; the runner simply honours it.
//!
//! The crate is deliberately independent of `dias-core`: it depends
//! only on the book records and the [`BookStore`] seam, so the core
//! glue stays a thin layer over this contract.

pub mod errors;
pub mod registry;
pub mod runner;
pub mod store;

pub use errors::{AgentError, AgentErrorKind};
pub use registry::{
    authorize, create_agent, delete_agent, find_agent, get_agent, load_agents, new_agent_id,
    preset_agent, presets, update_agent, AgentDraft, AgentPreset, ExternalAgent, OutputParser,
    PromptDelivery,
};
pub use runner::{build_argv, parse_stream_json, run_agent, RunOutcome, StreamParse};
pub use store::{BookStore, JsonFileStore};
