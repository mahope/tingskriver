//! App updates without Velopack and without UI (issue #170).
//!
//! - [`flow`]: the state machine from "søg" to "genstart nu", a pure
//!   function, including the rule that nothing is downloaded or restarted
//!   while the user records, dictates or has work running;
//! - [`settings`]: the user's choices (automatic checks, how often, channel)
//!   and when the next check is due;
//! - [`notes`]: release notes as plain blocks for the dialog.
//!
//! The Velopack calls live in `tingskriver-app/src/update.rs`.

pub mod flow;
pub mod notes;
pub mod settings;
