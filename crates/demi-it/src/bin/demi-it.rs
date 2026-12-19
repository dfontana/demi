//! The real `demi` CLI, daemon, writer guard and TUI, with test-only entry
//! points for the scripted peer, notification recorder and accelerated auto-park.

fn main() {
    if let Some(code) = demi::try_guard_entry() {
        std::process::exit(code);
    }
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("__daemon-checks") {
        use std::time::{Duration, Instant};
        // One clock per real daemon process. Only PushService sees scaled
        // instants; the shipping two-second settle test runs unchanged.
        fn push_now(now: Instant) -> Instant {
            static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            let start = *START.get_or_init(|| now);
            start + now.saturating_duration_since(start) * 20
        }
        let result = demi_daemon::Config::from_env()
            .map(|cfg| {
                cfg.with_test_checks(Duration::from_millis(100), push_now, || {
                    eprintln!("demi-it: push sweep drained");
                })
            })
            .and_then(demi_daemon::run);
        if let Err(error) = result {
            eprintln!("demi-it: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("__daemon-auto-park-test") {
        let result = demi_daemon::Config::from_env()
            .map(|cfg| cfg.with_idle_park_after_for_test(std::time::Duration::from_millis(500)))
            .and_then(demi_daemon::run);
        if let Err(error) = result {
            eprintln!("demi-it: {error}");
            std::process::exit(1);
        }
        return;
    }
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
    if args.get(1).map(String::as_str) == Some("scripted-pi") {
        if !args.windows(2).any(|pair| pair == ["--mode", "rpc"]) {
            peer_failure("only accepts --mode rpc; use a dedicated attach fixture");
        }
        let script = std::env::var_os("DEMI_TEST_SCRIPT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                let root = std::env::var_os("DEMI_TEST_SCRIPTS")
                    .expect("scripted-pi requires DEMI_TEST_SCRIPT or DEMI_TEST_SCRIPTS");
                let role = if std::env::var("DEMI_ROLE").as_deref() == Ok("director") {
                    "director"
                } else {
                    "worker"
                };
                std::path::PathBuf::from(root).join(format!("{role}.json"))
            });
        record_peer_pid();
        if let Err(error) = demi_it::scripted_pi::run(&script, |error| peer_failure(error)) {
            peer_failure(&error);
        }
        return;
    }
    if args.len() == 1 {
        if std::env::var_os("DEMI_IT_LAZY_SYNTAX").is_some() {
            demi_tui::use_lazy_syntax();
        }
        if let Some(path) = std::env::var_os("DEMI_IT_CLIPBOARD_FILE") {
            demi_tui::use_file_clipboard(path.into());
        }
    }
    std::process::exit(demi::main(args));
}

/// Process-lifecycle tests address the exact fixture generation without
/// looking for a command line (or changing the production registry).
fn record_peer_pid() {
    let Some(root) = std::env::var_os("DEMI_TEST_SCRIPTS").map(std::path::PathBuf::from) else {
        return;
    };
    let id = std::env::var("DEMI_AGENT_ID").expect("scripted Pi agent id");
    let agent_dir =
        std::path::PathBuf::from(std::env::var_os("XDG_STATE_HOME").expect("test XDG_STATE_HOME"))
            .join("demi/agents")
            .join(&id);
    let generation = std::fs::read_to_string(agent_dir.join("writer.may-start"))
        .expect("armed writer generation");
    let launch: u32 = generation
        .trim_end()
        .strip_prefix("headless-")
        .expect("headless writer generation")
        .parse()
        .unwrap();
    std::fs::write(
        root.join(format!("script-pid-{id}-{launch}")),
        std::process::id().to_string(),
    )
    .expect("record scripted Pi PID");
}

fn peer_failure(error: &str) -> ! {
    if let Some(dir) = std::env::var_os("DEMI_TEST_SCRIPTS") {
        let path =
            std::path::PathBuf::from(dir).join(format!("script-error-{}", std::process::id()));
        let _ = std::fs::write(path, error);
    }
    eprintln!("scripted-pi: {error}");
    std::process::exit(2);
}
