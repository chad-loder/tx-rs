//! The command line: parsing it, and the help text.

pub mod args;
pub mod close;

/// What `tx -h` prints.
pub const HELP: &str = include_str!("help.txt");
