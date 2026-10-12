use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use demi_core::Store;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("demi-cli-smoke-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn demi(db: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_demi"))
        .arg("--db")
        .arg(db)
        .args(args)
        .output()
        .expect("launch demi CLI")
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("CLI stdout is UTF-8")
}

fn field(output: &str, name: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}=")))
        .unwrap_or_else(|| panic!("missing {name} in output: {output}"))
        .to_owned()
}

#[test]
fn demo_inspection_commands_and_cross_process_lock_smoke() {
    let temp = TempDir::new();
    let db = temp.0.join("state.sqlite");

    let demo = demi(&db, &["demo"]);
    assert!(
        demo.status.success(),
        "{}",
        String::from_utf8_lossy(&demo.stderr)
    );
    let demo_output = stdout(&demo);
    let root_id = field(&demo_output, "root_id");
    let child_id = field(&demo_output, "child_id");

    let agents = demi(&db, &["agents"]);
    assert!(
        agents.status.success(),
        "{}",
        String::from_utf8_lossy(&agents.stderr)
    );
    let agents_output = stdout(&agents);
    assert!(agents_output.contains(&root_id));
    assert!(agents_output.contains(&child_id));

    let transcript = demi(&db, &["transcript", &child_id]);
    assert!(
        transcript.status.success(),
        "{}",
        String::from_utf8_lossy(&transcript.stderr)
    );
    assert!(stdout(&transcript).contains("Echo: Report the durable milestone ID."));

    let search = demi(&db, &["search", &root_id, "milestone"]);
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    assert!(stdout(&search).contains("milestone"));

    let ready = temp.0.join("lock-ready");
    let mut lock_holder = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "hold_db_lock_child_process", "--nocapture"])
            .env("DEMI_LOCK_TEST_DB", &db)
            .env("DEMI_LOCK_TEST_READY", &ready)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn lock-holding process"),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        if let Some(status) = lock_holder.0.try_wait().unwrap() {
            panic!("lock-holding child exited before acquiring lock: {status}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for child DB lock"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let second_process = demi(&db, &["agents"]);
    assert!(
        !second_process.status.success(),
        "second process opened the locked DB"
    );
    let error = String::from_utf8_lossy(&second_process.stderr);
    assert!(error.contains("already open by another store"), "{error}");
}

#[tokio::test]
async fn hold_db_lock_child_process() {
    let (Some(db), Some(ready)) = (
        std::env::var_os("DEMI_LOCK_TEST_DB"),
        std::env::var_os("DEMI_LOCK_TEST_READY"),
    ) else {
        return;
    };

    let _store = Store::open(db)
        .await
        .expect("open DB and hold its process lock");
    fs::write(ready, "locked").unwrap();
    tokio::time::sleep(Duration::from_secs(30)).await;
}
