//! `demi` plus a fake Pi: `demi-it fake-pi …` runs the fake, anything else
//! is the real `demi` (CLI, `daemon`, `shim`).

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("fake-pi") {
        demi_fake::main(args);
        return;
    }
    std::process::exit(demi::main(args));
}
