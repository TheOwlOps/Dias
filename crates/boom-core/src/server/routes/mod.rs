//! Route handlers, one module per area — mirroring the `_handle_*`
//! methods of `gateway/api.py`.

pub mod bots;
pub mod bot_skills;
pub mod admission;
pub mod approvals;
pub mod browser;
pub mod bot_groups;
pub mod bot_catalog;
pub mod bot_templates;
pub mod bot_template_store;
pub mod mcp;
pub mod mcp_oauth;
pub mod channels;
pub mod login;
pub mod connectors;
pub mod chat;
pub mod combos;
pub mod groups;
pub mod health;
pub mod goal_runner;
pub mod goals;
pub mod initiative;
pub mod long_runs;
pub mod plan_gate;
pub mod marketplace;
pub mod misc;
pub mod message_feedback;
pub mod providers;
pub mod oauth;
pub mod usage;
pub mod proxy;
pub mod speech;
pub mod tools;
pub mod tickets;
pub mod tasks;
pub mod ssh;
