//! Test-only crate. Its `demi-it` binary is the real `demi` plus a
//! `scripted-pi` subcommand, so end-to-end tests run the daemon, writer guard,
//! CLI and scripted Pi wire peer from one executable.

pub mod scripted_pi;
