//! Offline synthetic image-read transcript journeys.
//!
//! The first test starts from normalized ACP entries and exercises the owner's
//! PTY view directly. The second starts at the fake Pi JSONL boundary and
//! follows tool events through the adapter, daemon history, and PTY replay.
//! Neither fixture executes `read`, opens a provider, or displays real pixels.

use demi_protocol::acp::{
    Content, ContentBlock, ContentChunk, ImageContent, MessageId, SessionUpdate, TextContent,
    ToolCall, ToolCallContent, ToolCallStatus, ToolKind as AcpToolKind,
};
use serde_json::{Value, json};

use crate::common::{Client, WAIT, World, ensure_director, pi_text_exchange, wait};
use crate::pty::{ESC, ScriptedPeer, TuiPty};

const PROMPT: &str = "Inspect two synthetic images";
const READ_NOTE: &str = "Read image file [image/png]";
const PNG_A: &str = "iVBORw0KGgoAAAANSUhEUgAAAAwAAAAHCAIAAACz0DtzAAAAEUlEQVR4nGPgSbhAEDEMa0UAN0dnsT0rW6oAAAAASUVORK5CYII=";
const PNG_B: &str = "iVBORw0KGgoAAAANSUhEUgAAAAUAAAAJCAIAAAB1z3HJAAAAEUlEQVR4nGPYEsCFjBgGmA8AeGUvd5QWz7YAAAAASUVORK5CYII=";
const IMAGE_PLACEHOLDER: char = '\u{10EEEE}';
const KITTY_TRANSFER: &[u8] = b"\x1b_Ga=T,U=1,f=100,";

fn image_read(id: &str, path: &str, data: &str) -> SessionUpdate {
    SessionUpdate::ToolCall(
        ToolCall::new(id.to_owned(), format!("read {path}"))
            .kind(AcpToolKind::Read)
            .status(ToolCallStatus::Completed)
            .content(vec![
                ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new(
                    READ_NOTE,
                )))),
                ToolCallContent::Content(Content::new(ContentBlock::Image(ImageContent::new(
                    data,
                    "image/png",
                )))),
            ]),
    )
}

fn add_normalized(peer: &ScriptedPeer, at: u64, update: SessionUpdate) {
    peer.add_entry(json!({
        "at":at,
        "update":serde_json::to_value(update).expect("serialize normalized ACP update")
    }));
}

fn text_chunk(id: &str, text: &str, assistant: bool) -> SessionUpdate {
    let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(text)))
        .message_id(MessageId::new(id));
    if assistant {
        SessionUpdate::AgentMessageChunk(chunk)
    } else {
        SessionUpdate::UserMessageChunk(chunk)
    }
}

fn seed_normalized_history(peer: &ScriptedPeer) {
    let mut at = 1;
    // A little ordinary prose makes it clear that these read summaries are
    // distinct transcript items alongside user and assistant messages.
    for index in 0..3 {
        add_normalized(
            peer,
            at,
            text_chunk(
                &format!("prompt-{index}"),
                &format!("Earlier synthetic prompt {index:02}"),
                false,
            ),
        );
        at += 1;
        add_normalized(
            peer,
            at,
            text_chunk(
                &format!("reply-{index}"),
                &format!("Earlier synthetic reply {index:02}"),
                true,
            ),
        );
        at += 1;
    }
    add_normalized(peer, at, text_chunk("current-prompt", PROMPT, false));
    at += 1;
    add_normalized(peer, at, image_read("read-a", "shot-a.png", PNG_A));
    at += 1;
    add_normalized(peer, at, image_read("read-b", "shot-b.png", PNG_B));
    at += 1;
    add_normalized(
        peer,
        at,
        text_chunk(
            "current-reply",
            "Both synthetic image reads are complete.",
            true,
        ),
    );
}

fn mode_shown(tui: &TuiPty, mode: &str) -> bool {
    tui.screen_rows()
        .get(1)
        .is_some_and(|row| row.starts_with("To ") && row.split_whitespace().last() == Some(mode))
}

fn read_summary_shown(tui: &TuiPty, path: &str, dimensions: &str) -> bool {
    tui.screen_rows()
        .iter()
        .any(|row| row.contains(path) && row.contains("image/png") && row.contains(dimensions))
}

fn text_cell(tui: &TuiPty, needle: &str) -> (u16, u16) {
    use unicode_width::UnicodeWidthStr;

    tui.screen_rows()
        .iter()
        .enumerate()
        .find_map(|(y, row)| {
            row.find(needle).map(|byte| {
                let col = row[..byte].width() + needle.width() / 2 + 1;
                ((y + 1) as u16, col as u16)
            })
        })
        .unwrap_or_else(|| panic!("{needle:?} is not visible:\n{}", tui.screen()))
}

fn click_text(tui: &mut TuiPty, needle: &str) {
    let (row, col) = text_cell(tui, needle);
    // SGR mouse coordinates are one-based, as used by the existing PTY
    // journeys. Clicking the title itself exercises its exact transcript hit.
    tui.key(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").as_bytes());
}

fn transcript_focus(tui: &mut TuiPty) {
    // The first Escape leaves Insert mode; the second moves to the transcript.
    tui.key(&[ESC, ESC].concat());
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn contains_bytes_after(tui: &TuiPty, offset: usize, needle: &[u8]) -> bool {
    contains_bytes(tui.output().get(offset..).unwrap_or_default(), needle)
}

fn placeholder_count(tui: &TuiPty) -> usize {
    tui.screen()
        .chars()
        .filter(|character| *character == IMAGE_PLACEHOLDER)
        .count()
}

fn synthetic_pi_exchange() -> Value {
    let tool = |id: &str, path: &str| {
        json!({
            "type":"toolCall",
            "id":id,
            "name":"read",
            "arguments":{"path":path}
        })
    };
    let result = |data: &str| {
        json!({"content":[
            {"type":"text","text":READ_NOTE},
            {"type":"image","mimeType":"image/png","data":data}
        ]})
    };
    let mut exchange = pi_text_exchange(PROMPT, "Both synthetic image reads are complete.");
    exchange["emit"].as_array_mut().unwrap().splice(
        3..6,
        [
            json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":"read-a","toolName":"read"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":"read-b","toolName":"read"}}}),
            json!({"record":{"type":"message_end","message":{"role":"assistant","stopReason":"toolUse","content":[tool("read-a","shot-a.png"),tool("read-b","shot-b.png")]}}}),
            json!({"record":{"type":"tool_execution_start","toolCallId":"read-a","toolName":"read","args":{"path":"shot-a.png"}}}),
            json!({"record":{"type":"tool_execution_end","toolCallId":"read-a","toolName":"read","isError":false,"result":result(PNG_A)}}),
            json!({"record":{"type":"tool_execution_start","toolCallId":"read-b","toolName":"read","args":{"path":"shot-b.png"}}}),
            json!({"record":{"type":"tool_execution_end","toolCallId":"read-b","toolName":"read","isError":false,"result":result(PNG_B)}}),
            json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Both synthetic image reads are complete."}}}),
            json!({"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Both synthetic image reads are complete."}]}}}),
        ],
    );
    exchange
}

#[test]
fn normalized_image_fixture_keeps_quiet_summary_and_exact_preview_selectable() {
    // This peer serves normalized ACP history directly; it does not model Pi's
    // tool execution. Kitty is acknowledged by this synthetic PTY only. We
    // assert terminal bytes and parsed cells, never what a graphics terminal
    // would actually paint as pixels.
    let world = World::socket_only();
    let peer = ScriptedPeer::start(&world, "plain");
    seed_normalized_history(&peer);

    let mut tui = TuiPty::spawn_with_pixels(&world, 28, 110, 880, 448, &[("TERM", "xterm-kitty")]);
    let probe = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";
    tui.wait_for("synthetic Kitty capability query", WAIT, |t| {
        t.output_contains(probe)
    });
    tui.send(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22;52c");
    tui.wait_for("Quiet replays both readable image summaries", WAIT, |t| {
        mode_shown(t, "Quiet")
            && read_summary_shown(t, "shot-a.png", "12×7")
            && read_summary_shown(t, "shot-b.png", "5×9")
    });
    assert!(!tui.shown(READ_NOTE));
    assert!(
        !tui.output_contains(KITTY_TRANSFER),
        "Quiet should not transmit image pixels before an explicit preview"
    );

    // Two normalized image reads compete for the same action. Click the exact
    // first heading to open only its preview, not its text result or the other
    // image. The real-daemon journey below also exercises keyboard refolding.
    click_text(&mut tui, "shot-a.png");
    tui.wait_for("exact first image preview", WAIT, |t| {
        contains_bytes(t.output(), PNG_A.as_bytes())
    });
    assert!(!contains_bytes(tui.output(), PNG_B.as_bytes()));
    assert!(!tui.shown(READ_NOTE));
    assert!(placeholder_count(&tui) > 0);
    click_text(&mut tui, "shot-a.png");
    tui.wait_for("normalized image preview refold", WAIT, |t| {
        read_summary_shown(t, "shot-a.png", "12×7") && placeholder_count(t) == 0
    });
    assert!(!tui.shown(READ_NOTE));
    tui.quit();

    // Non-Kitty fallback is a separate synthetic PTY byte stream, not a pixel
    // test. It replays the same normalized fixture and supplies a text label.
    let mut fallback = TuiPty::spawn(&world, 22, 54, &[("TERM", "xterm-256color")]);
    fallback.wait_for("read summary on a non-Kitty terminal", WAIT, |t| {
        mode_shown(t, "Quiet") && read_summary_shown(t, "shot-a.png", "12×7")
    });
    assert!(fallback.output_contains(probe));
    assert!(!fallback.output_contains(KITTY_TRANSFER));
    click_text(&mut fallback, "shot-a.png");
    fallback.wait_for("text fallback for the selected image", WAIT, |t| {
        t.shown("[image: image/png 12×7]")
    });
    assert!(!fallback.output_contains(KITTY_TRANSFER));
    assert!(!fallback.shown(READ_NOTE));
    fallback.quit();
}

fn send_and_wait_reply(owner: &mut Client, id: &str, prompt: &str, reply: &str) {
    owner.ok("agents.send", json!({"id":id,"text":prompt}));
    let mut observed = Value::Null;
    assert!(
        wait(|| {
            observed = owner.transcript(id);
            observed["entries"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["update"]["sessionUpdate"] == "agent_message_chunk"
                        && entry["update"]["content"]["text"] == reply
                })
            })
        }),
        "scripted Pi did not produce {reply:?}: {observed}"
    );
    owner.idle(id);
}

#[test]
fn scripted_pi_read_tool_events_replay_and_follow_the_real_chat_mode_journey() {
    // This World uses the repository's strict fake Pi peer and real offline
    // adapter/daemon path. The paths intentionally have no files: the script
    // reports synthetic read results but never executes Pi's read tool.
    let mut world = World::sandbox();
    let mut cases: Vec<_> = (0..8)
        .map(|index| {
            pi_text_exchange(
                &format!("Earlier synthetic prompt {index:02}"),
                &format!("Earlier synthetic reply {index:02}"),
            )
        })
        .collect();
    cases.push(synthetic_pi_exchange());
    world.expect_case("director", cases);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    for index in 0..8 {
        send_and_wait_reply(
            &mut owner,
            &director,
            &format!("Earlier synthetic prompt {index:02}"),
            &format!("Earlier synthetic reply {index:02}"),
        );
    }
    send_and_wait_reply(
        &mut owner,
        &director,
        PROMPT,
        "Both synthetic image reads are complete.",
    );

    let history = owner.transcript(&director);
    let entries = history["entries"].as_array().expect("transcript entries");
    let tools: Vec<_> = entries
        .iter()
        .filter(|entry| entry["update"]["sessionUpdate"] == "tool_call")
        .collect();
    assert_eq!(tools.len(), 2, "normalized tool history: {history}");
    for (tool, id, path, data) in [
        (&tools[0], "read-a", "shot-a.png", PNG_A),
        (&tools[1], "read-b", "shot-b.png", PNG_B),
    ] {
        let update = &tool["update"];
        assert_eq!(update["toolCallId"], id);
        assert_eq!(update["title"], format!("read {path}"));
        assert_eq!(update["status"], "completed");
        assert_eq!(update["content"][0]["content"]["text"], READ_NOTE);
        assert_eq!(update["content"][1]["content"]["mimeType"], "image/png");
        assert_eq!(update["content"][1]["content"]["data"], data);
        assert_eq!(update["rawOutput"]["content"][1]["data"], "");
        assert_eq!(
            update["rawOutput"]["content"][1]["omittedBytes"],
            data.len()
        );
        assert!(!world.path(&format!("work/{path}")).exists());
    }

    // Start only after settlement to exercise the ordinary daemon transcript
    // page replay, not an event-only display. Kitty is simulated in this PTY;
    // the assertions below cover byte emission and cells, not rendered pixels.
    let mut tui = TuiPty::spawn_with_pixels(&world, 28, 110, 880, 448, &[("TERM", "xterm-kitty")]);
    let probe = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";
    tui.wait_for("synthetic Kitty capability query", WAIT, |t| {
        t.output_contains(probe)
    });
    tui.send(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22;52c");
    tui.wait_for("history-replayed Quiet image summaries", WAIT, |t| {
        mode_shown(t, "Quiet")
            && read_summary_shown(t, "shot-a.png", "12×7")
            && read_summary_shown(t, "shot-b.png", "5×9")
    });
    assert!(!tui.shown(READ_NOTE));
    assert!(!tui.output_contains(KITTY_TRANSFER));

    click_text(&mut tui, "shot-a.png");
    tui.wait_for("exact first read preview", WAIT, |t| {
        contains_bytes(t.output(), PNG_A.as_bytes())
    });
    assert!(!contains_bytes(tui.output(), PNG_B.as_bytes()));
    assert!(!tui.shown(READ_NOTE));

    // The first visit to All starts folded even though Quiet has a preview.
    // Image B is emitted automatically without opening either result body.
    transcript_focus(&mut tui);
    let all_start = tui.output().len();
    tui.key(b" v");
    tui.wait_for("All auto thumbnail from the other read", WAIT, |t| {
        mode_shown(t, "All") && contains_bytes_after(t, all_start, PNG_B.as_bytes())
    });
    assert!(!tui.shown(READ_NOTE));
    assert!(placeholder_count(&tui) > 0);
    let all_placeholders = placeholder_count(&tui);

    // Exact click expands All details; another click refolds them.
    click_text(&mut tui, "shot-b.png");
    tui.wait_for("All read details expanded", WAIT, |t| t.shown(READ_NOTE));
    transcript_focus(&mut tui);
    tui.key(b"\r");
    tui.wait_for("Enter refolds the selected All result", WAIT, |t| {
        !t.shown(READ_NOTE)
    });

    // Returning to the visited Quiet view restores its own explicit preview.
    transcript_focus(&mut tui);
    tui.key(b" v");
    tui.wait_for("Quiet restores its preview", WAIT, |t| {
        mode_shown(t, "Quiet") && placeholder_count(t) > 0
    });
    assert!(placeholder_count(&tui) < all_placeholders);
    click_text(&mut tui, "shot-a.png");
    tui.wait_for("Quiet refold", WAIT, |t| {
        read_summary_shown(t, "shot-a.png", "12×7") && placeholder_count(t) == 0
    });
    assert!(!tui.shown(READ_NOTE));

    // Resize at a phone-width reference size, then scroll the real replayed
    // history with supported transcript keys and return to the read summaries.
    tui.resize(22, 54);
    tui.wait_for("54-column Quiet summary", WAIT, |t| {
        mode_shown(t, "Quiet") && read_summary_shown(t, "shot-a.png", "12×7")
    });
    transcript_focus(&mut tui);
    for _ in 0..32 {
        tui.key(b"k");
    }
    tui.wait_for("earlier replayed conversation", WAIT, |t| {
        t.shown("Earlier synthetic prompt 00")
    });
    for _ in 0..32 {
        tui.key(b"j");
    }
    tui.wait_for("read summaries after returning to the tail", WAIT, |t| {
        read_summary_shown(t, "shot-a.png", "12×7") && read_summary_shown(t, "shot-b.png", "5×9")
    });
    tui.quit();

    // No graphics capability: the explicit preview is a bounded text label.
    let mut fallback = TuiPty::spawn(&world, 22, 54, &[("TERM", "xterm-256color")]);
    fallback.wait_for("non-Kitty history replay", WAIT, |t| {
        mode_shown(t, "Quiet") && read_summary_shown(t, "shot-a.png", "12×7")
    });
    assert!(fallback.output_contains(probe));
    assert!(!fallback.output_contains(KITTY_TRANSFER));
    click_text(&mut fallback, "shot-a.png");
    fallback.wait_for("non-Kitty image label", WAIT, |t| {
        t.shown("[image: image/png 12×7]")
    });
    assert!(!fallback.output_contains(KITTY_TRANSFER));
    assert!(!fallback.shown(READ_NOTE));
    fallback.quit();
}
