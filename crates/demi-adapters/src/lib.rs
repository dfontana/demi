//! Harness adapters (DESIGN §6). Only this crate knows harness wire formats;
//! everything it emits is `demi-protocol` vocabulary. demid drives every
//! harness through `driver::{Harness, Driver}`.

pub mod command;
pub mod driver;
pub mod pi;
pub mod tools;
