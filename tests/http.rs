//! HTTP integration suite: shared harness in child modules, tests by area.

#[path = "http/checks.rs"]
mod checks;
#[cfg(feature = "flow")]
#[path = "http/durable_activity.rs"]
mod durable_activity;
#[cfg(feature = "flow")]
#[path = "http/editor_contract.rs"]
mod editor_contract;
#[path = "http/fixtures.rs"]
mod fixtures;
#[cfg(feature = "flow")]
#[path = "http/flow_nesting.rs"]
mod flow_nesting;
#[cfg(feature = "flow")]
#[path = "http/flow_samples.rs"]
mod flow_samples;
#[cfg(feature = "flow")]
#[path = "http/flows.rs"]
mod flows;
#[path = "http/harness.rs"]
mod harness;
#[path = "http/scenarios.rs"]
mod scenarios;
mod support;

pub(crate) use std::fs;
pub(crate) use std::io::{Read, Write};
pub(crate) use std::net::TcpStream;
pub(crate) use std::time::{Duration, Instant};

pub(crate) use ed25519_dalek::SigningKey;
pub(crate) use serde_json::{json, Value};

pub(crate) use checks::*;
pub(crate) use fixtures::*;
pub(crate) use harness::*;
pub(crate) use scenarios::*;

#[path = "http/auth.rs"]
mod auth;
#[path = "http/backup_rules.rs"]
mod backup_rules;
#[path = "http/call.rs"]
mod call;
#[path = "http/component.rs"]
mod component;
#[path = "http/composite.rs"]
mod composite;
#[path = "http/config.rs"]
mod config;
#[path = "http/control.rs"]
mod control;
#[path = "http/install.rs"]
mod install;
#[path = "http/installs.rs"]
mod installs;
#[path = "http/lifecycle.rs"]
mod lifecycle;
#[path = "http/logs.rs"]
mod logs;
#[path = "http/mcp.rs"]
mod mcp;
#[path = "http/mcp_component.rs"]
mod mcp_component;
#[path = "http/protocol.rs"]
mod protocol;
#[cfg(feature = "flow")]
#[path = "http/run_contract.rs"]
mod run_contract;
#[cfg(feature = "flow")]
#[path = "http/run_fixtures.rs"]
mod run_fixtures;
#[path = "http/schema.rs"]
mod schema;
#[path = "http/settings.rs"]
mod settings;
#[path = "http/static_site.rs"]
mod static_site;
#[path = "http/transfer.rs"]
mod transfer;
#[path = "http/ui.rs"]
mod ui;
#[path = "http/upgrade.rs"]
mod upgrade;
