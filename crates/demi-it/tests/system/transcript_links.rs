//! Direct-terminal PTY coverage for bare GitHub links in General replies.

use crate::common::{self, WAIT, World};
use crate::pty::{ESC, TuiPty};

const PROMPT: &str = "Show me the transcript link";
const TARGET: &str =
    "https://github.com/dfontana/demi/releases/download/v0.1.9/demi-aarch64-apple-darwin.tar.gz";
const HEAD: &str = "https://";
const TAIL: &str = "demi-aarch64-apple-darwin.tar.gz";
const CONTEXT_LINES: usize = 36;

fn reply() -> String {
    let context = (0..CONTEXT_LINES)
        .map(|line| format!("Post-link context {line:02} stays readable."))
        .collect::<Vec<_>>()
        .join("\n");
    format!("The release is at {TARGET}.\n\n{context}")
}

fn linked(text: &str) -> String {
    format!("\x1b]8;;{TARGET}\x1b\\{text}\x1b]8;;\x1b\\")
}

#[test]
fn clipped_bare_github_link_repaints_its_full_osc8_target() {
    let world = World::sandbox();
    world.expect_case("director", vec![common::pi_text_exchange(PROMPT, &reply())]);

    // World/TuiPty use an isolated environment and a native PTY: no terminal
    // relay or network/provider is involved in this direct-route journey.
    let mut terminal = TuiPty::spawn(&world, 22, 40, &[("TERM", "xterm-256color")]);
    terminal.wait_for("General chat", WAIT, |t| {
        t.screen_rows()
            .get(1)
            .is_some_and(|row| row.starts_with("To director "))
    });
    terminal.send(format!("i{PROMPT}\r").as_bytes());
    terminal.wait_for("reply context at the tail", WAIT, |t| {
        t.shown(&format!("Post-link context {:02}", CONTEXT_LINES - 1))
    });
    world.idle("director");

    // Scroll from the reply tail until the URL tail alone enters the viewport.
    // This proves the link start is clipped while its own painted text remains.
    terminal.key(&[ESC, ESC].concat());
    let start = terminal.output().len();
    for _ in 0..CONTEXT_LINES {
        terminal.key(b"k");
        if terminal.shown(TAIL) {
            break;
        }
    }
    assert!(
        !terminal.shown(HEAD) && terminal.shown(TAIL),
        "{}",
        terminal.screen()
    );
    let repaint = String::from_utf8_lossy(&terminal.output()[start..]);
    let open = format!("\x1b]8;;{TARGET}\x1b\\");
    assert!(repaint.split(&open).skip(1).any(|s| {
        s.split_once("\x1b]8;;\x1b\\")
            .is_some_and(|(ink, _)| ink.ends_with(TAIL))
    }));

    // Reveal the same reply on a wide screen; the new line now fits.
    let start = terminal.output().len();
    terminal.resize(24, 120);
    terminal.key(b"kkkk");
    terminal.wait_for("unwrapped release", WAIT, |t| t.shown(TARGET));
    assert!(String::from_utf8_lossy(&terminal.output()[start..]).contains(&linked(TARGET)));
    assert!(terminal.quit().success());
}

#[test]
fn markdown_label_is_paint_only_and_a_known_relay_keeps_plain_ink() {
    for relay in [false, true] {
        let world = World::sandbox();
        world.expect_case(
            "director",
            vec![common::pi_text_exchange(
                PROMPT,
                &format!("[Release notes]({TARGET})."),
            )],
        );
        let env = if relay {
            &[("ZMX_SESSION", "outer")][..]
        } else {
            &[]
        };
        let mut terminal = TuiPty::spawn(&world, 28, 54, env);
        terminal.wait_for("General", WAIT, |t| t.shown("To director "));
        terminal.send(format!("i{PROMPT}\r").as_bytes());
        terminal.wait_for("Markdown reply", WAIT, |t| {
            t.shown("Release notes (https://")
        });
        world.idle("director");
        assert_eq!(
            terminal.output_contains(linked("Release notes").as_bytes()),
            !relay
        );
        assert_eq!(terminal.output_contains(b"\x1b]8;"), !relay);
        assert!(terminal.quit().success());
    }
}
