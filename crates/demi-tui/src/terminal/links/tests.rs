use super::*;
use demi_render::TranscriptView;
use demi_render::model::{Item, ItemBody};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::widgets::{Clear, Paragraph, Widget};

// Observe the terminal stream, not just the desired frame. vt100 handles
// cursor movement, style, and wide characters, and dispatches OSC 8 to us.
#[derive(Default)]
struct Clicks {
    active: Option<(u16, u16, String)>,
    runs: Vec<(u16, u16, String, String)>,
}

impl vt100::Callbacks for Clicks {
    fn unhandled_osc(&mut self, screen: &mut vt100::Screen, params: &[&[u8]]) {
        let [b"8", b"", uri @ ..] = params else {
            panic!("unexpected OSC: {params:?}")
        };
        let uri = String::from_utf8(uri.join(&b';')).unwrap();
        let (y, x) = screen.cursor_position();
        if uri.is_empty() {
            let (row, start, target) = self.active.take().unwrap();
            assert_eq!(row, y, "a link crossed a cursor move");
            self.runs.push((
                row,
                start,
                target,
                screen.contents_between(row, start, y, x),
            ));
        } else {
            assert!(self.active.replace((y, x, uri)).is_none(), "nested OSC 8");
        }
    }
}

fn paint(md: &str, width: u16, scroll: usize, overlay: impl FnOnce(&mut Buffer)) -> Buffer {
    let mut view = TranscriptView::new(vec![Item {
        id: 1,
        rev: 1,
        body: ItemBody::Assistant(md.into()),
    }]);
    view.prepare(width.into());
    view.scroll = scroll;
    let area = Rect::new(1, 1, width, 1);
    let mut buffer = Buffer::empty(Rect::new(0, 0, 80, 4));
    Paragraph::new(view.visible(1)).render(area, &mut buffer);
    let mut links = FrameLinks::default();
    links.capture(&mut buffer, area, view.visible_web_links(1));
    overlay(&mut buffer);
    links.encode(&mut buffer);
    buffer
}

fn repaint(previous: &Buffer, next: &Buffer, expected: &[(u16, &str, &str)]) -> String {
    let mut bytes = Vec::new();
    CrosstermBackend::new(&mut bytes)
        .draw(previous.diff_iter(next))
        .unwrap();
    let mut parser = vt100::Parser::new_with_callbacks(
        4.try_into().unwrap(),
        80.try_into().unwrap(),
        0,
        Clicks::default(),
    );
    parser.process(&bytes);
    let clicks = parser.callbacks();
    assert!(clicks.active.is_none(), "OSC 8 left open");
    let runs: Vec<_> = clicks
        .runs
        .iter()
        .map(|(row, x, target, text)| {
            assert_eq!(*row, 1);
            (*x, target.as_str(), text.as_str())
        })
        .collect();
    assert_eq!(runs, expected);
    String::from_utf8(bytes).unwrap()
}

#[test]
fn identical_ink_retargets_on_stream_growth_scroll_and_reflow() {
    let a = "https://example.test/a";
    let b = "https://example.test/another;value#end";
    let first = paint(a, 8, 0, |_| {});
    let grown = paint(b, 8, 0, |_| {});
    repaint(&first, &grown, &[(1, b, "https://")]);
    repaint(&grown, &grown, &[]);
    let middle = paint(b, 8, 1, |_| {});
    repaint(&grown, &middle, &[(1, b, "example.")]);
    let wider = paint(b, 12, 1, |_| {});
    repaint(&middle, &wider, &[(1, b, "ple.test/ano")]);
    let label = |url| paint(&format!("[界docs]({url})"), 6, 0, |_| {});
    repaint(&label(a), &label(b), &[(1, b, "界"), (3, b, "docs")]);
    let prefix = paint(&format!("ｶﾞ [docs]({a})"), 7, 0, |_| {});
    repaint(&Buffer::empty(prefix.area), &prefix, &[(4, a, "docs")]);
    let mark = paint(&format!("ﾞ[docs]({a})"), 5, 0, |_| {});
    assert_eq!(mark[(1, 1)].symbol(), "ﾞ");
    assert!(mark[(2, 1)].symbol().contains("docs"));
    // Paragraph clips a glyph it cannot fit. Never link empty padding.
    let clipped = paint(&format!("[ｶﾞ]({a})"), 1, 0, |_| {});
    repaint(&Buffer::empty(clipped.area), &clipped, &[]);
}

#[test]
fn untrusted_controls_never_reach_the_terminal_stream() {
    for md in [
        "[bad](https://one.test/&#x1b;]8;;file:///bad&#x07;)",
        "https://one.test/\x1b]52;c;YQ==\x07",
        "[plain](file:///path)",
    ] {
        let buf = paint(md, 70, 0, |_| {});
        let bytes = repaint(&Buffer::empty(buf.area), &buf, &[]);
        assert!(
            !bytes.contains("\x1b]") && !bytes.contains('\x07'),
            "{bytes:?}"
        );
    }
}

#[test]
fn partial_cover_and_reveal_do_not_link_the_popup_or_neighbouring_text() {
    let target = "https://one.test/docs";
    let source = format!("[ABCDEFGH]({target})");
    let full = paint(&source, 8, 0, |_| {});
    let covered = paint(&source, 8, 0, |buf| {
        let area = Rect::new(3, 1, 2, 1);
        let same = buf[(3, 1)].style();
        Clear.render(area, buf);
        Paragraph::new("CD").style(same).render(area, buf);
        buf[(6, 1)].set_symbol("!");
    });
    let bytes = repaint(
        &full,
        &covered,
        &[(1, target, "AB"), (5, target, "E"), (7, target, "GH")],
    );
    assert!(bytes.contains("CD") && bytes.contains('!'));
    repaint(&covered, &full, &[(1, target, "ABCDEFGH")]);
    let plain = paint("ABCDEFGH", 8, 0, |buf| {
        buf.set_style(Rect::new(1, 1, 8, 1), full[(1, 1)].style());
    });
    assert!(repaint(&full, &plain, &[]).contains("ABCDEFGH"));
    let mixed = paint(&format!("[AB**CD**EFGH]({target})"), 8, 0, |_| {});
    repaint(
        &full,
        &mixed,
        &[(1, target, "AB"), (3, target, "CD"), (5, target, "EFGH")],
    );
}
