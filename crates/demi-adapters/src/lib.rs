//! Harness adapters (DESIGN §6). Only this crate knows harness wire formats;
//! everything it emits is `demi-protocol` vocabulary.

pub mod command;
pub mod pi;
pub mod tools;
