//! `herdr-core`: one executable for the core (`serve`), its holders (`hold`)
//! and the command line (`rgn`, `hc`, everything else).

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let code = match args.get(1).and_then(|a| a.to_str()) {
        Some("serve") => regina_core::serve::main(),
        Some("hold") => {
            let socket = args.iter().position(|a| a == "--socket").and_then(|i| args.get(i + 1));
            match socket {
                Some(s) => regina_holder::run(std::path::Path::new(s)),
                None => {
                    eprintln!("holder: hold needs --socket <path>");
                    2
                }
            }
        }
        _ => regina_cli::main(args),
    };
    std::process::exit(code);
}
