//! Images and Mermaid diagrams through kitty Unicode placeholders, and the
//! text fallbacks when graphics are off or rendering fails.

use super::plain;
use crate as demi_render;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use demi_render::TranscriptView;
use demi_render::graphics::{Kitty, is_image_row};
use demi_render::model::{Image, Item, ItemBody, Tool, ToolKind, ToolOut, ToolStatus};
use ratatui::text::Line;

const KITTY: Kitty = Kitty {
    cell_width: 10,
    cell_height: 20,
};
const FLOW: &str = "flowchart LR\n  A[Start] --> B{Ok?}\n  B -->|yes| C[Done]\n";

fn view(bodies: Vec<ItemBody>) -> TranscriptView {
    TranscriptView::new(
        bodies
            .into_iter()
            .enumerate()
            .map(|(i, body)| Item {
                id: i as u64,
                rev: 0,
                body,
            })
            .collect(),
    )
}

fn png(w: u32, h: u32) -> Image {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([0, 120, 200]));
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    Image {
        mime: "image/png".into(),
        data: STANDARD.encode(out),
    }
}

/// The (row, column) encoded by a placeholder cell's diacritics, as indexes
/// into kitty's table (only the first few entries are needed here).
fn cell_row(line: &Line<'_>) -> usize {
    const FIRST: [char; 8] = [
        '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}',
        '\u{033F}',
    ];
    let mark = line.spans[0].content.chars().nth(1).unwrap();
    FIRST.iter().position(|&c| c == mark).unwrap()
}

#[test]
fn mermaid_renders_as_an_image_only_with_graphics_and_a_closed_fence() {
    let md = format!("Flow:\n\n```mermaid\n{FLOW}```\n\nafter");

    let mut off = view(vec![ItemBody::Assistant(md.clone())]);
    let text = plain(&off.snapshot_lines(80));
    assert!(text.contains("Start"), "{text}");
    assert!(off.visible_images(100).is_empty());
    assert!(!off.snapshot_lines(80).iter().any(is_image_row));

    let mut on = view(vec![ItemBody::Assistant(md)]);
    on.graphics = Some(KITTY);
    let rows = on.snapshot_lines(80);
    let image_rows: Vec<_> = rows.iter().filter(|l| is_image_row(l)).collect();
    assert!(!image_rows.is_empty());
    assert!(plain(&rows).starts_with("Flow:"));
    assert!(plain(&rows).ends_with("after"));
    let images = on.visible_images(rows.len());
    assert_eq!(images.len(), 1);
    let p = &images[0];
    assert_eq!(usize::from(p.rows), image_rows.len());
    assert!(usize::from(p.cols) <= 80);
    assert_eq!(
        image_rows[0].spans[0].style.fg,
        Some(ratatui::style::Color::Indexed((p.id & 0xff) as u8))
    );
    assert_eq!(on.image_ids(), [p.id].into());
    let bytes = demi_render::graphics::transmit(p);
    let payload = String::from_utf8(bytes).unwrap();
    assert!(payload.starts_with(&format!(
        "\x1b_Ga=T,U=1,f=100,t=d,i={},c={},r={},q=2,m=",
        p.id, p.cols, p.rows
    )));
    let first = payload.split(';').nth(1).unwrap();
    let head = STANDARD
        .decode(&first[..first.find('\x1b').unwrap()][..12])
        .unwrap();
    assert!(head.starts_with(b"\x89PNG"), "{head:?}");

    // A still-streaming block (no closing fence) stays ASCII until it closes.
    let mut open = view(vec![ItemBody::Assistant(format!("```mermaid\n{FLOW}"))]);
    open.graphics = Some(KITTY);
    assert!(!open.snapshot_lines(80).iter().any(is_image_row));
    assert!(open.visible_images(100).is_empty());
}

#[test]
fn unrenderable_mermaid_falls_back_to_ascii_or_source_with_graphics_on() {
    let mut v = view(vec![ItemBody::Assistant(
        "```mermaid\npie\n  title Unsupported\n```".into(),
    )]);
    v.graphics = Some(KITTY);
    let text = plain(&v.snapshot_lines(100));
    assert!(text.contains("showing source"), "{text}");
    assert!(v.visible_images(100).is_empty());
}

#[test]
fn images_show_a_label_without_graphics_and_placeholders_with_them() {
    let img = png(40, 20);
    let mut off = view(vec![ItemBody::Image(img.clone())]);
    assert_eq!(plain(&off.snapshot_lines(80)), "[image: image/png 40×20]");

    let mut on = view(vec![ItemBody::Image(img.clone())]);
    on.graphics = Some(KITTY);
    let rows = on.snapshot_lines(80);
    // 40×20 px at 10×20 px cells: four columns, one row.
    assert_eq!(rows.len(), 1);
    assert!(is_image_row(&rows[0]));
    assert_eq!(rows[0].width(), 4);

    // All folds exact text but shows a bounded image thumbnail; expanded,
    // the original text and one strictly validated image remain.
    let tool = Tool {
        name: "read".into(),
        kind: ToolKind::Read,
        params: "shot.png".into(),
        status: ToolStatus::Done,
        output: vec![
            ToolOut::Text("Read image file [image/png]".into()),
            ToolOut::Image(img),
        ],
        summary: None,
    };
    let mut t = view(vec![ItemBody::Tool(tool)]);
    t.graphics = Some(KITTY);
    let collapsed = t.snapshot_lines(80);
    assert!(collapsed.len() > 1);
    assert!(plain(&collapsed).contains("  image/png 40×20"));
    assert!(!plain(&collapsed).contains("Read image file"));
    assert_eq!(collapsed.iter().filter(|l| is_image_row(l)).count(), 1);
    assert_eq!(t.visible_images(10).len(), 1);
    t.toggle(0);
    let expanded = t.snapshot_lines(80);
    assert!(expanded.iter().any(is_image_row));
    assert_eq!(t.visible_images(10).len(), 1);
}

#[test]
fn unreported_cell_size_uses_fallback_metrics() {
    let mut on = view(vec![ItemBody::Image(png(80, 32))]);
    on.graphics = Some(Kitty::default());
    let rows = on.snapshot_lines(80);

    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(is_image_row));
    assert_eq!(rows[0].width(), 10);
    let placements = on.visible_images(rows.len());
    assert_eq!((placements[0].cols, placements[0].rows), (10, 2));
}

#[test]
fn placeholder_rows_clip_when_scrolled_and_leave_the_viewport() {
    // 100×100 px: ten columns, five rows.
    let mut v = view(vec![
        ItemBody::Assistant("above".into()),
        ItemBody::Image(png(100, 100)),
        ItemBody::Assistant("below\n\nmore\n\nend".into()),
    ]);
    v.graphics = Some(KITTY);
    let total = v.snapshot_lines(40).len();
    assert_eq!(total, 1 + 5 + 5);
    let id = v.visible_images(3)[0].id;

    // Scrolled so that rows 2..5 of the image are at the top: those rows,
    // with their own row numbers, are what the viewport draws.
    v.scroll = 3;
    let visible = v.visible(3);
    assert!(visible.iter().all(is_image_row));
    assert_eq!(
        visible.iter().map(cell_row).collect::<Vec<_>>(),
        vec![2, 3, 4]
    );
    assert_eq!(v.visible_images(3).len(), 1);

    // Scrolled past it: nothing to place, though the layout still has it.
    v.scroll = 6;
    assert!(!v.visible(5).iter().any(is_image_row));
    assert!(v.visible_images(5).is_empty());
    assert_eq!(v.image_ids(), [id].into());

    // A narrower pane re-fits the image under a new id; the old one is gone.
    v.prepare(6);
    let ids = v.image_ids();
    assert_eq!(ids.len(), 1);
    assert!(!ids.contains(&id));
    // Same size again: the id is stable, so it is not re-sent.
    v.prepare(40);
    assert_eq!(v.image_ids(), [id].into());
    // Graphics off: no image rows, no ids.
    v.graphics = None;
    v.prepare(40);
    assert!(v.image_ids().is_empty());
}

#[test]
fn normalized_image_blocks_render_from_entries() {
    use demi_protocol::acp::{
        Content, ContentBlock, ContentChunk, ImageContent, SessionUpdate, TextContent, ToolCall,
        ToolCallContent, ToolCallStatus, ToolKind as AcpKind,
    };
    use demi_protocol::event::TranscriptEntry;
    use demi_protocol::ids::Timestamp;

    // The same 1×1 PNG as the adapter's crafted Pi 1.5.0 fixture.
    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
    let image = || ContentBlock::Image(ImageContent::new(PNG_1X1, "image/png"));
    let entry = |update| TranscriptEntry {
        at: Timestamp(1),
        update,
    };
    let entries = vec![
        entry(SessionUpdate::UserMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new("look")),
        ))),
        entry(SessionUpdate::UserMessageChunk(ContentChunk::new(image()))),
        entry(SessionUpdate::ToolCall(
            ToolCall::new("t1", "read shot.png")
                .kind(AcpKind::Read)
                .status(ToolCallStatus::Completed)
                .content(vec![
                    ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new(
                        "Read image file [image/png]",
                    )))),
                    ToolCallContent::Content(Content::new(image())),
                ]),
        )),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    v.toggle(2);
    let text = plain(&v.snapshot_lines(80));
    assert_eq!(
        text,
        "look\n\n[image: image/png 1×1]\n\n  read ✓ shot.png  image/png 1×1\n    Read image file [image/png]\n    [image: image/png 1×1]"
    );
    v.graphics = Some(KITTY);
    let rows = v.snapshot_lines(80);
    assert_eq!(rows.iter().filter(|l| is_image_row(l)).count(), 2);
    assert_eq!(v.visible_images(10).len(), 2);
}

#[test]
fn normalized_image_reads_preview_only_when_approved_and_keep_exact_heading_hits() {
    use demi_protocol::acp::{
        Content, ContentBlock, ImageContent, SessionUpdate, TextContent, ToolCall, ToolCallContent,
        ToolCallStatus, ToolKind as AcpKind,
    };
    use demi_protocol::event::TranscriptEntry;
    use demi_protocol::ids::{AgentId, Timestamp};

    let valid = png(4_000, 2_000);
    let mut truncated = STANDARD.decode(&valid.data).unwrap();
    truncated.truncate(truncated.len() - 12);
    let invalid = Image {
        mime: "image/png".into(),
        data: STANDARD.encode(truncated),
    };
    let call = |id: &'static str,
                title: &'static str,
                kind: AcpKind,
                status: ToolCallStatus,
                image: Option<&Image>,
                text: Option<&str>| {
        let mut content = Vec::new();
        if let Some(text) = text {
            content.push(ToolCallContent::Content(Content::new(ContentBlock::Text(
                TextContent::new(text),
            ))));
        }
        if let Some(image) = image {
            content.push(ToolCallContent::Content(Content::new(ContentBlock::Image(
                ImageContent::new(image.data.clone(), image.mime.clone()),
            ))));
        }
        ToolCall::new(id, title)
            .kind(kind)
            .status(status)
            .content(content)
    };
    let entries = [
        call(
            "read-valid",
            "read /private/project/screenshots/final-shot.png",
            AcpKind::Read,
            ToolCallStatus::Completed,
            Some(&valid),
            Some("Read image file [image/png]"),
        ),
        call(
            "read-invalid",
            "read /private/project/screenshots/broken-shot.png",
            AcpKind::Read,
            ToolCallStatus::Completed,
            Some(&invalid),
            Some("Read image file [image/png]"),
        ),
        call(
            "read-failed",
            "read failed.png",
            AcpKind::Read,
            ToolCallStatus::Failed,
            Some(&valid),
            Some("failed output"),
        ),
        call(
            "read-text",
            "read notes.txt",
            AcpKind::Read,
            ToolCallStatus::Completed,
            None,
            Some("ordinary text output"),
        ),
        call(
            "exec-image",
            "exec image.bin",
            AcpKind::Execute,
            ToolCallStatus::Completed,
            Some(&valid),
            Some("ordinary tool output"),
        ),
    ]
    .into_iter()
    .map(|update| TranscriptEntry {
        at: Timestamp(1),
        update: SessionUpdate::ToolCall(update),
    })
    .collect::<Vec<_>>();

    let mut view = TranscriptView::from_entries(&entries);
    view.graphics = Some(KITTY);
    let all = view.snapshot_lines(54);
    let all_text = plain(&all);
    assert!(all_text.contains("final-shot.png"), "{all_text}");
    assert!(all_text.contains("4000×2000"), "{all_text}");
    assert!(!all_text.contains("Read image file"), "{all_text}");
    assert!(all_text.contains("unreadable"), "{all_text}");
    assert!(
        !all_text.contains("broken-shot.png 4000×2000"),
        "{all_text}"
    );
    assert_eq!(all.iter().filter(|line| is_image_row(line)).count(), 6);
    let preview = view.visible_images(all.len());
    assert_eq!(preview.len(), 1);
    assert!(usize::from(preview[0].rows) <= crate::graphics::READ_PREVIEW_MAX_ROWS);
    assert!(usize::from(preview[0].cols) <= crate::graphics::READ_PREVIEW_MAX_COLS);
    let preview_id = preview[0].id;

    // Changing width reuses the same bounded raster/placement while the result
    // remains in the viewport; scrolling beyond the item drops the viewport ref.
    let wide = view.snapshot_lines(120);
    let wide_preview = view.visible_images(wide.len());
    assert_eq!(wide_preview[0].id, preview_id);
    assert!(std::sync::Arc::ptr_eq(
        &preview[0].png,
        &wide_preview[0].png
    ));
    let below = view.item_start(2).unwrap();
    view.scroll = below;
    assert!(view.visible_images(3).is_empty());
    view.scroll = 0;

    let header = view.item_start(0).unwrap();
    assert!(matches!(view.hit(header), Some(crate::view::Hit::Tool(0))));
    assert!(matches!(
        view.hit(header + 1),
        Some(crate::view::Hit::Item(0))
    ));
    assert!(view.click(header + 1));
    assert!(
        !view.expanded.contains(&0),
        "thumbnail click is not a toggle"
    );
    view.toggle_focused(); // keyboard Enter on the focused result
    let expanded = view.snapshot_lines(54);
    let expanded_text = plain(&expanded);
    assert_eq!(
        expanded_text.matches("Read image file [image/png]").count(),
        1
    );
    assert_eq!(view.visible_images(expanded.len()).len(), 1);
    let full_id = view.visible_images(expanded.len())[0].id;
    assert_ne!(
        full_id, preview_id,
        "the resized raster has its own placement key"
    );
    view.toggle(0);
    view.snapshot_lines(54);
    assert_eq!(view.image_ids(), [preview_id].into());

    // Quiet exposes only completed image reads. It never places a thumbnail
    // until the exact heading is selected, then its body click stays inert.
    view.expanded.clear();
    let root = AgentId::from("root");
    view.general_scope(Some((&root, "Director", Default::default(), false)));
    let quiet = plain(&view.snapshot_lines(54));
    assert!(quiet.contains("▸ read"), "{quiet}");
    assert!(
        quiet.contains("final-shot.png") && quiet.contains("4000×2000"),
        "{quiet}"
    );
    assert!(
        quiet.contains("broken-shot.png") && quiet.contains("unreadable"),
        "{quiet}"
    );
    assert!(!quiet.contains("failed.png"), "{quiet}");
    assert!(!quiet.contains("notes.txt"), "{quiet}");
    assert!(!quiet.contains("image.bin"), "{quiet}");
    assert!(view.image_ids().is_empty());
    assert!(view.visible_images(quiet.lines().count()).is_empty());

    view.focused = None;
    assert!(view.focus_step(true, 10));
    assert_eq!(view.focused, Some(0));
    view.toggle_focused();
    let preview_rows = view.snapshot_lines(54);
    let preview_text = plain(&preview_rows);
    assert!(preview_text.contains("▾ read"), "{preview_text}");
    assert!(!preview_text.contains("Read image file"), "{preview_text}");
    assert_eq!(view.visible_images(preview_rows.len()).len(), 1);
    let preview_body = view.item_start(0).unwrap() + 1;
    assert!(matches!(
        view.hit(preview_body),
        Some(crate::view::Hit::Item(0))
    ));
    assert!(view.click(preview_body));
    assert!(
        view.expanded.contains(&0),
        "preview body click does not collapse"
    );
    assert!(view.click(view.item_start(0).unwrap()));
    view.snapshot_lines(54);
    assert!(
        !view.expanded.contains(&0),
        "exact heading click closes preview"
    );
    assert!(view.image_ids().is_empty());

    // On a text-only terminal the same explicit Quiet action remains useful,
    // but is one honest textual row rather than an attempted empty drawing.
    view.graphics = None;
    view.focused = None;
    view.snapshot_lines(54);
    assert!(view.focus_step(true, 10));
    view.toggle_focused();
    let fallback = plain(&view.snapshot_lines(54));
    assert!(
        fallback.contains("[image: image/png 4000×2000]"),
        "{fallback}"
    );
    assert!(!fallback.contains("Read image file"), "{fallback}");
    assert!(view.image_ids().is_empty());
}

#[test]
fn general_graphics_keep_kitty_ids_beneath_narrow_project_rails() {
    use demi_protocol::acp::{
        ContentBlock, ContentChunk, ImageContent, MessageId, SessionUpdate, TextContent, ToolCall,
        ToolCallContent, ToolCallStatus,
    };
    use demi_protocol::event::TranscriptEntry;
    use demi_protocol::ids::{AgentId, Timestamp};
    use demi_protocol::meta::{DemiMeta, Origin, ProjectReplyContext, ProjectResultProvenance};
    use ratatui::style::Color;

    let project = ProjectResultProvenance {
        root_id: AgentId::from("root"),
        lead_id: AgentId::from("lead"),
    };
    let mut source = ContentChunk::new(ContentBlock::Text(TextContent::new(format!(
        "<agent-result id=\"lead\" turn=\"1\" status=\"done\">\n```mermaid\n{FLOW}```\n</agent-result>"
    )))).message_id(MessageId::new("m1"));
    DemiMeta {
        origin: Some(Origin::Demi),
        project_result: Some(project.clone()),
        ..Default::default()
    }
    .write(&mut source.meta);
    let img = png(35, 30);
    let image = || ContentBlock::Image(ImageContent::new(img.data.clone(), img.mime.clone()));
    let mut reply = ContentChunk::new(image()).message_id(MessageId::new("m2"));
    DemiMeta {
        project_reply_to: Some(ProjectReplyContext {
            project: project.clone(),
            source_id: "m1".into(),
        }),
        ..Default::default()
    }
    .write(&mut reply.meta);
    let tool = ToolCall::new("tool", "read shot.png")
        .status(ToolCallStatus::Completed)
        .content(vec![ToolCallContent::from(image())]);
    let entries = [
        SessionUpdate::UserMessageChunk(source),
        SessionUpdate::ToolCall(tool),
        SessionUpdate::AgentMessageChunk(reply),
    ]
    .map(|update| TranscriptEntry {
        at: Timestamp(1),
        update,
    });
    let mut v = TranscriptView::from_entries(&entries);
    v.graphics = Some(KITTY);
    v.toggle(1);
    let scope = |raw| {
        Some((
            &project.root_id,
            "Director",
            [(project.lead_id.clone(), "A worker".to_owned())].into(),
            raw,
        ))
    };
    v.general_scope(scope(false));

    for width in [1, 2, 3, 4, 9] {
        let rows = v.snapshot_lines(width);
        let placements = v.visible_images(rows.len());
        assert_eq!(placements.len(), 2);
        assert!(rows.iter().all(|r| r.width() <= width));
        let copy: Vec<_> = v.visible_copy_rows(rows.len()).collect();
        let child = v.item_start(2).unwrap();
        for (i, row) in rows.iter().enumerate().filter(|(_, r)| is_image_row(r)) {
            assert!(copy[i].cells.is_empty());
            let placeholder_index = usize::from(width > 1);
            if width > 1 {
                let rail = if i < child {
                    Color::Rgb(86, 148, 159)
                } else {
                    Color::Rgb(180, 99, 122)
                };
                assert_eq!(row.spans[0].style.fg, Some(rail));
            }
            let fg = row.spans[placeholder_index].style.fg;
            assert!(
                placements
                    .iter()
                    .any(|p| fg == Some(Color::Indexed((p.id & 0xff) as u8)))
            );
        }
    }
    v.general_scope(scope(true));
    let total = v.snapshot_lines(9).len();
    // Source is now a collapsed raw header; the expanded tool image returns.
    assert_eq!(v.visible_images(total).len(), 2);
    assert!(v.snapshot_lines(9).iter().all(|r| r.width() <= 9));
    v.graphics = None;
    assert!(!v.snapshot_lines(9).iter().any(is_image_row));
    assert!(v.image_ids().is_empty());
}
