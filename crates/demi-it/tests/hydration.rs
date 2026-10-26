//! Display hydration journeys: real daemon/shim/CLI and fake Pi/zmx only.
use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::{event::TranscriptEntry, transcript::Transcript};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;
const BIN: &str = env!("CARGO_BIN_EXE_demi-it");

struct World {
    dir: TempDir,
    daemon: Option<Child>,
}
impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for p in ["home", "work"] {
            fs::create_dir(dir.path().join(p)).unwrap();
        }
        fs::write(dir.path().join("pi.py"), PI).unwrap();
        fs::write(dir.path().join("zmx.py"), ZMX).unwrap();
        let mut w = Self { dir, daemon: None };
        w.start();
        w
    }
    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }
    fn command(&self) -> Command {
        let mut c = Command::new(BIN);
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.path("home"))
            .env("XDG_STATE_HOME", self.path("home/state"))
            .env("XDG_DATA_HOME", self.path("home/data"))
            .env("XDG_CONFIG_HOME", self.path("home/config"))
            .env("DEMI_RUNTIME_DIR", self.path("rt"))
            .env("DEMI_SHIM_COMMAND", json!([BIN, "shim"]).to_string())
            .env(
                "DEMI_PI_COMMAND",
                json!(["python3", self.path("pi.py"), BIN]).to_string(),
            )
            .env(
                "DEMI_ZMX_COMMAND",
                json!(["python3", self.path("zmx.py")]).to_string(),
            );
        c
    }
    fn start(&mut self) {
        self.daemon = Some(
            self.command()
                .arg("daemon")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(fs::File::create(self.path("daemon.log")).unwrap())
                .spawn()
                .unwrap(),
        );
        wait(|| UnixStream::connect(self.path("rt/demid.sock")).is_ok());
    }
    fn restart(&mut self) {
        if let Some(mut c) = self.daemon.take() {
            c.kill().unwrap();
            c.wait().unwrap();
        }
        self.start();
    }
    fn client(&self) -> Client {
        let s = UnixStream::connect(self.path("rt/demid.sock")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut c = Client {
            r: BufReader::new(s.try_clone().unwrap()),
            w: s,
            n: 0,
        };
        c.call(
            "hello",
            json!({"client":"cli","protocolVersion":PROTOCOL_VERSION}),
        );
        c
    }
    fn attach(&self, c: &mut Client, id: &str, mode: &str) {
        self.begin_attach(id, mode);
        self.finish_attach(c, id);
    }
    fn begin_attach(&self, id: &str, mode: &str) {
        fs::write(self.path("home/mode"), mode).unwrap();
        let _ = fs::remove_file(self.path("home/finish"));
        let _ = fs::remove_file(self.path("home/attached"));
        let attached = self.command().args(["attach", id]).output().unwrap();
        assert!(
            attached.status.success(),
            "{}",
            String::from_utf8_lossy(&attached.stderr)
        );
        wait(|| self.path("home/attached").exists());
    }
    fn finish_attach(&self, c: &mut Client, id: &str) {
        fs::write(self.path("home/finish"), "").unwrap();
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
            requests.extend(text.lines().filter_map(|l| {
                let fields: Vec<_> = l.splitn(4, '\t').collect();
                if fields.get(1) != Some(&"i") {
                    return None;
                }
                let v: Value = serde_json::from_str(fields.get(3)?).ok()?;
                (v["type"] == "get_entries").then_some(v)
            }));
        }
        requests
    }
}
impl Drop for World {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "{}",
                fs::read_to_string(self.path("daemon.log")).unwrap_or_default()
            );
        }
        if let Some(mut c) = self.daemon.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        // Every harness and fake zmx command carries this unique temp path.
        let _ = Command::new("pkill")
            .args(["-9", "-f"])
            .arg(self.dir.path())
            .status();
    }
}
fn wait(mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(f(), "timed out");
}
struct Client {
    r: BufReader<UnixStream>,
    w: UnixStream,
    n: u64,
}
impl Client {
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.n += 1;
        writeln!(
            self.w,
            "{}",
            json!({"jsonrpc":"2.0","id":self.n,"method":method,"params":params})
        )
        .unwrap();
        loop {
            let mut line = String::new();
            assert!(self.r.read_line(&mut line).unwrap() > 0);
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == self.n {
                assert!(v.get("error").is_none(), "{method}: {v}");
                return v["result"].clone();
            }
        }
    }
    fn spawn(&mut self, w: &World) -> String {
        let dispatched = w
            .command()
            .args(["dispatch", "--cwd"])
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
    fn idle(&mut self, id: &str) {
        wait(|| {
            let r = self.call("agents.get", json!({"id":id}));
            r["row"]["lifecycle"]["state"] == "running" && r["row"]["status"] == "idle"
        });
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
                json!({"id":id, "limit":limit, "before":before}),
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
    fn send(&mut self, id: &str, text: &str) {
        self.call("agents.send", json!({"id":id,"text":text}));
        self.idle(id);
    }
}
fn texts(entries: &Value) -> Vec<String> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["update"]["content"]["text"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn compaction_attach_twice_restart_and_park_never_duplicate_or_reinject_history() {
    let mut w = World::new();
    let mut c = w.client();
    let id = c.spawn(&w);
    w.attach(&mut c, &id, "compact");
    let first = c.entries(&id);
    assert_eq!(texts(&first), ["seed", "ok: seed", "attached 1", "reply 1"]);
    assert!(first.to_string().contains("compaction_update"));
    c.send(&id, "headless");
    w.attach(&mut c, &id, "normal");
    let before = c.entries(&id);
    assert_eq!(
        texts(&before),
        [
            "seed",
            "ok: seed",
            "attached 1",
            "reply 1",
            "headless",
            "ok: headless",
            "attached 2",
            "reply 2"
        ]
    );
    let requests = w.requests(&id);
    assert_eq!(requests.len(), 2, "one read per attach: {requests:?}");
    assert!(
        requests.iter().all(|r| r["since"].is_string()),
        "{requests:?}"
    );
    w.restart();
    c = w.client();
    c.idle(&id);
    assert_eq!(
        c.entries(&id),
        before,
        "log replay retains the exact display"
    );
    assert_eq!(w.requests(&id), requests, "restart never asks again");
    c.call("agents.stop", json!({"id":id,"mode":"park"}));
    wait(|| c.call("agents.get", json!({"id":id}))["row"]["lifecycle"]["state"] == "parked");
    c.send(&id, "after park");
    assert_eq!(texts(&c.entries(&id)).len(), 10);
    assert_eq!(
        w.requests(&id),
        requests,
        "completed leases do not rehydrate on every relaunch"
    );
    // Only explicit sends were written to Pi.
    let session =
        fs::read_to_string(w.path(&format!("home/data/demi/pi-sessions/{id}/{id}.jsonl"))).unwrap();
    let user_count = session
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["message"]["role"] == "user")
        .count();
    assert_eq!(
        user_count, 5,
        "display history was not sent back into context"
    );
    let shown = w.command().args(["show", &id]).output().unwrap();
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    assert!(String::from_utf8_lossy(&shown.stdout).contains("reply 1"));
}

#[test]
fn restart_while_attached_keeps_the_lease_tail() {
    let mut w = World::new();
    let mut c = w.client();
    let id = c.spawn(&w);
    w.begin_attach(&id, "normal");
    w.restart();
    c = w.client();
    w.finish_attach(&mut c, &id);
    assert_eq!(
        texts(&c.entries(&id)),
        ["seed", "ok: seed", "attached 1", "reply 1"]
    );
    let requests = w.requests(&id);
    assert_eq!(requests.len(), 1);
    assert!(requests[0]["since"].is_string());
}

#[test]
fn typed_branch_change_and_new_session_append_after_a_marker() {
    let mut w = World::new();
    let mut c = w.client();
    let id = c.spawn(&w);
    w.attach(&mut c, &id, "normal");
    w.attach(&mut c, &id, "branch");
    let branched = c.entries(&id);
    assert_eq!(
        texts(&branched),
        [
            "seed",
            "ok: seed",
            "attached 1",
            "reply 1",
            "attached 2",
            "reply 2"
        ]
    );
    let notice = branched
        .as_array()
        .unwrap()
        .iter()
        .position(|e| e.to_string().contains("branch changed in Pi"))
        .expect("notice");
    assert!(
        texts(&json!(branched.as_array().unwrap()[notice..])).starts_with(&["attached 2".into()])
    );
    w.attach(&mut c, &id, "new");
    let changed = c.entries(&id);
    let mut kept = texts(&branched);
    kept.extend(["attached 3".into(), "reply 3".into()]);
    assert_eq!(texts(&changed), kept, "earlier display history is kept");
    let marker = changed
        .as_array()
        .unwrap()
        .iter()
        .position(|e| e["update"]["title"] == "new session")
        .expect("new session marker");
    assert_eq!(marker, branched.as_array().unwrap().len());
    assert_eq!(
        texts(&json!(changed.as_array().unwrap()[marker..])),
        ["attached 3", "reply 3"]
    );
    assert_eq!(c.paged(&id, 2), changed, "older pages show the same");
    let requests = w.requests(&id);
    assert_eq!(requests.len(), 3);
    assert!(requests[1]["since"].is_string());
    assert!(
        requests[2].get("since").is_none(),
        "a changed session is read whole"
    );
    w.restart();
    c = w.client();
    c.idle(&id);
    assert_eq!(c.entries(&id), changed);
    assert_eq!(c.paged(&id, 3), changed);
}

/// `/resume` back to a session already shown: its entries appear again,
/// whole and in order, after a second marker, in every read path.
#[test]
fn resume_back_shows_the_session_again_after_a_marker() {
    let mut w = World::new();
    let mut c = w.client();
    let id = c.spawn(&w);
    w.attach(&mut c, &id, "normal");
    w.attach(&mut c, &id, "new");
    w.attach(&mut c, &id, "back");
    let all = c.entries(&id);
    let markers: Vec<_> = all
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["update"]["title"].as_str())
        .collect();
    assert_eq!(markers, ["new session", "new session"]);
    assert_eq!(
        texts(&all),
        [
            "seed",
            "ok: seed",
            "attached 1",
            "reply 1",
            "attached 2",
            "reply 2",
            "seed",
            "ok: seed",
            "attached 1",
            "reply 1",
            "attached 3",
            "reply 3"
        ]
    );
    // The TUI installs pages as served, never re-coalescing repeated keys.
    let entries: Vec<TranscriptEntry> = serde_json::from_value(all.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(Transcript::from_entries(entries).entries()).unwrap(),
        all
    );
    assert_eq!(c.paged(&id, 2), all);
    w.restart();
    c = w.client();
    c.idle(&id);
    assert_eq!(c.entries(&id), all);
    assert_eq!(c.paged(&id, 3), all);
}

#[test]
fn an_oversized_hydration_fails_with_one_notice_and_the_agent_goes_idle() {
    let w = World::new();
    let mut c = w.client();
    let id = c.spawn(&w);
    w.begin_attach(&id, "huge");
    fs::write(w.path("home/finish"), "").unwrap();
    wait(|| c.call("attach.status", json!({"id":id}))["state"] == "failed");
    let status = c.call("attach.status", json!({"id":id}));
    assert!(
        status["notice"]
            .as_str()
            .unwrap()
            .contains("exceeds the 8 MiB record cap"),
        "{status}"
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
    assert!(!shown.contains("dropped an oversized Pi record"), "{shown}");
    assert!(shown.len() < 1 << 20, "bounded");
    c.send(&id, "after");
    wait(|| texts(&c.entries(&id)).contains(&"ok: after".to_owned()));
}

const PI: &str = r#"
import sys,os,json,time,pathlib
args=sys.argv[2:]
if '--mode' in args: os.execv(sys.argv[1],[sys.argv[1],'fake-pi']+args)
home=pathlib.Path(os.environ['HOME']); session=pathlib.Path(args[args.index('--session')+1])
mode=(home/'mode').read_text(); n=int((home/'count').read_text())+1 if (home/'count').exists() else 1
(home/'count').write_text(str(n))
if mode=='new': session=session.parent/'new.jsonl'
if mode=='back': session=session.parent/(session.parent.name+'.jsonl')
entries=[json.loads(l) for l in session.read_text().splitlines()] if session.exists() else []
parent=entries[-1]['id'] if entries else None
if mode=='branch': parent=next(e['id'] for e in entries if e.get('message',{}).get('role')=='user')
with open(session,'a') as f:
    if not entries: f.write(json.dumps({'type':'session','version':3,'id':'new-session','timestamp':'2026-01-01T00:00:00.000Z'})+'\n')
    def append(e):
        global parent
        e.update(id='attached-'+str(n)+'-'+str(time.time_ns()),parentId=parent,timestamp='2026-01-01T00:00:00.000Z')
        parent=e['id']; f.write(json.dumps(e)+'\n'); f.flush()
    if mode=='compact': append({'type':'compaction','summary':'summary only for context','tokensBefore':1000,'firstKeptEntryId':parent})
    if mode=='huge':
        for i in range(3): append({'type':'message','message':{'role':'toolResult','toolCallId':'t'+str(i),'toolName':'read','content':[{'type':'text','text':'x'*(3<<20)}],'isError':False,'timestamp':int(time.time()*1000)}})
    for role,text in [('user','attached '+str(n)),('assistant','reply '+str(n))]:
        append({'type':'message','message':{'role':role,'content':[{'type':'text','text':text}],'timestamp':int(time.time()*1000)}})
trace=pathlib.Path(os.environ['DEMI_SESSION_TRACE'])
with open(trace,'a') as f: f.write(json.dumps({'event':'session_start','at':int(time.time()*1000),'sessionFile':str(session),'reason':{'new':'new','back':'resume'}.get(mode,'startup')})+'\n')
(home/'attached').touch()
while not (home/'finish').exists(): time.sleep(.025)
"#;
const ZMX: &str = r#"
import sys,os,json,pathlib,subprocess,time
root=pathlib.Path(os.environ['ZMX_DIR']); root.mkdir(parents=True,exist_ok=True)
a=sys.argv[1:]
if a[0]=='watch':
    p=root/(a[1]+'.json'); child=subprocess.Popen(a[2:]); p.write_text(json.dumps({'name':a[1],'pid':os.getpid()}))
    child.wait(); p.unlink(missing_ok=True)
elif a[0]=='list':
    for p in root.glob('*.json'):
        r=json.loads(p.read_text()); print('name='+r['name']+' pid='+str(r['pid'])+' clients=0')
elif a[0]=='attach':
    if '--labels' not in a: sys.exit(0)
    name=a[3]; subprocess.Popen([sys.executable,__file__,'watch',name]+a[4:],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
    for _ in range(500):
        if (root/(name+'.json')).exists(): break
        time.sleep(.01)
    else: sys.exit(5)
else: sys.exit(2)
"#;
