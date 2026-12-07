//! Command-line helpers shared by the benchmark binaries.
//!
//! The binaries read `std::env::args_os`, because `std::env::args` panics on a
//! non-UTF-8 argument before the program can report it (#388). Path arguments
//! stay OS strings; every other argument goes through [`utf8_arg`].

use std::ffi::OsStr;

/// One command-line argument as UTF-8 text, or an error that names it.
pub fn utf8_arg(arg: &OsStr) -> Result<&str, String> {
    arg.to_str()
        .ok_or_else(|| format!("argument is not valid UTF-8: {}", arg.to_string_lossy()))
}
