//! Owner terminal-import journeys against the real CLI/TUI and daemon. The PTY is
//! the terminal peer: it only sends synthetic protocol bytes, never accesses
//! the desktop clipboard or a real SSH connection. Pi is a strict RPC fixture.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;

use crate::common::{WAIT, World, ensure_director, pi_text_exchange, wait};
use crate::pty::{ESC, TuiPty};

mod director;
mod fragmented;
mod project;

const LEAD: &str = "Atlas";
const WORKER: &str = "Ink";
const OTHER: &str = "Pen";
const DRAFT: &str = "Check sample";
const EDITED: &str = "Check sample now";
const FILENAME: &str = "drop.bin";
const REPLY: &str = "Sample received.";
const SOURCE_BYTES: &[u8] = b"Decoy bytes on the daemon host";
const WIRE_BYTES: &[u8] = b"Bytes from the terminal\0\xff";
const URI_MIME: &str = "text/uri-list";
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAwAAAAHCAIAAACz0DtzAAAAEUlEQVR4nGPgSbhAEDEMa0UAN0dnsT0rW6oAAAAASUVORK5CYII=";

#[derive(Clone, Copy)]
enum Terminal {
    Local,
    Ssh,
    Clipboard,
}

fn import_world(terminal: Terminal) -> World {
    let mut world = World::socket_only();
    world.config("[notify]\ndesktop = false\nbell = false\n");
    world.extra_env.push((
        "XDG_CACHE_HOME".into(),
        world.path("cache").to_str().unwrap().to_owned(),
    ));
    if matches!(terminal, Terminal::Ssh) {
        // Documentation addresses only. The local PTY supplies every reply.
        world.extra_env.push((
            "SSH_CONNECTION".into(),
            "192.0.2.9 49152 192.0.2.10 22".into(),
        ));
    }
    world
}

fn attachment_prompt(draft: &str, copy: &Path) -> String {
    let path = serde_json::to_string(&copy.canonicalize().unwrap()).unwrap();
    let separator = if draft.is_empty() { "" } else { "\n\n" };
    format!("{draft}{separator}Attached files (local paths):\n- {path}")
}

fn idle_exchange(text: &str, reply: &str) -> Value {
    // Attachment admission is IdleOnly; unlike a normal owner prompt
    // it must not expose steer/follow-up behavior to native Pi.
    let mut exchange = pi_text_exchange(text, reply);
    exchange["expect"]
        .as_object_mut()
        .unwrap()
        .remove("streamingBehavior");
    exchange
}

struct Fixture {
    tui: TuiPty,
    world: World,
    worker: String,
    competitors: [String; 3],
}

impl Fixture {
    fn open(rows: u16, cols: u16, terminal: Terminal) -> Self {
        let mut world = import_world(terminal);
        world.start_daemon(&[]);
        let mut owner = world.client();
        let director = ensure_director(&mut owner);
        let spawn = |parent: &str, name: &str| {
            world.agent_client(parent).id(
                "agents.spawn",
                json!({"role":"worker", "cwd":world.path("work"), "name":name}),
            )
        };
        let lead = spawn(&director, LEAD);
        owner.idle(&lead);
        let worker = spawn(&lead, WORKER);
        owner.idle(&worker);
        let other = spawn(&lead, OTHER);
        owner.idle(&other);

        let mut tui = TuiPty::spawn(&world, rows, cols, &[("TERM", "xterm-256color")]);
        negotiate(&mut tui, matches!(terminal, Terminal::Clipboard));
        tui.wait_for("director chat", WAIT, |t| addressed(t, "director"));
        tui.key(b" w");
        let disclosure = format!("▸ {LEAD} ");
        tui.wait_for(
            "General selected and Atlas folded in Project Desk",
            WAIT,
            |t| t.shown("Project desk") && t.shown("› General") && t.shown(&disclosure),
        );
        tui.key(b"j");
        tui.wait_for("Atlas selected in Desk", WAIT, |t| {
            t.shown(&format!("› {disclosure}"))
        });
        tui.key(b"\x1b[C"); // Right expands the selected branch.
        let worker_row = format!(" {WORKER} ");
        let other_row = format!(" {OTHER} ");
        tui.wait_for("Atlas's two workers in the painted tree", WAIT, |t| {
            t.shown(&worker_row) && t.shown(&other_row)
        });
        let rows = tui.screen_rows();
        let selected = rows.iter().position(|row| row.starts_with('›')).unwrap();
        let target = rows
            .iter()
            .position(|row| row.contains(&worker_row))
            .unwrap();
        assert!(target > selected);
        tui.key(&vec![b'j'; target - selected]);
        tui.wait_for("Ink selected in Desk", WAIT, |t| {
            t.screen_rows()
                .iter()
                .any(|row| row.starts_with('›') && row.contains(&worker_row))
        });
        tui.key(b"\r");
        tui.wait_for("Ink's normal chat", WAIT, |t| addressed(t, WORKER));
        tui.key(b" p");
        show(&mut tui, "h  Take over");
        tui.key(b"h");
        show(&mut tui, "Took over Atlas.");
        owner.until(&worker, "handled by the owner", |row| {
            row["projectAuthority"]["handler"] == "owner"
        });
        assert!(addressed(&tui, WORKER), "takeover moved to another chat");
        assert!(frame(&tui, 0, |body| body.starts_with("t=a:")).is_none());
        tui.key(b"i");
        tui.key(DRAFT.as_bytes());
        tui.wait_for("draft painted just above the Insert footer", WAIT, |t| {
            composer(t, DRAFT).is_some()
        });
        Self {
            tui,
            world,
            worker,
            competitors: [director, lead, other],
        }
    }

    fn import_root(&self) -> PathBuf {
        self.world.path("cache/demi/terminal-imports-v1")
    }

    fn assert_no_send(&self) {
        for id in std::iter::once(&self.worker).chain(&self.competitors) {
            assert!(
                prompts(&self.world, id).is_empty(),
                "premature send to {id}"
            );
        }
    }

    fn send(mut self, draft: &str, attachment: Option<&Path>) {
        self.assert_no_send();
        let (text, exchange) = if let Some(copy) = attachment {
            let text = attachment_prompt(draft, copy);
            let exchange = idle_exchange(&text, REPLY);
            (text, exchange)
        } else {
            (draft.to_owned(), pi_text_exchange(draft, REPLY))
        };
        let [director, lead, other] = &self.competitors;
        // The real delivery pump can relay the settled result to the lead.
        // Its attribution may quote the original owner draft, never the
        // target-only cache path projection. Pin this exact separate RPC.
        let result = format!(
            "<agent-result id=\"{}\" name=\"{WORKER}\" turn=\"1\" status=\"done\" prompted_by=\"owner\" prompt=\"{draft}\">\n{REPLY}\n</agent-result>",
            self.worker
        );
        self.world.expect_case("worker", vec![exchange]);
        self.world.expect_case(
            "worker",
            vec![json!({
                "expect":{"type":"prompt", "message":result, "streamingBehavior":"followUp"},
                "emit":[{"reply":{"success":true,"data":{"disposition":"started"}}}]
            })],
        );
        self.tui.key(b"\r");
        show(&mut self.tui, REPLY);
        assert!(addressed(&self.tui, WORKER));
        assert_eq!(prompts(&self.world, &self.worker), [text]);
        assert!(
            wait(|| !prompts(&self.world, lead).is_empty()),
            "lead never received the worker's settled result"
        );
        assert_eq!(
            prompts(&self.world, lead),
            [result],
            "lead may receive the settled result, not the projected prompt"
        );
        for id in [director, other] {
            assert!(prompts(&self.world, id).is_empty(), "send escaped to {id}");
        }
        self.tui.quit();
    }
}

fn addressed(tui: &TuiPty, recipient: &str) -> bool {
    tui.screen_rows().iter().any(|row| {
        row.strip_prefix("To ")
            .and_then(|address| address.split_whitespace().next())
            == Some(recipient)
    })
}

fn show(tui: &mut TuiPty, text: &str) {
    tui.wait_for(text, WAIT, |t| t.shown(text));
}

fn composer(tui: &TuiPty, draft: &str) -> Option<(usize, usize)> {
    let rows = tui.screen_rows();
    // The Insert controls follow the active editor. On a Desk page a
    // separate shell footer sits below those controls.
    let y = usize::from(tui.cursor_cell()?.0);
    (rows.get(y + 1)?.split_whitespace().next() == Some("INSERT") && rows[y].trim_end() == draft)
        .then_some((0, y))
}

fn osc(body: &str) -> String {
    format!("\x1b]72;{body}\x1b\\")
}

fn frame(tui: &TuiPty, since: usize, matches: impl FnMut(&str) -> bool) -> Option<String> {
    osc_frame(tui, since, "\x1b]72;", matches)
}

fn osc_frame(
    tui: &TuiPty,
    since: usize,
    prefix: &str,
    mut matches: impl FnMut(&str) -> bool,
) -> Option<String> {
    String::from_utf8_lossy(&tui.output()[since..])
        .split(prefix)
        .skip(1)
        .filter_map(|tail| tail.split_once("\x1b\\").map(|(body, _)| body))
        .find(|body| matches(body))
        .map(str::to_owned)
}

fn await_frame(tui: &mut TuiPty, since: usize, body: &str) -> usize {
    let wire = osc(body);
    let mut end = None;
    tui.wait_for(body, WAIT, |t| {
        end = t.output()[since..]
            .windows(wire.len())
            .position(|w| w == wire.as_bytes())
            .map(|start| since + start + wire.len());
        end.is_some()
    });
    end.unwrap()
}

fn negotiate(tui: &mut TuiPty, clipboard: bool) {
    let mut query = None;
    tui.wait_for("OSC 72 query followed by primary DA", WAIT, |t| {
        query = frame(t, 0, |body| body.starts_with("t=q:i="));
        query.as_ref().is_some_and(|body| {
            String::from_utf8_lossy(t.output())
                .split_once(&osc(body))
                .is_some_and(|(_, after)| after.contains("\x1b[c"))
        })
    });
    let query = query.unwrap();
    assert_ne!(
        query
            .strip_prefix("t=q:i=")
            .unwrap()
            .parse::<u32>()
            .unwrap(),
        0
    );
    // The matching positive capability reply must precede DA1. The target
    // still must not advertise until an eligible composer is painted.
    let mode = if clipboard {
        assert!(tui.output_contains(b"\x1b[?5522$p"));
        "\x1b[?5522;2$y" // Mode supported, currently reset.
    } else {
        ""
    };
    assert!(tui.output_contains(b"\x1b]7501;?\x1b\\"));
    tui.send(format!("{}\x1b]7501;?\x1b\\\x1b[?1;2c{mode}", osc(&query)).as_bytes());
}

fn arm(tui: &mut TuiPty, since: usize) -> u32 {
    let mut id = None;
    tui.wait_for("URI MIME arm with private version-0 namespace", WAIT, |t| {
        let Some(advertise) = frame(t, since, |body| {
            body.starts_with("t=a:i=") && body.ends_with(";text/uri-list")
        }) else {
            return false;
        };
        let advertised = advertise
            .strip_prefix("t=a:i=")
            .unwrap()
            .strip_suffix(";text/uri-list")
            .unwrap()
            .parse::<std::num::NonZeroU32>()
            .unwrap()
            .get();
        let namespace = format!("t=a:i={advertised}:x=1;0:demi-private-");
        id = Some(advertised);
        frame(t, since, |body| {
            body.strip_prefix(&namespace).is_some_and(|nonce| {
                !nonce.is_empty()
                    && nonce
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        })
        .is_some()
    });
    id.unwrap()
}

fn start_drop(tui: &mut TuiPty, id: u32, host: &str, cols: u16) {
    start_drop_for(tui, id, host, cols, WORKER);
}

fn start_drop_for(tui: &mut TuiPty, id: u32, host: &str, cols: u16, recipient: &str) {
    start_drop_at(tui, id, host, cols, recipient, DRAFT);
}

fn start_drop_at(tui: &mut TuiPty, id: u32, host: &str, cols: u16, recipient: &str, draft: &str) {
    let (x, y) = composer(tui, draft).expect("drop into the painted text row, not its footer");
    let since = tui.output().len();
    let footer_y = y + 1;
    tui.send(osc(&format!("t=m:i={id}:x={x}:y={footer_y}:o=1;{URI_MIME}")).as_bytes());
    await_frame(tui, since, &format!("t=m:i={id}:o=0"));
    let since = tui.output().len();
    tui.send(osc(&format!("t=m:i={id}:x={x}:y={y}:o=1;{URI_MIME}")).as_bytes());
    await_frame(tui, since, &format!("t=m:i={id}:o=1;{URI_MIME}"));
    tui.wait_for("copy destination and names/bytes disclosure", WAIT, |t| {
        hover_cue(t, host, cols, recipient)
    });
    assert!(
        frame(tui, since, |body| body.starts_with(&format!("t=r:i={id}"))).is_none(),
        "hover requested bytes before drop"
    );
    // The final MIME order, not the hover's order, controls subsequent requests.
    let since = tui.output().len();
    tui.send(
        osc(&format!(
            "t=M:i={id}:x={x}:y={y}:o=1;text/plain image/png {URI_MIME}"
        ))
        .as_bytes(),
    );
    await_frame(tui, since, &format!("t=r:i={id}:x=3"));
    show(tui, "Copying files");
    assert!(tui.shown("Esc cancel copy"), "{}", tui.screen());
    assert!(!tui.shown("Enter send"));
    tui.wait_for(
        "dashboard shows sole import without a guessed percentage",
        WAIT,
        |t| {
            t.output_contains(
                b"\x1b]7501;state=working:id=demi:app=demi:msg=Q29weWluZyBmaWxlcw==\x1b\\",
            )
        },
    );
}

// The test crate needn't depend on a clipboard/terminal library to play fixture
// bytes. OSC 72 allows unpadded standard Base64 in a data frame.
pub(super) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::new();
    for chunk in bytes.chunks(3) {
        let [a, b, c] = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let indexes = [
            a >> 2,
            (a & 3) << 4 | b >> 4,
            (b & 15) << 2 | c >> 6,
            c & 63,
        ];
        encoded.extend(
            indexes[..chunk.len() + 1]
                .iter()
                .map(|&i| ALPHABET[usize::from(i)] as char),
        );
    }
    encoded
}

fn uri_offer(tui: &mut TuiPty, id: u32, source: &Path, bytes_offered: bool) {
    let x = if bytes_offered { ":X=1" } else { "" };
    let header = format!("t=r:i={id}:x=3{x}");
    let uri = format!("# fixture\r\nfile://{}\r\n", source.display());
    tui.send(
        format!(
            "{}{}",
            osc(&format!("{header};{}", base64(uri.as_bytes()))),
            osc(&header)
        )
        .as_bytes(),
    );
}

fn file_data(id: u32) -> String {
    osc(&format!("t=r:i={id}:x=3:y=1;{}", base64(WIRE_BYTES)))
}

fn file_chunk(tui: &mut TuiPty, id: u32) {
    tui.send(file_data(id).as_bytes());
}

fn cached_payloads(root: &Path) -> Vec<PathBuf> {
    let entries = match root.read_dir() {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("read import cache {root:?}: {error}"),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            files.extend(cached_payloads(&entry.path()));
        } else if entry.file_name() != ".demi-cache-generation" {
            // The directory identity marker is metadata, not an imported file.
            files.push(entry.path());
        }
    }
    files
}

fn prompts(world: &World, id: &str) -> Vec<String> {
    let path = world.agent_dir(id).join("events.1.log");
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {path:?}: {err}"))
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\t');
            if parts.nth(1)? != "i" {
                return None;
            }
            let input: Value = serde_json::from_str(parts.nth(1)?).unwrap();
            matches!(
                input["type"].as_str(),
                Some("prompt" | "steer" | "follow_up")
            )
            .then(|| input["message"].as_str().unwrap().to_owned())
        })
        .collect()
}

fn hostname(world: &World) -> String {
    let result = world.cmd("hostname").output().expect("test host name");
    assert!(result.status.success());
    String::from_utf8(result.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

fn hover_cue(tui: &TuiPty, host: &str, cols: u16, recipient: &str) -> bool {
    let prefix = format!("Copy to {recipient}@");
    // The rule reserves one cell on either side of the cue. If the short
    // disclosure leaves room for the full host, require it verbatim.
    let fits = prefix.width() + host.width() + " · names+bytes".width() + 2 <= usize::from(cols);
    tui.screen_rows().iter().any(|row| {
        let Some((_, cue)) = row.split_once(&prefix) else {
            return false;
        };
        let Some((shown_host, disclosure)) = cue.split_once(" · ") else {
            return false;
        };
        (disclosure.starts_with("names+bytes") || disclosure.starts_with("names + contents"))
            && (shown_host == host
                || (!fits
                    && shown_host.split_once('…').is_some_and(|(head, tail)| {
                        !head.is_empty()
                            && !tail.is_empty()
                            && host.starts_with(head)
                            && host.ends_with(tail)
                    })))
    })
}

fn attachment_journey(rows: u16, cols: u16, ssh: bool) {
    let mut fixture = Fixture::open(
        rows,
        cols,
        if ssh { Terminal::Ssh } else { Terminal::Local },
    );
    let source = fixture
        .world
        .path(if ssh { "absent/drop.bin" } else { FILENAME });
    if !ssh {
        fs::write(&source, SOURCE_BYTES).unwrap();
    }
    let host = hostname(&fixture.world);
    let id = arm(&mut fixture.tui, 0);
    start_drop(&mut fixture.tui, id, &host, cols);
    fixture.assert_no_send();
    assert!(cached_payloads(&fixture.import_root()).is_empty());
    let since = fixture.tui.output().len();
    uri_offer(&mut fixture.tui, id, &source, true);
    await_frame(&mut fixture.tui, since, &format!("t=r:i={id}:x=3:y=1"));
    file_chunk(&mut fixture.tui, id);
    show(
        &mut fixture.tui,
        &format!("Copying files · {} B", WIRE_BYTES.len()),
    );
    fixture.tui.key(b"\r");
    show(&mut fixture.tui, "not sent");
    fixture.assert_no_send();
    assert!(composer(&fixture.tui, DRAFT).is_some());
    assert!(!fixture.tui.output_contains(b"\x1b]7501;state=done"));
    fixture
        .tui
        .send(osc(&format!("t=r:i={id}:x=3:y=1")).as_bytes());
    let committed = await_frame(&mut fixture.tui, since, &format!("t=r:i={id}:o=1"));
    await_frame(&mut fixture.tui, committed, &format!("t=A:i={id}"));
    fixture.tui.wait_for(
        "one attached file with its name and removal hint",
        WAIT,
        |t| {
            t.screen_rows().iter().any(|row| {
                row.contains("1 file") && row.contains("Alt+d") && row.contains(FILENAME)
            })
        },
    );
    assert!(addressed(&fixture.tui, WORKER));
    assert!(fixture.tui.footer().contains("Enter send"));
    assert!(!fixture.tui.shown("not sent"));
    fixture
        .tui
        .wait_for("only committed cache import is Done", WAIT, |t| {
            t.output_contains(b"\x1b]7501;state=done:id=demi:app=demi\x1b\\")
        });
    let root = fixture.import_root();
    let files = cached_payloads(&root);
    assert_eq!(files.len(), 1, "exactly one completed copy: {files:?}");
    let copy = &files[0];
    assert!(
        copy.starts_with(root.join(&fixture.worker)),
        "wrong worker cache: {copy:?}"
    );
    assert_eq!(fs::read(copy).unwrap(), WIRE_BYTES);
    if ssh {
        assert!(
            !source.exists(),
            "SSH source must not exist on the daemon host"
        );
    } else {
        assert_eq!(fs::read(source).unwrap(), SOURCE_BYTES);
    }
    // Leave an observable edit after the receipt, so the exact sent text must
    // come from Enter on the updated draft, not from the completed drop.
    fixture.tui.key(b" now");
    fixture
        .tui
        .wait_for("edited text remains in Insert", WAIT, |t| {
            composer(t, EDITED).is_some()
        });
    fixture.send(EDITED, Some(copy));
}

#[test]
fn live_handback_never_turns_a_private_drop_into_a_shared_prompt() {
    for committed in [false, true] {
        let mut fixture = Fixture::open(28, 54, Terminal::Ssh);
        let host = hostname(&fixture.world);
        let id = arm(&mut fixture.tui, 0);
        start_drop(&mut fixture.tui, id, &host, 54);
        let since = fixture.tui.output().len();
        uri_offer(
            &mut fixture.tui,
            id,
            &fixture.world.path("absent/drop.bin"),
            true,
        );
        await_frame(&mut fixture.tui, since, &format!("t=r:i={id}:x=3:y=1"));
        file_chunk(&mut fixture.tui, id);
        show(&mut fixture.tui, "Copying files");
        let eof = osc(&format!("t=r:i={id}:x=3:y=1"));
        if committed {
            fixture.tui.send(eof.as_bytes());
            await_frame(&mut fixture.tui, since, &format!("t=r:i={id}:o=1"));
            show(&mut fixture.tui, "Alt+d");
        }
        let [director, lead, _] = &fixture.competitors;
        let handback = fixture.world.client().ok(
            "project.handbackLive",
            json!({"directorId":director,"leadId":lead,"expectedRevision":1,
                "operationId":"01M9TH7A28JVDZ30P89K9R0072"}),
        );
        assert_eq!(handback["disposition"]["status"], "applied");
        show(&mut fixture.tui, "Shared reply");
        if committed {
            fixture.tui.key(b"\r");
            show(
                &mut fixture.tui,
                "Attachment audience changed · Alt+d remove",
            );
            assert!(!fixture.tui.footer().contains("Enter send"));
            // Owner can explicitly drop the now-unusable reference, not the text.
            fixture.tui.key(b"\x1b[100;3u");
            show(&mut fixture.tui, "Attachment removed from draft");
            assert_eq!(cached_payloads(&fixture.import_root()).len(), 1);
        } else {
            await_frame(&mut fixture.tui, since, &format!("t=r:i={id}:o=0"));
            fixture.tui.key(eof.as_bytes());
            assert!(wait(|| cached_payloads(&fixture.import_root()).is_empty()));
        }
        assert!(!fixture.tui.shown("Alt+d"));
        assert!(composer(&fixture.tui, DRAFT).is_some());
        fixture.assert_no_send();
        fixture.tui.quit();
    }
}

#[test]
fn local_drop_copies_terminal_bytes_but_waits_for_enter() {
    attachment_journey(24, 120, false);
}

#[test]
fn ssh_drop_copies_terminal_bytes_without_a_server_path() {
    attachment_journey(28, 54, true);
}

#[test]
fn prior_send_check_and_later_drop_failure_do_not_hide_attachments() {
    let mut fixture = Fixture::open(22, 40, Terminal::Local);
    let source = fixture.world.path(FILENAME);
    let host = hostname(&fixture.world);
    fixture.world.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":DRAFT,"streamingBehavior":"steer"},
            "emit":[{"reply":{"success":false,"error":"currently compacting"}}]
        })],
    );
    let tui = &mut fixture.tui;
    tui.key(b"\r");
    show(tui, "Check: send to Ink");
    let edited = tui.output().len();
    // A real edit disarms the ordinary draft's exact retry guard, but
    // deliberately leaves its Check reminder for the owner.
    tui.key(b"!\x7f");
    let id = arm(tui, edited);
    start_drop(tui, id, &host, 40);
    assert!(tui.shown("Check: send to Ink"));
    let since = tui.output().len();
    uri_offer(tui, id, &source, true);
    await_frame(tui, since, &format!("t=r:i={id}:x=3:y=1"));
    file_chunk(tui, id);
    tui.send(osc(&format!("t=r:i={id}:x=3:y=1")).as_bytes());
    let committed = await_frame(tui, since, &format!("t=r:i={id}:o=1"));
    let chip = "1 file · Alt+d remove · drop.bin";
    show(tui, chip);
    assert!(tui.shown("Check: send to Ink"));

    let next = arm(tui, committed);
    start_drop(tui, next, &host, 40);
    assert!(tui.shown(chip));
    uri_offer(tui, next, &source, false);
    show(tui, "Paths only · no files copied");
    assert!(tui.shown(chip) && tui.shown("Check: send to Ink"));
    assert!(composer(tui, DRAFT).is_some());
    tui.key(b"\x1b[100;3u");
    show(tui, "Attachment removed from draft");
    assert!(!tui.shown(chip));
    assert!(tui.shown("Check: send to Ink"));
    assert_eq!(prompts(&fixture.world, &fixture.worker), [DRAFT]);
    tui.quit();
}

#[test]
fn tight_composer_refuses_path_only_and_cancels_an_unfinished_copy() {
    let mut fixture = Fixture::open(22, 40, Terminal::Local);
    let source = fixture.world.path(FILENAME);
    fs::write(&source, SOURCE_BYTES).unwrap();
    let host = hostname(&fixture.world);
    let id = arm(&mut fixture.tui, 0);
    start_drop(&mut fixture.tui, id, &host, 40);
    let refused = fixture.tui.output().len();
    uri_offer(&mut fixture.tui, id, &source, false);
    let failed = await_frame(&mut fixture.tui, refused, &format!("t=r:i={id}:o=0"));
    await_frame(&mut fixture.tui, failed, &format!("t=A:i={id}"));
    show(&mut fixture.tui, "Paths only · no files copied");
    assert!(
        frame(&fixture.tui, refused, |body| body
            == format!("t=r:i={id}:x=3:y=1"))
        .is_none()
    );
    assert!(cached_payloads(&fixture.import_root()).is_empty());
    assert!(!fixture.tui.shown("Alt+d"));
    fixture.assert_no_send();

    let next = arm(&mut fixture.tui, refused);
    assert_ne!(id, next);
    start_drop(&mut fixture.tui, next, &host, 40);
    let since = fixture.tui.output().len();
    uri_offer(&mut fixture.tui, next, &source, true);
    await_frame(&mut fixture.tui, since, &format!("t=r:i={next}:x=3:y=1"));
    file_chunk(&mut fixture.tui, next);
    // Leave Insert before EOF, then deliver the old EOF after the new arm.
    fixture.tui.key(ESC);
    let canceled = await_frame(&mut fixture.tui, since, &format!("t=r:i={next}:o=0"));
    await_frame(&mut fixture.tui, canceled, &format!("t=A:i={next}"));
    show(&mut fixture.tui, "Copy canceled");
    let reentered = fixture.tui.output().len();
    fixture.tui.key(b"i");
    assert_ne!(next, arm(&mut fixture.tui, reentered));
    fixture
        .tui
        .key(osc(&format!("t=r:i={next}:x=3:y=1")).as_bytes());
    assert!(
        composer(&fixture.tui, DRAFT).is_some(),
        "cancellation lost the draft:\n{}",
        fixture.tui.screen()
    );
    assert!(cached_payloads(&fixture.import_root()).is_empty());
    assert!(!fixture.tui.shown("Alt+d"));
    fixture.send(DRAFT, None);
}

fn png_chip(tui: &TuiPty) -> bool {
    tui.screen_rows().iter().any(|row| {
        row.contains("1 file")
            && row.contains("Alt+d")
            && row.contains("12×7")
            // A 40-column rule has room for the preview but not its full label.
            && (row.width() == 40 || row.contains("paste.png"))
    })
}

fn clipboard_read(tui: &TuiPty, since: usize) -> Option<String> {
    osc_frame(tui, since, "\x1b]5522;", |body| {
        body.starts_with("type=read:")
    })
}

const MIME_PNG: &str = "aW1hZ2UvcG5n";

fn offer_png(tui: &mut TuiPty) {
    offer_mime(tui, MIME_PNG);
}

fn offer_mime(tui: &mut TuiPty, mime: &str) {
    tui.send(
        format!(
            concat!(
                "\x1b]5522;type=read:status=OK:pw=dGVzdA==\x1b\\",
                "\x1b]5522;type=read:status=DATA:mime=Lg==:pw=dGVzdA==;{mime}\x1b\\",
                "\x1b]5522;type=read:status=DONE:pw=dGVzdA==\x1b\\",
            ),
            mime = mime
        )
        .as_bytes(),
    );
}

// Leave the read outstanding until the caller sends this exact reply.
fn begin_png(tui: &mut TuiPty, since: usize) -> String {
    clipboard_reply(tui, since, MIME_PNG, PNG).concat()
}

fn clipboard_reply(tui: &mut TuiPty, since: usize, mime: &str, payload: &str) -> [String; 3] {
    const READ_GRANT: &str = "type=read:pw=dGVzdA==:name=UGFzdGUgZXZlbnQ=:id=";
    tui.wait_for("clipboard events enabled in Insert", WAIT, |t| {
        t.output_contains(b"\x1b[?5522h")
    });
    assert!(
        clipboard_read(tui, since).is_none(),
        "read without a paste event"
    );
    offer_mime(tui, mime);
    tui.wait_for("paste grant redeemed once", WAIT, |t| {
        clipboard_read(t, since).is_some()
    });
    let request = clipboard_read(tui, since).unwrap();
    let (metadata, requested) = request.split_once(';').expect("single MIME request");
    assert_eq!(requested, mime);
    let id = metadata
        .strip_prefix(READ_GRANT)
        .expect("scoped read with one-use grant");
    assert!(!id.is_empty());
    [
        format!("\x1b]5522;type=read:status=OK:id={id}\x1b\\"),
        format!("\x1b]5522;type=read:status=DATA:mime={mime}:id={id};{payload}\x1b\\"),
        format!("\x1b]5522;type=read:status=DONE:id={id}\x1b\\"),
    ]
}

fn paste_png(tui: &mut TuiPty, draft: &str) {
    let answer = begin_png(tui, 0);
    tui.send(answer.as_bytes());
    tui.wait_for("PNG attachment label and bounded preview", WAIT, |t| {
        png_chip(t) && composer(t, draft).is_some()
    });
}

#[test]
fn clipboard_png_is_a_removable_attachment_not_an_instruction() {
    let mut fixture = Fixture::open(24, 120, Terminal::Clipboard);
    paste_png(&mut fixture.tui, DRAFT);
    fixture.assert_no_send();
    let root = fixture.import_root();
    let files = cached_payloads(&root);
    let [copy] = files.as_slice() else {
        panic!("expected one PNG: {files:?}");
    };
    assert!(copy.starts_with(root.join(&fixture.worker)));
    assert_eq!(base64(&fs::read(copy).unwrap()), PNG.trim_end_matches('='));

    fixture.tui.key(b"\x1b[100;3u"); // Alt+d removes only the draft reference.
    fixture.tui.wait_for(
        "remove image without editing the original draft",
        WAIT,
        |t| {
            t.shown("Attachment removed from draft")
                && !t.shown("paste.png")
                && composer(t, DRAFT).is_some()
        },
    );
    fixture.send(DRAFT, None);
}
