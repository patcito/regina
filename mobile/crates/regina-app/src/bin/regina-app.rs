//! `regina-app`: drives a running Regina window over its control socket
//! (`do`, `ls`, `commands`, `status`, `check`), as 0.1.27's `regina-app` did.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut out, mut err) = (std::io::stdout().lock(), std::io::stderr().lock());
    std::process::exit(regina_app::control::cli(&args, &mut out, &mut err));
}
