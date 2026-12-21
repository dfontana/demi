use super::*;

#[test]
fn paste_and_drop_are_exclusive_and_cancellation_stays_on_the_project() {
    let mut world = import_world(Terminal::Clipboard);
    world.start_daemon(&[]);
    let director = ensure_director(&mut world.client());
    let mut tui = open(&world, 22, 40, true);
    tui.send(DRAFT.as_bytes());
    tui.wait_for("project caption", WAIT, |t| composer(t, DRAFT).is_some());
    let (x, y) = composer(&tui, DRAFT).unwrap();
    let id = arm(&mut tui, 0);
    let since = tui.output().len();
    let answer = begin_png(&mut tui, 0);
    show(&mut tui, "Pasting · not sent");
    await_frame(&mut tui, since, &format!("t=A:i={id}"));

    // Even a buffered final drop and URI list cannot start a second import.
    let motion = |kind, id, y| {
        osc(&format!(
            "t={kind}:i={id}:x={x}:y={y}:o=1;text/plain image/png {URI_MIME}"
        ))
    };
    tui.send(motion('m', id, y).as_bytes());
    tui.send(motion('M', id, y).as_bytes());
    uri_offer(&mut tui, id, &world.path("absent/drop.bin"), true);
    tui.send(answer.as_bytes());
    tui.wait_for("only the original PNG committed", WAIT, png_chip);
    assert!(
        frame(&tui, since, |b| b.starts_with("t=m:")
            || b.starts_with("t=r:"))
        .is_none()
    );
    let (_, copy) = reservation(&world, &[&director]);
    assert_eq!(base64(&fs::read(copy).unwrap()), PNG.trim_end_matches('='));

    // An accepted hover keeps its disclosure; neither it nor the ensuing
    // transfer lets a new clipboard grant read bytes or queue a later paste.
    let next = arm(&mut tui, since);
    assert_ne!(next, id);
    let id = next;
    let since = tui.output().len();
    let (_, y) = composer(&tui, DRAFT).unwrap();
    tui.send(motion('m', id, y).as_bytes());
    await_frame(&mut tui, since, &format!("t=m:i={id}:o=1;{URI_MIME}"));
    let host = hostname(&world);
    tui.wait_for("visible destination and disclosure", WAIT, |t| {
        hover_cue(t, &host, 40, NEW)
    });
    offer_png(&mut tui);
    show(&mut tui, "Paste skipped");
    assert!(hover_cue(&tui, &host, 40, NEW), "{}", tui.screen());
    tui.send(motion('M', id, y).as_bytes());
    await_frame(&mut tui, since, &format!("t=r:i={id}:x=3"));
    offer_png(&mut tui);
    uri_offer(&mut tui, id, &world.path("absent/drop.bin"), true);
    await_frame(&mut tui, since, &format!("t=r:i={id}:x=3:y=1"));
    file_chunk(&mut tui, id);
    tui.send(osc(&format!("t=r:i={id}:x=3:y=1")).as_bytes());
    await_frame(&mut tui, since, &format!("t=r:i={id}:o=1"));
    show(&mut tui, "2 files · Alt+d remove · drop.bin");
    assert!(clipboard_read(&tui, since).is_none());
    assert!(!tui.shown("Paste skipped"), "{}", tui.screen());

    // A fresh paste is allowed. Editing cancels it in this view, not General.
    let late = begin_png(&mut tui, since);
    show(&mut tui, "Pasting · not sent");
    tui.send(b"Z");
    tui.send(late.as_bytes());
    show(&mut tui, "Paste canceled · draft changed");
    assert!(
        tui.shown("2 files") && tui.shown(&format!("{DRAFT}Z")),
        "{}",
        tui.screen()
    );
    tui.key(&[ESC, ESC].concat());
    tui.wait_for("General", WAIT, |t| addressed(t, "director"));
    assert!(!tui.shown("Paste canceled"), "{}", tui.screen());
    assert_eq!(cached_payloads(&world.path(CACHE)).len(), 2);
    assert!(prompts(&world, &director).is_empty());
    tui.quit();
}
