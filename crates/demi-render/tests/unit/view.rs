use super::*;
use crate::tests::plain_lines as plain;
use demi_protocol::acp::{ContentBlock, ContentChunk, SessionUpdate, TextContent};
use demi_protocol::ids::Timestamp;
use ratatui::style::Modifier;

fn view(bodies: Vec<ItemBody>) -> TranscriptView {
    TranscriptView::new(
        bodies
            .into_iter()
            .enumerate()
            .map(|(id, body)| Item {
                id: id as ItemId,
                rev: 0,
                body,
            })
            .collect(),
    )
}

#[test]
fn layout_follows_revision_width_focus_and_expansion() {
    let reversed = |line: &Line<'_>| line.style.add_modifier.contains(Modifier::REVERSED);
    let mut v = view(vec![ItemBody::Thinking {
        text: "first\n\nsecond".into(),
    }]);
    let collapsed = v.layout(40).to_vec();
    assert_eq!(collapsed.len(), 1);
    assert!(!reversed(&collapsed[0]));
    v.focus_step(true, 10);
    let focused = v.layout(40).to_vec();
    assert!(reversed(&focused[0]));
    assert!(
        !focused[0].spans[0]
            .style
            .add_modifier
            .contains(Modifier::REVERSED)
    );

    v.toggle_focused();
    let expanded = v.layout(40).to_vec();
    assert!(expanded.len() > collapsed.len());
    assert!(reversed(&expanded[0]) && !expanded[1..].iter().any(reversed));
    v.items[0].body = ItemBody::Thinking {
        text: "changed".into(),
    };
    v.items[0].rev += 1;
    assert!(plain(v.layout(40)).join("\n").contains("changed"));

    for width in 0..=4 {
        assert!(v.layout(width).iter().all(|line| line.width() <= width));
        if width == 0 {
            assert_eq!(v.hit(0), None);
        } else {
            assert_eq!(v.hit(0), Some(Hit::Tool(0)));
        }
    }
    v.focused = None;
    v.expanded.clear();
    assert_eq!(plain(v.layout(40)), ["  changed"]);
    assert!(!reversed(&v.layout(40)[0]));
}

#[test]
fn cached_classes_preserve_owner_notice_spacing_and_block_hits() {
    let mut v = view(vec![
        ItemBody::User("owner".into()),
        ItemBody::Assistant("reply".into()),
        ItemBody::Notice {
            level: Level::Info,
            text: "notice".into(),
        },
        ItemBody::Thinking {
            text: "thought".into(),
        },
        ItemBody::Notice {
            level: Level::Warn,
            text: "warning".into(),
        },
        ItemBody::Mail("mail".into()),
        ItemBody::Assistant("answer".into()),
        ItemBody::User("next".into()),
        ItemBody::User("last".into()),
    ]);
    let expected = [
        "owner",
        "",
        "reply",
        "· notice",
        "",
        "  thought",
        "· warning",
        "  mail",
        "",
        "answer",
        "",
        "next",
        "",
        "last",
    ];
    assert_eq!(plain(v.layout(40)), expected);
    for row in [1, 4, 8, 10, 12] {
        assert_eq!(v.hit(row), None);
        assert!(!v.click(row));
    }
    assert_eq!(v.hit(3), Some(Hit::Item(2)));
    assert_eq!(v.hit(5), Some(Hit::Tool(3)));
    assert_eq!(v.hit(7), Some(Hit::Tool(5)));
    assert_eq!(v.hit(13), Some(Hit::Item(8)));
    v.scroll = 5;
    assert_eq!(v.hit(0), Some(Hit::Tool(3)));
    v.focus_step(true, 3);
    assert_eq!(v.focused, Some(3));
    v.focus_step(true, 3);
    assert_eq!(v.focused, Some(5));
    assert!(v.click(0));
    assert!(v.expanded.contains(&3));
    assert_eq!(v.hit(usize::MAX), None);
}

#[test]
fn full_item_extents_are_nonempty_and_viewport_relative() {
    let mut v = view(vec![
        ItemBody::User("start".into()),
        ItemBody::Assistant("one\n\ntwo".into()),
        ItemBody::Assistant("last".into()),
    ]);
    assert_eq!(plain(v.layout(20)), ["start", "", "one", "", "two", "last"]);
    assert_eq!(v.fully_visible_items(4).collect::<Vec<_>>(), [(0, 0..1)]);
    v.scroll = 1;
    assert_eq!(v.fully_visible_items(4).collect::<Vec<_>>(), [(1, 1..4)]);
    v.scroll = 3;
    assert_eq!(v.fully_visible_items(3).collect::<Vec<_>>(), [(2, 2..3)]);
    assert_eq!(v.fully_visible_items(0).count(), 0);
    v.layout(0);
    assert_eq!(v.fully_visible_items(20).count(), 0);
}

#[test]
fn quiet_general_keeps_raw_ids_and_does_not_classify_text_or_director_speech() {
    let root = AgentId::from("director");
    let lead = AgentId::from("atlas");
    let meta = DemiMeta {
        origin: Some(Origin::Demi),
        project_result: Some(ProjectResultProvenance {
            root_id: root.clone(),
            lead_id: lead.clone(),
        }),
        ..Default::default()
    };
    let body = "identical project activity";
    let make = |user: bool, meta: &DemiMeta| {
        let mut c = ContentChunk::new(ContentBlock::Text(TextContent::new(body)));
        meta.write(&mut c.meta);
        TranscriptEntry {
            at: Timestamp(1),
            update: if user {
                SessionUpdate::UserMessageChunk(c)
            } else {
                SessionUpdate::AgentMessageChunk(c)
            },
        }
    };
    let entries = [
        make(true, &meta),
        make(true, &DemiMeta::default()),
        make(false, &meta),
    ];
    let mut v = TranscriptView::from_entries(&entries);
    let ids = |v: &mut TranscriptView| {
        v.layout(40);
        v.fully_visible_items(30)
            .map(|(id, _)| id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&mut v), [0, 1, 2]);
    v.general_scope(Some((&root, [lead.clone()].into(), false)));
    assert_eq!(ids(&mut v), [1, 2]);
    assert_eq!(v.project_mail_count(), 1);
    v.general_scope(Some((&root, [lead.clone()].into(), true)));
    assert_eq!(ids(&mut v), [0, 1, 2]);
    v.general_scope(Some((&lead, [lead.clone()].into(), false)));
    assert_eq!(ids(&mut v), [0, 1, 2]);
    v.general_scope(Some((&root, HashSet::new(), false)));
    assert_eq!(ids(&mut v), [0, 1, 2]);
    v.general_scope(Some((&root, [lead].into(), false)));
    v.sync(&[make(true, &DemiMeta::default())]);
    assert_eq!(ids(&mut v), [0]);
    assert_eq!(v.project_mail_count(), 0);
}

#[test]
fn cached_image_placements_survive_reflatten_and_clear_at_zero_width() {
    // The adapter fixture's 1×1 PNG: no file or terminal access.
    let mut v = view(vec![
        ItemBody::Image(crate::model::Image {
            mime: "image/png".into(),
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==".into(),
        }),
        ItemBody::Assistant("reply".into()),
    ]);
    v.graphics = Some(Kitty::default());
    v.layout(40);
    let image = v.visible_images(1).pop().unwrap();
    assert_eq!(v.image_ids(), [image.id].into());
    assert_eq!(v.hit(0), Some(Hit::Item(0)));
    v.items[1].rev += 1;
    v.layout(40);
    assert!(Arc::ptr_eq(&image, &v.visible_images(1)[0]));
    v.scroll = 1;
    assert!(v.visible_images(1).is_empty());
    assert_eq!(v.image_ids(), [image.id].into());
    assert!(v.layout(0).is_empty());
    assert!(v.visible_images(10).is_empty());
    assert!(v.image_ids().is_empty());
    v.scroll = 0;
    v.layout(40);
    assert!(Arc::ptr_eq(&image, &v.visible_images(1)[0]));
    v.graphics = None;
    assert_eq!(plain(v.layout(40)), ["[image: image/png 1×1]", "reply"]);
    assert!(v.image_ids().is_empty());
}

#[test]
fn sync_replacement_and_shrink_cannot_reuse_old_lines_or_hits() {
    let entry = |text: &str| TranscriptEntry {
        at: Timestamp(1),
        update: SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
            TextContent::new(text),
        ))),
    };
    let mut v = TranscriptView::from_entries(&[entry("old"), entry("tail")]);
    assert_eq!(plain(v.layout(40)), ["old", "tail"]);
    v.sync(&[entry("replacement"), entry("tail")]);
    assert_eq!(plain(v.layout(40)), ["replacement", "tail"]);
    v.sync(&[entry("short")]);
    assert_eq!(plain(v.layout(40)), ["short"]);
    assert_eq!(v.hit(0), Some(Hit::Item(0)));
    assert_eq!(v.hit(1), None);
    v.sync(&[]);
    assert!(v.layout(40).is_empty());
    assert_eq!(v.hit(0), None);
}
