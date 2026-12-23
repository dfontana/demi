//! A valid terminal reply can be split just after ESC. Once that byte has
//! canceled the transfer, the rest of DATA must not act as editor commands.
use std::time::Duration;

use super::*;

fn general() -> (World, String, TuiPty) {
    let mut world = import_world(Terminal::Clipboard);
    world.start_daemon(&[]);
    let director = ensure_director(&mut world.client());
    let mut tui = TuiPty::spawn(&world, 24, 120, &[("TERM", "xterm-256color")]);
    negotiate(&mut tui, true);
    tui.wait_for("General", WAIT, |t| {
        addressed(t, "director") && t.shown("General")
    });
    tui.send(b"iabc");
    tui.wait_for("initial draft", WAIT, |t| t.inserting("abc"));
    (world, director, tui)
}

fn deliver(tui: &mut TuiPty, reply: &str, delayed: bool, canceled: &str) {
    if !delayed {
        tui.send(reply.as_bytes());
        return;
    }
    // Split the actual DATA opener, not the grant, OK or final frame.
    tui.send(b"\x1b");
    tui.collect(Duration::from_millis(160));
    tui.wait_for(canceled, WAIT, |t| {
        t.footer().contains("NORMAL") && t.shown(canceled)
    });
    tui.send(reply.strip_prefix('\x1b').unwrap().as_bytes());
    tui.send(b"i"); // A real key immediately after the final frame.
}

fn edit_and_send(
    world: &World,
    director: &str,
    tui: &mut TuiPty,
    draft: &str,
    file: Option<&Path>,
) {
    tui.send(b" now");
    let edited = format!("{draft} now");
    // Wait for the real edit, not just INSERT (a leaked 'i' can do that).
    // Compare the whole draft against the journal, even if framing leaked.
    tui.wait_for("deliberate edit in General", WAIT, |t| {
        addressed(t, "director") && t.footer().contains("INSERT") && t.shown(" now")
    });
    let exact_draft = composer(tui, &edited).is_some();
    let screen = tui.screen();
    assert!(prompts(world, director).is_empty(), "{screen}");
    let (text, exchange) = if let Some(path) = file {
        let text = attachment_prompt(&edited, path);
        let exchange = idle_exchange(&text, REPLY);
        (text, exchange)
    } else {
        assert!(!tui.shown("Alt+d"), "{screen}");
        assert!(cached_payloads(&world.path("cache/demi/terminal-imports-v1")).is_empty());
        let exchange = pi_text_exchange(&edited, REPLY);
        (edited, exchange)
    };
    world.expect_case("director", vec![exchange]);
    tui.send(b"\r");
    assert!(wait(|| !prompts(world, director).is_empty()), "{screen}");
    assert_eq!(prompts(world, director), [text], "{screen}");
    assert!(exact_draft, "{screen}");
    show(tui, REPLY);
    tui.quit();
}

#[test]
fn clipboard_text_data_after_lone_escape_is_not_input() {
    for delayed in [false, true] {
        let (world, director, mut tui) = general();
        let [ok, data, done] = clipboard_reply(&mut tui, 0, "dGV4dC9wbGFpbg==", &base64(b" paste"));
        tui.send(ok.as_bytes());
        show(&mut tui, "Esc cancel paste");
        deliver(
            &mut tui,
            &format!("{data}{done}"),
            delayed,
            "Paste canceled",
        );
        let draft = if delayed { "abc" } else { "abc paste" };
        if !delayed {
            tui.wait_for("clipboard text inserted", WAIT, |t| t.inserting(draft));
        }
        edit_and_send(&world, &director, &mut tui, draft, None);
    }
}

#[test]
fn a_split_reply_never_rearms_held_enter_after_a_blocked_paste_send() {
    for denied in [true, false] {
        let (world, director, mut tui) = general();
        let [ok, data, done] = clipboard_reply(&mut tui, 0, "dGV4dC9wbGFpbg==", &base64(b" paste"));
        tui.send(ok.as_bytes());
        show(&mut tui, "Esc cancel paste");
        tui.send(b"\r");
        show(&mut tui, "Not sent");
        let late = if denied {
            tui.send(done.replace("DONE", "EPERM").as_bytes());
            show(&mut tui, "clipboard access was denied");
            // Even an unrelated late passive reply must not turn a repeat
            // into a fresh press after the read has already failed.
            "\x1b]99;i=q:p=?;unfocused\x1b\\".to_string()
        } else {
            format!("{data}{done}")
        };
        tui.send(b"\x1b");
        tui.collect(Duration::from_millis(175));
        assert!(tui.footer().contains("NORMAL"), "{}", tui.screen());
        tui.send(&[&late.as_bytes()[1..], b"\r\r"].concat());
        tui.collect(Duration::from_millis(200));
        assert!(prompts(&world, &director).is_empty(), "{}", tui.screen());
        assert!(
            tui.shown("abc") && tui.footer().contains("NORMAL"),
            "{}",
            tui.screen()
        );

        // Both an explicit key-up and a quiet legacy interval permit a
        // deliberate send, without needing to edit the retained draft.
        if denied {
            tui.send(b"\x1b[13;1:3u");
        } else {
            tui.collect(Duration::from_millis(1000));
        }
        world.expect_case("director", vec![pi_text_exchange("abc", REPLY)]);
        tui.send(b"\r");
        show(&mut tui, REPLY);
        assert_eq!(prompts(&world, &director), ["abc"]);
        tui.quit();
    }
}

#[test]
fn modified_enter_bursts_cannot_submit_newly_pasted_text_before_release() {
    let alt = b"\x1b\r".as_slice();
    let plain = b"\r".as_slice();
    for (press, repeat) in [
        (alt, alt),
        (b"\x1b[13;33u", plain), // Meta released before Enter
        (b"\x1b[13;5u", plain),  // Control released before Enter
        (plain, alt),
    ] {
        let (world, director, mut tui) = general();
        let [ok, data, done] = clipboard_reply(&mut tui, 0, "dGV4dC9wbGFpbg==", &base64(b" paste"));
        tui.send(ok.as_bytes());
        tui.send(press);
        show(&mut tui, "Not sent");
        tui.send(&[data.as_bytes(), done.as_bytes(), repeat].concat());
        tui.collect(Duration::from_millis(200));
        assert!(prompts(&world, &director).is_empty(), "{}", tui.screen());
        assert!(tui.inserting("abc paste"), "{}", tui.screen());

        let mut exchange = pi_text_exchange("abc paste", REPLY);
        if press == alt {
            exchange["expect"]["streamingBehavior"] = json!("followUp");
        }
        world.expect_case("director", vec![exchange]);
        tui.send(b"\x1b[13;3:3u"); // Enter released with Alt still down
        tui.send(press);
        show(&mut tui, REPLY);
        assert_eq!(prompts(&world, &director), ["abc paste"]);
        tui.quit();
    }
}

#[test]
fn drop_file_data_after_lone_escape_is_not_input() {
    for delayed in [false, true] {
        let (world, director, mut tui) = general();
        let id = arm(&mut tui, 0);
        start_drop_at(&mut tui, id, &hostname(&world), 120, "director", "abc");
        let since = tui.output().len();
        uri_offer(&mut tui, id, &world.path("absent/drop.bin"), true);
        let request = format!("t=r:i={id}:x=3:y=1");
        await_frame(&mut tui, since, &request);
        let reply = format!("{}{}", file_data(id), osc(&request));
        deliver(&mut tui, &reply, delayed, "Copy canceled");
        if delayed {
            await_frame(&mut tui, since, &format!("t=r:i={id}:o=0"));
            assert!(frame(&tui, since, |b| b == format!("t=r:i={id}:o=1")).is_none());
            edit_and_send(&world, &director, &mut tui, "abc", None);
        } else {
            await_frame(&mut tui, since, &format!("t=r:i={id}:o=1"));
            show(&mut tui, "1 file · Alt+d remove · drop.bin");
            let files = cached_payloads(&world.path("cache/demi/terminal-imports-v1"));
            assert_eq!(files.len(), 1);
            assert_eq!(fs::read(&files[0]).unwrap(), WIRE_BYTES);
            edit_and_send(&world, &director, &mut tui, "abc", Some(&files[0]));
        }
    }
}
