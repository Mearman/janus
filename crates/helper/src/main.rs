//! march-helper: the only component that runs as root.
//!
//! Started by a front end through `pkexec` (see `packaging/`). Reads one JSON
//! request per run on stdin, validates it, performs the privileged build and
//! streams JSON messages on stdout. See `march_core::protocol`.

use std::io::{self, BufReader};

fn main() {
    if std::env::args().any(|a| a == "--version") {
        println!("march-helper {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // SAFETY-relevant: never inherit a caller-controlled PATH for tools run as root.
    std::env::set_var("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin");
    let stdin = BufReader::new(io::stdin());
    if let Err(e) = march_core::protocol::serve(stdin, io::stdout()) {
        eprintln!("march-helper: {e:#}");
        std::process::exit(1);
    }
}
