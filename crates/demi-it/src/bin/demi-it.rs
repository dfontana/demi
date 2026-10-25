//! `demi-it shim …` | `demi-it fake-pi …` | `demi-it daemon`.

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        // The shim forks, so it must run before anything starts threads.
        Some("shim") => demi_shim::main(&args[2..]),
        Some("fake-pi") => demi_fake::main(args),
        Some("daemon") => {
            let r = demi_daemon::Config::from_env().and_then(demi_daemon::run);
            if let Err(e) = r {
                eprintln!("demid: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("usage: demi-it shim|fake-pi|daemon …");
            std::process::exit(2);
        }
    }
}
