//! Workspace RPC and CLI journeys against disposable jj repositories and the fake harness.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_demi-it");
const WAIT: Duration = Duration::from_secs(15);

struct World {
    tmp: TempDir,
}

impl World {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["home", "work"] {
            fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        fs::write(
            tmp.path().join("jj.toml"),
            "[user]\nname = \"Test\"\nemail = \"test@example.invalid\"\n",
        )
        .unwrap();
        Self { tmp }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.tmp.path().join(path)
    }

    fn cmd(&self, program: &str) -> Command {
        let home = self.path("home");
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("DEMI_RUNTIME_DIR", self.path("rt"))
            .env("DEMI_PI_COMMAND", json!([BIN, "fake-pi"]).to_string())
            .env("JJ_CONFIG", self.path("jj.toml"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.path("work"));
        command
    }

    fn demi(&self, args: &[&str]) -> Output {
        self.cmd(BIN).args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.demi(args);
        assert!(
            out.status.success(),
            "demi {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn rows(&self) -> Vec<Value> {
        serde_json::from_str(&self.ok(&["ls", "--json"])).unwrap()
    }

    fn row(&self, name: &str) -> Value {
        self.rows()
            .into_iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no agent {name}"))
    }

    fn until(&self, name: &str, description: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + WAIT;
        let mut row = Value::Null;
        while Instant::now() < end {
            row = self.row(name);
            if predicate(&row) {
                return row;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{name} never {description}: {row}");
    }

    fn idle(&self, name: &str) -> Value {
        self.until(name, "settle", |row| {
            row["lifecycle"]["state"] == "running" && row["status"] == "idle"
        })
    }

    fn jj(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.cmd("jj").current_dir(dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "jj {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn commit_id(&self, dir: &Path, revset: &str) -> String {
        self.jj(
            dir,
            &[
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                revset,
                "-T",
                "commit_id ++ \"\\n\"",
            ],
        )
        .trim()
        .to_owned()
    }

    fn change_id(&self, dir: &Path, revset: &str) -> String {
        self.jj(
            dir,
            &[
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                revset,
                "-T",
                "change_id",
            ],
        )
    }

    fn repo(&self, name: &str) -> PathBuf {
        let repo = self.path(&format!("work/{name}"));
        let out = self
            .cmd("jj")
            .args(["git", "init", "--colocate", repo.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "jj git init: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        fs::write(repo.join("seed.txt"), "base\n").unwrap();
        self.jj(&repo, &["commit", "-m", "base"]);
        self.jj(&repo, &["bookmark", "create", "main", "-r", "@-"]);
        repo
    }
}

fn rpc(world: &World, method: &str, params: Value) -> Value {
    let mut stream = UnixStream::connect(world.path("rt/demid.sock")).unwrap();
    let reader = stream.try_clone().unwrap();
    let mut reader = BufReader::new(reader);
    for (id, method, params) in [
        (
            1,
            "hello",
            json!({"client": "cli", "protocolVersion": demi_protocol::PROTOCOL_VERSION}),
        ),
        (2, method, params),
    ] {
        writeln!(
            stream,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        )
        .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id);
        assert!(response.get("error").is_none(), "{response}");
        if id == 2 {
            return response["result"].clone();
        }
    }
    unreachable!()
}

impl Drop for World {
    fn drop(&mut self) {
        let out = self.demi(&["daemon", "status"]);
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(pid) = text
            .split("pid ")
            .nth(1)
            .and_then(|s| s.split(',').next())
            .and_then(|s| s.parse::<i32>().ok())
        {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
        let _ = Command::new("pkill")
            .args(["-9", "-f"])
            .arg(self.tmp.path())
            .status();
    }
}

#[test]
fn settled_workspace_diffstat_is_persisted_and_diff_forget_are_reachable() {
    let world = World::new();
    let repo = world.repo("review");
    let dispatch = world.ok(&[
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "main",
        "--name",
        "reviewer",
        "initial task",
    ]);
    let id = dispatch.split_whitespace().nth(1).unwrap().to_owned();
    world.idle("reviewer");
    let workspace = PathBuf::from(world.row("reviewer")["cwd"].as_str().unwrap());
    fs::write(workspace.join("settled.txt"), "settled edit\n").unwrap();
    world.ok(&["send", "reviewer", "record the edit"]);
    let row = world.until("reviewer", "persist a diffstat", |row| {
        row["status"] == "idle" && row["diffstat"]["files"] == 1
    });
    assert_eq!(
        row["diffstat"],
        json!({"files": 1, "added": 1, "removed": 0})
    );

    let ws_name = format!("demi-{}@", id.to_ascii_lowercase());
    let owner_diff = world.jj(&repo, &["diff", "-r", &ws_name, "--git"]);
    assert!(owner_diff.contains("+settled edit"), "{owner_diff}");
    let cli_diff = world.ok(&["diff", "reviewer"]);
    assert!(cli_diff.contains("+settled edit"), "{cli_diff}");
    let ls = world.ok(&["ls"]);
    assert!(ls.contains("DIFF") && ls.contains("+1 -0"), "{ls}");

    // A live workspace owner blocks forget, including destructive removal.
    let refused = world.demi(&["forget", "reviewer", "--delete-dir"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("still used by agent(s): reviewer") && !stderr.contains(&id),
        "{stderr}"
    );

    // A second agent joining the same workspace remains a user after the
    // owner is stopped, so forgetting must continue to refuse.
    let workspace_id = world.row("reviewer")["workspaceId"]
        .as_str()
        .unwrap()
        .to_owned();
    let joined = rpc(
        &world,
        "agents.spawn",
        json!({
            "task": "join the review workspace",
            "name": "joiner",
            "role": "worker",
            "cwd": workspace,
            "workspace": {"kind": "join", "workspace_id": workspace_id}
        }),
    );
    assert_eq!(joined["name"], "joiner");
    world.idle("joiner");
    world.ok(&["stop", "reviewer", "--kill"]);
    let refused = world.demi(&["forget", "reviewer", "--delete-dir"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("still used by agent(s): joiner"));

    // Registry stats survive a daemon restart because they live in SQLite.
    world.ok(&["daemon", "restart"]);
    assert_eq!(world.row("reviewer")["diffstat"], row["diffstat"]);

    world.ok(&["stop", "joiner", "--kill"]);
    let forgotten = world.ok(&["forget", "reviewer", "--delete-dir"]);
    assert!(forgotten.contains("directory deleted"), "{forgotten}");
    assert!(!workspace.exists());
    let relaunched = world.demi(&["send", "reviewer", "after forget"]);
    assert!(!relaunched.status.success());
    assert!(String::from_utf8_lossy(&relaunched.stderr).contains("agent workspace is forgotten"));
    let list = world.jj(&repo, &["workspace", "list"]);
    assert!(
        !list.contains(&format!("demi-{}", id.to_ascii_lowercase())),
        "{list}"
    );
}

#[test]
fn root_base_is_refused_and_nested_children_use_frozen_parent_unless_overridden() {
    let world = World::new();
    let repo = world.repo("nested");
    fs::write(
        repo.join("owner-unsnapshotted.txt"),
        "owner stays untouched\n",
    )
    .unwrap();
    let parent_out = world.ok(&[
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "main",
        "--name",
        "parent",
        "parent task",
    ]);
    let parent_id = parent_out.split_whitespace().nth(1).unwrap().to_owned();
    world.idle("parent");
    let owner_at = world.commit_id(&repo, "@");
    let parent_row = world.row("parent");
    assert_eq!(parent_row["parentId"], Value::Null);
    assert_eq!(parent_row["depth"], 1);
    let parent_path = PathBuf::from(parent_row["cwd"].as_str().unwrap());
    fs::write(parent_path.join("parent.txt"), "before nested dispatch\n").unwrap();

    let nested_out = world
        .cmd(BIN)
        .current_dir(&parent_path)
        .env("DEMI_AGENT_ID", &parent_id)
        .env("DEMI_SOCKET", world.path("rt/demid.sock"))
        .args(["dispatch", "--isolated", "--name", "nested", "nested task"])
        .output()
        .unwrap();
    assert!(
        nested_out.status.success(),
        "{}",
        String::from_utf8_lossy(&nested_out.stderr)
    );
    let nested_out = String::from_utf8(nested_out.stdout).unwrap();
    let nested_id = nested_out.split_whitespace().nth(1).unwrap().to_owned();
    let nested_row = world.idle("nested");
    assert_eq!(nested_row["parentId"], parent_id);
    assert_eq!(nested_row["depth"], 2);
    let child_path = PathBuf::from(nested_row["cwd"].as_str().unwrap());
    let too_deep = world
        .cmd(BIN)
        .current_dir(&child_path)
        .env("DEMI_AGENT_ID", &nested_id)
        .env("DEMI_SOCKET", world.path("rt/demid.sock"))
        .args(["dispatch", "--name", "too-deep", "third-level task"])
        .output()
        .unwrap();
    assert!(!too_deep.status.success());
    assert!(
        String::from_utf8_lossy(&too_deep.stderr).contains("maximum dispatch depth 2"),
        "{}",
        String::from_utf8_lossy(&too_deep.stderr)
    );
    assert!(world.rows().iter().all(|row| row["name"] != "too-deep"));
    assert!(child_path.starts_with(world.path("home/data/demi/workspaces")));
    assert_eq!(child_path.parent(), parent_path.parent());
    assert_eq!(
        fs::read_to_string(child_path.join("parent.txt")).unwrap(),
        "before nested dispatch\n"
    );

    let frozen = world.commit_id(&parent_path, "@-");
    let child_parent =
        world.commit_id(&repo, &format!("demi-{}@-", nested_id.to_ascii_lowercase()));
    assert_eq!(
        child_parent, frozen,
        "child base differs from frozen parent @-"
    );
    assert_eq!(world.commit_id(&repo, "@"), owner_at);
    assert_eq!(
        fs::read_to_string(repo.join("owner-unsnapshotted.txt")).unwrap(),
        "owner stays untouched\n"
    );

    // A subsequent parent edit is not pulled into the already-frozen child.
    fs::write(parent_path.join("after-child.txt"), "later parent edit\n").unwrap();
    assert!(!child_path.join("after-child.txt").exists());

    // Explicit bases take precedence and do not run `jj new` in the parent.
    let parent_ws = format!("demi-{}@", parent_id.to_ascii_lowercase());
    let parent_change = world.change_id(&repo, &parent_ws);
    let parent_frozen = world.commit_id(&repo, &format!("{parent_ws}-"));
    let explicit_out = world
        .cmd(BIN)
        .current_dir(&parent_path)
        .env("DEMI_AGENT_ID", &parent_id)
        .env("DEMI_SOCKET", world.path("rt/demid.sock"))
        .args([
            "dispatch",
            "--isolated",
            "--base",
            "main",
            "--name",
            "explicit",
            "explicit base task",
        ])
        .output()
        .unwrap();
    assert!(
        explicit_out.status.success(),
        "{}",
        String::from_utf8_lossy(&explicit_out.stderr)
    );
    let explicit_out = String::from_utf8(explicit_out.stdout).unwrap();
    let explicit_id = explicit_out.split_whitespace().nth(1).unwrap().to_owned();
    let explicit_row = world.idle("explicit");
    let explicit_path = PathBuf::from(explicit_row["cwd"].as_str().unwrap());
    assert_eq!(
        world.commit_id(
            &repo,
            &format!("demi-{}@-", explicit_id.to_ascii_lowercase())
        ),
        world.commit_id(&repo, "main")
    );
    assert!(!explicit_path.join("parent.txt").exists());
    assert_eq!(world.change_id(&repo, &parent_ws), parent_change);
    assert_eq!(
        world.commit_id(&repo, &format!("{parent_ws}-")),
        parent_frozen
    );

    let root_out = world.ok(&[
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "root()",
        "--name",
        "root-base",
        "must fail",
    ]);
    assert!(root_out.contains("root-base"));
    // Three live writers own the default per-repo capacity. Even an invalid
    // base is not prepared until admission; retire the completed explicit job.
    world.until("root-base", "queue behind the three writers", |row| {
        row["lifecycle"]["state"] == "queued"
    });
    world.ok(&["stop", "explicit"]);
    let failed = world.until("root-base", "reject the root base", |row| {
        row["lifecycle"]["state"] == "failed"
    });
    assert!(
        failed["lifecycle"]["message"]
            .as_str()
            .unwrap()
            .contains("root commit")
    );
    assert_eq!(world.commit_id(&repo, "@"), owner_at);
    assert_eq!(
        fs::read_to_string(repo.join("owner-unsnapshotted.txt")).unwrap(),
        "owner stays untouched\n"
    );
}

#[test]
fn forget_delete_dir_keeps_work_of_an_agent_killed_mid_turn() {
    let world = World::new();
    let repo = world.repo("killed");
    let slow = format!(
        "fake:{}",
        json!({"reply": "slow", "chunks": 50, "delay_ms": 100})
    );
    world.ok(&[
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "main",
        "--name",
        "slow",
        &slow,
    ]);
    let row = world.until("slow", "start its turn", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] != "idle"
    });
    let workspace = PathBuf::from(row["cwd"].as_str().unwrap());
    fs::write(workspace.join("mid-turn.txt"), "mid turn\n").unwrap();
    assert!(world.ok(&["stop", "slow", "--kill"]).contains("stopped"));
    // The exit snapshot saves the mid-turn edit; later edits need forget's.
    world.until("slow", "stop and snapshot", |row| {
        row["lifecycle"]["state"] == "stopped" && row["diffstat"]["files"] == 1
    });
    fs::write(workspace.join("after-kill.txt"), "after kill\n").unwrap();

    world.ok(&["forget", "slow", "--delete-dir"]);
    assert!(!workspace.exists());
    let kept = |file: &str| {
        world.jj(
            &repo,
            &[
                "--ignore-working-copy",
                "file",
                "show",
                "-r",
                "all() ~ ::@",
                file,
            ],
        )
    };
    assert_eq!(kept("mid-turn.txt"), "mid turn\n");
    assert_eq!(kept("after-kill.txt"), "after kill\n");
}

#[test]
fn parked_agents_can_be_killed_and_forgotten_then_deleted() {
    let world = World::new();
    let repo = world.repo("parked");
    for name in ["a", "b"] {
        world.ok(&[
            "dispatch",
            "--cwd",
            repo.to_str().unwrap(),
            "--isolated",
            "--base",
            "main",
            "--name",
            name,
            "task",
        ]);
        world.idle(name);
    }
    assert_eq!(world.ok(&["diff", "a"]), "(no changes)\n");

    world.ok(&["stop", "a"]);
    world.until("a", "park", |row| row["lifecycle"]["state"] == "parked");
    assert!(world.ok(&["stop", "a", "--kill"]).contains("stopped"));
    assert_eq!(world.row("a")["lifecycle"]["state"], "stopped");

    world.ok(&["stop", "b"]);
    world.until("b", "park", |row| row["lifecycle"]["state"] == "parked");
    let workspace = PathBuf::from(world.row("b")["cwd"].as_str().unwrap());
    let kept = world.ok(&["forget", "b"]);
    assert!(kept.contains("directory kept"), "{kept}");
    assert!(workspace.exists());
    let resumed = world.demi(&["resume", "b"]);
    assert!(!resumed.status.success());
    assert!(String::from_utf8_lossy(&resumed.stderr).contains("agent workspace is forgotten"));

    let deleted = world.ok(&["forget", "b", "--delete-dir"]);
    assert!(deleted.contains("directory deleted"), "{deleted}");
    assert!(!workspace.exists());
    let again = world.demi(&["forget", "b"]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("workspace is forgotten"));
}

#[test]
fn lifecycle_commands_take_several_agents_and_carry_on_past_a_failure() {
    let world = World::new();
    let repo = world.repo("several");
    for name in ["x", "y"] {
        world.ok(&[
            "dispatch",
            "--cwd",
            repo.to_str().unwrap(),
            "--isolated",
            "--base",
            "main",
            "--name",
            name,
            "task",
        ]);
        world.idle(name);
    }

    assert_eq!(
        world.ok(&["interrupt", "x", "y"]),
        "x: interrupted\ny: interrupted\n"
    );
    let out = world.demi(&["stop", "x", "nope", "y", "x"]);
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stdout, "x: parked\ny: parked\n");
    assert!(
        stderr.contains("nope: not stopped: no agent named nope"),
        "{stderr}"
    );
    assert!(stderr.contains("1 of 3 agents not stopped"), "{stderr}");
    for name in ["x", "y"] {
        world.until(name, "park", |row| row["lifecycle"]["state"] == "parked");
    }

    let resumed = world.ok(&["resume", "x", "y"]);
    assert!(resumed.contains("x: resumed") && resumed.contains("y: resumed"));
    let both = world.demi(&["resume", "x", "--all"]);
    assert!(!both.status.success(), "an agent list and --all conflict");

    world.ok(&["stop", "--kill", "x", "y"]);
    for name in ["x", "y"] {
        world.until(name, "kill", |row| row["lifecycle"]["state"] == "stopped");
    }
    let dirs: Vec<PathBuf> = ["x", "y"]
        .map(|n| PathBuf::from(world.row(n)["cwd"].as_str().unwrap()))
        .into();
    let forgotten = world.ok(&["forget", "x", "y", "--delete-dir"]);
    assert_eq!(forgotten.matches("forgotten; directory deleted").count(), 2);
    assert!(dirs.iter().all(|d| !d.exists()));
    // The same agent by name and by id runs once.
    let y_id = world.row("y")["id"].as_str().unwrap().to_owned();
    let removed = world.ok(&["remove", "x", "y", &y_id]);
    assert_eq!(removed.matches("y: removed").count(), 1, "{removed}");
    assert!(removed.contains("x: removed") && removed.contains("y: removed"));

    // One agent keeps the old single-error output.
    let single = world.demi(&["remove", "x"]);
    assert_eq!(
        String::from_utf8_lossy(&single.stderr),
        "demi: no agent named x\n"
    );
}
