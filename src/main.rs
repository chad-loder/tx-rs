//! The `tx` command: arguments in, exit status out.

use std::process::ExitCode;

/// Parsing a record allocates for every key and string, from every scan
/// thread at once; the system allocator spends more time than the parser.
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    tx::restore_sigpipe();
    tx::run(std::env::args_os())
}
