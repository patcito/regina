//! `regina-app`: drives a running Regina window over its control socket
//! (`pair`, `hosts`, `do`, `ls`, `commands`, `status`, `check`).

use std::io::{BufReader, IsTerminal};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = regina_app::settings_file::app_dir();
    let stdin = std::io::stdin();
    let stdin_is_tty = stdin.is_terminal();
    let mut stdin_lock = stdin.lock();
    let (mut out, mut err) = (std::io::stdout().lock(), std::io::stderr().lock());

    // When pairing from piped stdin without --yes, open the controlling terminal
    // for the confirmation prompt so `rgn pair ... | regina-app pair` can still confirm.
    #[cfg(unix)]
    let mut tty_reader = (!stdin_is_tty).then(|| std::fs::File::open("/dev/tty").ok().map(BufReader::new)).flatten();
    #[cfg(not(unix))]
    let mut tty_reader: Option<BufReader<std::fs::File>> = None;

    let confirm: Option<&mut dyn std::io::BufRead> = tty_reader.as_mut().map(|r| r as &mut dyn std::io::BufRead);
    std::process::exit(regina_app::control::cli_in_io(&args, &dir, &mut stdin_lock, stdin_is_tty, confirm, &mut out, &mut err));
}
