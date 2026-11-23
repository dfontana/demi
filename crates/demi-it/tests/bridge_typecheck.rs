//! Optional strict TypeScript check for the Pi bridge. When selected by
//! libtest, write pass/skip notices directly to stderr so they're visible
//! even with libtest's default output capture.

mod common;

use std::io::{self, Write};

use common::World;

/// Explain why the check did not run and how to opt in.
const SKIP: &str = "\
bridge type check: SKIPPED — `DEMI_TS_NODE_MODULES` is unset and
  `bridge/node_modules` is not present as a directory.
  A passing `cargo test --workspace` does NOT mean the TypeScript bridge
  typechecks.
  To run it against an existing install (nothing is installed or fetched;
  needs TypeScript 5.4+, Pi declarations, TypeBox and @types/node):
    DEMI_TS_NODE_MODULES=/path/to/existing/node_modules cargo test -p demi-it --test bridge_typecheck
  See bridge/README.md.";

#[test]
fn bridge_typecheck() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let modules = std::env::var_os("DEMI_TS_NODE_MODULES")
        .map(std::path::PathBuf::from)
        .or_else(|| Some(root.join("bridge/node_modules")).filter(|path| path.is_dir()));
    let Some(modules) = modules else {
        writeln!(io::stderr().lock(), "{SKIP}").expect("write type-check outcome");
        return;
    };

    let world = World::socket_only();
    let cache = world.path("typecheck-cache");
    std::fs::create_dir_all(&cache).unwrap();
    let output = world
        .cmd("node")
        .arg(root.join("bridge/typecheck/check.mjs"))
        .env("DEMI_TS_NODE_MODULES", &modules)
        .env("DEMI_CACHE_DIR", &cache)
        .current_dir(&root)
        .output()
        .expect("run node");
    assert!(
        output.status.success(),
        "bridge type check: FAILED ({}): exit {:?}\nstdout:\n{}\nstderr:\n{}",
        modules.display(),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    writeln!(
        io::stderr().lock(),
        "bridge type check: passed (configured modules directory: {})",
        modules.display()
    )
    .expect("write type-check outcome");
}
