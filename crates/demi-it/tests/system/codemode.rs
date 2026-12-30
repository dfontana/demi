//! Stock Pi-shaped tool events, with no actual script, files or network.
use crate::common::{WAIT, World, ensure_director, pi_text_exchange};
use crate::pty::{ESC, TuiPty};
use serde_json::json;

fn toggle_mode(tui: &mut TuiPty) {
    tui.key(&[ESC, ESC].concat());
    tui.key(b" v");
}

fn row(tui: &TuiPty, text: &str) -> usize {
    tui.screen_rows()
        .iter()
        .position(|line| line.contains(text))
        .unwrap()
}

fn click(tui: &mut TuiPty, text: &str) {
    let row = row(tui, text) + 1;
    tui.key(format!("\x1b[<0;10;{row}M\x1b[<0;10;{row}m").as_bytes());
}

#[test]
fn nested_calls_stream_and_replay_in_all_without_changing_quiet() {
    let mut world = World::sandbox();
    let gate = world.pi_gate("first nested call");
    let mut exchange = pi_text_exchange("Inspect the sample", "Inspection complete.");
    let args = json!({"code":"// hidden-script\nreturn await tools.read({path:'a.rs'})"});
    let call = json!({"type":"toolCall","id":"root","name":"codemode","arguments":args});
    exchange["emit"].as_array_mut().unwrap().splice(
        3..3,
        [
            json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":"root","toolName":"codemode"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_end","toolCall":call}}}),
            json!({"record":{"type":"message_end","message":{"role":"assistant","stopReason":"toolUse","content":[call]}}}),
            json!({"record":{"type":"tool_execution_start","toolName":"codemode","toolCallId":"root","args":args}}),
            json!({"record":{"type":"tool_execution_start","toolName":"read","toolCallId":"root/1","parentToolCallId":"root","args":{"path":"a.rs"}}}),
            json!({"record":{"type":"tool_execution_update","toolName":"read","toolCallId":"root/1","parentToolCallId":"root","partialResult":{"content":[{"type":"text","text":"pending"}]}}}),
            json!({"wait":gate.path()}),
            json!({"record":{"type":"tool_execution_start","toolName":"web_fetch","toolCallId":"root/2","parentToolCallId":"root","args":{"url":"docs"}}}),
            json!({"record":{"type":"tool_execution_end","toolName":"web_fetch","toolCallId":"root/2","parentToolCallId":"root","result":{"content":[{"type":"text","text":"Notes\n\n[Details](https://example.org/long-synthetic-document)"}]}}}),
            json!({"record":{"type":"tool_execution_end","toolName":"read","toolCallId":"root/1","parentToolCallId":"root","result":{"content":[{"type":"text","text":"one\ntwo"}]}}}),
            json!({"record":{"type":"tool_execution_end","toolName":"codemode","toolCallId":"root","result":{"content":[{"type":"text","text":"Script completed\nMultiline result with enough detail to wrap in a narrow window."}]}}}),
        ],
    );
    world.expect_case("director", vec![exchange]);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let id = ensure_director(&mut owner);
    let clipboard = world.path("tool-selection");
    let mut tui = TuiPty::spawn(
        &world,
        22,
        40,
        &[("DEMI_IT_CLIPBOARD_FILE", clipboard.to_str().unwrap())],
    );
    tui.wait_for("General", WAIT, |t| {
        t.shown("To director ") && t.shown("Quiet")
    });
    toggle_mode(&mut tui);
    tui.wait_for("All", WAIT, |t| t.shown("All"));
    owner.ok("agents.send", json!({"id":id,"text":"Inspect the sample"}));
    let release = gate.wait_for_peer();
    tui.wait_for("running child", WAIT, |t| {
        t.shown("└─ read ◐ a.rs  1 lines")
    });
    release.release();
    tui.wait_for("both completed", WAIT, |t| t.shown("Inspection complete."));
    owner.idle(&id);
    assert!(tui.shown("├─ read ✓ a.rs  2 lines") && tui.shown("└─ web_fetch ✓ docs"));
    let read = row(&tui, "├─ read");
    assert!(tui.cell(read, 3).unwrap().dim());
    assert!(tui.cell(read, 6).unwrap().bold());
    // Drag from 'read' through 'web_fetch' across the decorative elbow.
    let (from, to) = (read + 1, read + 2);
    tui.key(format!("\x1b[<0;7;{from}M\x1b[<32;15;{to}M\x1b[<0;15;{to}m").as_bytes());
    tui.wait_for("selected rows copied", WAIT, |_| clipboard.is_file());
    assert_eq!(
        std::fs::read_to_string(clipboard).unwrap(),
        "read ✓ a.rs  2 lines\nweb_fetch"
    );
    click(&mut tui, "codemode ✓");
    tui.wait_for("multiline result", WAIT, |t| {
        t.shown("│ Multiline result") && t.shown("│ detail to wrap")
    });
    click(&mut tui, "web_fetch ✓");
    tui.wait_for("child link", WAIT, |t| t.shown("Details"));
    assert!(
        tui.output_contains(b"\x1b]8;;https://example.org/long-synthetic-document\x1b\\Details")
    );
    // Another expansion takes the transcript over the viewport height.
    // Scroll back to the prompt and forward to the answer without moving
    // the results away from their headings or folding the group.
    click(&mut tui, "read ✓ a.rs");
    tui.key(&[ESC, ESC].concat());
    tui.key(b"kkkk");
    tui.wait_for("prompt above expanded calls", WAIT, |t| {
        t.shown("Inspect the sample") && !t.shown("Inspection complete.")
    });
    assert!(tui.shown("│    one") && tui.shown("│    two"));
    tui.key(b"jjjj");
    tui.wait_for("tail below expanded calls", WAIT, |t| {
        t.shown("Inspection complete.") && t.shown("└─ web_fetch") && t.shown("Details")
    });
    assert!(!tui.output_contains(b"hidden-script"));
    toggle_mode(&mut tui);
    tui.wait_for("Quiet", WAIT, |t| {
        t.shown("Quiet") && t.shown("Inspection complete.")
    });
    assert!(!tui.shown("a.rs") && !tui.shown("codemode") && !tui.shown("Details"));
    assert!(tui.quit().success());

    let live = owner.transcript(&id);
    owner.ok("agents.stop", json!({"id":id,"mode":"kill"}));
    assert_eq!(owner.transcript(&id)["entries"], live["entries"]);
    let mut tui = TuiPty::spawn(&world, 22, 40, &[]);
    tui.wait_for("replayed Quiet response", WAIT, |t| {
        t.shown("Quiet") && t.shown("Inspection complete.")
    });
    toggle_mode(&mut tui);
    for (rows, cols) in [(22, 40), (28, 54), (24, 120)] {
        tui.resize(rows, cols);
        tui.wait_for("replayed tools", WAIT, |t| {
            t.shown("web_fetch ✓") && t.shown(&"─".repeat(usize::from(cols)))
        });
        assert!(tui.shown("├─ read ✓ a.rs  2 lines") && tui.shown("└─ web_fetch ✓ docs"));
    }
    assert!(tui.quit().success());
}
