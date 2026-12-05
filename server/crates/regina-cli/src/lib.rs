//! The command line (COMPAT C).

/// Runs the CLI for `argv` (argv[0] included); returns the exit code.
pub fn main(argv: Vec<std::ffi::OsString>) -> i32 {
    let _ = argv;
    0
}
