//! `demi` plus a fake Pi: `demi-it fake-pi …` runs the fake, anything else
//! is the real `demi` (CLI, `daemon`, `shim`).

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Integration tests must never reach the real desktop API, even if a
    // TUI captures desktop-looking environment variables. Policy tests use
    // an injected notifier; this test-only process boundary is a no-op.
    if args.get(1).map(String::as_str) == Some("__notify") {
        return;
    }
    if args.get(1).map(String::as_str) == Some("fake-pi") {
        demi_fake::main(args);
        return;
    }
    std::process::exit(demi::main(args));
}
