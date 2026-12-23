//! Bracketed paste in General, through the real decoder and writer journal.
use std::time::Duration;

use super::{chat_addressed_to, quit_case, wait_chat_state, wait_shown};
use crate::common::{WAIT, World, pi_text_exchange};
use crate::fresh::prompt_frames;
use crate::pty::{ESC, TuiPty};

fn general_draft() -> (World, String, TuiPty) {
    let world = World::for_tui();
    let mut tui = TuiPty::spawn(&world, 28, 54, &[]);
    wait_chat_state(&mut tui, "director", "idle");
    let id = world.idle("director")["id"].as_str().unwrap().to_owned();
    tui.send(b"iPRIVATE");
    tui.wait_for("private General draft", WAIT, |t| t.inserting("PRIVATE"));
    (world, id, tui)
}

fn send_once(world: &World, id: &str, tui: &mut TuiPty, expected: &str) {
    assert!(chat_addressed_to(tui, "director"));
    assert!(prompt_frames(world, id, 1).is_empty());
    world.expect_case(
        "director",
        vec![pi_text_exchange(expected, "deliberate send")],
    );
    tui.send(b"\r");
    wait_shown(tui, "deliberate send");
    quit_case(world, tui);
    let prompts = prompt_frames(world, id, 1);
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["message"], expected);
}

fn check_refusal(world: &World, id: &str, tui: &mut TuiPty, mode: &str) {
    tui.wait_for("visible refusal without a prompt", WAIT, |t| {
        let prompts = prompt_frames(world, id, 1);
        assert!(prompts.is_empty(), "paste reached Pi: {prompts:?}");
        t.shown("Paste refused")
    });
    // Release any trailing legacy Enter, then press and release a distinct
    // Enter. Neither the burst nor a new press may accept the old draft.
    tui.key(b"\x1b[13;1:3u\x1b[13;1:1u\x1b[13;1:3u");
    assert!(tui.shown("Paste refused"), "{}", tui.screen());
    assert!(prompt_frames(world, id, 1).is_empty());
    tui.send(ESC);
    tui.wait_for("Esc dismisses only the refusal", WAIT, |t| {
        !t.shown("Paste refused")
            && chat_addressed_to(t, "director")
            && t.footer().trim_start().starts_with(mode)
    });
    if mode == "NORMAL" {
        tui.send(b"i");
    }
    edit_and_send(world, id, tui);
}

fn edit_and_send(world: &World, id: &str, tui: &mut TuiPty) {
    tui.wait_for("original draft and cursor", WAIT, |t| {
        chat_addressed_to(t, "director") && t.inserting("PRIVATE")
    });
    // Only a visibly different, deliberate send can satisfy the peer.
    tui.send(b" approved");
    tui.wait_for("edited draft", WAIT, |t| t.inserting("PRIVATE approved"));
    send_once(world, id, tui, "PRIVATE approved");
}

fn late_escape(tui: &mut TuiPty) {
    // This must be a lone legacy ESC, not the CSI-u Esc used for dismissal.
    tui.send(b"\x1b");
    tui.collect(Duration::from_millis(160));
    tui.wait_for("raw Esc left Insert", WAIT, |t| {
        t.footer().trim_start().starts_with("NORMAL") && t.shown("PRIVATE")
    });
}

#[test]
fn late_opener_never_turns_embedded_newlines_into_send() {
    let (world, id, mut tui) = general_draft();
    late_escape(&mut tui);
    tui.send(b"[200~important question\r\nnot a send\x1b[201~");
    check_refusal(&world, &id, &mut tui, "NORMAL");
}

#[test]
fn late_partial_opener_and_trailing_enter_cannot_send() {
    let (world, id, mut tui) = general_draft();
    late_escape(&mut tui);
    tui.key(b"[2");
    tui.send(b"00~important question\r\nnot a send\x1b[201~\r");
    check_refusal(&world, &id, &mut tui, "NORMAL");
}

#[test]
fn oversized_paste_blocks_same_burst_enter() {
    let (world, id, mut tui) = general_draft();
    let mut frame = b"\x1b[200~".to_vec();
    frame.resize(frame.len() + 1024 * 1024 + 1, b'x');
    frame.extend_from_slice(b"\x1b[201~\r");
    tui.send(&frame);
    check_refusal(&world, &id, &mut tui, "INSERT");
}

#[test]
fn invalid_utf8_paste_blocks_same_burst_enter() {
    let (world, id, mut tui) = general_draft();
    tui.send(b"\x1b[200~bad\xffbytes\r\n q\x1b[201~\r");
    check_refusal(&world, &id, &mut tui, "INSERT");
}

#[test]
fn unfinished_dcs_quarantines_keys_until_ctrl_x_restores_the_draft() {
    let (world, id, mut tui) = general_draft();
    tui.send(b"\x1bPiNO\r q");
    tui.wait_for("recovery hint for unfinished DCS", WAIT, |t| {
        t.shown("Waiting for terminal data") && t.shown("Ctrl+x")
    });
    assert!(prompt_frames(&world, &id, 1).is_empty());
    tui.send(b"\x18"); // Legacy Ctrl+x (CAN), not another control sequence.
    tui.wait_for("DCS canceled", WAIT, |t| {
        !t.shown("Waiting for terminal data")
    });
    edit_and_send(&world, &id, &mut tui);
}

#[test]
fn multiline_pastes_with_split_and_whole_terminators_are_literal_until_enter() {
    let (world, id, mut tui) = general_draft();
    tui.key(b"\x1b[200~%diINJECTED\r\n q\x1b[20");
    assert!(tui.inserting("PRIVATE"), "{}", tui.screen());
    tui.send(b"1~");
    wait_shown(&mut tui, "PRIVATE%diINJECTED");
    tui.paste(b" first\r\nsecond");
    wait_shown(&mut tui, "second");
    send_once(
        &world,
        &id,
        &mut tui,
        "PRIVATE%diINJECTED\n q first\nsecond",
    );
}
