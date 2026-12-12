//! Display-only Pi hydration from explicit get_entries wire replies.
//! Session files are test-owned fixtures; the RPC peer never persists state.
use crate::common;
use common::{BIN, Client, World, until as wait};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

const PI_WRAPPER: &str = r#"#!/bin/sh
if [ "$1" = "--mode" ] && [ "$2" = "rpc" ]; then
  exec "$DEMI_TEST_BIN" scripted-pi "$@"
fi
: > "$HOME/attached-$DEMI_AGENT_ID"
while [ ! -e "$HOME/finish-$DEMI_AGENT_ID" ]; do sleep 0.02; done
exit 0
"#;

impl World {
    fn for_hydration() -> Self {
        let mut world = Self::socket_only();
        fs::write(world.path("pi-wrapper.sh"), PI_WRAPPER).unwrap();
        fs::set_permissions(
            world.path("pi-wrapper.sh"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        fs::write(world.path("zmx.py"), ZMX).unwrap();
        world.extra_env.extend([
            ("DEMI_TEST_BIN".into(), BIN.into()),
            (
                "DEMI_PI_COMMAND".into(),
                json!([world.path("pi-wrapper.sh")]).to_string(),
            ),
            (
                "DEMI_ZMX_COMMAND".into(),
                json!(["python3", world.path("zmx.py")]).to_string(),
            ),
        ]);
        world.start_hydration();
        world
    }

    fn command(&self) -> Command {
        let mut command = self.cmd(BIN);
        command.current_dir(std::env::current_dir().unwrap());
        command
    }

    fn start_hydration(&mut self) {
        self.start_daemon(&[]);
    }

    fn begin_attach(&self, id: &str) {
        let _ = fs::remove_file(self.path(&format!("home/finish-{id}")));
        let attached = self
            .command()
            .args(["repair", "attach", "--id", id])
            .output()
            .unwrap();
        assert!(
            attached.status.success(),
            "{}",
            String::from_utf8_lossy(&attached.stderr)
        );
        wait(|| self.path(&format!("home/attached-{id}")).exists());
    }

    fn finish_attach(&self, c: &mut Client, id: &str) {
        fs::write(self.path(&format!("home/finish-{id}")), "").unwrap();
        wait(|| c.call("attach.status", json!({"id":id}))["state"] == "completed");
        c.idle(id);
    }

    fn requests(&self, id: &str) -> Vec<Value> {
        let mut requests = Vec::new();
        for n in 1..10 {
            let text = fs::read_to_string(
                self.path(&format!("home/state/demi/agents/{id}/events.{n}.log")),
            )
            .unwrap_or_default();
            requests.extend(text.lines().filter_map(|line| {
                let fields: Vec<_> = line.splitn(4, '\t').collect();
                if fields.get(1) != Some(&"i") {
                    return None;
                }
                let value: Value = serde_json::from_str(fields.get(3)?).ok()?;
                (value["type"] == "get_entries").then_some(value)
            }));
        }
        requests
    }
}

impl Client {
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.ok(method, params)
    }

    fn seed(&mut self, w: &World) -> String {
        w.expect_prompt("seed", "ok: seed");
        let dispatched = w
            .command()
            .args(["agent", "dispatch", "--cwd"])
            .arg(w.path("work"))
            .arg("seed")
            .output()
            .unwrap();
        assert!(
            dispatched.status.success(),
            "{}",
            String::from_utf8_lossy(&dispatched.stderr)
        );
        let id = String::from_utf8(dispatched.stdout)
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_owned();
        self.idle(&id);
        id
    }

    fn entries(&mut self, id: &str) -> Value {
        self.call("transcript.get", json!({"id":id}))["entries"].clone()
    }

    /// The whole transcript, read `limit` entries at a time from the newest.
    fn paged(&mut self, id: &str, limit: usize) -> Value {
        let mut all = Vec::new();
        let mut before = Value::Null;
        loop {
            let page = self.call(
                "transcript.get",
                json!({"id":id,"limit":limit,"before":before}),
            );
            let mut entries = page["entries"].as_array().unwrap().clone();
            entries.append(&mut all);
            all = entries;
            before = page["before"].clone();
            if before.is_null() {
                return Value::Array(all);
            }
        }
    }

    fn send(&mut self, w: &World, id: &str, text: &str) {
        let output = format!("response: {text}");
        w.expect_prompt(text, &output);
        self.call("agents.send", json!({"id":id,"text":text}));
        self.idle(id);
        assert!(texts(&self.entries(id)).contains(&output));
    }
}

fn texts(entries: &Value) -> Vec<String> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| {
            entry["update"]["content"]["text"]
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}

fn message_entry(id: &str, parent: Option<&str>, role: &str, text: &str) -> Value {
    json!({
        "type":"message", "id":id, "parentId":parent,
        "timestamp":"2026-01-01T00:00:00.000Z",
        "message":{"role":role,"content":[{"type":"text","text":text}],"timestamp":1760000000000_u64}
    })
}

fn write_session(w: &World, id: &str, entries: &[Value]) {
    let path = w.path(&format!("home/data/demi/pi-sessions/{id}/{id}.jsonl"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut lines = vec![json!({"type":"session","version":3,"id":"fixture-session","timestamp":"2026-01-01T00:00:00.000Z"}).to_string()];
    lines.extend(entries.iter().map(Value::to_string));
    fs::write(path, lines.join("\n") + "\n").unwrap();
}

fn append_session(w: &World, id: &str, entries: &[Value]) {
    let path = w.path(&format!("home/data/demi/pi-sessions/{id}/{id}.jsonl"));
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    for entry in entries {
        use std::io::Write;
        writeln!(file, "{entry}").unwrap();
    }
}

fn hydration_case(w: &World, since: &str, entries: Vec<Value>, leaf: &str) {
    w.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"get_entries","since":since},
            "emit":[{"reply":{"success":true,"data":{"entries":entries,"leafId":leaf}}}]
        })],
    );
}

#[test]
fn two_attach_hydrations_compaction_restart_and_park_do_not_reinject_history() {
    let mut w = World::for_hydration();
    let mut c = w.client();
    let id = c.seed(&w);
    let base = vec![
        message_entry("seed-user", None, "user", "seed"),
        message_entry("seed-assistant", Some("seed-user"), "assistant", "ok: seed"),
    ];
    write_session(&w, &id, &base);

    let first = vec![
        json!({"type":"compaction","id":"compaction-1","parentId":"seed-assistant","summary":"context summary","tokensBefore":1000,"firstKeptEntryId":"seed-assistant"}),
        message_entry(
            "attached-1-user",
            Some("compaction-1"),
            "user",
            "attached user 1",
        ),
        message_entry(
            "attached-1-assistant",
            Some("attached-1-user"),
            "assistant",
            "reply 1",
        ),
    ];
    hydration_case(&w, "seed-assistant", first.clone(), "attached-1-assistant");
    w.begin_attach(&id);
    append_session(&w, &id, &first);
    w.finish_attach(&mut c, &id);
    let hydrated = c.entries(&id);
    assert_eq!(
        texts(&hydrated),
        ["seed", "ok: seed", "attached user 1", "reply 1"]
    );
    assert!(hydrated.to_string().contains("compaction_update"));

    // The strict peer does not own session persistence. Record the next Pi
    // branch explicitly so the subsequent attach has a real entry-tail.
    let headless = vec![
        message_entry(
            "headless-user",
            Some("attached-1-assistant"),
            "user",
            "headless",
        ),
        message_entry(
            "headless-assistant",
            Some("headless-user"),
            "assistant",
            "response: headless",
        ),
    ];
    c.send(&w, &id, "headless");
    append_session(&w, &id, &headless);
    let second = vec![
        message_entry(
            "attached-2-user",
            Some("headless-assistant"),
            "user",
            "attached user 2",
        ),
        message_entry(
            "attached-2-assistant",
            Some("attached-2-user"),
            "assistant",
            "reply 2",
        ),
    ];
    hydration_case(
        &w,
        "headless-assistant",
        second.clone(),
        "attached-2-assistant",
    );
    w.begin_attach(&id);
    append_session(&w, &id, &second);
    w.finish_attach(&mut c, &id);
    let before = c.entries(&id);
    assert_eq!(
        texts(&before),
        [
            "seed",
            "ok: seed",
            "attached user 1",
            "reply 1",
            "headless",
            "response: headless",
            "attached user 2",
            "reply 2"
        ]
    );
    let requests = w.requests(&id);
    assert_eq!(
        requests.len(),
        2,
        "one get_entries per attach: {requests:?}"
    );
    assert_eq!(requests[0]["since"], "seed-assistant");
    assert_eq!(requests[1]["since"], "headless-assistant");

    w.restart();
    c = w.client();
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&id).join("launch.4.json").exists());
    assert_eq!(
        c.entries(&id),
        before,
        "the journal retains the exact hydrated view"
    );
    c.call("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert_eq!(
        c.entries(&id),
        before,
        "explicit resume does not alter the view"
    );
    assert_eq!(
        w.requests(&id),
        requests,
        "restart and resume never rehydrate"
    );
    c.call("agents.stop", json!({"id":id,"mode":"park"}));
    wait(|| c.call("agents.get", json!({"id":id}))["row"]["lifecycle"]["state"] == "parked");
    c.send(&w, &id, "after park");
    assert_eq!(texts(&c.entries(&id)).len(), 10);
    assert_eq!(
        w.requests(&id),
        requests,
        "ordinary relaunch does not rehydrate"
    );
    let shown = w
        .command()
        .args(["data", "transcript", &id])
        .output()
        .unwrap();
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    assert!(String::from_utf8_lossy(&shown.stdout).contains("reply 1"));
}

#[test]
fn restart_while_attached_keeps_the_lease_tail_and_hydrates_once_on_return() {
    let mut w = World::for_hydration();
    let mut c = w.client();
    let id = c.seed(&w);
    let base = vec![
        message_entry("seed-user", None, "user", "seed"),
        message_entry("seed-assistant", Some("seed-user"), "assistant", "ok: seed"),
    ];
    let appended = vec![
        message_entry(
            "attached-user",
            Some("seed-assistant"),
            "user",
            "attached user",
        ),
        message_entry(
            "attached-assistant",
            Some("attached-user"),
            "assistant",
            "attached reply",
        ),
    ];
    write_session(&w, &id, &base);
    hydration_case(&w, "seed-assistant", appended.clone(), "attached-assistant");
    w.begin_attach(&id);
    w.restart();
    c = w.client();
    append_session(&w, &id, &appended);
    w.finish_attach(&mut c, &id);
    assert_eq!(
        texts(&c.entries(&id)),
        ["seed", "ok: seed", "attached user", "attached reply"]
    );
    let requests = w.requests(&id);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["since"], "seed-assistant");
}

#[test]
fn a_pi_branch_change_is_notice_then_append_and_paging_stays_stable() {
    let mut w = World::for_hydration();
    let mut c = w.client();
    let id = c.seed(&w);
    let base = vec![
        message_entry("seed-user", None, "user", "seed"),
        message_entry("seed-assistant", Some("seed-user"), "assistant", "ok: seed"),
    ];
    write_session(&w, &id, &base);
    let first = vec![
        message_entry(
            "attached-1-user",
            Some("seed-assistant"),
            "user",
            "attached user 1",
        ),
        message_entry(
            "attached-1-assistant",
            Some("attached-1-user"),
            "assistant",
            "reply 1",
        ),
    ];
    hydration_case(&w, "seed-assistant", first.clone(), "attached-1-assistant");
    w.begin_attach(&id);
    append_session(&w, &id, &first);
    w.finish_attach(&mut c, &id);

    let branch = vec![
        message_entry("branch-user", Some("seed-user"), "user", "attached user 2"),
        message_entry(
            "branch-assistant",
            Some("branch-user"),
            "assistant",
            "reply 2",
        ),
    ];
    hydration_case(
        &w,
        "attached-1-assistant",
        branch.clone(),
        "branch-assistant",
    );
    w.begin_attach(&id);
    append_session(&w, &id, &branch);
    w.finish_attach(&mut c, &id);
    let branched = c.entries(&id);
    assert_eq!(
        texts(&branched),
        [
            "seed",
            "ok: seed",
            "attached user 1",
            "reply 1",
            "attached user 2",
            "reply 2"
        ]
    );
    let notice = branched
        .as_array()
        .unwrap()
        .iter()
        .position(|entry| entry.to_string().contains("branch changed in Pi"))
        .expect("branch notice");
    assert!(
        texts(&json!(branched.as_array().unwrap()[notice..]))
            .starts_with(&["attached user 2".into()])
    );
    assert_eq!(c.paged(&id, 2), branched);
    assert_eq!(
        w.requests(&id)
            .iter()
            .map(|request| request["since"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["seed-assistant", "attached-1-assistant"]
    );
    w.restart();
    c = w.client();
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.entries(&id), branched);
    c.call("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert_eq!(c.entries(&id), branched);
    assert_eq!(c.paged(&id, 3), branched);
}

#[test]
fn an_oversized_hydration_fails_with_one_notice_and_leaves_the_agent_idle() {
    let w = World::for_hydration();
    let mut c = w.client();
    let id = c.seed(&w);
    let base = vec![
        message_entry("seed-user", None, "user", "seed"),
        message_entry("seed-assistant", Some("seed-user"), "assistant", "ok: seed"),
    ];
    write_session(&w, &id, &base);
    let huge = "x".repeat(9 << 20);
    let oversized = json!({
        "type":"message", "id":"too-large", "parentId":"seed-assistant",
        "timestamp":"2026-01-01T00:00:00.000Z",
        "message":{"role":"toolResult","toolCallId":"tool","toolName":"read","content":[{"type":"text","text":huge}],"isError":false}
    });
    hydration_case(&w, "seed-assistant", vec![oversized], "too-large");
    w.begin_attach(&id);
    fs::write(w.path(&format!("home/finish-{id}")), "").unwrap();
    wait(|| c.call("attach.status", json!({"id":id}))["state"] == "failed");
    let status = c.call("attach.status", json!({"id":id}));
    assert_eq!(status["state"], "failed");
    assert!(
        status["notice"]
            .as_str()
            .unwrap()
            .contains("exceeds the 8 MiB record cap")
    );
    let row = c.call("agents.get", json!({"id":id}))["row"].clone();
    assert_eq!(
        (&row["lifecycle"]["state"], &row["status"]),
        (&json!("running"), &json!("idle")),
        "{row}"
    );
    let shown = c.entries(&id).to_string();
    assert_eq!(
        shown
            .matches("couldn't load Pi's session after attach")
            .count(),
        1
    );
    assert!(!shown.contains("dropped an oversized Pi record"));
    assert!(shown.len() < 1 << 20);
    c.send(&w, &id, "after");
}

const ZMX: &str = r#"
import sys,os,json,pathlib,subprocess,time
root=pathlib.Path(os.environ['ZMX_DIR']); root.mkdir(parents=True,exist_ok=True)
a=sys.argv[1:]
if a[0]=='watch':
    name=a[1]; p=root/(name+'.json'); child=subprocess.Popen(a[2:]); p.write_text(json.dumps({'name':name,'pid':os.getpid()}))
    child.wait(); p.unlink(missing_ok=True)
elif a[0]=='list':
    for p in root.glob('*.json'):
        r=json.loads(p.read_text()); print('name='+r['name']+' pid='+str(r['pid'])+' clients=0')
elif a[0]=='attach':
    if '--labels' not in a: sys.exit(0)
    name=a[3]
    subprocess.Popen([sys.executable,__file__,'watch',name]+a[4:],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
    for _ in range(500):
        if (root/(name+'.json')).exists(): break
        time.sleep(.01)
    else: sys.exit(5)
else: sys.exit(2)
"#;
