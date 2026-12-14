//! Library target for `qioqio-cli`, exposing command parsing, mock scripting, policy bridges, and wiring.

pub mod auth;
pub mod commands;
pub mod i18n;
pub mod interactive;
pub mod mock_script;
pub mod policy;
pub mod progress;
pub mod reflect;
pub mod ui_core;
pub mod ui_iocraft;
pub mod wiring;


#[cfg(test)]
mod cli_tests;
#[cfg(test)]
mod cli_tests_runtime;
