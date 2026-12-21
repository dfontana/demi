//! General keeps completed unsent references with the same director's local
//! draft. Only a new, explicit Enter can project them into a fresh Pi session.

use super::*;
use crate::fresh::{
    conversation, normalized_screen, prompt_frames, submit_fresh_with_released_enter,
    wait_for_generation,
};

const DIRECTOR: &str = "director";
const FILE_CHIP: &str = "1 file · Alt+d remove · drop.bin";
const START_FRESH: &str = "Enter start fresh · Esc cancel";

fn general(world: &World, rows: u16, cols: u16, draft: &str) -> TuiPty {
    let mut tui = TuiPty::spawn(world, rows, cols, &[("TERM", "xterm-256color")]);
    negotiate(&mut tui, true);
    tui.wait_for("direct General", WAIT, |t| {
        addressed(t, DIRECTOR) && t.shown("General")
    });
    tui.send(format!("i{draft}").as_bytes());
    tui.wait_for("General composer", WAIT, |t| t.inserting(draft));
    tui
}

#[test]
fn escape_cancels_the_transfer_even_when_file_completion_keeps_general_in_insert() {
    for paste in [true, false] {
        let mut world = import_world(Terminal::Clipboard);
        world.start_daemon(&[]);
        let director = ensure_director(&mut world.client());
        let draft = "@w";
        let mut tui = general(&world, 22, 40, draft);
        show(&mut tui, "Files");
        let id = arm(&mut tui, 0);
        let since = tui.output().len();
        let late = if paste {
            let answer = begin_png(&mut tui, since);
            show(&mut tui, "Esc cancel paste");
            answer
        } else {
            start_drop_at(&mut tui, id, &hostname(&world), 40, DIRECTOR, draft);
            uri_offer(&mut tui, id, &world.path("absent/drop.bin"), true);
            await_frame(&mut tui, since, &format!("t=r:i={id}:x=3:y=1"));
            file_chunk(&mut tui, id);
            show(&mut tui, &format!("Copying files · {} B", WIRE_BYTES.len()));
            osc(&format!("t=r:i={id}:x=3:y=1"))
        };
        tui.key(ESC);
        tui.key(late.as_bytes());
        show(
            &mut tui,
            if paste {
                "Paste canceled"
            } else {
                "Copy canceled"
            },
        );
        if !paste {
            await_frame(&mut tui, since, &format!("t=r:i={id}:o=0"));
            assert!(frame(&tui, since, |b| b == format!("t=r:i={id}:o=1")).is_none());
        }
        assert!(
            tui.inserting(draft) && !tui.shown("Alt+d"),
            "{}",
            tui.screen()
        );
        assert!(cached_payloads(&world.path("cache/demi/terminal-imports-v1")).is_empty());
        assert!(prompts(&world, &director).is_empty());
        tui.quit();
    }
}

#[test]
fn completing_a_path_cannot_also_send_the_attachment_on_a_legacy_enter_burst() {
    let mut world = import_world(Terminal::Clipboard);
    fs::write(world.path("work/witness.md"), b"demo").unwrap();
    world.start_daemon(&[]);
    let director = ensure_director(&mut world.client());
    let mut tui = general(&world, 22, 40, "");
    paste_png(&mut tui, "");
    tui.key(b"@w");
    show(&mut tui, "witness.md");
    tui.key(b"\r\r");
    tui.collect(std::time::Duration::from_millis(350));
    assert!(prompts(&world, &director).is_empty(), "{}", tui.screen());
    assert!(
        tui.shown("witness.md") && !tui.shown("Files ·") && png_chip(&tui),
        "{}",
        tui.screen()
    );
    tui.quit();
}

fn offer_drop(tui: &mut TuiPty, world: &World, cols: u16, since: usize) -> u32 {
    tui.wait_for("drop target is the director draft", WAIT, |t| {
        addressed(t, DIRECTOR) && composer(t, DRAFT).is_some()
    });
    let id = arm(tui, since);
    start_drop_for(tui, id, &hostname(world), cols, DIRECTOR);
    let since = tui.output().len();
    uri_offer(tui, id, &world.path("absent/drop.bin"), true);
    await_frame(tui, since, &format!("t=r:i={id}:x=3:y=1"));
    file_chunk(tui, id);
    show(tui, &format!("Copying files · {} B", WIRE_BYTES.len()));
    id
}

fn drop_in_general(
    tui: &mut TuiPty,
    world: &World,
    director: &str,
    cols: u16,
    since: usize,
) -> PathBuf {
    let id = offer_drop(tui, world, cols, since);
    let since = tui.output().len();
    tui.send(osc(&format!("t=r:i={id}:x=3:y=1")).as_bytes());
    await_frame(tui, since, &format!("t=r:i={id}:o=1"));
    show(tui, FILE_CHIP);
    let root = world.path("cache/demi/terminal-imports-v1");
    let files = cached_payloads(&root);
    let [copy] = files.as_slice() else {
        panic!("expected one dropped file: {files:?}");
    };
    assert!(copy.starts_with(root.join(director)));
    assert_eq!(fs::read(copy).unwrap(), WIRE_BYTES);
    copy.clone()
}

fn send_file(
    tui: &mut TuiPty,
    world: &World,
    director: &str,
    launch: u32,
    text: &str,
    reply: &str,
) {
    assert!(prompt_frames(world, director, launch).is_empty());
    world.expect_case("director", vec![idle_exchange(text, reply)]);
    tui.send(b"\r");
    tui.wait_for("explicit send consumed the draft and its chip", WAIT, |t| {
        t.shown(reply) && !t.shown("Alt+d") && t.inserting("") && addressed(t, DIRECTOR)
    });
    world.client().idle(director);
    assert_eq!(
        prompt_frames(world, director, launch),
        [json!({"type":"prompt", "message":text})]
    );
}

fn review_new(tui: &mut TuiPty) {
    tui.send(b"/new");
    tui.wait_for("/new typed into General", WAIT, |t| {
        composer(t, "/new").is_some()
    });
    submit_fresh_with_released_enter(tui);
    show(tui, START_FRESH);
    assert!(normalized_screen(tui).contains("Start a fresh conversation with director?"));
}

#[test]
fn general_new_keeps_only_the_unsent_clipboard_image_until_explicit_send() {
    for (rows, cols) in [(24, 120), (28, 54), (22, 40)] {
        let mut world = import_world(Terminal::Clipboard);
        world.start_daemon(&[]);
        let mut owner = world.client();
        let director = ensure_director(&mut owner);
        owner.idle(&director);
        let mut tui = general(&world, rows, cols, DRAFT);
        let file = drop_in_general(&mut tui, &world, &director, cols, 0);
        let old_prompt = attachment_prompt(DRAFT, &file);
        send_file(&mut tui, &world, &director, 1, &old_prompt, REPLY);

        // Start with only a PNG in the next draft. /new must stay a local
        // action, not a prompt with the image or a reason to remove it.
        paste_png(&mut tui, "");
        let root = world.path("cache/demi/terminal-imports-v1").join(&director);
        let mut files = cached_payloads(&root);
        files.retain(|path| path != &file);
        let [image] = files.as_slice() else {
            panic!("expected one more image: {files:?}");
        };
        assert_eq!(base64(&fs::read(image).unwrap()), PNG.trim_end_matches('='));
        let before = conversation(&mut owner, &director);
        assert_eq!(before["generation"], 0);
        review_new(&mut tui);
        assert!(normalized_screen(&tui).contains("Files stay in your draft. Nothing is sent."));
        tui.send(ESC);
        tui.wait_for(
            "Esc keeps /new, the old reply and unsent image",
            WAIT,
            |t| {
                !t.shown(START_FRESH)
                    && t.shown(REPLY)
                    && png_chip(t)
                    && t.footer().contains("Enter review /new")
                    && composer(t, "/new").is_some()
            },
        );
        assert_eq!(conversation(&mut owner, &director), before);
        assert!(!world.agent_dir(&director).join("launch.2.json").exists());

        submit_fresh_with_released_enter(&mut tui);
        show(&mut tui, START_FRESH);
        submit_fresh_with_released_enter(&mut tui);
        wait_for_generation(&mut tui, &mut owner, &director, 1);
        tui.wait_for("fresh General retained just the unsent PNG", WAIT, |t| {
            addressed(t, DIRECTOR)
                && !t.shown(REPLY)
                && !t.shown(FILENAME)
                && png_chip(t)
                && t.footer().contains("Enter send")
                && composer(t, "").is_some()
        });
        assert_eq!(
            prompt_frames(&world, &director, 1),
            [json!({"type":"prompt", "message":old_prompt})]
        );
        assert_eq!(
            owner.ok("transcript.get", json!({"id":director}))["entries"],
            json!([])
        );
        // A fresh Enter alone must also work with no caption at all.
        let caption = if cols == 40 { "" } else { EDITED };
        if !caption.is_empty() {
            tui.send(caption.as_bytes());
            tui.wait_for("caption added after reset", WAIT, |t| {
                composer(t, caption).is_some() && png_chip(t)
            });
        }
        let prompt = attachment_prompt(caption, image);
        send_file(&mut tui, &world, &director, 2, &prompt, "Image received.");
        tui.quit();
    }
}

#[test]
fn stale_attachment_send_during_peer_new_keeps_text_and_file_for_deliberate_retry() {
    let mut world = import_world(Terminal::Clipboard);
    world.delay_pi_exit();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    owner.idle(&director);
    let mut author = general(&world, 24, 120, DRAFT);
    let mut peer = general(&world, 24, 120, "");
    let file = drop_in_general(&mut author, &world, &director, 120, 0);
    // The scripted harness would accept the stale request. A fixture mismatch
    // cannot stand in for a refusal at Demi's old-conversation boundary.
    let stale = attachment_prompt(DRAFT, &file);
    world.expect_case(
        "director",
        vec![idle_exchange(&stale, "Unwanted stale prompt")],
    );
    review_new(&mut peer);
    submit_fresh_with_released_enter(&mut peer);
    assert!(wait(|| world.path("home/shutting-down").exists()));
    author.send(b"\r");
    show(&mut author, "Sending to director");
    assert_eq!(conversation(&mut owner, &director)["generation"], 0);
    fs::write(world.path("home/finish"), "").unwrap();
    wait_for_generation(&mut peer, &mut owner, &director, 1);
    peer.wait_for("fresh peer did not acquire the other draft", WAIT, |t| {
        t.inserting("") && !t.shown("Alt+d") && !t.shown(DRAFT)
    });
    author.wait_for(
        "stale Send refused; draft still editable in General",
        WAIT,
        |t| {
            (t.shown("Not sent") || t.shown("refused"))
                && t.shown(FILE_CHIP)
                && composer(t, DRAFT).is_some()
                && t.shown("no messages yet")
                && t.footer().contains("Enter send")
        },
    );
    assert!(prompt_frames(&world, &director, 1).is_empty());
    assert!(prompt_frames(&world, &director, 2).is_empty());
    author.send(b" now");
    author.wait_for("fresh edit, same file", WAIT, |t| {
        composer(t, EDITED).is_some() && t.shown(FILE_CHIP)
    });
    let prompt = attachment_prompt(EDITED, &file);
    send_file(&mut author, &world, &director, 2, &prompt, REPLY);
    author.quit();
    peer.quit();
}

#[test]
fn peer_new_cancels_unfinished_drop_but_allows_a_new_transfer() {
    let mut world = import_world(Terminal::Clipboard);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    owner.idle(&director);
    let mut author = general(&world, 24, 120, DRAFT);
    let mut peer = general(&world, 24, 120, "");
    let old = offer_drop(&mut author, &world, 120, 0);
    let since = author.output().len();
    review_new(&mut peer);
    submit_fresh_with_released_enter(&mut peer);
    wait_for_generation(&mut peer, &mut owner, &director, 1);
    let canceled = await_frame(&mut author, since, &format!("t=r:i={old}:o=0"));
    await_frame(&mut author, canceled, &format!("t=A:i={old}"));
    author.wait_for(
        "fresh General kept text but not the incomplete copy",
        WAIT,
        |t| {
            t.shown("no messages yet")
                && t.shown("Copy canceled")
                && !t.shown("Alt+d")
                && composer(t, DRAFT).is_some()
        },
    );
    assert!(prompt_frames(&world, &director, 1).is_empty());
    assert!(cached_payloads(&world.path("cache/demi/terminal-imports-v1")).is_empty());

    // The old EOF cannot add a chip when the replacement target has armed.
    assert_ne!(arm(&mut author, canceled), old);
    author.send(osc(&format!("t=r:i={old}:x=3:y=1")).as_bytes());
    let file = drop_in_general(&mut author, &world, &director, 120, canceled);
    let prompt = attachment_prompt(DRAFT, &file);
    send_file(&mut author, &world, &director, 2, &prompt, REPLY);
    author.quit();
    peer.quit();
}
