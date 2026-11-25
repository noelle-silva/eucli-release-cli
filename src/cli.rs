//! `clap` CLI definitions and handlers.
//!
//! The entry point signature is final; the implementation lands in T07.

/// Parses arguments and runs the requested command, returning the exit code.
#[allow(unused_variables)]
pub fn run_from_args<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    0
}
