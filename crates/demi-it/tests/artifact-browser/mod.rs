use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::json;

use super::{Shelf, World, fs, launch, list, publish, record_stage_on_launch, review};
use crate::common::{self, Client};

const KEY: &str = "browser-journey";
const MARKDOWN_KEY: &str = "markdown-large-index";
const MARKDOWN_ENTRY: &str = "large.md";
const FEEDBACK_KEY: &str = "browser-feedback";
const FEEDBACK_ENTRY: &str = "notes.md";
const FEEDBACK_QUOTE: &str = "Ship today.";
const FEEDBACK_REQUEST: &str = "Name the approving owner.";
const FILES: &[&str] = &[
    "pages/review.html",
    "pages/linked.html",
    "media/chart.png",
    "media/review.css",
];

fn chromium_path() -> PathBuf {
    let chromium = PathBuf::from(
        std::env::var_os("DEMI_TEST_CHROMIUM")
            .expect("set DEMI_TEST_CHROMIUM to an absolute, cached chrome-headless-shell path"),
    );
    assert!(chromium.is_absolute() && chromium.is_file());
    assert_eq!(chromium.file_name().unwrap(), "chrome-headless-shell");
    chromium
}

fn browser_command(
    world: &World,
    chromium: &Path,
    browser_dir: &Path,
    phase: &str,
    url: &str,
    adapter_port: &str,
    expected_creator: Option<&str>,
) -> Command {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/artifact-browser/journey.cjs");
    let mut command = world.cmd("node");
    command
        .env("XDG_CACHE_HOME", browser_dir.join("cache"))
        .env("XDG_RUNTIME_DIR", browser_dir)
        .env("TMPDIR", browser_dir)
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=./no-session-bus")
        .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=./no-system-bus")
        .args([
            script.as_os_str(),
            chromium.as_os_str(),
            browser_dir.as_os_str(),
        ])
        .args([phase, url, adapter_port]);
    if let Some(creator) = expected_creator {
        command.arg(creator);
    }
    command
}

fn run_browser(
    world: &World,
    chromium: &Path,
    browser_dir: &Path,
    phase: &str,
    url: &str,
    adapter_port: &str,
    expected_creator: Option<&str>,
) {
    let out = browser_command(
        world,
        chromium,
        browser_dir,
        phase,
        url,
        adapter_port,
        expected_creator,
    )
    .output()
    .expect("run the dependency-free browser test with Node");
    assert!(
        out.status.success(),
        "browser phase {phase}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    print!("{}", String::from_utf8_lossy(&out.stdout));
}

fn fixture(inputs: &Path, updated: bool) {
    let status = if updated { "updated" } else { "sample" };
    fs::write(
        inputs.join(FILES[0]),
        format!(
            r##"<!doctype html><html><head><title>Browser fixture</title>
<link rel="stylesheet" href="../media/review.css"></head><body>
<section><h1>Deployment review</h1>
<p id="opening">A plain sample sentence for selecting words.</p></section>
<p id="reference-decoy">🧪 exact threshold or exact threshold?</p>
<figure><img src="../media/chart.png" alt="Deployment chart"><figcaption><p>Deployment chart</p></figcaption></figure>
<p><a href="linked.html">Linked appendix</a> · <a href="#later">Jump to later heading</a></p>
<div class="spacer" role="presentation"></div>
<h2 id="later">Later heading</h2><p>The {status} acceptance criteria belong here.</p>
<p id="reference">🧪 exact threshold or exact threshold?</p>
<script>document.body.dataset.authorScriptRan = 'yes'</script>
</body></html>"##,
        ),
    )
    .unwrap();
}

pub(super) fn journey() {
    let chromium = chromium_path();
    let mut world = World::socket_only();
    record_stage_on_launch(&mut world);
    let shelf = Shelf::ephemeral();
    shelf.config(&world);
    world.start_daemon(&[]);
    assert_eq!(
        list(&world, None)["status"],
        "ready",
        "{}",
        world.daemon_logs()
    );
    let (id, stage) = launch(&world, "browser-reporter", None);
    let inputs = stage.join(KEY);
    fs::create_dir_all(inputs.join("pages")).unwrap();
    fs::create_dir_all(inputs.join("media")).unwrap();
    fixture(&inputs, false);
    fs::write(inputs.join(FILES[1]), "<h1>Passive appendix</h1>").unwrap();
    fs::write(inputs.join(FILES[2]), include_bytes!("chart.png")).unwrap();
    fs::write(
        inputs.join(FILES[3]),
        "p { color: rgb(24, 49, 84); }\n\
         .spacer { height: 1400px; }\n\
         #opening[style] { display: none; }\n\
         #opening { outline: none !important; }",
    )
    .unwrap();
    let first = publish(&world, &id, KEY, "Deployment review", FILES);
    let url = first["receipt"]["url"].as_str().unwrap();
    assert!(shelf.path(url).starts_with("/r/"));
    let browser_dir = world.path("browser");
    fs::create_dir(&browser_dir).unwrap();
    // Keep one browser-only hostname and port across desktop and phone so the
    // phones see the desktop's IndexedDB. The native run uses direct loopback
    // and a different profile. Headless Chromium uses an in-memory clipboard.
    let adapter_port = Shelf::ephemeral().0.port().to_string();
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "desktop",
        url,
        &adapter_port,
        None,
    );
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "current-phone",
        url,
        &adapter_port,
        None,
    );
    fixture(&inputs, true);
    let second = review::request_and_revise(
        &world,
        &shelf,
        &first["receipt"],
        "Deployment review",
        "Deployment review, revised",
        FILES,
    );
    assert_eq!(second["created"], false);
    assert_eq!(second["receipt"]["url"], url);
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "phone",
        url,
        &adapter_port,
        None,
    );
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "native",
        url,
        &adapter_port,
        None,
    );
    world.check_script_exit("browser-reporter");
    world.stop_daemon();
}

fn received_feedback(client: &mut Client, creator: &str, input: &str) -> bool {
    client.transcript(creator)["entries"]
        .as_array()
        .expect("publisher transcript entries")
        .iter()
        .any(|entry| {
            entry["update"]["sessionUpdate"] == "user_message_chunk"
                && entry["update"]["content"]["text"] == input
        })
}

pub(super) fn markdown_journey() {
    let chromium = chromium_path();
    let mut world = World::socket_only();
    record_stage_on_launch(&mut world);
    let shelf = Shelf::ephemeral();
    shelf.config(&world);
    world.start_daemon(&[]);
    assert_eq!(
        list(&world, None)["status"],
        "ready",
        "{}",
        world.daemon_logs()
    );
    let (id, stage) = launch(&world, "markdown-reporter", None);
    let inputs = stage.join(MARKDOWN_KEY);
    fs::create_dir_all(&inputs).unwrap();
    let prose = r#"This realistic synthetic Markdown paragraph stresses a long manifest with 1349–1408, "quotes" & café. "#.repeat(14);
    let paragraphs = (0..160)
        .map(|line| {
            if line == 0 {
                format!(
                    "This first paragraph contains the exact browser-local evidence phrase. {prose}"
                )
            } else {
                format!("Checkpoint {line:04}: {prose}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    fs::write(
        inputs.join(MARKDOWN_ENTRY),
        format!("# Large manifest review\n\n{paragraphs}\n"),
    )
    .unwrap();
    let published = publish(
        &world,
        &id,
        MARKDOWN_KEY,
        "Large Markdown review",
        &[MARKDOWN_ENTRY],
    );
    let url = published["receipt"]["url"].as_str().unwrap();
    assert!(shelf.path(url).starts_with("/r/"));
    // Serve the stored edition with a fresh frame; don't regenerate the projection.
    world.check_script_exit("markdown-reporter");
    world.restart();

    let browser_dir = world.path("browser");
    fs::create_dir(&browser_dir).unwrap();
    let adapter_port = Shelf::ephemeral().0.port().to_string();
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "markdown",
        url,
        &adapter_port,
        None,
    );
    world.stop_daemon();
}

fn reload_fixture(markdown: bool, updated: bool) -> String {
    let heading = |level, text| {
        if markdown {
            format!("{} {text}\n\n", "#".repeat(level))
        } else {
            format!("<h{level}>{text}</h{level}>\n")
        }
    };
    let paragraph = |text| {
        if markdown {
            format!("{text}\n\n")
        } else {
            format!("<p>{text}</p>\n")
        }
    };
    let mut body = heading(1, "Threshold review");
    if updated {
        body.push_str(&paragraph("New opening paragraph."));
    }
    let ambiguous = "This exact block is ambiguous.";
    for text in [
        "A previously submitted block.",
        "🧪 same snippet or same snippet!",
        "🧪 same snippet or same snippet?",
        "Keep this whole block.",
        ambiguous,
        if updated {
            "The threshold is twenty."
        } else {
            "The threshold was ten."
        },
    ] {
        body.push_str(&paragraph(text));
    }
    if updated {
        body.push_str(&heading(2, "Another heading"));
        body.push_str(&paragraph(ambiguous));
    }
    body
}

pub(super) fn reload_journey() {
    let chromium = chromium_path();
    let mut world = World::socket_only();
    record_stage_on_launch(&mut world);
    let shelf = Shelf::ephemeral();
    shelf.config(&world);
    world.start_daemon(&[]);
    assert_eq!(
        list(&world, None)["status"],
        "ready",
        "{}",
        world.daemon_logs()
    );
    let mut owner = world.client();
    for (phase, entry) in [("reload-md", "review.md"), ("reload-html", "review.html")] {
        let (id, stage) = launch(&world, phase, None);
        let inputs = stage.join(phase);
        fs::create_dir_all(&inputs).unwrap();
        let staged = inputs.join(entry);
        let markdown = entry.ends_with(".md");
        fs::write(&staged, reload_fixture(markdown, false)).unwrap();
        let first = publish(&world, &id, phase, "Reload review", &[entry]);
        let url = first["receipt"]["url"].as_str().unwrap();
        assert!(shelf.path(url).starts_with("/r/"));
        owner.ok("agents.stop", json!({"id":id,"mode":"kill"}));
        owner.until(&id, "stopped", |row| row["lifecycle"]["state"] == "stopped");

        let browser_dir = world.path(phase);
        fs::create_dir(&browser_dir).unwrap();
        let adapter_port = Shelf::ephemeral().0.port().to_string();
        // An end-of-file without the acknowledgement makes Node fail and
        // close Chromium even if a publication assertion unwinds here.
        let mut child = browser_command(
            &world,
            &chromium,
            &browser_dir,
            phase,
            url,
            &adapter_port,
            None,
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let ready = line == "ready to republish\n";
        let mut gate = child.stdin.take().unwrap();
        if ready {
            fs::write(&staged, reload_fixture(markdown, true)).unwrap();
            owner.ok("agents.resume", json!({"id":id}));
            owner.idle(&id);
            let second = review::request_and_revise(
                &world,
                &shelf,
                &first["receipt"],
                "Threshold review",
                "Reload review, revised",
                &[entry],
            );
            assert_eq!(second["created"], false);
            assert_eq!(second["receipt"]["url"], url);
            owner.ok("agents.stop", json!({"id":id,"mode":"park"}));
            world.assert_script_exit(&id, 2);
            // A parked writer is eligible to wake for new input; make it
            // explicitly stopped so the post-reload comments remain held.
            owner.ok("agents.stop", json!({"id":id,"mode":"kill"}));
            owner.until(&id, "stopped", |row| row["lifecycle"]["state"] == "stopped");
            let _ = gate.write_all(b"reload\n");
        }
        drop(gate);
        let out = child.wait_with_output().unwrap();
        stdout.read_to_string(&mut line).unwrap();
        assert!(
            ready && out.status.success(),
            "browser phase {phase}: {line}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        print!("{line}");
        assert!(!world.agent_dir(&id).join("events.3.log").exists());
    }
    world.stop_daemon();
}

pub(super) fn feedback_journey() {
    let chromium = chromium_path();
    let mut world = World::socket_only();
    record_stage_on_launch(&mut world);
    let shelf = Shelf::ephemeral();
    shelf.config(&world);
    world.start_daemon(&[]);
    assert_eq!(
        list(&world, None)["status"],
        "ready",
        "{}",
        world.daemon_logs()
    );

    let mut owner = world.client();
    let director = common::ensure_director(&mut owner);
    let lead_name = "Atlas";
    let lead = world.agent_client(&director).id(
        "agents.spawn",
        json!({"role":"worker", "name":lead_name, "cwd":world.path("work")}),
    );
    let row = world.idle(lead_name);
    assert_eq!(row["id"], lead);
    assert_eq!(row["parentId"], director);
    let authority = owner.ok("project.authority", json!({"leadId":lead}));
    assert_eq!(authority["authority"]["handler"], "director");

    let stage =
        PathBuf::from(fs::read_to_string(world.path(&format!("home/stage-{lead}"))).unwrap());
    assert!(stage.is_absolute() && stage.is_dir());
    let inputs = stage.join(FEEDBACK_KEY);
    fs::create_dir_all(&inputs).unwrap();
    fs::write(inputs.join(FEEDBACK_ENTRY), format!("{FEEDBACK_QUOTE}\n")).unwrap();
    let published = publish(
        &world,
        &lead,
        FEEDBACK_KEY,
        "Browser feedback review",
        &[FEEDBACK_ENTRY],
    );
    let receipt = &published["receipt"];
    assert_eq!(receipt["creator"], lead);
    assert_eq!(receipt["key"], FEEDBACK_KEY);
    let url = receipt["url"].as_str().unwrap();
    assert!(shelf.path(url).starts_with("/r/"));

    // Match the browser's actual rendered selection anchor and JSON body.
    let payload = json!({"notes":[{
        "number":1,
        "anchor":{
            "page":FEEDBACK_ENTRY,
            "edition":"1",
            "node":1,
            "kind":"selection",
            "label":"Selection in Paragraph 1",
            "quote":FEEDBACK_QUOTE,
            "source":"rendered",
            "context":FEEDBACK_QUOTE,
            "start":0,
            "end":FEEDBACK_QUOTE.len()
        },
        "request":FEEDBACK_REQUEST
    }]});
    let input = review::browser_input(FEEDBACK_KEY, 1, &payload);

    owner.ok("agents.stop", json!({"id":lead,"mode":"kill"}));
    owner.until(&lead, "stopped", |row| {
        row["lifecycle"]["state"] == "stopped"
    });

    let browser_dir = world.path("browser");
    fs::create_dir(&browser_dir).unwrap();
    let adapter_port = Shelf::ephemeral().0.port().to_string();
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "feedback-held",
        url,
        &adapter_port,
        Some(&lead),
    );
    assert!(!received_feedback(&mut owner, &lead, &input));
    assert!(!received_feedback(&mut owner, &director, &input));

    let scripted =
        review::ScriptedRevision::expect(&world, "worker", &input, "Synthetic feedback received.");
    // Normal project result delivery is not a copy of the review prompt.
    let result = format!(
        "<agent-result id=\"{lead}\" name=\"{lead_name}\" turn=\"1\" status=\"done\">\nSynthetic feedback received.\n</agent-result>"
    );
    let mut report = common::pi_text_exchange(&result, "Result acknowledged.");
    report["expect"]["streamingBehavior"] = json!("followUp");
    world.expect_case("director", vec![report]);
    owner.ok("agents.resume", json!({"id":lead}));
    owner.idle(&lead);
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "feedback-retry",
        url,
        &adapter_port,
        Some(&lead),
    );
    scripted.start(&world, &mut owner, &lead);
    fs::write(inputs.join(FEEDBACK_ENTRY), "Ship after Ada approves.\n").unwrap();
    let revised = world.agent_client(&lead).ok(
        "artifacts.publish",
        scripted.params(
            FEEDBACK_KEY,
            "Browser feedback review, revised",
            &[FEEDBACK_ENTRY],
        ),
    );
    assert_eq!(revised["receipt"]["url"], url);
    assert!(
        shelf
            .get(shelf.path(url), 200)
            .contains("Ship after Ada approves.")
    );
    scripted.finish();
    owner.idle(&lead);
    assert!(!received_feedback(&mut owner, &director, &input));
    assert_eq!(
        owner.ok("project.authority", json!({"leadId":lead})),
        authority
    );
    owner.ok("agents.stop", json!({"id":lead,"mode":"park"}));
    world.assert_script_exit(&lead, 2);
    world.stop_daemon();
}
