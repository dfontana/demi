//! Per-agent process holder (DESIGN §4), ported from spike S2b.
//!
//! The shim is protocol-ignorant: it owns the harness's stdin/stdout, appends
//! every stdout line and every stdin line it writes to a per-launch log as
//! `<seq>\t<o|i|t|x>\t<unix ms>\t<line>\n` (`t`: a time mark a
//! client asked for; `x`: a stdout line over the 8 MiB cap, logged as
//! `<bytes>\t<first 1 KiB>` and never buffered whole), and serves one client
//! at a time over a Unix socket. It detaches with `setsid` only.
//!
//! Usage: `demi shim --dir <agentDir> --id <agent-id> --launch <n> [--linger-secs S] -- <argv...>`.
//! The foreground process prints `ready <shim-pid> <child-pid> <socket>` (exit 0)
//! or `error: …` (exit 1) once the detached shim is listening.
//!
//! Files in the agent dir: `shim.lock shim.sock shim.log events.<n>.log
//! stderr.<n>.log exit.<n>.json`. The short socket is
//! `$DEMI_RUNTIME_DIR/s/<id>.sock` (default runtime dir `/tmp/demi-<uid>`).

mod fsutil;

pub use fsutil::private_dir;
mod log;
pub mod paths;
mod request;
mod server;

pub use request::{ShimRequest, ShimSignal};

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::exit;
use std::time::Duration;

use nix::unistd::{self, ForkResult};

/// macOS `sun_path` is 104 bytes including the NUL (Linux 108); use the smaller.
pub(crate) const SUN_PATH_MAX: usize = 103;
const DEFAULT_LINGER: Duration = Duration::from_secs(86_400);

type Res<T> = Result<T, String>;

fn err<E: std::fmt::Display>(ctx: &str) -> impl FnOnce(E) -> String + '_ {
    move |e| format!("{ctx}: {e}")
}

/// Parsed `demi shim` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Opts {
    pub dir: PathBuf,
    pub id: String,
    pub launch: u32,
    pub linger: Duration,
    pub argv: Vec<String>,
}

impl Opts {
    /// Parses the arguments that follow `shim` (no program name).
    pub fn parse(args: &[String]) -> Res<Opts> {
        let sep = args
            .iter()
            .position(|x| x == "--")
            .ok_or("missing -- <argv>")?;
        let get = |k: &str| {
            args[..sep]
                .iter()
                .position(|x| x == k)
                .and_then(|i| args.get(i + 1))
                .cloned()
        };
        let argv = args[sep + 1..].to_vec();
        let id = get("--id").ok_or("missing --id")?;
        if argv.is_empty() || id.is_empty() || id.contains('/') {
            return Err("bad --id or empty argv".into());
        }
        Ok(Opts {
            dir: get("--dir").ok_or("missing --dir")?.into(),
            id,
            launch: get("--launch")
                .ok_or("missing --launch")?
                .parse()
                .map_err(err("--launch"))?,
            linger: get("--linger-secs").map_or(Ok(DEFAULT_LINGER), |s| {
                s.parse()
                    .map(Duration::from_secs)
                    .map_err(err("--linger-secs"))
            })?,
            argv,
        })
    }
}

/// Runs the shim; never returns. Call it before any other thread exists: it
/// forks, and the foreground parent exits once the detached child reports.
pub fn main(args: &[String]) -> ! {
    let opts = Opts::parse(args).unwrap_or_else(|e| {
        eprintln!("usage: demi shim --dir D --id ID --launch N [--linger-secs S] -- argv...\n{e}");
        exit(2)
    });
    // O_CLOEXEC, so the harness never inherits the readiness pipe.
    let (mut rd, wr) = io::pipe().expect("pipe");
    // SAFETY: no other threads exist yet (no runtime); the child continues as the shim.
    #[allow(unsafe_code)]
    let forked = unsafe { unistd::fork() }.expect("fork");
    match forked {
        ForkResult::Parent { .. } => {
            drop(wr);
            let mut s = String::new();
            let _ = rd.read_to_string(&mut s);
            print!("{s}");
            exit(if s.starts_with("ready ") { 0 } else { 1 });
        }
        ForkResult::Child => drop(rd),
    }
    let mut ready = Some(wr);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async move {
        if let Err(e) = server::run(opts, &mut ready).await {
            if let Some(mut w) = ready {
                let _ = writeln!(w, "error: {e}");
            }
            exit(1);
        }
    });
    exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn parses_options_and_argv() {
        let o = Opts::parse(&args(
            "--dir /a --id w1 --launch 3 --linger-secs 5 -- pi --mode rpc",
        ))
        .unwrap();
        assert_eq!(o.dir, PathBuf::from("/a"));
        assert_eq!(
            (o.id.as_str(), o.launch, o.linger),
            ("w1", 3, Duration::from_secs(5))
        );
        assert_eq!(o.argv, ["pi", "--mode", "rpc"]);
        assert_eq!(
            Opts::parse(&args("--dir /a --id w1 --launch 1 -- x"))
                .unwrap()
                .linger,
            DEFAULT_LINGER
        );
    }

    #[test]
    fn rejects_bad_arguments() {
        for bad in [
            "--dir /a --id w1 --launch 1",
            "--dir /a --id w1 --launch 1 --",
            "--dir /a --id a/b --launch 1 -- x",
            "--dir /a --id w1 --launch x -- x",
            "--id w1 --launch 1 -- x",
        ] {
            assert!(Opts::parse(&args(bad)).is_err(), "{bad}");
        }
    }
}
