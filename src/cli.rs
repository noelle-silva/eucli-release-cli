//! Command-line interface (stub for T11).

use std::ffi::OsString;

/// Parses `args` and runs the requested command, returning the process exit
/// code. T11 implements the real command surface.
pub fn run_from_args<I, T>(_args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    0
}
