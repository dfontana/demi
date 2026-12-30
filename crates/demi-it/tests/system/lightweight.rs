//! Real daemon, disposable jj stores and scripted Pi. These tests exercise
//! the wire boundary, not tool execution by a real Pi/provider.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Barrier;

use demi_protocol::daemon::method::*;
use demi_protocol::env::PROJECT_REPOSITORY;
use demi_protocol::envelope::format_agent_message;
use demi_protocol::ids::AgentId;
use serde_json::{Value, json};

use crate::common::{
    BIN, Client, PiGate, WAIT, World, ensure_director, pi_model_telemetry, pi_text_exchange, sql,
    wait,
};
use crate::pty::TuiPty;

const MCP_SNAPSHOT: &str = "PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT";

/// Capture the actual guarded process's entry cwd and argv before the peer
/// reads any prompt. For a JJ cwd, also witness the parent commit at entry.
/// The wrapper uses no owner profile and then execs the standard strict peer.
const CAPTURE: &str = r#"
import json, os, pathlib, subprocess, sys
root = pathlib.Path(os.environ['DEMI_TEST_SCRIPTS'])
agent = os.environ['DEMI_AGENT_ID']
state = pathlib.Path(os.environ['XDG_STATE_HOME']) / 'demi' / 'agents' / agent
generation = (state / 'writer.may-start').read_text().strip()
path = root / (agent + '.' + generation + '.json')
argv = sys.argv[2:]
cwd = pathlib.Path.cwd()
base = None
if (cwd / '.jj').is_dir():
    base = subprocess.check_output([
        'jj', '--config=snapshot.auto-update-stale=false', '--ignore-working-copy',
        'log', '--no-graph', '-r', '@-', '-T', 'commit_id'
    ], text=True).strip()
raw = os.environ.get('DEMI_PROJECT_MCP')
temp = path.with_suffix('.tmp')
temp.write_text(json.dumps(dict(cwd=str(cwd), argv=argv, base=base,
    marker=os.environ.get('DEMI_LIGHTWEIGHT_LEAD'), parent=os.environ.get('DEMI_PARENT_ID'),
    repository=os.environ.get('DEMI_PROJECT_REPOSITORY'),
    panel_launch=os.environ.get('DEMI_PANEL_LAUNCH'),
    project_mcp=json.loads(raw) if raw else None,
    mcp_snapshot=os.environ.get('PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT'))))
temp.rename(path)
if raw and os.environ.get('DEMI_PANEL_LAUNCH'):
    import hashlib
    digest = hashlib.sha256(raw.encode()).hexdigest()
    if (root / 'wrong-mcp').exists():
        digest = '0' * 64
    status = dict(launch=int(os.environ['DEMI_PANEL_LAUNCH']), digest=digest)
    print(json.dumps(dict(type='extension_ui_request', method='setStatus',
        statusKey='demi.projectMcp.v1', statusText=json.dumps(status))), flush=True)
os.execv(sys.argv[1], [sys.argv[1], 'scripted-pi', *argv])
"#;

fn world(config: &str) -> World {
    world_with_mcp("[\"fixture-only\"]", config)
}

fn world_with_mcp(mcp: &str, config: &str) -> World {
    let mut world = World::socket_only();
    world.config(format!(
        "[defaults]\ntools = [\"read\", \"edit\", \"write\", \"bash\"]\nmcp = {mcp}\n{config}"
    ));
    let wrapper = world.path("capture.py");
    fs::write(&wrapper, CAPTURE).unwrap();
    world.extra_env.extend([
        (
            "DEMI_PI_COMMAND".into(),
            json!(["python3", wrapper, BIN]).to_string(),
        ),
        // Stale role metadata must not restrict the regular worker launch.
        ("DEMI_LIGHTWEIGHT_LEAD".into(), "1".into()),
        (PROJECT_REPOSITORY.into(), "inherited-value".into()),
        (MCP_SNAPSHOT.into(), "inherited-value".into()),
    ]);
    world.start_daemon(&[]);
    world
}

fn launch_receipt(world: &World, id: &str, generation: u32) -> PathBuf {
    world.path(&format!("{id}.headless-{generation}.json"))
}

fn launch(world: &World, id: &str, generation: u32) -> Value {
    let path = launch_receipt(world, id, generation);
    assert!(wait(|| path.is_file()), "missing launch receipt {path:?}");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn arg(launch: &Value, flag: &str) -> Option<String> {
    launch["argv"]
        .as_array()
        .unwrap()
        .windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str().unwrap().to_owned())
}

fn tools(launch: &Value) -> BTreeSet<String> {
    arg(launch, "--tools")
        .expect("fixture configured an explicit tool list")
        .split(',')
        .map(str::to_owned)
        .collect()
}

fn assert_workspace_free(launch: &Value, director: &str) {
    assert!(
        launch["marker"].is_null() || launch["marker"] == "",
        "{launch}"
    );
    assert_eq!(launch["parent"], director);
    assert!(launch["base"].is_null(), "not a repo launch: {launch}");
    let enabled = tools(launch);
    for tool in [
        "agents", "read", "edit", "write", "bash", "dispatch", "result", "send", "wait",
    ] {
        assert!(enabled.contains(tool), "missing {tool}: {launch}");
    }
    assert!(!enabled.contains("request_workspace"));
    assert_eq!(arg(launch, "--mcp").as_deref(), Some("fixture-only"));
    assert_eq!(arg(launch, "--exclude-tools"), None);
    assert_eq!(launch["mcp_snapshot"], "");
    assert!(launch["panel_launch"].is_string(), "{launch}");
    let argv = launch["argv"].as_array().unwrap();
    for flag in ["--no-extensions", "-ne", "--no-mcp"] {
        assert!(!argv.iter().any(|arg| arg == flag), "{flag}: {launch}");
    }
    // Normal managed Pi starts do not approve its cwd as a trusted project.
    assert!(argv.iter().any(|arg| arg == "--no-approve"), "{launch}");
    for flag in [
        "--no-skills",
        "--no-prompt-templates",
        "--no-themes",
        "--no-context-files",
    ] {
        assert!(
            !argv.iter().any(|arg| arg == flag),
            "unexpected {flag}: {launch}"
        );
    }
}

fn id(receipt: &Value, field: &str) -> String {
    receipt[field].as_str().unwrap().to_owned()
}

fn operation(n: u16) -> String {
    format!("01M9TH7A28JVDZ30P89K9R{n:04}")
}

fn create_params(director: &str, n: u16, text: &str) -> Value {
    json!({"directorId":director, "operationId":operation(n), "text":text})
}

fn status_params(director: &str, n: u16) -> Value {
    json!({"directorId":director, "operationId":operation(n)})
}

fn authority(owner: &mut Client, lead: &str) -> Value {
    owner.ok(PROJECT_AUTHORITY, json!({"leadId":lead}))["authority"].clone()
}

fn send(target: &str, text: &str) -> Value {
    json!({"id":target, "text":text})
}

fn send_held(lead: &str, revision: u64, text: &str) -> Value {
    json!({"id":lead, "authority":{"leadId":lead,"revision":revision}, "text":text})
}

fn reject(client: &mut Client, method: &str, params: Value) -> Value {
    match client.request(method, params.clone()) {
        Err(error) => error,
        Ok(value) => panic!("{method} unexpectedly accepted {params}: {value}"),
    }
}

pub(super) fn hold(world: &World, text: &str, output: &str) -> PiGate {
    let gate = world.pi_gate(text);
    let mut exchange = pi_text_exchange(text, output);
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":gate.path()}));
    world.expect_case("worker", vec![exchange]);
    gate
}

fn settled(owner: &mut Client, agent: &str, turn: u32, text: &str) -> Value {
    let mut result = Value::Null;
    assert!(
        wait(|| {
            result = owner.ok(AGENTS_RESULT, json!({"id":agent}));
            result["turn"] == turn && result["text"] == text
        }),
        "no turn {turn} for {agent}: {result}"
    );
    owner.idle(agent);
    assert_eq!(result["status"], "done");
    result
}

fn native_journal(world: &World, id: &str, generation: u32) -> Vec<(bool, Value)> {
    fs::read_to_string(world.agent_dir(id).join(format!("events.{generation}.log")))
        .unwrap()
        // A live writer may still be appending the last record.
        .split_inclusive('\n')
        .take_while(|line| line.ends_with('\n'))
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            let incoming = match fields.nth(1)? {
                "i" => true,
                "o" => false,
                _ => return None,
            };
            Some((incoming, serde_json::from_str(fields.nth(1)?).unwrap()))
        })
        .collect()
}

fn model_inputs(world: &World, id: &str, generation: u32) -> Vec<Value> {
    native_journal(world, id, generation)
        .into_iter()
        .filter_map(|(incoming, value)| {
            (incoming
                && matches!(
                    value["type"].as_str(),
                    Some("prompt" | "steer" | "follow_up")
                ))
            .then_some(value)
        })
        .collect()
}

fn check_model_probe_before_prompt(world: &World, lead: &str, actual: &str) {
    let frames = native_journal(world, lead, 1);
    let (provider, model_id) = actual.split_once('/').unwrap();
    let probe = frames
        .iter()
        .position(|(incoming, frame)| {
            *incoming && frame["type"] == "get_state" && frame["id"].is_string()
        })
        .expect("the writer must receive a correlated state probe");
    let reply = frames
        .iter()
        .position(|(incoming, frame)| {
            !incoming
                && frame["command"] == "get_state"
                && frame["id"] == frames[probe].1["id"]
                && frame["data"]["model"] == json!({"provider":provider,"id":model_id})
        })
        .expect("the same writer must report its actual exact identity");
    assert!(probe < reply);
    if let Some(first_prompt) = frames
        .iter()
        .position(|(incoming, frame)| *incoming && frame["type"] == "prompt")
    {
        assert!(
            reply < first_prompt,
            "prompt was journaled before verification"
        );
    }
}

#[test]
fn owner_creation_is_atomic_exact_and_durable_without_replaying_discussion() {
    const FIRST: &str = "  Review the export: Café!\n\nKeep spaces and line breaks.  ";
    const SECOND: &str = "  Review the export: Café!\n\nKeep this project separate.  ";
    const NEXT: &str = "/home/example/app is the location for our next question.";
    let mut world = world("");
    let mut owner = world.client();
    let general = ensure_director(&mut owner);
    let director = owner.id(DIRECTOR_CREATE, json!({"name":"Other director"}));
    owner.idle(&director);
    let mut bound = world.agent_client(&director);
    let first = create_params(&director, 1, FIRST);
    let query = status_params(&director, 1);
    let version = "SELECT value FROM meta WHERE key='schema_version'";
    assert_eq!(owner.ok(PROJECT_CREATE_STATUS, query.clone()), Value::Null);
    reject(&mut bound, PROJECT_CREATE, first.clone());
    reject(&mut bound, PROJECT_CREATE_STATUS, query.clone());
    reject(
        &mut owner,
        PROJECT_CREATE,
        create_params(&director, 3, "   \n"),
    );
    assert_eq!(
        owner.ok(AGENTS_LIST, json!({})).as_array().unwrap().len(),
        2
    );
    assert_ne!(
        sql(&world, version),
        json!([["4"]]),
        "no durable create yet"
    );

    let first_gate = hold(&world, FIRST, "Private first conclusion.");
    let second_gate = hold(&world, SECOND, "Private second conclusion.");
    // Use independent owner connections: a retry racing the initial create
    // returns the original receipt, not a second worker or a second prompt.
    let barrier = Barrier::new(2);
    let run = || {
        let mut client = world.client();
        barrier.wait();
        client.ok(PROJECT_CREATE, first.clone())
    };
    let receipt = std::thread::scope(|scope| {
        let initial = scope.spawn(run);
        let retry = run();
        assert_eq!(initial.join().unwrap(), retry);
        retry
    });
    assert_eq!(receipt["directorId"], director);
    assert_eq!(receipt["operationId"], operation(1));
    assert_eq!(owner.ok(PROJECT_CREATE_STATUS, query.clone()), receipt);
    assert_eq!(
        owner.ok(PROJECT_CREATE_STATUS, status_params(&general, 1)),
        Value::Null
    );
    reject(
        &mut owner,
        PROJECT_CREATE,
        create_params(&director, 1, SECOND),
    );
    let another = owner.ok(PROJECT_CREATE, create_params(&director, 2, SECOND));
    let lead = id(&receipt, "leadId");
    let other = id(&another, "leadId");
    assert_ne!(lead, other);
    assert_ne!(receipt["name"], another["name"]);
    for title in [&receipt["name"], &another["name"]] {
        let title = title.as_str().unwrap();
        assert!(
            !title.is_empty() && title.chars().count() <= 96,
            "{title:?}"
        );
        assert!(
            !title
                .chars()
                .any(|c| c.is_control() || matches!(c, '/' | '\\')),
            "{title:?}"
        );
    }
    let first_release = first_gate.wait_for_peer();
    let second_release = second_gate.wait_for_peer();
    let mut planner = world.agent_client(&lead);
    for (method, request) in [
        (AGENTS_GET, json!({"id":other})),
        (AGENTS_SEND, send(&other, "Cross-project mutation")),
        (AGENTS_RESULT, json!({"id":other})),
        (AGENTS_WAIT, json!({"ids":[other],"timeoutMs":0})),
        (PROJECT_CREATE_STATUS, query.clone()),
    ] {
        reject(&mut planner, method, request);
    }
    assert_eq!(
        sql(&world, version),
        json!([["4"]]),
        "downgrade fence in durable registry"
    );
    let mut revisions = Vec::new();
    for agent in [&lead, &other] {
        let row = owner.row(agent);
        let handling = authority(&mut owner, agent);
        assert_eq!(row["parentId"], director);
        assert_eq!(row["role"], "worker");
        assert_eq!(row["lightweightNameRevision"], 1);
        assert!(row["workspaceId"].is_null());
        assert_eq!(handling["leadId"], *agent);
        assert_eq!(handling["directorId"], director);
        assert_eq!(handling["handler"], "owner");
        assert_eq!(handling["revision"], 1);
        assert_eq!(row["projectAuthority"], handling);
        revisions.push(handling["revision"].as_u64().unwrap());
        reject(
            &mut bound,
            AGENTS_SEND,
            send(agent, "Bypass the owner hold"),
        );
    }
    assert_eq!(
        owner.ok(AGENTS_LIST, json!({})).as_array().unwrap().len(),
        4
    );
    let initial = launch(&world, &lead, 1);
    let independent = launch(&world, &other, 1);
    assert_workspace_free(&initial, &director);
    assert_workspace_free(&independent, &director);
    assert_ne!(arg(&initial, "--session"), arg(&independent, "--session"));
    first_release.release();
    second_release.release();
    for (agent, text, output) in [
        (&lead, FIRST, "Private first conclusion."),
        (&other, SECOND, "Private second conclusion."),
    ] {
        settled(&mut owner, agent, 1, output);
        let input = model_inputs(&world, agent, 1);
        assert_eq!(input.len(), 1, "{input:?}");
        assert_eq!(input[0]["message"], text);
        assert_eq!(input[0]["_meta"]["demi"]["origin"], "human");
    }
    assert_eq!(
        bound.ok(AGENTS_WAIT, json!({"timeoutMs":0}))["deliveries"],
        json!([])
    );
    assert!(model_inputs(&world, &general, 1).is_empty());
    assert!(model_inputs(&world, &director, 1).is_empty());

    let rename = json!({"directorId":director,"leadId":lead,"expectedNameRevision":1,"name":"Export research"});
    reject(&mut bound, PROJECT_RENAME, rename.clone());
    let renamed = owner.ok(PROJECT_RENAME, rename.clone());
    assert_eq!(renamed["name"], "Export research");
    assert_eq!(renamed["nameRevision"], 2);
    let mut stale = rename;
    stale["name"] = json!("Must not overwrite");
    reject(&mut owner, PROJECT_RENAME, stale);
    assert_eq!(owner.row(&lead)["name"], "Export research");
    assert_eq!(authority(&mut owner, &lead)["revision"], revisions[0]);
    assert_eq!(owner.row(&other)["lightweightNameRevision"], 1);
    assert_eq!(authority(&mut owner, &other)["revision"], revisions[1]);

    owner.ok(AGENTS_STOP, json!({"id":lead,"mode":"park"}));
    owner.ok(AGENTS_STOP, json!({"id":other,"mode":"park"}));
    world.assert_script_exit(&lead, 1);
    world.assert_script_exit(&other, 1);
    world.restart();
    let mut owner = world.client();
    assert_eq!(owner.ok(PROJECT_CREATE_STATUS, query), receipt);
    assert_eq!(owner.ok(PROJECT_CREATE, first), receipt);
    assert_eq!(owner.row(&lead)["lifecycle"]["state"], "parked");
    assert_eq!(owner.row(&lead)["name"], "Export research");
    assert!(!launch_receipt(&world, &lead, 2).exists());
    assert!(!launch_receipt(&world, &other, 2).exists());

    world.expect_prompt(NEXT, "Discussion continued without a workspace.");
    owner.ok(AGENTS_SEND, send_held(&lead, revisions[0], NEXT));
    settled(
        &mut owner,
        &lead,
        2,
        "Discussion continued without a workspace.",
    );
    let resumed = launch(&world, &lead, 2);
    assert_workspace_free(&resumed, &director);
    assert_eq!(arg(&resumed, "--session"), arg(&initial, "--session"));
    assert_eq!(resumed["cwd"], initial["cwd"]);
    let inputs = model_inputs(&world, &lead, 2);
    assert_eq!(inputs.len(), 1, "no replay: {inputs:?}");
    assert_eq!(inputs[0]["message"], NEXT);
    owner.ok(AGENTS_STOP, json!({"id":lead,"mode":"park"}));
    world.assert_script_exit(&lead, 2);
    reject(
        &mut world.agent_client(&director),
        AGENTS_REMOVE,
        json!({"id":other}),
    );
    world.ok(&["agent", "remove", &other]);
    world.restart();
    let mut owner = world.client();
    assert_eq!(
        owner.ok(PROJECT_CREATE_STATUS, status_params(&director, 2)),
        another
    );
    assert_eq!(
        owner.ok(PROJECT_CREATE, create_params(&director, 2, SECOND)),
        another
    );
    assert!(authority(&mut owner, &other).is_null());
    reject(&mut owner, AGENTS_GET, json!({"id":other}));
    assert_eq!(authority(&mut owner, &lead)["handler"], "owner");
    assert!(!launch_receipt(&world, &other, 2).exists());
    assert_eq!(sql(&world, version), json!([["4"]]));
}

#[test]
fn project_mcp_draft_keeps_general_untouched_and_gates_the_opening_at_all_widths() {
    use crate::pty::ESC;
    const TEXT: &str = "Keep  this exact opening";
    const REPLY: &str = "The selected server is ready.";
    for (rows, cols) in [(22, 40), (28, 54), (24, 120)] {
        let world = world_with_mcp("'inherit'", "");
        let mut owner = world.client();
        let director = ensure_director(&mut owner);
        let agent_dir = world.path("home/.pi/agent");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(
            agent_dir.join("mcp.json"),
            r#"{"mcpServers":{"alpha":{"command":"global"},"beta":{"command":"global"}}}"#,
        )
        .unwrap();
        let repo = world.init_repo("selected", "seed.txt", "offline\n", true);
        fs::write(repo.join(".mcp.json"), r#"{"mcpServers":{"alpha":{"url":"https://repo.invalid"},"gamma":{"command":"local"}}}"#).unwrap();
        world.expect_prompt(TEXT, REPLY);
        let mut tui = TuiPty::spawn(&world, rows, cols, &[("TERM", "xterm-256color")]);
        let show = |t: &mut TuiPty, text: &str| t.wait_for(text, WAIT, |t| t.shown(text));
        show(&mut tui, "To director");
        tui.key(b" n");
        show(&mut tui, "New project");
        tui.paste(format!("/repo {}", repo.display()).as_bytes());
        tui.key(b"\r");
        tui.wait_for("source selected", WAIT, |t| {
            t.shown("selected") && !t.shown("Repository path") && !t.shown("Repository · none")
        });
        tui.key(b"/mcp\r");
        show(&mut tui, "alpha · Off");
        for text in [
            "/mcp · Draft · ↑/↓ choose · / filter",
            "beta · Off",
            "gamma · Off",
            "Space: Enable (repo)",
            "mcp 0/3",
        ] {
            assert!(tui.shown(text), "{text}: {}", tui.screen());
        }
        assert_eq!(tui.shown("r refresh"), cols >= 54, "{}", tui.screen());
        assert!(!tui.shown(".mcp.json") && !tui.shown("N: Disable all"));
        tui.key(b" ");
        show(&mut tui, "alpha · Enabled");
        assert!(tui.shown("Space: Disable · D: Defaults"));
        tui.key(ESC);
        show(&mut tui, "mcp 1/3");
        tui.paste(TEXT.as_bytes());
        show(&mut tui, TEXT);
        tui.key(&[ESC, b" cp"].concat());
        show(&mut tui, "alpha · Enabled");
        tui.key(ESC);
        tui.wait_for("unchanged exact draft", WAIT, |t| {
            t.shown(TEXT) && t.shown("mcp 1/3")
        });
        assert_eq!(
            owner.ok(AGENTS_LIST, json!({})).as_array().unwrap().len(),
            1
        );
        tui.key(b"i\r");
        show(&mut tui, REPLY);
        let lead = world.row("Keep this exact opening");
        assert_eq!(lead["parentId"], director);
        let id = id(&lead, "id");
        settled(&mut owner, &id, 1, REPLY);
        let launched = launch(&world, &id, 1);
        let wire = &launched["project_mcp"];
        assert_eq!(wire["agentId"], id);
        assert_eq!(wire["repository"], json!(repo.canonicalize().unwrap()));
        assert_eq!(
            wire["servers"],
            json!([{"name":"alpha","source":"repository"}])
        );
        assert!(launched["mcp_snapshot"].is_null());
        assert_eq!(arg(&launched, "--mcp"), None);
        assert!(
            launched["argv"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a == "--no-mcp")
        );
        let journal = native_journal(&world, &id, 1);
        let confirmed = journal
            .iter()
            .position(|(input, frame)| !input && frame["statusKey"] == "demi.projectMcp.v1")
            .unwrap();
        let opening = journal
            .iter()
            .position(|(input, frame)| *input && frame["type"] == "prompt")
            .unwrap();
        assert!(confirmed < opening);
        let inputs = model_inputs(&world, &id, 1);
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0]["message"], TEXT);
        assert!(model_inputs(&world, &director, 1).is_empty());
        tui.quit();
    }
}

#[test]
fn project_mcp_wrong_digest_holds_the_only_opening_without_a_fallback() {
    let world = world("");
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    fs::write(world.path("wrong-mcp"), "").unwrap();
    let mut params = create_params(&director, 24, "Keep this opening");
    params["mcp"] = json!({"globalSha256":null,"servers":[]});
    let created = owner.ok(PROJECT_CREATE, params.clone());
    let lead = id(&created, "leadId");
    let row = world.until("Keep this opening", "failed with held input", |r| {
        r["lifecycle"]["state"] == "failed" && r["heldRecovery"].is_string()
    });
    let message = row["lifecycle"]["message"].as_str().unwrap();
    assert!(
        message.contains("MCP") && message.contains("no prompt sent"),
        "{message}"
    );
    assert_eq!(row["held"], 1);
    assert_eq!(owner.ok(PROJECT_CREATE, params), created);
    assert!(model_inputs(&world, &lead, 1).is_empty());
    assert!(!launch_receipt(&world, &lead, 2).exists());
}

#[test]
fn explicit_project_model_requires_the_exact_reported_provider_before_the_opening() {
    const MODEL: &str = "fixture-choice/planning/v1";
    const TEXT: &str = "  Plan the release\n\nKeep both sign-offs.  ";
    const REPLY: &str = "Both sign-offs kept.";
    const VERSION: &str = "SELECT value FROM meta WHERE key='schema_version'";

    // The fake can either attest the exact pair or report the same model ID
    // from a different provider. Thinking is intentionally clamped by Pi.
    for actual in [MODEL, "other-provider/planning/v1"] {
        let mut world = world("");
        let mut owner = world.client();
        let root = ensure_director(&mut owner);
        let initial = launch(&world, &root, 1);
        let matches = actual == MODEL;
        let reusable = pi_model_telemetry(actual, "medium");
        world.scripted(json!({"reusable": reusable, "cases": []}));
        if matches {
            world.expect_prompt(TEXT, REPLY);
        }
        let mut params = create_params(&root, 25, TEXT);
        params["model"] = json!(MODEL);
        params["thinking"] = json!("high");
        let query = status_params(&root, 25);
        let receipt = owner.ok(PROJECT_CREATE, params.clone());
        let lead = id(&receipt, "leadId");
        assert_eq!(receipt["directorId"], root);
        assert_eq!(owner.ok(PROJECT_CREATE_STATUS, query.clone()), receipt);
        assert_eq!(owner.ok(PROJECT_CREATE, params.clone()), receipt);
        for (field, changed) in [("model", "other-provider/planning/v1"), ("thinking", "off")] {
            let mut different = params.clone();
            different[field] = json!(changed);
            reject(&mut owner, PROJECT_CREATE, different);
        }
        assert_eq!(sql(&world, VERSION), json!([["5"]]));

        let born = launch(&world, &lead, 1);
        assert_workspace_free(&born, &root);
        assert_eq!(arg(&born, "--model").as_deref(), Some(MODEL));
        assert_eq!(arg(&born, "--thinking").as_deref(), Some("high"));
        assert_ne!(arg(&initial, "--model").as_deref(), Some(MODEL));
        assert_ne!(arg(&initial, "--thinking").as_deref(), Some("high"));
        if matches {
            settled(&mut owner, &lead, 1, REPLY);
            owner.ok(AGENTS_STOP, json!({"id":lead,"mode":"park"}));
            world.assert_script_exit(&lead, 1);
            let inputs = model_inputs(&world, &lead, 1);
            assert_eq!(inputs.len(), 1, "{inputs:?}");
            assert_eq!(inputs[0]["message"], TEXT);
        } else {
            // A different provider is not a delivery. Recover only the
            // advertised unwritten batch; neither recovery nor an identical
            // create/status check starts another writer or replays that text.
            let failed = world.until(
                receipt["name"].as_str().unwrap(),
                "dormant with held input",
                |row| row["lifecycle"]["state"] == "failed" && row["heldRecovery"].is_string(),
            );
            assert_eq!(failed["held"], 1);
            let reason = failed["lifecycle"]["message"].as_str().unwrap();
            assert!(
                reason.contains(MODEL) && reason.contains(actual),
                "{reason}"
            );
            assert!(model_inputs(&world, &lead, 1).is_empty());
            let recovery = json!({
                "id":lead,
                "authority":{"leadId":lead,"revision":authority(&mut owner, &lead)["revision"]},
                "expectedHeldRecovery":failed["heldRecovery"]
            });
            let returned = owner.ok(PROJECT_RECOVER_HELD, recovery.clone());
            assert_eq!(returned["cleared"], json!([TEXT]));
            assert_eq!(owner.ok(PROJECT_RECOVER_HELD_STATUS, recovery), returned);
            let recovered = owner.row(&lead);
            assert_eq!(recovered["held"].as_u64().unwrap_or_default(), 0);
            assert!(recovered["heldRecovery"].is_null());
        }
        check_model_probe_before_prompt(&world, &lead, actual);
        assert!(model_inputs(&world, &root, 1).is_empty());
        assert!(!launch_receipt(&world, &root, 2).exists());

        world.restart();
        let mut owner = world.client();
        assert_eq!(owner.ok(PROJECT_CREATE_STATUS, query), receipt);
        assert_eq!(owner.ok(PROJECT_CREATE, params), receipt);
        assert_eq!(
            owner.ok(AGENTS_LIST, json!({})).as_array().unwrap().len(),
            2
        );
        assert!(!launch_receipt(&world, &lead, 2).exists());
    }
}

fn isolated(repo: &Path, task: &str, base: &str) -> Value {
    json!({"role":"worker", "cwd":repo, "task":task, "workspace":{"kind":"isolated","base":base}})
}

fn commit(world: &World, repo: &Path, revset: &str) -> String {
    world.jj(
        repo,
        &[
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-r",
            revset,
            "-T",
            "commit_id",
        ],
    )
}

fn assert_implementation(
    world: &World,
    row: &Value,
    repo: &Path,
    lead: &str,
    base: &str,
) -> PathBuf {
    let child = id(row, "id");
    assert_eq!(row["parentId"], lead);
    assert_eq!(row["workspaceCreator"], child);
    assert_eq!(row["workspaceProjectLead"], lead);
    assert_eq!(row["projectAuthority"]["leadId"], lead);
    assert!(row["lightweightNameRevision"].is_null());
    assert!(row["workspaceId"].is_string());
    assert!(row["jjWorkspace"].is_string());
    assert_eq!(row["workspaceBase"], base);
    let path = fs::canonicalize(id(row, "cwd")).unwrap();
    assert_ne!(path, fs::canonicalize(repo).unwrap());
    assert!(
        path.starts_with(fs::canonicalize(world.path("home/data/demi/workspaces")).unwrap()),
        "{path:?}"
    );
    let witness = launch(world, &child, 1);
    assert_eq!(witness["parent"], lead);
    assert_eq!(witness["cwd"], json!(path));
    assert_eq!(
        witness["base"], base,
        "exact JJ parent before the harness handled input"
    );
    assert!(
        witness["marker"].is_null() || witness["marker"] == "",
        "{witness}"
    );
    assert_eq!(arg(&witness, "--mcp").as_deref(), Some("fixture-only"));
    assert_eq!(witness["mcp_snapshot"], "");
    for full in ["edit", "write", "bash", "dispatch"] {
        assert!(
            tools(&witness).contains(full),
            "{full} unavailable: {witness}"
        );
    }
    assert!(!tools(&witness).contains("request_workspace"));
    path
}

#[test]
fn director_handled_workspace_free_lead_uses_mcp_panel_and_passes_the_snapshot_to_its_worker() {
    const PLAN: &str = "Plan a synthetic MCP integration.";
    const PLANNED: &str = "The MCP integration plan is ready.";
    const WORK: &str = "Use the fixture service in this disposable workspace.";
    const DONE: &str = "The fixture result is ready.";
    const INSTANCE: &str = "fixture-mcp-instance";
    const ROUTE: &str = "fixture-mcp-route";
    const SERVER: &str = "Synthetic echo server";

    let world = world_with_mcp("'inherit'", "");
    let mut telemetry = pi_model_telemetry("fixture/wire", "minimal");
    let commands = telemetry
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|step| step["expect"]["type"] == "get_commands")
        .unwrap();
    commands["emit"][0]["reply"]["data"]["commands"] = json!([{
        "name":"mcp","source":"extension","description":"Fixture MCP manager"
    }]);
    world.scripted(json!({"reusable":telemetry,"cases":[]}));
    let repo = world.init_repo("fixture repo", "seed.txt", "fixture only\n", true);
    let base = commit(&world, &repo, "@-");
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    owner.idle(&director);
    world.expect_prompt(PLAN, PLANNED);
    let receipt = owner.ok(PROJECT_CREATE, create_params(&director, 90, PLAN));
    let lead = id(&receipt, "leadId");
    settled(&mut owner, &lead, 1, PLANNED);
    let label = "MCP fixture project";
    owner.ok(
        PROJECT_RENAME,
        json!({"directorId":director,"leadId":lead,"expectedNameRevision":1,"name":label}),
    );
    let moved = owner.ok(
        PROJECT_HANDBACK_QUIET,
        json!({"directorId":director,"leadId":lead,"expectedRevision":1,"operationId":operation(91)}),
    );
    let prior_authority = moved["authority"].clone();
    assert_eq!(prior_authority["handler"], "director", "{moved}");
    let lead_launch = launch(&world, &lead, 1);
    assert_eq!(arg(&lead_launch, "--mcp"), None);
    assert_eq!(lead_launch["mcp_snapshot"], "");
    let bridge_launch = lead_launch["panel_launch"]
        .as_str()
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let mut bridge = Client::connect(&world.runtime().join("demid.sock"));
    bridge.ok(
        "hello",
        json!({"client":"bridge","protocolVersion":demi_protocol::PROTOCOL_VERSION,
               "agentId":lead,"panelLaunch":bridge_launch}),
    );
    // This synthetic peer stands in for the installed MCP producer, not a
    // separate project manager. Its state changes only on this writer's Apply.
    let peer = std::thread::spawn(move || {
        let mut job = None;
        let mut prepared = false;
        while let Some(call) = bridge.note() {
            assert_eq!(call["method"], "bridge.panel", "{call}");
            let params = &call["params"];
            assert_eq!(params["launch"], bridge_launch);
            let op = &params["op"];
            let kind = op["kind"].as_str().unwrap();
            let reply = match kind {
                "catalog" => {
                    json!({"kind":"catalog","routes":[{"invocation":"mcp","route":ROUTE}]})
                }
                "open" | "read" => {
                    if kind == "open" {
                        assert_eq!(op["route"], ROUTE);
                    } else {
                        assert_eq!(op["instance"], INSTANCE);
                    }
                    let (rev, state, actions) = if job.is_some() {
                        (2, "Enabled", json!([]))
                    } else {
                        (
                            1,
                            "Disabled",
                            json!([{"actionRef":"enable","label":"Enable fixture","key":"E"}]),
                        )
                    };
                    json!({"kind":"view","view":{
                        "instance":INSTANCE,"rev":rev,"title":"Fixture MCP manager","summary":null,
                        "rows":[{"id":"echo","label":SERVER,"state":state,"details":[],"actions":[]}],
                        "actions":actions,"job":job
                    }})
                }
                "prepare" => {
                    assert!(!prepared && job.is_none());
                    assert_eq!(
                        op,
                        &json!({"kind":"prepare","instance":INSTANCE,"rev":1,"actionRef":"enable"})
                    );
                    prepared = true;
                    json!({"kind":"prepared","prepared":{
                        "instance":INSTANCE,"rev":1,"plan":"enable-once",
                        "review":{"change":"Enable fixture","location":"Current session"}
                    }})
                }
                "apply" => {
                    assert!(prepared && job.is_none());
                    assert_eq!(op["plan"], "enable-once");
                    job = Some(json!({"job":params["job"],"phase":"succeeded","canCancel":false}));
                    json!({"kind":"job","job":job})
                }
                "close" => json!({"kind":"closed"}),
                _ => panic!("unexpected MCP operation: {op}"),
            };
            bridge.ok(
                BRIDGE_PANEL_REPLY,
                json!({"token":params["token"],"reply":reply}),
            );
            if kind == "apply" {
                bridge.ok(
                    BRIDGE_PANEL_SETTLE,
                    json!({"job":params["job"],"phase":"succeeded"}),
                );
            }
            if kind == "close" {
                assert!(job.is_some(), "closed without a confirmed change");
                return json!({"version":1,"servers":[{"name":"echo","identity":"0123456789abcdef"}]});
            }
        }
        panic!("panel bridge disconnected before Close");
    });

    let mut tui = TuiPty::spawn(&world, 30, 120, &[("TERM", "xterm-256color")]);
    let show = |tui: &mut TuiPty, text: &str| tui.wait_for(text, WAIT, |t| t.shown(text));
    show(&mut tui, "To director");
    tui.key(b" w");
    show(&mut tui, label);
    tui.key(b"j");
    tui.key(b"\r");
    show(&mut tui, "MCP fixture project / Overview");
    tui.key(b" pl");
    show(&mut tui, "To MCP fixture project");
    tui.key(b"i");
    tui.key(b"/mcp");
    tui.key(b"\r");
    show(&mut tui, "/mcp · MCP fixture project");
    tui.wait_for("fixture is disabled on this writer", WAIT, |t| {
        t.shown(SERVER) && t.shown("Disabled")
    });
    tui.key(b"E");
    tui.wait_for("fixture is enabled on the same writer", WAIT, |t| {
        t.shown(SERVER) && t.shown("Enabled")
    });
    tui.key(b"\x1b");
    let snapshot = peer.join().unwrap();
    tui.quit();

    assert_eq!(authority(&mut owner, &lead), prior_authority);
    assert!(model_inputs(&world, &director, 1).is_empty());
    let inputs = model_inputs(&world, &lead, 1);
    assert_eq!(inputs.len(), 1, "the command was not a prompt: {inputs:?}");
    assert_eq!(inputs[0]["message"], PLAN);
    assert_eq!(launch(&world, &director, 1)["mcp_snapshot"], "");

    // Ordinary dispatch collects this from the session's provider;
    // the peer supplies the same v1 launch hint here.
    let mut planner = world.agent_client(&lead);
    let mut worker = isolated(&repo, WORK, &base);
    worker["env"] = json!({(MCP_SNAPSHOT): snapshot.to_string()});
    let finish = hold(&world, WORK, DONE);
    let child = planner.id(AGENTS_SPAWN, worker);
    // No incidental result push to the planner: the assertion is the actual
    // child launch, not what a model would do with its implementation result.
    let seen = finish.wait_for_peer();
    owner.ok(AGENTS_STOP, json!({"id":lead,"mode":"park"}));
    world.assert_script_exit(&lead, 1);
    seen.release();
    settled(&mut owner, &child, 1, DONE);
    let child_launch = launch(&world, &child, 1);
    assert_eq!(child_launch["parent"], lead);
    assert_eq!(child_launch["base"], base);
    assert_eq!(arg(&child_launch, "--mcp"), None);
    assert_eq!(child_launch["mcp_snapshot"], snapshot.to_string());
    assert_eq!(authority(&mut owner, &lead), prior_authority);
}

#[test]
fn explicit_mcp_none_survives_create_resume_and_dispatch() {
    const DENIAL: &str = r#"{"version":1,"servers":[]}"#;
    let world = world_with_mcp("'none'", "");
    let repo = world.init_repo("denied repo", "seed.txt", "fixture only\n", true);
    let base = commit(&world, &repo, "@-");
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    owner.idle(&director);
    world.expect_prompt("Plan without MCP", "Planning without MCP.");
    let receipt = owner.ok(
        PROJECT_CREATE,
        create_params(&director, 92, "Plan without MCP"),
    );
    let lead = id(&receipt, "leadId");
    settled(&mut owner, &lead, 1, "Planning without MCP.");
    owner.ok(AGENTS_STOP, json!({"id":lead,"mode":"park"}));
    world.assert_script_exit(&lead, 1);
    owner.ok(AGENTS_RESUME, json!({"id":lead}));
    owner.idle(&lead);
    let mut request = isolated(&repo, "Implement without MCP", &base);
    request["env"] = json!({(MCP_SNAPSHOT):"{\"version\":1,\"servers\":[{\"name\":\"echo\",\"identity\":\"0123456789abcdef\"}]}"});
    let finish = hold(&world, "Implement without MCP", "Implemented without MCP.");
    let child = world.agent_client(&lead).id(AGENTS_SPAWN, request);
    let seen = finish.wait_for_peer();
    owner.ok(AGENTS_STOP, json!({"id":lead,"mode":"park"}));
    world.assert_script_exit(&lead, 2);
    seen.release();
    settled(&mut owner, &child, 1, "Implemented without MCP.");
    for (agent, generation) in [(&lead, 1), (&lead, 2), (&child, 1)] {
        let born = launch(&world, agent, generation);
        assert!(
            born["argv"]
                .as_array()
                .unwrap()
                .iter()
                .any(|arg| arg == "--no-mcp")
        );
        assert_eq!(arg(&born, "--mcp"), None);
        assert_eq!(born["mcp_snapshot"], DENIAL);
    }
    assert!(
        model_inputs(&world, &lead, 2).is_empty(),
        "no opening replay"
    );
}

#[test]
fn repository_binding_survives_restart_and_refuses_a_replaced_source() {
    const TEXT: &str = "  Discuss staged exports.  ";
    const REPLY: &str = "No export work started.";
    const IMPLEMENT: &str = "Implement the approved staged export.";
    const DONE: &str = "Staged export implemented.";
    const WORKSPACES: &str = "SELECT COUNT(*) FROM workspaces";
    const VERSION: &str = "SELECT value FROM meta WHERE key='schema_version'";

    let mut world = world("");
    let repo = world.init_repo("source checkout", "seed.txt", "base\n", true);
    let foreign = world.init_repo("foreign store", "seed.txt", "unrelated\n", true);
    let linked = world.path("another checkout");
    world.jj(
        &repo,
        &["workspace", "add", "-r", "main", linked.to_str().unwrap()],
    );
    let alias = world.path("chosen alias");
    std::os::unix::fs::symlink(&linked, &alias).unwrap();
    let source = linked.canonicalize().unwrap();
    let subdirectory = linked.join("nested");
    fs::create_dir(&subdirectory).unwrap();
    fs::write(subdirectory.join("unsnapshotted"), "keep me\n").unwrap();
    let linked_before = commit(&world, &linked, "@");
    let main = commit(&world, &repo, "main");

    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let base_marker = sql(&world, VERSION);
    let mut params = create_params(&director, 30, TEXT);
    for invalid in [
        Path::new("relative"),
        &world.path("missing"),
        &world.path("missing/../another checkout"),
        &subdirectory,
    ] {
        params["repository"] = json!(invalid);
        let refused = reject(&mut owner, PROJECT_CREATE, params.clone());
        assert_eq!(refused["noEffect"], "refused", "{refused}");
        assert!(
            owner
                .ok(PROJECT_CREATE_STATUS, status_params(&director, 30))
                .is_null()
        );
    }
    assert_eq!(sql(&world, VERSION), base_marker);
    assert_eq!(world.rows().len(), 1);
    assert_eq!(sql(&world, WORKSPACES), json!([[0]]));

    params["repository"] = json!(alias);
    reject(
        &mut world.agent_client(&director),
        PROJECT_CREATE,
        params.clone(),
    );
    let opening = hold(&world, TEXT, REPLY);
    let receipt = owner.ok(PROJECT_CREATE, params.clone());
    let lead = id(&receipt, "leadId");
    let release = opening.wait_for_peer();
    assert_eq!(model_inputs(&world, &lead, 1)[0]["message"], TEXT);
    assert!(model_inputs(&world, &director, 1).is_empty());
    let initial = launch(&world, &lead, 1);
    assert_workspace_free(&initial, &director);
    assert_eq!(initial["repository"], json!(source));
    let director_env = launch(&world, &director, 1);
    assert!(director_env["repository"].is_null() || director_env["repository"] == "");
    let row = owner.row(&lead);
    assert_eq!(row["projectRepository"], json!(source));
    assert_ne!(row["cwd"], row["projectRepository"]);
    assert!(row["workspaceId"].is_null());
    assert_eq!(sql(&world, WORKSPACES), json!([[0]]));
    assert_eq!(commit(&world, &linked, "@"), linked_before);
    assert_ne!(sql(&world, VERSION), base_marker);

    let mut planner = world.agent_client(&lead);
    reject(
        &mut planner,
        AGENTS_SPAWN,
        isolated(&repo, IMPLEMENT, "main"),
    );
    assert_eq!(sql(&world, WORKSPACES), json!([[0]]));
    assert_eq!(commit(&world, &linked, "@"), linked_before);
    world.expect_prompt(IMPLEMENT, DONE);
    let worker = planner.id(AGENTS_SPAWN, isolated(&source, IMPLEMENT, "main"));
    settled(&mut owner, &worker, 1, DONE);
    let delivery = planner.ok(AGENTS_WAIT, json!({"ids":[worker], "timeoutMs":0}));
    assert_eq!(delivery["deliveries"][0]["workerId"], worker);
    let worker_row = owner.row(&worker);
    let path = assert_implementation(&world, &worker_row, &source, &lead, &main);
    let worker_env = launch(&world, &worker, 1);
    assert!(worker_env["repository"].is_null() || worker_env["repository"] == "");
    let mut implementer = world.agent_client(&worker);
    reject(
        &mut implementer,
        AGENTS_SPAWN,
        isolated(&foreign, IMPLEMENT, "main"),
    );
    let descendant = implementer.id(AGENTS_SPAWN, json!({"role":"worker", "cwd":path}));
    assert_eq!(
        owner.idle(&descendant)["workspaceId"],
        worker_row["workspaceId"]
    );
    let mut managed = create_params(&director, 31, TEXT);
    managed["repository"] = json!(path);
    reject(&mut owner, PROJECT_CREATE, managed);
    assert_eq!(world.rows().len(), 4);
    assert!(subdirectory.join("unsnapshotted").is_file());
    release.release();
    settled(&mut owner, &lead, 1, REPLY);

    // The old bridge's `request_workspace` used this exact agents.spawn
    // payload. After restart, it remains subject to the persisted checkout
    // proof and can still dispatch from the bound source, not an alias to
    // another checkout of the same store.
    world.restart();
    let mut owner = world.client();
    let mut legacy_bridge = world.agent_client(&lead);
    reject(
        &mut legacy_bridge,
        AGENTS_SPAWN,
        isolated(&repo, IMPLEMENT, "main"),
    );
    assert_eq!(sql(&world, WORKSPACES), json!([[1]]));
    world.expect_prompt("Implement after restart", "Resumed placement verified.");
    let after_restart = legacy_bridge.id(
        AGENTS_SPAWN,
        isolated(&source, "Implement after restart", "main"),
    );
    settled(&mut owner, &after_restart, 1, "Resumed placement verified.");
    assert_implementation(&world, &owner.row(&after_restart), &source, &lead, &main);
    assert!(!launch_receipt(&world, &lead, 2).exists());

    // A durable receipt describes the original creation even after the
    // chosen checkout disappears and another valid repository takes its path.
    world.stop_daemon();
    fs::rename(&linked, world.path("moved original checkout")).unwrap();
    world.init_repo("../another checkout", "seed.txt", "replacement\n", true);
    world.start_daemon(&[]);
    let mut owner = world.client();
    assert_eq!(
        owner.ok(PROJECT_CREATE_STATUS, status_params(&director, 30)),
        receipt
    );
    assert_eq!(owner.ok(PROJECT_CREATE, params.clone()), receipt);
    params["repository"] = json!(repo);
    reject(&mut owner, PROJECT_CREATE, params);
    assert_eq!(owner.row(&lead)["projectRepository"], json!(source));
    let mut planner = world.agent_client(&lead);
    reject(
        &mut planner,
        AGENTS_SPAWN,
        isolated(&source, IMPLEMENT, "main"),
    );
    assert_eq!(sql(&world, WORKSPACES), json!([[2]]));
    assert_eq!(world.rows().len(), 5);
    assert!(!launch_receipt(&world, &lead, 2).exists());
}

#[test]
fn verified_workspace_dispatch_keeps_results_inside_the_owner_held_branch() {
    const DISCUSS: &str = "Inspect options and explain the implementation plan.";
    const IMPLEMENT: &str = "Update the export only in an isolated checkout.";
    const CHILD_RESULT: &str = "The isolated implementation is ready.";
    const NEXT: &str = "Check the alternate output as a follow-up.";
    const NEXT_RESULT: &str = "The alternate output agrees.";
    let world = world("");
    let repo = world.init_repo("source", "seed.txt", "base\n", true);
    let other_repo = world.init_repo("foreign", "seed.txt", "unrelated\n", true);
    let main = commit(&world, &repo, "main");
    assert_eq!(main.len(), 40);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let gate = hold(&world, DISCUSS, "Private planning conclusion.");
    let creation = owner.ok(PROJECT_CREATE, create_params(&director, 4, DISCUSS));
    let lead = id(&creation, "leadId");
    let release = gate.wait_for_peer();
    let revision = authority(&mut owner, &lead)["revision"].as_u64().unwrap();
    let mut planner = world.agent_client(&lead);
    let mut bound_director = world.agent_client(&director);
    let workspace_count = "SELECT COUNT(*) FROM workspaces";

    let valid = isolated(&repo, IMPLEMENT, "main");
    for (field, value) in [
        ("cwd", json!("relative")),
        ("cwd", json!(world.path("work"))),
        ("cwd", json!(world.path("missing"))),
        ("role", json!("director")),
        ("env", json!({(PROJECT_REPOSITORY):"/outside"})),
    ] {
        let mut request = valid.clone();
        request[field] = value;
        reject(&mut planner, AGENTS_SPAWN, request);
    }
    let mut missing_cwd = valid.clone();
    missing_cwd.as_object_mut().unwrap().remove("cwd");
    reject(&mut planner, AGENTS_SPAWN, missing_cwd);
    for base in ["missing_bookmark", "main | @"] {
        reject(&mut planner, AGENTS_SPAWN, isolated(&repo, IMPLEMENT, base));
    }
    reject(
        &mut planner,
        AGENTS_SEND,
        send(&director, "Route around owner"),
    );
    assert!(planner.ok(AGENTS_RESULT, json!({"id":director})).is_null());
    reject(
        &mut planner,
        AGENTS_WAIT,
        json!({"ids":[director],"timeoutMs":0}),
    );
    assert_eq!(planner.row(&director)["id"], director);
    assert_eq!(sql(&world, workspace_count), json!([[0]]));
    assert_eq!(
        owner.ok(AGENTS_LIST, json!({})).as_array().unwrap().len(),
        2
    );

    world.expect_prompt(IMPLEMENT, CHILD_RESULT);
    let child = planner.id(AGENTS_SPAWN, valid.clone());
    settled(&mut owner, &child, 1, CHILD_RESULT);
    let child_row = owner.row(&child);
    let path = assert_implementation(&world, &child_row, &repo, &lead, &main);
    let delivery = planner.ok(AGENTS_WAIT, json!({"ids":[child],"timeoutMs":0}));
    assert_eq!(delivery["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(delivery["deliveries"][0]["workerId"], child);
    assert_eq!(delivery["deliveries"][0]["parentId"], lead);
    assert_eq!(delivery["deliveries"][0]["text"], CHILD_RESULT);
    assert_eq!(
        bound_director.ok(AGENTS_WAIT, json!({"timeoutMs":0}))["deliveries"],
        json!([])
    );
    let visible = planner.ok(AGENTS_LIST, json!({}));
    assert_eq!(visible.as_array().unwrap().len(), 3, "{visible}");
    assert_eq!(planner.row(&child)["id"], child);
    reject(
        &mut planner,
        AGENTS_SPAWN,
        isolated(&path, IMPLEMENT, "main"),
    );

    let mut implementer = world.agent_client(&child);
    let request = json!({"role":"worker", "cwd":other_repo, "workspace":{"kind":"shared"}});
    reject(&mut implementer, AGENTS_SPAWN, request);
    let link = path.join("escape");
    std::os::unix::fs::symlink(&other_repo, &link).unwrap();
    let request = json!({"role":"worker", "cwd":link, "workspace":{"kind":"shared"}});
    reject(&mut implementer, AGENTS_SPAWN, request);
    fs::remove_file(link).unwrap();
    assert_eq!(sql(&world, workspace_count), json!([[1]]));
    assert_eq!(
        owner.ok(AGENTS_LIST, json!({})).as_array().unwrap().len(),
        3
    );

    // A placed worker retains ordinary nested dispatch inside its managed
    // workspace. The lead can navigate the resulting grandchild's lane.
    let nested = implementer.id(AGENTS_SPAWN, json!({"role":"worker", "cwd":path}));
    let nested_row = owner.idle(&nested);
    assert_eq!(nested_row["parentId"], child);
    assert_eq!(nested_row["workspaceId"], child_row["workspaceId"]);
    // The direct implementation is still the owner's exact review target,
    // not the workspace-free lead, an agent client or a shared user.
    let review = WORKSPACES_UNLANDED_REVIEW_TARGET;
    world.jj(
        &repo,
        &[
            "config",
            "set",
            "--repo",
            "revset-aliases.\"trunk()\"",
            "main",
        ],
    );
    fs::write(path.join("export.txt"), "implementation\n").unwrap();
    world.jj(&path, &["util", "snapshot"]);
    let target = owner.ok(review, json!({"id":child}));
    assert_eq!(target["workspaceId"], child_row["workspaceId"]);
    assert_eq!(target["base"], main);
    assert_eq!(target["tip"], commit(&world, &path, "@"));
    reject(&mut planner, review, json!({"id":child}));
    reject(&mut owner, review, json!({"id":lead}));
    reject(&mut owner, review, json!({"id":nested}));
    assert_eq!(planner.row(&nested)["id"], nested);
    assert!(planner.ok(AGENTS_RESULT, json!({"id":nested})).is_null());
    assert_eq!(
        planner.ok(AGENTS_WAIT, json!({"ids":[nested],"timeoutMs":0}))["deliveries"],
        json!([])
    );

    let native = format_agent_message(&id(&creation, "name"), &AgentId(lead.clone()), NEXT);
    world.expect_prompt(&native, NEXT_RESULT);
    planner.ok(AGENTS_SEND, send(&child, NEXT));
    settled(&mut owner, &child, 2, NEXT_RESULT);
    assert_eq!(
        planner.ok(AGENTS_RESULT, json!({"id":child}))["text"],
        NEXT_RESULT
    );
    assert_eq!(
        planner.ok(AGENTS_WAIT, json!({"timeoutMs":0}))["deliveries"][0]["text"],
        NEXT_RESULT
    );
    assert_eq!(
        model_inputs(&world, &child, 1).len(),
        2,
        "reuse, not redispatch"
    );
    assert!(!launch_receipt(&world, &child, 2).exists());

    let quiet_handback = |n| {
        json!({
            "leadId":lead,
            "directorId":director,
            "expectedRevision":revision,
            "operationId":operation(n)
        })
    };
    let blocked = owner.ok(PROJECT_HANDBACK_QUIET, quiet_handback(5));
    assert_eq!(blocked["disposition"]["status"], "refused", "{blocked}");
    assert_eq!(authority(&mut owner, &lead)["handler"], "owner");
    release.release();
    settled(&mut owner, &lead, 1, "Private planning conclusion.");
    // This is deliberately the legacy quiet operation. The journal's
    // settlement precedes the actor's final telemetry/receipt drain. A
    // *confirmed* refusal is not an unknown transfer: only in that case
    // issue a fresh intent after checking the handler and revision.
    let mut attempt = 6;
    let mut returned = Value::Null;
    assert!(
        wait(|| {
            returned = owner.ok(PROJECT_HANDBACK_QUIET, quiet_handback(attempt));
            assert_eq!(returned["operationId"], operation(attempt));
            if returned["disposition"]["status"] == "applied" {
                return true;
            }
            assert_eq!(returned["disposition"]["status"], "refused", "{returned}");
            assert!(
                returned["disposition"]["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("live turns and input")),
                "{returned}"
            );
            let current = authority(&mut owner, &lead);
            assert_eq!(current["handler"], "owner");
            assert_eq!(current["revision"], revision);
            attempt += 1;
            false
        }),
        "quiet handback remained blocked after settlement: {returned}"
    );
    assert_eq!(returned["authority"]["leadId"], lead);
    assert_eq!(returned["authority"]["directorId"], director);
    assert_eq!(returned["authority"]["revision"], revision + 1);
    assert_eq!(returned["authority"]["handler"], "director");
    assert_eq!(returned["noteStatus"], Value::Null);
    assert_eq!(authority(&mut owner, &lead)["handler"], "director");
    assert_eq!(
        owner.ok(PROJECT_CREATE_STATUS, status_params(&director, 4)),
        creation,
        "historical create receipt does not imply a current owner hold"
    );
    assert_eq!(
        sql(&world, "SELECT value FROM meta WHERE key='schema_version'"),
        json!([["4"]]),
        "Handback does not lower the downgrade fence"
    );
    assert_eq!(
        bound_director.ok(AGENTS_RESULT, json!({"id":lead})),
        Value::Null
    );
    assert_eq!(
        bound_director.ok(AGENTS_RESULT, json!({"id":child})),
        Value::Null
    );
    assert_eq!(
        bound_director.ok(AGENTS_WAIT, json!({"timeoutMs":0}))["deliveries"],
        json!([])
    );
    assert_eq!(
        model_inputs(&world, &director, 1).len(),
        0,
        "quiet handback writes no director prompt"
    );
    assert_eq!(
        model_inputs(&world, &lead, 1).len(),
        1,
        "no synthetic planning continuation"
    );
    assert!(!launch_receipt(&world, &lead, 2).exists());
}

#[test]
fn explicit_resume_of_parked_first_path_uses_no_command_catalogue() {
    resume_first_path(false);
}

#[test]
fn explicit_resume_of_unwritten_path_after_allocated_launch_uses_no_command_catalogue() {
    resume_first_path(true);
}

fn resume_first_path(fail_first_launch: bool) {
    const BLOCK: &str = "Hold the only worker slot.";
    const OPEN: &str = "  /tmp/example with spaces\n\nPlan the change.  ";
    let world = world("\n[limits]\nmax_running = 1\n");
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let gate = hold(&world, BLOCK, "Released the worker slot.");
    let blocker = owner.id(
        AGENTS_SPAWN,
        json!({"role":"worker","cwd":world.path("."),"task":BLOCK}),
    );
    let release = gate.wait_for_peer();
    owner.until(&blocker, "occupy the only worker slot", |row| {
        row["status"] == "thinking"
    });
    let lead = id(
        &owner.ok(PROJECT_CREATE, create_params(&director, 10, OPEN)),
        "leadId",
    );
    assert_eq!(owner.row(&lead)["lifecycle"]["state"], "queued");
    owner.ok(AGENTS_STOP, json!({"id":lead,"mode":"park"}));
    let parked = owner.row(&lead);
    assert_eq!(parked["lifecycle"]["state"], "parked");
    assert_eq!(parked["held"], 1);
    assert!(!launch_receipt(&world, &lead, 1).exists());
    release.release();
    settled(&mut owner, &blocker, 1, "Released the worker slot.");

    let generation = if fail_first_launch {
        // Opening the journal fails AFTER allocating generation 1, but
        // before Pi gets a writer or a prompt. Remove only this obstruction.
        // The synthetic agent directory must be private even under umask 022.
        let journal = world.agent_dir(&lead).join("events.1.log");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&journal)
            .unwrap();
        let error = reject(&mut owner, AGENTS_RESUME, json!({"id":lead}));
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("launch journal"),
            "{error}"
        );
        let failed = owner.row(&lead);
        assert_eq!(failed["lifecycle"]["state"], "failed");
        assert_eq!(failed["held"], 1);
        assert!(!launch_receipt(&world, &lead, 1).exists());
        fs::remove_dir(journal).unwrap();
        2
    } else {
        1
    };
    world.expect_prompt(OPEN, "Received the exact opening.");
    owner.ok(AGENTS_RESUME, json!({"id":lead}));
    settled(&mut owner, &lead, 1, "Received the exact opening.");
    let input = model_inputs(&world, &lead, generation);
    assert_eq!(input.len(), 1);
    assert_eq!(input[0]["message"], OPEN);
    assert_eq!(input[0]["_meta"]["demi"]["origin"], "human");
    let journal = fs::read_to_string(
        world
            .agent_dir(&lead)
            .join(format!("events.{generation}.log")),
    )
    .unwrap();
    assert!(
        !journal.lines().any(|line| {
            let mut fields = line.splitn(4, '\t');
            fields.nth(1) == Some("i")
                && fields
                    .nth(1)
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .is_some_and(|payload| payload["type"] == "get_commands")
        }),
        "verified opening should never consult the command catalogue: {journal}"
    );
}

#[test]
fn queued_implementation_does_not_start_until_exact_pin_and_path_are_admitted() {
    const BLOCK: &str = "Hold the repository writer slot.";
    const DISCUSS: &str = "Consider two isolated changes.";
    const FAIL: &str = "Do not launch into an unverified pre-existing directory.";
    const WORK: &str = "Start from the original bookmark commit.";
    let world = world("\n[limits]\nwriters_per_repo = 1\n");
    let repo = world.init_repo("queue", "seed.txt", "first base\n", true);
    world.jj(
        &repo,
        &[
            "config",
            "set",
            "--repo",
            "revset-aliases.'trunk()'",
            "main",
        ],
    );
    let base = commit(&world, &repo, "main");
    assert_eq!(commit(&world, &repo, "trunk()"), base);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let lead_gate = hold(&world, DISCUSS, "Planning complete.");
    let lead = id(
        &owner.ok(PROJECT_CREATE, create_params(&director, 7, DISCUSS)),
        "leadId",
    );
    let lead_release = lead_gate.wait_for_peer();
    let blocker_gate = hold(&world, BLOCK, "Writer finished its turn.");
    let blocker = owner.id(AGENTS_SPAWN, isolated(&repo, BLOCK, "main"));
    let blocker_release = blocker_gate.wait_for_peer();
    owner.until(&blocker, "hold the only repo writer slot", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "thinking"
    });
    let mut planner = world.agent_client(&lead);
    world.expect_prompt(WORK, "Used the old exact pin.");
    let fail = planner.id(AGENTS_SPAWN, isolated(&repo, FAIL, "main"));
    let succeed = planner.id(
        AGENTS_SPAWN,
        json!({"role":"worker","task":WORK,"cwd":repo,"workspace":{"kind":"isolated"}}),
    );
    for child in [&fail, &succeed] {
        let row = owner.row(child);
        assert_eq!(row["lifecycle"]["state"], "queued");
        assert_eq!(row["workspaceBase"], base);
        assert!(
            !Path::new(&id(&row, "cwd")).exists(),
            "no allocation before admission: {row}"
        );
        assert!(!launch_receipt(&world, child, 1).exists());
    }
    let occupied = PathBuf::from(id(&owner.row(&fail), "cwd"));
    fs::create_dir_all(&occupied).unwrap();
    let keep = occupied.join("keep.txt");
    fs::write(&keep, "do not delete\n").unwrap();
    fs::write(repo.join("seed.txt"), "different base\n").unwrap();
    world.jj(&repo, &["commit", "-m", "Move main after dispatch"]);
    world.jj(&repo, &["bookmark", "set", "main", "-r", "@-"]);
    assert_ne!(commit(&world, &repo, "main"), base);

    blocker_release.release();
    settled(&mut owner, &blocker, 1, "Writer finished its turn.");
    let failed = owner.until(&fail, "refuse occupied isolated path", |row| {
        row["lifecycle"]["state"] == "failed"
    });
    assert_eq!(failed["cwd"], json!(occupied));
    assert_eq!(fs::read_to_string(keep).unwrap(), "do not delete\n");
    assert!(failed["jjWorkspace"].is_null(), "{failed}");
    assert!(
        !launch_receipt(&world, &fail, 1).exists(),
        "no launch in an unverified or fallback checkout"
    );
    assert!(!world.agent_dir(&fail).join("events.1.log").exists());
    settled(&mut owner, &succeed, 1, "Used the old exact pin.");
    let path = assert_implementation(&world, &owner.row(&succeed), &repo, &lead, &base);
    assert_eq!(
        fs::read_to_string(path.join("seed.txt")).unwrap(),
        "first base\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("seed.txt")).unwrap(),
        "different base\n"
    );
    assert_eq!(model_inputs(&world, &succeed, 1).len(), 1);
    // Drain the one success route before releasing the planning exchange.
    let delivery = planner.ok(AGENTS_WAIT, json!({"ids":[succeed],"timeoutMs":0}));
    assert_eq!(delivery["deliveries"][0]["text"], "Used the old exact pin.");
    lead_release.release();
    settled(&mut owner, &lead, 1, "Planning complete.");
}
