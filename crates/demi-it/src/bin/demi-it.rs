//! `demi` plus a fake Pi: `demi-it fake-pi …` runs the fake; anything else
//! is the real `demi` CLI.

fn main() {
    if let Some(code) = demi::try_guard_entry() {
        std::process::exit(code);
    }
    let args: Vec<String> = std::env::args().collect();
    // Integration tests must never reach the real desktop API, even if a
    // TUI captures desktop-looking environment variables. This fake notifier
    // appends `summary<TAB>body` to `notifications.log` in the TUI's
    // XDG_RUNTIME_DIR, if it sent one, and fails while `notify-fail` exists.
    if args.get(1).map(String::as_str) == Some("__notify") {
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from) {
            use std::io::Write;
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("notifications.log"));
            if let Ok(mut log) = log {
                let _ = writeln!(log, "{}\t{}", args[2], args[3]);
            }
            if dir.join("notify-fail").exists() {
                eprintln!("fake notifier is down");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("fake-pi") {
        demi_fake::main(args);
        return;
    }
    std::process::exit(demi::main(args));
}
