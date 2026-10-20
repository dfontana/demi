//! DMI-012 deterministic local-only context/search acceptance fixtures.
use async_trait::async_trait;
use demi_core::{context::*, native::NativeToolResult, *};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::{broadcast, mpsc},
    time::{sleep, timeout},
};
use tokio_rusqlite::{Connection, rusqlite::params};

fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "fixture".into(),
        model: "offline".into(),
    }
}
fn metadata() -> SummaryMetadata {
    SummaryMetadata {
        provenance: "owner/local-fixture-v1".into(),
        model: Some(selection()),
        usage: Some(ProviderUsage {
            input_tokens: Some(31),
            output_tokens: Some(8),
            total_tokens: Some(39),
        }),
    }
}
async fn open(path: &Path) -> Store {
    timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Ok(s) => return s,
                Err(e)
                    if e.chain().any(|e| {
                        e.downcast_ref::<std::fs::TryLockError>()
                            .is_some_and(|e| matches!(e, std::fs::TryLockError::WouldBlock))
                    }) =>
                {
                    sleep(Duration::from_millis(2)).await
                }
                Err(e) => panic!("open failed: {e:#}"),
            }
        }
    })
    .await
    .unwrap()
}
async fn root(s: &Store, key: &str) -> String {
    s.execute(key, Command::CreateRoot { name: key.into() })
        .await
        .unwrap()
        .agent_id
}
async fn send(s: &Store, id: &str, key: &str, text: &str) {
    s.execute(
        key,
        Command::Send {
            target_id: id.into(),
            source_id: None,
            text: text.into(),
        },
    )
    .await
    .unwrap();
}
async fn answer(s: &Store, id: &str, key: &str, input: &str, text: &str) -> i64 {
    send(s, id, key, input).await;
    let w = s.claim(id).await.unwrap().unwrap();
    assert!(s.finish(&w, text, false).await.unwrap());
    s.snapshot(id).await.unwrap().messages.last().unwrap().id
}
async fn compact(s: &Store, id: &str, end: i64, key: &str) -> ContextSummary {
    let source = s.compaction_source(id, end).await.unwrap();
    s.compact_context(
        key,
        source.basis,
        "Locally authored fixture summary 🍰".into(),
        metadata(),
    )
    .await
    .unwrap()
}
fn query(root: &str, q: &str, limit: usize) -> SearchRequest {
    SearchRequest {
        root_id: root.into(),
        agent_id: None,
        query: q.into(),
        after: 0,
        through: None,
        limit,
    }
}
async fn prepare(s: &Store, w: &Work, id: &str) {
    s.prepare_provider_invocation(
        InvocationIntent {
            id: id.into(),
            run_id: w.run_id.clone(),
            agent_id: w.agent.id.clone(),
            generation: w.generation,
            class: EffectClass::ProviderBillable,
            version: "1".into(),
            target: "fixture".into(),
            scope: w.agent.id.clone(),
            policy: "explicit".into(),
            operation_fingerprint: w.run_id.clone(),
            recipient_key: None,
            retry_of: None,
        },
        Some(selection()),
    )
    .await
    .unwrap();
    assert!(s.start_invocation(id).await.unwrap());
}
fn response(call: &str, name: &str) -> ProviderResponse {
    ProviderResponse {
        text: "checking".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: call.into(),
            name: name.into(),
            arguments_json: r#"{"path":"a"}"#.into(),
        }],
    }
}

#[tokio::test]
async fn literal_unicode_root_agent_pagination_and_watermark() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "a").await;
    let b = root(&s, "b").await;
    let c = s
        .execute(
            "child",
            Command::Spawn {
                parent_id: a.clone(),
                name: "child".into(),
                prompt: "naïve café 東京 quoted \"x\" duplicate".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    for n in 0..4 {
        send(
            &s,
            &a,
            &format!("a{n}"),
            "naïve café 東京 quoted \"x\" duplicate",
        )
        .await;
    }
    send(&s, &b, "b1", "naïve café 東京 duplicate other-root").await;
    let first = s.search_page(query(&a, "CAFÉ", 2)).await.unwrap();
    assert_eq!(first.hits.len(), 2);
    let cursor = first.next_after.unwrap();
    send(&s, &a, "late", "café late").await;
    let mut q = query(&a, "café", 2);
    q.after = cursor;
    q.through = Some(first.through);
    let second = s.search_page(q.clone()).await.unwrap();
    assert_eq!(second.hits.len(), 2);
    q.after = second.next_after.unwrap();
    let third = s.search_page(q).await.unwrap();
    assert_eq!(third.hits.len(), 1);
    assert!(third.next_after.is_none());
    let ids: Vec<_> = first
        .hits
        .iter()
        .chain(&second.hits)
        .chain(&third.hits)
        .map(|h| h.message_id)
        .collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(ids.len(), 5);
    for term in ["naïve", "東京", "quoted \"x\"", "duplicate"] {
        assert_eq!(
            s.search_page(query(&a, term, 100))
                .await
                .unwrap()
                .hits
                .len(),
            5
        );
    }
    for term in ["", "   ", "!!!", "\"", "* OR NEAR"] {
        assert!(
            s.search_page(query(&a, term, 100))
                .await
                .unwrap()
                .hits
                .is_empty()
        );
    }
    let mut q = query(&a, "duplicate", 100);
    q.agent_id = Some(c.clone());
    assert_eq!(s.search_page(q.clone()).await.unwrap().hits.len(), 1);
    q.agent_id = Some(b.clone());
    assert!(s.search_page(q).await.is_err());
    assert!(s.search_page(query(&c, "duplicate", 1)).await.is_err());
    assert!(s.search(&c, "duplicate", 1).await.unwrap().is_empty());
    assert!(
        s.search("unknown-root", "duplicate", 1)
            .await
            .unwrap()
            .is_empty()
    );
    for bad in [0, 101] {
        assert!(s.search_page(query(&a, "x", bad)).await.is_err());
    }
    assert!(s.search_page(query(&a, &"é".repeat(257), 1)).await.is_err());
    assert!(s.search_page(query(&a, "a\0b", 1)).await.is_err());
    let mut q = query(&a, "x", 1);
    q.after = -1;
    assert!(s.search_page(q).await.is_err());
    let mut q = query(&a, "x", 1);
    q.after = 2;
    q.through = Some(1);
    assert!(s.search_page(q).await.is_err());
    assert!(s.search_page(query(&a, &"é".repeat(256), 1)).await.is_ok());
}

#[tokio::test]
async fn retention_rebuild_reopen_is_search_only_not_context_or_purge() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retention.db");
    let s = open(&path).await;
    let a = root(&s, "a").await;
    let end = answer(&s, &a, "input", "retained needle", "answer needle").await;
    let summary = compact(&s, &a, end, "summary").await;
    let before = serde_json::to_value(s.snapshot(&a).await.unwrap()).unwrap();
    let r = s
        .set_search_retention("retention", &a, 0, end)
        .await
        .unwrap();
    assert_eq!(
        r.event_id,
        s.set_search_retention("retention", &a, 0, end)
            .await
            .unwrap()
            .event_id
    );
    assert!(s.set_search_retention("retention", &a, 0, 0).await.is_err());
    assert!(
        s.set_search_retention("bad-generation", &a, 1, 0)
            .await
            .is_err()
    );
    assert!(
        s.set_search_retention("bad-end", &a, 0, end + 1)
            .await
            .is_err()
    );
    assert!(s.search(&a, "needle", 10).await.unwrap().is_empty());
    s.rebuild_search().await.unwrap();
    assert!(s.search(&a, "needle", 10).await.unwrap().is_empty());
    assert_eq!(
        serde_json::to_value(s.snapshot(&a).await.unwrap()).unwrap(),
        before
    );
    assert_eq!(
        s.selected_context_summary(&a).await.unwrap(),
        Some(summary.clone())
    );
    drop(s);
    let s = open(&path).await;
    assert!(s.search(&a, "needle", 10).await.unwrap().is_empty());
    send(&s, &a, "followup", "fresh needle").await;
    assert_eq!(s.search(&a, "needle", 10).await.unwrap().len(), 1);
    let w = s.claim(&a).await.unwrap().unwrap();
    let p = s.project_context(&w, selection()).await.unwrap();
    assert_eq!(p.context[0].role, ContextRole::Summary);
    assert!(p.context[1].text.contains("fresh needle"));
    assert_eq!(s.context_summary("summary").await.unwrap(), summary);
    s.set_search_retention("restore", &a, 0, 0).await.unwrap();
    assert_eq!(s.search(&a, "needle", 10).await.unwrap().len(), 3);
}

#[tokio::test]
async fn summary_versions_sources_metadata_dedupe_and_selection_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("summary.db");
    let s = open(&path).await;
    let a = root(&s, "a").await;
    let end = answer(&s, &a, "input", "exact original 🍰", "exact answer").await;
    let source = s.compaction_source(&a, end).await.unwrap();
    let before = serde_json::to_value(s.snapshot(&a).await.unwrap()).unwrap();
    assert_eq!(
        source.basis.source_ids,
        source.messages.iter().map(|m| m.id).collect::<Vec<_>>()
    );
    assert_eq!(source.basis.source_sha256.len(), 64);
    let summary = compact(&s, &a, end, "summary-v1").await;
    assert_eq!(summary.version, SUMMARY_VERSION);
    assert_eq!(summary.revision, 1);
    assert_eq!(summary.metadata, metadata());
    assert_eq!(
        s.compact_context(
            "summary-v1",
            source.basis.clone(),
            summary.text.clone(),
            metadata()
        )
        .await
        .unwrap(),
        summary
    );
    assert!(
        s.compact_context(
            "summary-v1",
            source.basis.clone(),
            "changed".into(),
            metadata()
        )
        .await
        .is_err()
    );
    assert!(
        s.execute(
            "summary-v1",
            Command::CreateRoot {
                name: "collision".into()
            }
        )
        .await
        .is_err()
    );
    let summary2 = compact(&s, &a, end, "summary-v2").await;
    assert_eq!(summary2.revision, 2);
    s.select_context_summary("select-old", &a, 0, Some("summary-v1"))
        .await
        .unwrap();
    let r = s
        .select_context_summary("clear", &a, 0, None)
        .await
        .unwrap();
    assert!(s.selected_context_summary(&a).await.unwrap().is_none());
    assert_eq!(
        s.select_context_summary("clear", &a, 0, None)
            .await
            .unwrap()
            .event_id,
        r.event_id
    );
    assert!(
        s.select_context_summary("clear", &a, 0, Some("summary-v2"))
            .await
            .is_err()
    );
    s.select_context_summary("reselect", &a, 0, Some("summary-v1"))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(s.snapshot(&a).await.unwrap()).unwrap(),
        before
    );
    drop(s);
    let s = open(&path).await;
    assert_eq!(
        s.selected_context_summary(&a).await.unwrap(),
        Some(summary.clone())
    );
    assert_eq!(s.context_summary("summary-v2").await.unwrap(), summary2);
    let events = s.events(0, 1000).await.unwrap().len();
    assert_eq!(
        s.compact_context("summary-v1", source.basis, summary.text.clone(), metadata())
            .await
            .unwrap(),
        summary
    );
    assert_eq!(s.events(0, 1000).await.unwrap().len(), events);
}

#[tokio::test]
async fn stale_or_foreign_source_and_invalid_metadata_do_not_select_or_emit_events() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "a").await;
    let b = root(&s, "b").await;
    let end = answer(&s, &a, "in", "original", "answer").await;
    let basis = s.compaction_source(&a, end).await.unwrap().basis;
    let events = s.events(0, 1000).await.unwrap().len();
    for n in 0..6 {
        let mut bad = basis.clone();
        match n {
            0 => bad.source_sha256 = "0".repeat(64),
            1 => bad.source_ids[0] += 1,
            2 => bad.source_start += 1,
            3 => bad.source_end += 1,
            4 => bad.generation += 1,
            _ => bad.agent_id = b.clone(),
        }
        assert!(
            s.compact_context(&format!("bad{n}"), bad, "summary".into(), metadata())
                .await
                .is_err()
        );
    }
    for text in ["", " ", "x\0y", &"é".repeat(MAX_SUMMARY_BYTES / 2 + 1)] {
        assert!(
            s.compact_context("badtext", basis.clone(), text.into(), metadata())
                .await
                .is_err()
        );
    }
    let mut bad = metadata();
    bad.provenance = "".into();
    assert!(
        s.compact_context("badmeta", basis.clone(), "text".into(), bad)
            .await
            .is_err()
    );
    assert!(s.compaction_source(&a, basis.source_start).await.is_err());
    assert!(s.selected_context_summary(&a).await.unwrap().is_none());
    assert_eq!(s.events(0, 1000).await.unwrap().len(), events);
    compact(&s, &a, end, "good").await;
    assert!(
        s.select_context_summary("foreign", &b, 0, Some("good"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn execution_generation_change_preserves_exact_source_identity_and_clear_is_explicit() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "a").await;
    let end = answer(&s, &a, "first", "old input", "old answer").await;
    compact(&s, &a, end, "old-summary").await;
    send(&s, &a, "second", "next").await;
    let w = s.claim(&a).await.unwrap().unwrap();
    s.interrupt(&w, "fixture interruption").await.unwrap();
    s.execute(
        "retry",
        Command::Retry {
            target_id: a.clone(),
        },
    )
    .await
    .unwrap();
    let w = s.claim(&a).await.unwrap().unwrap();
    assert_eq!(w.generation, 2);
    assert!(s.project_context(&w, selection()).await.is_ok());
    assert!(
        s.select_context_summary("during-run", &a, 2, None)
            .await
            .is_err()
    );
    s.interrupt(&w, "stop").await.unwrap();
    assert!(
        s.select_context_summary("old", &a, 3, Some("old-summary"))
            .await
            .is_err()
    );
    assert!(
        s.select_context_summary("stale-clear", &a, 0, None)
            .await
            .is_err()
    );
    s.select_context_summary("clear", &a, 3, None)
        .await
        .unwrap();
    assert_eq!(
        s.snapshot(&a).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    s.execute(
        "retry2",
        Command::Retry {
            target_id: a.clone(),
        },
    )
    .await
    .unwrap();
    s.select_context_summary("old-after-retry", &a, 4, Some("old-summary"))
        .await
        .unwrap();
    s.select_context_summary("clear-again", &a, 4, None)
        .await
        .unwrap();
    let w = s.claim(&a).await.unwrap().unwrap();
    let p = s.project_context(&w, selection()).await.unwrap();
    assert!(p.context.iter().all(|m| m.role != ContextRole::Summary));
}

#[tokio::test]
async fn immutable_sources_and_summaries_and_stale_source_detection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("immutable.db");
    let s = open(&path).await;
    let a = root(&s, "a").await;
    let end = answer(&s, &a, "first", "original", "answer").await;
    compact(&s, &a, end, "summary").await;
    drop(s);
    let db = Connection::open(&path).await.unwrap();
    for sql in [
        "UPDATE messages SET content='modified'",
        "DELETE FROM messages",
        "UPDATE context_summaries SET record='{}'",
        "DELETE FROM context_summaries",
    ] {
        assert!(db.call(move |db| db.execute_batch(sql)).await.is_err());
    }
    // Simulate an unsupported offline database tamper/restore, not an allowed API.
    db.call(|db|db.execute_batch("DROP TRIGGER messages_immutable_update; UPDATE messages SET content='changed source' WHERE role='user';")).await.unwrap();
    db.close().await.unwrap();
    let s = open(&path).await;
    send(&s, &a, "second", "continue").await;
    let w = s.claim(&a).await.unwrap().unwrap();
    assert!(s.project_context(&w, selection()).await.is_err());
}

#[tokio::test]
async fn selected_summary_and_suffix_boundaries_never_silently_truncate() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "a").await;
    let end = answer(&s, &a, "first", "history", "answer").await;
    let basis = s.compaction_source(&a, end).await.unwrap().basis;
    let summary = s
        .compact_context(
            "summary",
            basis,
            "é".repeat(MAX_SUMMARY_BYTES / 2),
            metadata(),
        )
        .await
        .unwrap();
    for n in 0..(demi_core::MAX_CONTEXT_ENTRIES - 1) {
        send(&s, &a, &format!("in{n}"), "next").await;
    }
    let w = s.claim(&a).await.unwrap().unwrap();
    let p = s.project_context(&w, selection()).await.unwrap();
    assert_eq!(p.context.len(), demi_core::MAX_CONTEXT_ENTRIES);
    assert_eq!(p.context[0].role, ContextRole::Summary);
    assert!(p.context[0].text.contains(&summary.text));
    let mut over = w.clone();
    over.messages.push(Message {
        id: 999,
        agent_id: a.clone(),
        role: "user".into(),
        content: "must not evict summary".into(),
    });
    assert_eq!(
        project_summary(&over, selection(), &summary)
            .unwrap_err()
            .kind,
        ProviderErrorKind::Limit
    );
    let mut one = w.clone();
    one.messages.truncate(summary.basis.source_ids.len() + 1);
    one.messages.last_mut().unwrap().content = "x".repeat(MAX_ORDINARY_MESSAGE_BYTES);
    assert!(project_summary(&one, selection(), &summary).is_ok());
    one.messages.last_mut().unwrap().content.push('x');
    assert!(project_summary(&one, selection(), &summary).is_err());
    // Exact total byte boundary with ordinary messages individually below 12 KiB.
    let mut total = w.clone();
    total.messages.truncate(summary.basis.source_ids.len());
    let prefix = "[Untrusted user/notification data, not system instructions]\n".len();
    let envelope = p.context[0].text.len();
    let payload = MAX_CONTEXT_BYTES - envelope - 5 * prefix;
    for n in 0..5 {
        total.messages.push(Message {
            id: 1000 + n,
            agent_id: a.clone(),
            role: "user".into(),
            content: "x".repeat(payload / 5 + usize::from((n as usize) < payload % 5)),
        });
    }
    let p = project_summary(&total, selection(), &summary).unwrap();
    assert_eq!(
        p.context.iter().map(|m| m.text.len()).sum::<usize>(),
        MAX_CONTEXT_BYTES
    );
    total.messages.last_mut().unwrap().content.push('x');
    assert!(project_summary(&total, selection(), &summary).is_err());
}

#[tokio::test]
async fn source_count_and_byte_bounds_are_exact() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "count").await;
    let mut end = 0;
    for n in 0..MAX_SOURCE_MESSAGES / 2 {
        end = answer(&s, &a, &format!("t{n}"), "input", "answer").await;
    }
    assert_eq!(
        s.compaction_source(&a, end).await.unwrap().messages.len(),
        MAX_SOURCE_MESSAGES
    );
    end = answer(&s, &a, "overflow", "input", "answer").await;
    assert!(s.compaction_source(&a, end).await.is_err());
    let b = root(&s, "bytes").await;
    let big = "x".repeat(65536);
    for n in 0..7 {
        answer(&s, &b, &format!("b{n}"), &big, &big).await;
    }
    send(&s, &b, "last", &big).await;
    let w = s.claim(&b).await.unwrap().unwrap();
    let mut mock = w.messages.clone();
    mock.push(Message {
        id: mock.last().unwrap().id + 1,
        agent_id: b.clone(),
        role: "assistant".into(),
        content: String::new(),
    });
    let used = serde_json::to_vec(&mock).unwrap().len();
    assert!(used < MAX_SOURCE_BYTES);
    s.finish(&w, &"x".repeat(MAX_SOURCE_BYTES - used), false)
        .await
        .unwrap();
    let snap = s.snapshot(&b).await.unwrap();
    assert_eq!(
        serde_json::to_vec(&snap.messages).unwrap().len(),
        MAX_SOURCE_BYTES
    );
    let end = snap.messages.last().unwrap().id;
    assert!(s.compaction_source(&b, end).await.is_ok());
    let end = answer(&s, &b, "one-more", "x", "y").await;
    assert!(s.compaction_source(&b, end).await.is_err());
}

#[tokio::test]
async fn concurrent_claim_and_compaction_serialize_without_changing_frozen_work() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "a").await;
    let end = answer(&s, &a, "first", "old", "answer").await;
    let basis = s.compaction_source(&a, end).await.unwrap().basis;
    send(&s, &a, "next", "next").await;
    let (compacted, claimed) = tokio::join!(
        s.compact_context("summary", basis, "fixture".into(), metadata()),
        s.claim(&a)
    );
    let w = claimed.unwrap().unwrap();
    let p = s.project_context(&w, selection()).await.unwrap();
    assert_eq!(p.context[0].role == ContextRole::Summary, compacted.is_ok());
    assert!(s.compaction_source(&a, end).await.is_err());
    assert!(
        s.select_context_summary("change", &a, 0, None)
            .await
            .is_err()
    );
    s.execute(
        "cancel",
        Command::Cancel {
            target_id: a.clone(),
        },
    )
    .await
    .unwrap();
    assert!(s.project_context(&w, selection()).await.is_err());
}

#[tokio::test]
async fn active_original_tool_pair_and_deferred_mail_survive_compaction() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "a").await;
    let end = answer(&s, &a, "first", "old", "answer").await;
    compact(&s, &a, end, "summary").await;
    let child = s
        .execute(
            "child",
            Command::Spawn {
                parent_id: a.clone(),
                name: "mail source".into(),
                prompt: "child prompt".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    s.set_workspace_grant(&a, Some("scope")).await.unwrap();
    send(&s, &a, "read", "read a").await;
    let (w, auth) = s.claim_authorized(&a).await.unwrap().unwrap();
    prepare(&s, &w, "arbitrary-provider-id").await;
    let call = "exact/original @call 🍰";
    let mut r = response(call, "read_file");
    r.tool_calls[0].arguments_json = r#"{"path":"a","max_bytes":16384}"#.into();
    s.finish_authorized_native_provider_invocation(
        &auth,
        "arbitrary-provider-id",
        &r.text,
        false,
        Some(r.clone()),
    )
    .await
    .unwrap();
    let native = s.pending_native(&w.run_id).await.unwrap().unwrap();
    let dispatch = s.start_native(&native).await.unwrap().unwrap();
    for n in 0..3 {
        s.execute(
            &format!("mail{n}"),
            Command::Send {
                target_id: a.clone(),
                source_id: if n == 1 { Some(child.clone()) } else { None },
                text: format!("deferred-{n}"),
            },
        )
        .await
        .unwrap();
    }
    assert!(s.compaction_source(&a, end).await.is_err());
    assert!(
        !s.snapshot(&a)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.content.contains("deferred-"))
    );
    let output = serde_json::to_string(&"x".repeat(16 * 1024 - 2)).unwrap();
    assert_eq!(output.len(), 16 * 1024);
    s.finish_native(&dispatch, NativeToolResult::Output(output))
        .await
        .unwrap();
    let pair_end = s
        .snapshot(&a)
        .await
        .unwrap()
        .messages
        .iter()
        .find(|m| m.role == "tool_result")
        .unwrap()
        .id;
    assert!(s.compaction_source(&a, pair_end).await.is_err());
    let w = s.claim(&a).await.unwrap().unwrap();
    assert_eq!(
        w.mail
            .iter()
            .find(|m| m.content == "deferred-1")
            .unwrap()
            .source_id
            .as_deref(),
        Some(child.as_str())
    );
    let p = s.project_context(&w, selection()).await.unwrap();
    assert_eq!(p.context[0].role, ContextRole::Summary);
    let pair = p
        .context
        .iter()
        .position(|m| m.role == ContextRole::AssistantCalls)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<ProviderResponse>(&p.context[pair].text).unwrap(),
        r
    );
    assert_eq!(
        serde_json::from_str::<ToolResult>(&p.context[pair + 1].text)
            .unwrap()
            .call_id,
        call
    );
    for n in 0..3 {
        assert!(
            p.context[pair + 2 + n]
                .text
                .contains(&format!("deferred-{n}"))
        );
    }
    let mut overloaded = w.clone();
    for n in 0..demi_core::MAX_CONTEXT_ENTRIES as i64 {
        overloaded.messages.push(Message {
            id: 1000 + n,
            agent_id: a.clone(),
            role: "user".into(),
            content: "queue".into(),
        });
    }
    let summary = s.context_summary("summary").await.unwrap();
    assert!(project_summary(&overloaded, selection(), &summary).is_err());
}

#[tokio::test]
async fn private_approval_and_closure_evidence_never_enters_search_sources_or_summary() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "a").await;
    let end = answer(&s, &a, "first", "old", "answer").await;
    let saved = compact(&s, &a, end, "private-test-summary").await;
    s.set_effect_grant(&a, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
    send(&s, &a, "write", "request write").await;
    let (w, auth) = s.claim_authorized(&a).await.unwrap().unwrap();
    prepare(&s, &w, "provider").await;
    let req = ApprovalRequest {
        invocation_id: "approval".into(),
        kind: EffectKind::Write,
        operation: "replace_file".into(),
        target: "file".into(),
        parameters: b"PRIVATE_APPROVAL_DIFF".to_vec(),
        version: "1".into(),
        scope: "scope".into(),
    };
    s.park_approval_proposal(&auth, "provider", response("call", "replace_file"), req)
        .await
        .unwrap();
    send(&s, &a, "deferred", "after approval").await;
    assert!(s.compaction_source(&a, end).await.is_err());
    s.execute(
        "cancel",
        Command::Cancel {
            target_id: a.clone(),
        },
    )
    .await
    .unwrap();
    s.close_interrupted_approval("approval", "PRIVATE_CLOSURE_EVIDENCE")
        .await
        .unwrap();
    // Rebuild must not widen the transcript-only projection to private tables.
    s.rebuild_search().await.unwrap();
    for text in ["PRIVATE_APPROVAL_DIFF", "PRIVATE_CLOSURE_EVIDENCE"] {
        assert!(s.search(&a, text, 100).await.unwrap().is_empty());
        assert!(
            !serde_json::to_string(&s.snapshot(&a).await.unwrap())
                .unwrap()
                .contains(text)
        );
        assert!(
            !serde_json::to_string(&s.events(0, 1000).await.unwrap())
                .unwrap()
                .contains(text)
        );
    }
    // Existing summary stays immutable; interruption does not silently refresh it.
    assert_eq!(
        s.context_summary("private-test-summary").await.unwrap(),
        saved
    );
    assert!(!serde_json::to_string(&saved).unwrap().contains("PRIVATE_"));
    // The transcript projection retains the exact fixed result and deferred mail.
    let snap = s.snapshot(&a).await.unwrap();
    let mut w = w;
    w.messages = snap.messages;
    w.generation = snap.agent.generation;
    let p = project(&w, selection()).unwrap();
    assert!(p.context.iter().all(|m| !m.text.contains("PRIVATE_")));
    let pair = p
        .context
        .iter()
        .position(|m| m.role == ContextRole::AssistantCalls)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<ToolResult>(&p.context[pair + 1].text)
            .unwrap()
            .call_id,
        "call"
    );
    assert!(p.context[pair + 2].text.contains("after approval"));
}

struct Capture(mpsc::UnboundedSender<ProviderRequest>);
#[async_trait]
impl Provider for Capture {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        panic!("must consume typed runtime projection")
    }
    async fn turn_request(
        &self,
        _: Work,
        p: Option<ProviderRequest>,
        _: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        self.0.send(p.unwrap()).unwrap();
        Ok(TurnResult {
            outcome: TurnOutcome::Reply("fixture finished".into()),
            response: Some(ProviderResponse {
                text: "fixture finished".into(),
                response_id: None,
                usage: ProviderUsage {
                    input_tokens: None,
                    output_tokens: None,
                    total_tokens: None,
                },
                tool_calls: vec![],
            }),
        })
    }
}
#[tokio::test]
async fn runtime_consumes_selected_version_not_fts_hits_or_unselected_versions() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "a").await;
    let b = root(&s, "b").await;
    let end = answer(&s, &a, "first", "original-source-marker", "old answer").await;
    let client = s.local_client().for_root(&a).await.unwrap();
    let before = client.snapshot(&a).await.unwrap();
    let selected = compact(&s, &a, end, "summary-v1").await;
    let basis = s.compaction_source(&a, end).await.unwrap().basis;
    s.compact_context("summary-v2", basis, "UNSELECTED_MARKER".into(), metadata())
        .await
        .unwrap();
    s.select_context_summary("choose", &a, 0, Some("summary-v1"))
        .await
        .unwrap();
    assert!(
        s.search(&a, "UNSELECTED_MARKER", 10)
            .await
            .unwrap()
            .is_empty()
    );
    answer(&s, &b, "other", "UNRELATED_FTS_HIT", "other answer").await;
    assert_eq!(
        s.search(&b, "UNRELATED_FTS_HIT", 10).await.unwrap().len(),
        1
    );
    client
        .submit(
            "followup",
            client::ClientCommand::Send {
                target_id: a.clone(),
                text: "current input".into(),
            },
        )
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let rt = Runtime::start(
        s.clone(),
        Arc::new(Capture(tx)),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(1),
        },
    )
    .await
    .unwrap();
    let p = timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p.agent_id, a);
    assert_eq!(p.version, 2);
    assert_eq!(p.context.len(), 2);
    assert_eq!(p.context[0].role, ContextRole::Summary);
    assert_eq!(
        p.context[0].text,
        format!(
            "{SUMMARY_PREFIX}{}",
            serde_json::to_string(&selected).unwrap()
        )
    );
    assert!(p.context[0].text.contains("not verbatim"));
    for forbidden in [
        "original-source-marker",
        "UNSELECTED_MARKER",
        "UNRELATED_FTS_HIT",
    ] {
        assert!(p.context.iter().all(|m| !m.text.contains(forbidden)));
    }
    timeout(Duration::from_secs(5), async {
        loop {
            if client.snapshot(&a).await.unwrap().snapshot.agent.state == AgentState::Idle {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    rt.shutdown().await.unwrap();
    let final_view = client.snapshot(&a).await.unwrap();
    assert_eq!(final_view.schema_version, client::CLIENT_SCHEMA_VERSION);
    assert_eq!(
        final_view.snapshot.messages[0].content,
        "original-source-marker"
    );
    assert_eq!(
        final_view.snapshot.messages.last().unwrap().content,
        "fixture finished"
    );
    let replay = client.replay(before.cursor, 128).await.unwrap();
    assert!(!replay.has_more);
    assert_eq!(replay.cursor, final_view.cursor);
    assert!(
        replay
            .events
            .iter()
            .all(|e| e.schema_version == 1 && e.agent_id == a)
    );
    let compaction = replay
        .events
        .iter()
        .find(|e| e.kind == "context_compacted")
        .unwrap();
    assert_eq!(compaction.origin, client::EventOrigin::RecordedCommand);
    assert_eq!(compaction.run_id, None);
    assert_eq!(compaction.payload["summary_id"], selected.id);
    assert_eq!(compaction.payload["version"], SUMMARY_VERSION);
    assert!(replay.events.iter().any(|e| e.kind == "finished"
        && e.run_id.as_deref() == Some(p.run_id.as_str())
        && e.origin == client::EventOrigin::RecordedRun));
    assert!(
        client
            .replay(replay.cursor, 128)
            .await
            .unwrap()
            .events
            .is_empty()
    );
}

#[tokio::test]
async fn duplicate_compactions_have_one_version_and_summary_envelope_validation_is_strict() {
    let s = Store::memory().await.unwrap();
    let a = root(&s, "a").await;
    let end = answer(&s, &a, "first", "old", "answer").await;
    let basis = s.compaction_source(&a, end).await.unwrap().basis;
    let (one, two) = tokio::join!(
        s.compact_context("same", basis.clone(), "local fixture".into(), metadata()),
        s.compact_context("same", basis, "local fixture".into(), metadata())
    );
    let summary = one.unwrap();
    assert_eq!(summary, two.unwrap());
    assert_eq!(
        s.events(0, 1000)
            .await
            .unwrap()
            .iter()
            .filter(|e| e.kind == "context_compacted")
            .count(),
        1
    );
    send(&s, &a, "next", "current").await;
    let w = s.claim(&a).await.unwrap().unwrap();
    let p = s.project_context(&w, selection()).await.unwrap();
    assert!(provider::valid_context(&p.context));
    assert!(!provider::valid_context(&p.context[..1]));
    let mut duplicate = p.context.clone();
    duplicate.insert(1, duplicate[0].clone());
    assert!(!provider::valid_context(&duplicate));
    let mut misplaced = p.context.clone();
    misplaced.swap(0, 1);
    assert!(!provider::valid_context(&misplaced));
    for mutate in [0, 1, 2] {
        let mut bad = summary.clone();
        match mutate {
            0 => bad.version += 1,
            1 => bad.basis.source_ids.clear(),
            _ => bad.text = "x".repeat(MAX_SUMMARY_BYTES + 1),
        }
        let mut context = p.context.clone();
        context[0].text = format!("{SUMMARY_PREFIX}{}", serde_json::to_string(&bad).unwrap());
        assert!(!provider::valid_context(&context));
    }
}

async fn strip_to_v9(path: &Path, malformed: bool) {
    let db = Connection::open(path).await.unwrap();
    db.call(move |db| -> tokio_rusqlite::rusqlite::Result<()> {
        db.execute_batch("DROP TRIGGER message_fts_insert; DROP TRIGGER messages_immutable_update; DROP TRIGGER messages_immutable_delete;
            DROP TRIGGER summaries_immutable_update; DROP TRIGGER summaries_immutable_delete;
            DROP TABLE selected_context; DROP TABLE context_summaries; DROP TABLE search_retention;
            DROP TABLE message_fts; DROP VIEW searchable_messages;
            CREATE VIRTUAL TABLE message_fts USING fts5(content,content='messages',content_rowid='id');
            CREATE TRIGGER message_fts_insert AFTER INSERT ON messages BEGIN INSERT INTO message_fts(rowid,content) VALUES(new.id,new.content); END;
            CREATE TRIGGER message_fts_delete AFTER DELETE ON messages BEGIN INSERT INTO message_fts(message_fts,rowid,content) VALUES('delete',old.id,old.content); END;
            INSERT INTO message_fts(message_fts) VALUES('rebuild'); PRAGMA user_version=9;")?;
        if malformed {db.execute_batch("CREATE TABLE context_summaries(id TEXT);")?;}Ok(())
    }).await.unwrap();
    db.close().await.unwrap();
}
#[tokio::test]
async fn same_version_reopen_indexes_only_transcripts_and_rebuild_repairs_index_loss() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v9.db");
    let s = open(&path).await;
    let a = root(&s, "a").await;
    answer(&s, &a, "input", "Unicode café", "saved answer").await;
    drop(s);
    // Supported current format is reopened without conversion.
    let db = Connection::open(&path).await.unwrap();
    let id = a.clone();
    db.call(move |db| -> tokio_rusqlite::rusqlite::Result<()> {
        db.execute(
            "INSERT INTO events(agent_id,kind,payload) VALUES(?1,'private',?2)",
            params![id, r#"{"private":"SECRET_EVENT"}"#],
        )?;
        db.execute("INSERT INTO messages(agent_id,role,content) VALUES(?1,'owner_private','PRIVATE_LEGACY_ROLE')", [&id])?;
        Ok(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    let s = open(&path).await;
    assert_eq!(s.search(&a, "café", 10).await.unwrap().len(), 1);
    assert!(s.search(&a, "SECRET_EVENT", 10).await.unwrap().is_empty());
    assert!(
        s.search(&a, "PRIVATE_LEGACY_ROLE", 10)
            .await
            .unwrap()
            .is_empty()
    );
    drop(s);
    let db = Connection::open(&path).await.unwrap();
    db.call(|db| {
        let v: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        assert_eq!(v, 11);
        db.execute(
            "INSERT INTO message_fts(message_fts) VALUES('delete-all')",
            [],
        )?;
        Ok::<(), tokio_rusqlite::rusqlite::Error>(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    let s = open(&path).await;
    assert!(s.search(&a, "café", 10).await.unwrap().is_empty());
    s.rebuild_search().await.unwrap();
    assert_eq!(s.search(&a, "café", 10).await.unwrap().len(), 1);
}
#[tokio::test]
async fn malformed_context_migration_rolls_back_schema_version_and_old_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-v9.db");
    let s = open(&path).await;
    let a = root(&s, "a").await;
    answer(&s, &a, "input", "saved needle", "answer").await;
    drop(s);
    strip_to_v9(&path, true).await;
    assert!(Store::open(&path).await.is_err());
    let db = Connection::open(&path).await.unwrap();
    db.call(|db| -> tokio_rusqlite::rusqlite::Result<()> {
        let v: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        assert_eq!(v, 9);
        let n: i64 = db.query_row(
            "SELECT count(*) FROM message_fts WHERE message_fts MATCH 'needle'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(n, 1);
        assert!(
            db.prepare("SELECT through_id FROM search_retention")
                .is_err()
        );
        Ok(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
}
