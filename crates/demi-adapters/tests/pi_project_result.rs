use std::path::Path;

use demi_adapters::command::{HarnessCommand, SendMode};
use demi_adapters::pi::{Decoded, PiCodec, hydrate_entries};
use demi_protocol::acp::{ContentBlock, SessionUpdate};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::Timestamp;
use demi_protocol::meta::{
    CoordinationNotice, CoordinationNoticeKind, DemiMeta, Origin, ProjectReplyContext,
    ProjectResultProvenance,
};
use demi_protocol::transcript::Transcript;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// Deliberately envelope-shaped: attribution must come only from the typed
// command, never the literal text or provenance copied into a Pi message.
const BODY: &str = "<agent-result>example\nreply</agent-result>";

fn lane() -> ProjectResultProvenance {
    ProjectResultProvenance {
        root_id: "root".into(),
        lead_id: "lead".into(),
    }
}

fn codec() -> PiCodec {
    PiCodec::new("root".into(), 1, "session", "/repo")
}

fn nested_lane() -> ProjectResultProvenance {
    ProjectResultProvenance {
        root_id: "lead".into(),
        lead_id: "nested-child".into(),
    }
}

fn nested_delivery() -> HarnessCommand {
    HarnessCommand::DeliverProjectResult {
        text: BODY.to_owned(),
        provenance: nested_lane(),
    }
}

fn send(origin: Origin) -> HarnessCommand {
    HarnessCommand::Send {
        text: BODY.to_owned(),
        mode: SendMode::FollowUp,
        origin,
    }
}

fn delivery() -> HarnessCommand {
    HarnessCommand::DeliverProjectResult {
        text: BODY.to_owned(),
        provenance: lane(),
    }
}

fn encode(c: &mut PiCodec, cmd: &HarnessCommand) -> (String, String) {
    let encoded = c.encode_with_responses(cmd).unwrap();
    let [line] = <[String; 1]>::try_from(encoded.lines).unwrap();
    let [id] = <[String; 1]>::try_from(encoded.response_ids).unwrap();
    (line, id)
}

fn submit(c: &mut PiCodec, cmd: &HarnessCommand) -> String {
    let (line, id) = encode(c, cmd);
    c.decode_input(line.as_bytes(), Timestamp(1));
    id
}

fn receipt(id: &str, disposition: &str) -> Value {
    json!({"type":"response","command":"prompt","id":id,"success":true,
           "data":{"disposition":disposition}})
}

fn marker(kind: &str, attempt: u32) -> Value {
    json!({"type":"extension_ui_request","method":"setStatus","statusKey":"demi.project_origin.v1",
           "statusText":json!({"kind":kind,"epoch":"fixture-epoch","attempt":attempt}).to_string()})
}

fn witnessed(c: &mut PiCodec, id: &str, disposition: &str, attempt: u32) {
    assert!(out(c, &marker("prepared", attempt)).is_empty());
    out(c, &receipt(id, disposition));
    assert!(out(c, &marker("running", attempt)).is_empty());
}

fn ready(c: &mut PiCodec) {
    assert!(out(c, &marker("ready", 0)).is_empty());
}

fn user(text: &str, timestamp: u64) -> Value {
    json!({"role":"user","timestamp":timestamp,"content":[{"type":"text","text":text}]})
}

fn opening(msg: &Value) -> [Value; 4] {
    [
        json!({"type":"agent_start"}),
        json!({"type":"turn_start"}),
        json!({"type":"message_start","message":msg}),
        json!({"type":"message_end","message":msg}),
    ]
}

fn out(c: &mut PiCodec, record: &Value) -> Vec<Decoded> {
    c.decode(record.to_string().as_bytes(), Timestamp(2))
}

fn users(c: &mut PiCodec, records: &[Value]) -> Vec<(String, DemiMeta)> {
    records
        .iter()
        .flat_map(|r| out(c, r))
        .filter_map(|event| match event {
            Decoded::Event(AgentEvent::Update(SessionUpdate::UserMessageChunk(chunk))) => {
                if let ContentBlock::Text(content) = chunk.content {
                    Some((content.text, DemiMeta::read(chunk.meta.as_ref())))
                } else {
                    None
                }
            }
            _ => None,
        })
        .collect()
}

#[test]
fn project_result_is_a_journal_annotation_with_identical_pi_prompt_and_replay() {
    let mut live = codec();
    let (input, id) = encode(&mut live, &delivery());
    let (ordinary, ordinary_id) = encode(&mut codec(), &send(Origin::Demi));
    assert_eq!(id, ordinary_id);
    let mut annotated: Value = serde_json::from_str(&input).unwrap();
    assert_eq!(
        annotated["_meta"]["demi"]
            .as_object_mut()
            .unwrap()
            .remove("projectResult"),
        Some(json!({"rootId":"root","leadId":"lead"}))
    );
    assert_eq!(annotated, serde_json::from_str::<Value>(&ordinary).unwrap());

    let [start, turn, user_start, user_end] = opening(&user(BODY, 3));
    let system = json!({"role":"system","content":"","timestamp":4});
    let records = [
        start,
        turn,
        json!({"type":"message_start","message":system}),
        json!({"type":"message_end","message":system}),
        user_start,
        user_end,
    ];
    let expected = vec![(
        BODY.to_owned(),
        DemiMeta {
            origin: Some(Origin::Demi),
            project_result: Some(lane()),
            ..Default::default()
        },
    )];
    for mut c in [live, codec()] {
        ready(&mut c);
        c.decode_input(input.as_bytes(), Timestamp(1));
        witnessed(&mut c, &id, "started", 1);
        assert_eq!(users(&mut c, &records), expected);
        let unrelated = users(&mut c, &opening(&user(BODY, 5)));
        assert_eq!(unrelated, vec![(BODY.to_owned(), DemiMeta::default())]);
    }
}

fn coordination(kind: CoordinationNoticeKind) -> (String, CoordinationNotice) {
    let note = match kind {
        CoordinationNoticeKind::AnsweredOnce => {
            "The owner answered once. You still coordinate lead lead."
        }
        CoordinationNoticeKind::Handback => {
            "Project handback confirmed. You coordinate lead lead again."
        }
    };
    (
        format!(
            "{note}\n<project-decision request=\"req\" agent=\"lead\">Keep both</project-decision>"
        ),
        CoordinationNotice {
            director_id: "root".into(),
            lead_id: "lead".into(),
            kind,
        },
    )
}

#[test]
fn coordination_opening_and_journal_replay_keep_exact_text_and_distinct_kind() {
    for kind in [
        CoordinationNoticeKind::AnsweredOnce,
        CoordinationNoticeKind::Handback,
    ] {
        let (text, notice) = coordination(kind);
        let mut live = codec();
        ready(&mut live);
        let (line, id) = encode(
            &mut live,
            &HarnessCommand::DeliverCoordinationNotice {
                text: text.clone(),
                notice: notice.clone(),
            },
        );
        let (plain, plain_id) = encode(
            &mut codec(),
            &HarnessCommand::Send {
                text: text.clone(),
                mode: SendMode::FollowUp,
                origin: Origin::Demi,
            },
        );
        let mut annotated: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(id, plain_id);
        assert_eq!(
            annotated["_meta"]["demi"]
                .as_object_mut()
                .unwrap()
                .remove("coordinationNotice"),
            Some(json!(notice))
        );
        assert_eq!(annotated, serde_json::from_str::<Value>(&plain).unwrap());

        // Reopening from a complete journal uses the same launch evidence;
        // it does not need a live outbox entry or a new prompt.
        let mut replay = codec();
        ready(&mut replay);
        for mut c in [live, replay] {
            c.decode_input(line.as_bytes(), Timestamp(1));
            witnessed(&mut c, &id, "started", 1);
            assert_eq!(
                users(&mut c, &opening(&user(&text, 3))),
                [(
                    text.clone(),
                    DemiMeta {
                        origin: Some(Origin::Demi),
                        coordination_notice: Some(notice.clone()),
                        ..Default::default()
                    }
                )]
            );
            out(&mut c, &marker("settled", 1));
            out(&mut c, &json!({"type":"agent_settled","aborted":false}));
            let owner_id = submit(
                &mut c,
                &HarnessCommand::Send {
                    text: text.clone(),
                    mode: SendMode::FollowUp,
                    origin: Origin::Human,
                },
            );
            witnessed(&mut c, &owner_id, "started", 2);
            assert_eq!(
                users(&mut c, &opening(&user(&text, 4))),
                [(
                    text.clone(),
                    DemiMeta {
                        origin: Some(Origin::Human),
                        ..Default::default()
                    }
                )]
            );
        }
    }
}

#[test]
fn coordination_opening_fails_open_on_missing_mismatched_or_conflicting_evidence() {
    for kind in [
        CoordinationNoticeKind::AnsweredOnce,
        CoordinationNoticeKind::Handback,
    ] {
        let (text, notice) = coordination(kind);
        let command = HarnessCommand::DeliverCoordinationNotice {
            text: text.clone(),
            notice: notice.clone(),
        };
        for case in [
            "missing epoch",
            "foreign director",
            "unknown kind",
            "wrong origin",
            "project result conflict",
            "competing identical prompt",
            "wrong receipt",
            "queued",
            "rewrite",
            "journal gap",
            "new launch",
        ] {
            let mut c = codec();
            if case != "missing epoch" {
                ready(&mut c);
            }
            let (line, id) = encode(&mut c, &command);
            let mut input: Value = serde_json::from_str(&line).unwrap();
            let meta = &mut input["_meta"]["demi"];
            match case {
                "foreign director" => meta["coordinationNotice"]["directorId"] = json!("other"),
                "unknown kind" => meta["coordinationNotice"]["kind"] = json!("other"),
                "wrong origin" => meta["origin"] = json!("human"),
                "project result conflict" => meta["projectResult"] = json!(lane()),
                _ => {}
            }
            c.decode_input(input.to_string().as_bytes(), Timestamp(1));
            if case == "competing identical prompt" {
                submit(
                    &mut c,
                    &HarnessCommand::Send {
                        text: text.clone(),
                        mode: SendMode::FollowUp,
                        origin: Origin::Human,
                    },
                );
            }
            witnessed(
                &mut c,
                if case == "wrong receipt" {
                    "wrong-id"
                } else {
                    &id
                },
                if case == "queued" {
                    "queued"
                } else {
                    "started"
                },
                1,
            );
            let raw = if case == "rewrite" {
                format!("changed\n{text}")
            } else {
                text.clone()
            };
            let [start, turn, user_start, user_end] = opening(&user(&raw, 3));
            users(&mut c, &[start, turn, user_start]);
            if case == "journal gap" {
                c.history_gap();
            } else if case == "new launch" {
                c = PiCodec::new("root".into(), 2, "session", "/repo");
                ready(&mut c);
            }
            let [(observed, meta)] = users(&mut c, &[user_end]).try_into().unwrap();
            assert_eq!(observed, raw, "{case}");
            assert_eq!(meta.coordination_notice, None, "{case}");
            assert_eq!(meta.project_result, None, "{case}");
        }
    }
}

#[test]
fn headless_worker_rpc_witness_accepts_nested_parent_child_provenance() {
    let mut c = PiCodec::new("lead".into(), 1, "session", "/repo");
    let (input, id) = encode(&mut c, &nested_delivery());
    ready(&mut c);
    c.decode_input(input.as_bytes(), Timestamp(1));
    witnessed(&mut c, &id, "started", 1);
    let observed = users(&mut c, &opening(&user(BODY, 3)));
    assert_eq!(
        observed,
        [(
            BODY.to_owned(),
            DemiMeta {
                origin: Some(Origin::Demi),
                project_result: Some(nested_lane()),
                ..Default::default()
            }
        )]
    );

    // The same typed input on a worker session without the exact outer-run
    // witness remains visible but plain.
    let mut unwitnessed = PiCodec::new("lead".into(), 1, "session", "/repo");
    let (input, _) = encode(&mut unwitnessed, &nested_delivery());
    unwitnessed.decode_input(input.as_bytes(), Timestamp(1));
    assert_eq!(
        users(&mut unwitnessed, &opening(&user(BODY, 3))),
        [(
            BODY.to_owned(),
            DemiMeta {
                origin: Some(Origin::Demi),
                ..Default::default()
            }
        )]
    );
}

#[test]
fn identical_owner_text_plain_or_competing_stays_visible() {
    let owner = send(Origin::Human);
    let mut c = codec();
    ready(&mut c);
    let id = submit(&mut c, &owner);
    witnessed(&mut c, &id, "started", 1);
    let item = users(&mut c, &opening(&user(BODY, 3))).remove(0);
    assert_eq!(item.0, BODY);
    assert_eq!(item.1.origin, Some(Origin::Human));
    assert_eq!(item.1.project_result, None);

    // Any competing stdin prompt makes the correlation conservative, even
    // when a started receipt distinguishes the two by request id.
    for order in [[delivery(), owner.clone()], [owner, delivery()]] {
        let mut c = codec();
        ready(&mut c);
        let a = submit(&mut c, &order[0]);
        let b = submit(&mut c, &order[1]);
        witnessed(&mut c, &a, "started", 1);
        out(&mut c, &receipt(&b, "queued"));
        for records in [opening(&user(BODY, 3)), opening(&user(BODY, 4))] {
            let item = users(&mut c, &records).remove(0);
            assert_eq!(item.0, BODY);
            assert_eq!(item.1.project_result, None);
        }
    }
}

#[test]
fn legacy_or_unusable_receipts_never_tag_text_even_if_it_matches() {
    for (cmd, response) in [
        (send(Origin::Demi), receipt("d1", "started")),
        (delivery(), receipt("d1", "queued")),
        (delivery(), receipt("d1", "handled")),
        (delivery(), receipt("d1", "unknown-disposition")),
        (delivery(), receipt("different-id", "started")),
        (
            delivery(),
            json!({"type":"response","command":"prompt","id":"d1","success":false}),
        ),
    ] {
        let mut c = codec();
        ready(&mut c);
        assert_eq!(submit(&mut c, &cmd), "d1");
        out(&mut c, &marker("prepared", 1));
        out(&mut c, &response);
        out(&mut c, &marker("running", 1));
        let item = users(&mut c, &opening(&user(BODY, 3))).remove(0);
        assert_eq!(item.0, BODY);
        assert_eq!(item.1.project_result, None);
    }
}

#[test]
fn opening_proof_fails_open_on_rewrites_wrong_boundaries_and_log_gaps() {
    let [start, turn, user_start, user_end] = opening(&user(BODY, 3));
    let mut rewritten = user(BODY, 3);
    rewritten["content"].as_array_mut().unwrap().push(json!({
        "type":"image","mimeType":"image/png","data":"aW1hZ2U="
    }));
    for before_final in [
        vec![start.clone(), turn.clone()],       // Missing message_start.
        vec![start.clone(), user_start.clone()], // Missing turn_start.
        vec![
            start.clone(),
            turn.clone(),
            json!({"type":"message_start","message":user(BODY, 88)}),
        ],
        vec![
            start.clone(),
            turn.clone(),
            json!({"type":"message_start","message":rewritten}),
        ],
        vec![
            start.clone(),
            turn.clone(),
            json!({"type":"unrecognized"}),
            user_start.clone(),
        ],
        vec![
            start.clone(),
            turn.clone(),
            json!({"type":"agent_settled"}),
            user_start.clone(),
        ],
    ] {
        let mut c = codec();
        ready(&mut c);
        let id = submit(&mut c, &delivery());
        witnessed(&mut c, &id, "started", 1);
        assert!(users(&mut c, &before_final).is_empty());
        let item = users(&mut c, std::slice::from_ref(&user_end)).remove(0);
        assert_eq!(item.0, BODY);
        assert_eq!(item.1.project_result, None);
    }

    let mut c = codec();
    ready(&mut c);
    let id = submit(&mut c, &delivery());
    witnessed(&mut c, &id, "started", 1);
    assert!(users(&mut c, &[start, turn, user_start]).is_empty());
    c.decode_oversized(b"{", 9 << 20, Timestamp(2));
    assert_eq!(users(&mut c, &[user_end])[0].1.project_result, None);
}

#[test]
fn plausible_order_without_a_fresh_complete_witness_is_never_enough() {
    let trials = [
        (None, vec![]),
        (Some(marker("ready", 0)), vec![receipt("d1", "started")]),
        (
            Some(marker("ready", 0)),
            vec![marker("prepared", 1), receipt("d1", "started")],
        ),
        (
            Some(marker("ready", 0)),
            vec![
                receipt("d1", "started"),
                marker("prepared", 1),
                marker("running", 1),
            ],
        ),
        (
            Some(marker("ready", 0)),
            vec![
                marker("prepared", 2),
                receipt("d1", "started"),
                marker("running", 2),
            ],
        ),
        (
            Some(marker("ready", 0)),
            vec![
                marker("prepared", 1),
                receipt("d1", "started"),
                marker("running", 2),
            ],
        ),
        (
            Some(marker("ready", 0)),
            vec![
                marker("prepared", 1),
                marker("fenced", 1),
                receipt("d1", "started"),
                marker("running", 1),
            ],
        ),
        (
            Some(marker("ready", 0)),
            vec![
                marker("prepared", 1),
                receipt("d1", "started"),
                marker("running", 1),
                marker("ready", 0),
            ],
        ),
    ];
    for (session_start, observed) in trials {
        let mut c = codec();
        if let Some(entry) = session_start {
            out(&mut c, &entry);
        }
        assert_eq!(submit(&mut c, &delivery()), "d1");
        if observed.is_empty() {
            out(&mut c, &receipt("d1", "started"));
        }
        users(&mut c, &observed);
        let item = users(&mut c, &opening(&user(BODY, 3))).remove(0);
        assert_eq!(item.0, BODY);
        assert_eq!(item.1.project_result, None, "trace: {observed:?}");
    }
}

#[test]
fn a_new_attempt_requires_prior_witnessed_and_native_settlement() {
    for proper in [true, false] {
        let mut c = codec();
        ready(&mut c);
        let owner = submit(&mut c, &send(Origin::Human));
        witnessed(&mut c, &owner, "started", 1);
        assert_eq!(
            users(&mut c, &opening(&user(BODY, 3)))[0].1.project_result,
            None
        );
        if proper {
            out(&mut c, &marker("settled", 1));
        }
        out(&mut c, &json!({"type":"agent_settled","aborted":false}));
        let id = submit(&mut c, &delivery());
        witnessed(&mut c, &id, "started", 2);
        assert_eq!(
            users(&mut c, &opening(&user(BODY, 4)))[0].1.project_result,
            proper.then(lane)
        );
    }
}

#[test]
fn a_preexisting_attempt_cannot_witness_a_new_matching_typed_send() {
    let mut c = codec();
    ready(&mut c);
    out(&mut c, &marker("prepared", 1)); // Untracked extension preflight.
    let id = submit(&mut c, &delivery());
    out(&mut c, &receipt(&id, "started"));
    out(&mut c, &marker("running", 1));
    assert_eq!(
        users(&mut c, &opening(&user(BODY, 3)))[0].1.project_result,
        None
    );
}

#[test]
fn history_gap_disables_project_proof_and_live_message_ids() {
    let mut c = codec();
    ready(&mut c);
    let id = submit(&mut c, &delivery());
    witnessed(&mut c, &id, "started", 1);
    let [start, turn, user_start, user_end] = opening(&user(BODY, 3));
    users(&mut c, &[start, turn, user_start]);
    c.history_gap();
    assert_eq!(users(&mut c, &[user_end])[0].1.project_result, None);

    let assistant = json!({"role":"assistant","content":[{"type":"text","text":"reply"}]});
    let assistant_start = json!({"type":"message_start","message":assistant});
    let assistant_update = json!({"type":"message_update","assistantMessageEvent":{
        "type":"text_delta","delta":"reply"
    }});
    let assistant_end = json!({"type":"message_end","message":assistant});
    let settled = json!({"type":"agent_settled","aborted":false});
    for gap in [false, true] {
        let mut c = codec();
        if gap {
            c.history_gap();
        }
        out(&mut c, &assistant_start);
        let output = out(&mut c, &assistant_update);
        let message_id = output.iter().find_map(|item| match item {
            Decoded::Event(AgentEvent::Update(SessionUpdate::AgentMessageChunk(chunk))) => {
                chunk.message_id.as_ref().map(|id| id.to_string())
            }
            _ => None,
        });
        assert_eq!(
            message_id.as_deref(),
            Some(if gap { "gap:L1m1" } else { "L1m1" })
        );
        out(&mut c, &assistant_end);
        // A gap after a fully observed message but before settlement also
        // revokes that message's association with the eventual settlement.
        c.history_gap();
        assert!(out(&mut c, &settled).iter().any(|item| {
            matches!(item, Decoded::Settled(settlement) if settlement.source_message_id.is_none())
        }));
    }
}

#[test]
fn session_hydration_has_no_journal_proof() {
    let mut message = user(BODY, 3);
    let (_, notice) = coordination(CoordinationNoticeKind::Handback);
    message["_meta"] = json!({"demi":{
        "origin":"demi", "projectResult":lane(), "coordinationNotice":notice
    }});
    let data = json!({"leafId":"ab12","entries":[{"type":"message","id":"ab12",
                      "parentId":null,"message":message}]});
    let entries =
        hydrate_entries("root".into(), Path::new("/repo"), &data, None, Timestamp(2)).unwrap();
    let [entry] = &entries[..] else {
        panic!("expected one hydrated entry")
    };
    let SessionUpdate::UserMessageChunk(chunk) = &entry.update else {
        panic!("expected user")
    };
    let meta = DemiMeta::read(chunk.meta.as_ref());
    assert_eq!(meta.project_result, None);
    assert_eq!(meta.coordination_notice, None);
}

fn apply(c: &mut PiCodec, transcript: &mut Transcript, record: &Value) {
    for event in out(c, record) {
        if let Decoded::Event(AgentEvent::Update(update)) = event {
            transcript.apply(Timestamp(2), &update);
        }
    }
}

fn replies(transcript: &Transcript) -> Vec<(&str, Option<ProjectReplyContext>)> {
    transcript
        .entries()
        .iter()
        .filter_map(|entry| {
            let SessionUpdate::AgentMessageChunk(chunk) = &entry.update else {
                return None;
            };
            let ContentBlock::Text(text) = &chunk.content else {
                return None;
            };
            Some((
                text.text.as_str(),
                DemiMeta::read(chunk.meta.as_ref()).project_reply_to,
            ))
        })
        .collect()
}

#[test]
fn offline_pi_1_7_binds_two_settled_replies_to_their_actual_opening_ids() {
    let mut c = codec();
    let mut transcript = Transcript::default();
    let fixture = include_str!("fixtures/pi-1.7.0-offline-director-relays.jsonl");
    let mut settled = 0;
    for line in fixture.lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        if let Some(status) = record["statusText"].as_str() {
            let marker: Value = serde_json::from_str(status).unwrap();
            if marker["kind"] == "prepared" {
                let attempt = marker["attempt"].as_u64().unwrap();
                let word = ["one", "two"][(attempt - 1) as usize];
                let text = format!(
                    "<agent-result id=\"lead\" name=\"Lead\" turn=\"{attempt}\" status=\"done\">\nFixture result {word}.\n</agent-result>"
                );
                assert_eq!(
                    submit(
                        &mut c,
                        &HarnessCommand::DeliverProjectResult {
                            text,
                            provenance: lane(),
                        }
                    ),
                    format!("d{attempt}")
                );
            }
        }
        if record["type"] == "agent_settled" {
            // message_end, turn_end, agent_end and the settling witness are
            // all insufficient individually. No provisional label leaks.
            assert_eq!(
                replies(&transcript)
                    .iter()
                    .filter(|(_, link)| link.is_some())
                    .count(),
                settled
            );
            settled += 1;
        }
        apply(&mut c, &mut transcript, &record);
    }
    let sources: Vec<_> = transcript
        .entries()
        .iter()
        .filter_map(|entry| {
            let SessionUpdate::UserMessageChunk(chunk) = &entry.update else {
                return None;
            };
            assert_eq!(
                DemiMeta::read(chunk.meta.as_ref()).project_result,
                Some(lane())
            );
            Some(chunk.message_id.as_ref().unwrap().to_string())
        })
        .collect();
    assert_eq!(sources.len(), 2);
    assert_ne!(sources[0], sources[1]);
    assert_eq!(
        replies(&transcript),
        ["one", "two"]
            .iter()
            .zip(&sources)
            .map(|(word, id)| {
                (
                    if *word == "one" {
                        "Fixture reply one."
                    } else {
                        "Fixture reply two."
                    },
                    Some(ProjectReplyContext {
                        project: lane(),
                        source_id: id.clone(),
                    }),
                )
            })
            .collect::<Vec<_>>()
    );
}

fn complete_assistant(text: &str) -> Value {
    json!({"role":"assistant","timestamp":9,"stopReason":"stop","content":[{"type":"text","text":text}]})
}

fn assistant_records(assistant: &Value) -> [Value; 4] {
    [
        json!({"type":"message_start","message":assistant}),
        json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":assistant["content"][0]["text"]}}),
        json!({"type":"message_end","message":assistant}),
        json!({"type":"turn_end","message":assistant,"toolResults":[]}),
    ]
}

fn witnessed_opening(cmd: &HarnessCommand) -> (PiCodec, Transcript, Value) {
    let mut c = codec();
    let mut transcript = Transcript::default();
    ready(&mut c);
    let id = submit(&mut c, cmd);
    witnessed(&mut c, &id, "started", 1);
    let user = user(BODY, 3);
    for r in opening(&user) {
        apply(&mut c, &mut transcript, &r);
    }
    (c, transcript, user)
}

fn settle(c: &mut PiCodec, t: &mut Transcript, messages: &[Value]) {
    apply(
        c,
        t,
        &json!({"type":"agent_end","messages":messages,"willRetry":false}),
    );
    apply(c, t, &marker("settled", 1));
    apply(c, t, &json!({"type":"agent_settled","aborted":false}));
}

#[test]
fn incomplete_or_competing_responses_remain_unattributed() {
    for scenario in [
        "owner",
        "agent",
        "extra native user",
        "additional manifest source",
        "lost delta",
        "retry",
        "gap",
        "aborted",
        "unsettled",
        "replayed without journal",
    ] {
        let (mut c, mut transcript, user) = if scenario == "replayed without journal" {
            (codec(), Transcript::default(), user(BODY, 3))
        } else {
            witnessed_opening(&delivery())
        };
        let assistant = complete_assistant("Reply as director");
        for (idx, r) in assistant_records(&assistant).iter().enumerate() {
            if scenario != "lost delta" || idx != 1 {
                apply(&mut c, &mut transcript, r);
            }
        }
        let mut messages = vec![user, assistant];
        match scenario {
            "owner" => {
                submit(&mut c, &send(Origin::Human));
            }
            "agent" => {
                submit(&mut c, &send(Origin::Agent));
            }
            "extra native user" => {
                let extra = json!({"role":"user","timestamp":14,"content":[{"type":"text","text":"new question"}]});
                apply(
                    &mut c,
                    &mut transcript,
                    &json!({"type":"message_start","message":extra}),
                );
            }
            "additional manifest source" => {
                messages.insert(1, json!({"role":"custom","content":"extension mail"}))
            }
            "retry" => apply(&mut c, &mut transcript, &json!({"type":"auto_retry_start"})),
            "gap" => c.history_gap(),
            _ => {}
        }
        apply(
            &mut c,
            &mut transcript,
            &json!({"type":"agent_end","messages":messages,"willRetry":false}),
        );
        apply(&mut c, &mut transcript, &marker("settled", 1));
        if scenario != "unsettled" {
            apply(
                &mut c,
                &mut transcript,
                &json!({"type":"agent_settled","aborted":scenario == "aborted"}),
            );
        }
        assert!(
            replies(&transcript)
                .iter()
                .all(|(_, context)| context.is_none()),
            "{scenario}"
        );
        if scenario != "lost delta" {
            assert_eq!(
                replies(&transcript),
                [("Reply as director", None)],
                "{scenario}"
            );
        }
    }
}

#[test]
fn attribution_appends_after_existing_settlement_outputs() {
    let records = |command: &HarnessCommand| {
        let (mut c, mut transcript, user) = witnessed_opening(command);
        let assistant = complete_assistant("Reply as director");
        for r in assistant_records(&assistant) {
            apply(&mut c, &mut transcript, &r);
        }
        out(
            &mut c,
            &json!({"type":"agent_end","messages":[user,assistant],"willRetry":false}),
        );
        out(&mut c, &marker("settled", 1));
        out(&mut c, &json!({"type":"agent_settled","aborted":false}))
    };
    let plain = records(&send(Origin::Demi));
    let linked = records(&delivery());
    let (patch, prior) = linked.split_last().unwrap();
    assert_eq!(prior, plain);
    let Decoded::Event(AgentEvent::Update(SessionUpdate::AgentMessageChunk(chunk))) = patch else {
        panic!("expected a metadata-only assistant update");
    };
    assert!(matches!(&chunk.content, ContentBlock::Text(text) if text.text.is_empty()));
    assert!(
        DemiMeta::read(chunk.meta.as_ref())
            .project_reply_to
            .is_some()
    );
}

fn tool_turn(c: &mut PiCodec, t: &mut Transcript, name: &str, markers: &[Value]) -> [Value; 2] {
    let id = if name == "wait" { "one-call" } else { name };
    let call = json!({"type":"toolCall","name":name,"id":id,"arguments":{}});
    let assistant =
        json!({"role":"assistant","timestamp":5,"stopReason":"toolUse","content":[call]});
    let result = json!({"content":[{"type":"text","text":BODY}]});
    let tool_result = json!({"role":"toolResult","timestamp":6,"toolCallId":id,"toolName":name,"isError":false,"content":result["content"]});
    let mut records = vec![
        json!({"type":"message_start","message":assistant}),
        json!({"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":id,"toolName":name}}),
        json!({"type":"message_end","message":assistant}),
        json!({"type":"tool_execution_start","toolCallId":id,"toolName":name,"args":{}}),
    ];
    records.extend_from_slice(markers);
    records.extend([
        json!({"type":"tool_execution_end","toolCallId":id,"toolName":name,"isError":false,"result":result}),
        json!({"type":"message_start","message":tool_result}),
        json!({"type":"message_end","message":tool_result}),
        json!({"type":"turn_end","message":assistant,"toolResults":[tool_result]}),
        json!({"type":"turn_start"}),
    ]);
    for record in &records {
        apply(c, t, record);
    }
    [assistant, tool_result]
}

#[test]
fn relay_can_run_a_routine_tool_but_not_consume_other_result_mail() {
    for name in ["read", "agents", "result", "wait"] {
        let (mut c, mut transcript, user) = witnessed_opening(&delivery());
        let [tool_call, tool_result] = tool_turn(&mut c, &mut transcript, name, &[]);
        let assistant = complete_assistant("Reply after a tool");
        for record in assistant_records(&assistant) {
            apply(&mut c, &mut transcript, &record);
        }
        settle(
            &mut c,
            &mut transcript,
            &[user, tool_call, tool_result, assistant],
        );
        let expected = matches!(name, "read" | "agents").then(|| ProjectReplyContext {
            project: lane(),
            source_id: "L1u1".to_owned(),
        });
        assert_eq!(
            replies(&transcript),
            [("Reply after a tool", expected)],
            "{name}"
        );
    }
}

fn wait_marker_for(project: ProjectResultProvenance, digest: &str) -> Value {
    json!({"type":"extension_ui_request","method":"setStatus","statusKey":"demi.project_wait.v1",
        "statusText":json!({"toolCallId":"one-call","projectResult":project,"sha256":digest}).to_string()})
}

fn wait_marker(digest: &str) -> Value {
    wait_marker_for(lane(), digest)
}

// Keep the old raw wire spellings in fixtures. The current encoder has
// no way to submit a topic prompt or generate either of these annotations.
fn historical_topic_input(key: &str) -> Value {
    let mut scope = json!({"directorId":"root"});
    if key == "topicOrigin" {
        scope["leadId"] = json!("lead");
    }
    let mut prompt =
        json!({"type":"prompt","id":"d1","message":BODY,"_meta":{"demi":{"origin":"human"}}});
    prompt["_meta"]["demi"][key] = json!({
        "scope":scope,
        "topicId":"01KAZZR04G0000000000000001",
        "operationId":"01KAZZR04G0000000000000002"
    });
    prompt
}

#[test]
fn legacy_topic_journal_proves_only_the_opening_even_after_a_witnessed_wait() {
    for key in ["topicOrigin", "topicOriginV2"] {
        let mut c = codec();
        let mut transcript = Transcript::default();
        ready(&mut c);
        let input = historical_topic_input(key);
        c.decode_input(input.to_string().as_bytes(), Timestamp(1));
        witnessed(&mut c, "d1", "started", 1);
        let user = user(BODY, 3);
        let events: Vec<_> = opening(&user).iter().flat_map(|r| out(&mut c, r)).collect();
        assert!(!events.iter().any(|e| matches!(
            e,
            Decoded::Review(demi_adapters::driver::ReviewWitness::Input(Some(_)))
        )));
        let [chunk] = <[_; 1]>::try_from(
            events
                .iter()
                .filter_map(|e| match e {
                    Decoded::Event(AgentEvent::Update(SessionUpdate::UserMessageChunk(chunk))) => {
                        Some(chunk)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(chunk.message_id.as_ref().unwrap().to_string(), "L1u1");
        assert_eq!(
            chunk.meta.as_ref().unwrap()["demi"],
            input["_meta"]["demi"],
            "{key}"
        );
        assert!(DemiMeta::read(chunk.meta.as_ref()).topic_link().is_some());

        let wait = wait_marker(&format!("{:x}", Sha256::digest(BODY.as_bytes())));
        let tool = tool_turn(&mut c, &mut transcript, "wait", &[wait]);
        let assistant = complete_assistant("Raw historical reply");
        for record in assistant_records(&assistant) {
            apply(&mut c, &mut transcript, &record);
        }
        apply(
            &mut c,
            &mut transcript,
            &json!({"type":"agent_end","messages":[user,tool[0],tool[1],assistant],"willRetry":false}),
        );
        apply(&mut c, &mut transcript, &marker("settled", 1));
        let events = out(&mut c, &json!({"type":"agent_settled","aborted":false}));
        let [settlement] = <[_; 1]>::try_from(
            events
                .iter()
                .filter_map(|e| match e {
                    Decoded::Settled(s) => Some(s),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(settlement.text, "Raw historical reply");
        assert!(settlement.report.is_none());
        for e in events {
            if let Decoded::Event(AgentEvent::Update(update)) = e {
                transcript.apply(Timestamp(2), &update);
            }
        }
        assert_eq!(
            replies(&transcript),
            [("Raw historical reply", None)],
            "{key}"
        );
    }
}

#[test]
fn malformed_or_mixed_legacy_topic_journals_do_not_prove_a_source() {
    for (key, other) in [
        ("topicOrigin", "topicOriginV2"),
        ("topicOriginV2", "topicOrigin"),
    ] {
        for scenario in [
            "bad origin",
            "wrong director",
            "null marker",
            "both origins",
            "second null",
            "relay",
            "notice",
            "reply",
            "attachment",
            "streaming",
            "queued",
            "rewritten",
            "competing prompt",
            "log gap",
        ] {
            let mut c = codec();
            ready(&mut c);
            let mut input = historical_topic_input(key);
            let meta = &mut input["_meta"]["demi"];
            match scenario {
                "bad origin" => meta["origin"] = json!("agent"),
                "wrong director" => meta[key]["scope"]["directorId"] = json!("elsewhere"),
                "null marker" => meta[key] = Value::Null,
                "both origins" => {
                    meta[other] = historical_topic_input(other)["_meta"]["demi"][other].clone()
                }
                "second null" => meta[other] = Value::Null,
                "relay" => meta["projectResult"] = json!(lane()),
                "notice" => {
                    meta["coordinationNotice"] =
                        json!({"directorId":"root","leadId":"lead","kind":"handback"})
                }
                "reply" => meta["projectReplyTo"] = json!({"project":lane(),"sourceId":"other"}),
                "attachment" => meta["attachmentPromptExcerpt"] = json!("private name"),
                "streaming" => input["streamingBehavior"] = json!("followUp"),
                _ => {}
            }
            c.decode_input(input.to_string().as_bytes(), Timestamp(1));
            if scenario == "competing prompt" {
                submit(&mut c, &send(Origin::Human));
            }
            let disposition = if scenario == "queued" {
                "queued"
            } else {
                "started"
            };
            witnessed(&mut c, "d1", disposition, 1);
            if scenario == "log gap" {
                c.history_gap();
            }
            let mut records = opening(&user(BODY, 3));
            if scenario == "rewritten" {
                records[3]["message"]["content"][0]["text"] = json!("A different body");
            }
            let [(text, meta)] = <[_; 1]>::try_from(users(&mut c, &records)).unwrap();
            assert!(!text.is_empty());
            assert!(
                meta.topic_origin.is_none() && meta.topic_origin_v2.is_none(),
                "{key}: {scenario}"
            );
            assert!(
                meta.project_result.is_none()
                    && meta.coordination_notice.is_none()
                    && meta.project_reply_to.is_none(),
                "{key}: {scenario}"
            );
        }
    }
}

#[test]
fn worker_wait_projects_one_nested_child_reply_with_existing_witnesses() {
    let project = nested_lane();
    let mut c = PiCodec::new("lead".into(), 1, "session", "/repo");
    let mut transcript = Transcript::default();
    ready(&mut c);
    let input = submit(&mut c, &send(Origin::Human));
    witnessed(&mut c, &input, "started", 1);
    let source = user(BODY, 3);
    for record in opening(&source) {
        apply(&mut c, &mut transcript, &record);
    }

    let digest = format!("{:x}", Sha256::digest(BODY.as_bytes()));
    let marker = wait_marker_for(project.clone(), &digest);
    let [tool_call, tool_result] = tool_turn(&mut c, &mut transcript, "wait", &[marker]);
    let assistant = complete_assistant("Nested child response");
    for record in assistant_records(&assistant) {
        apply(&mut c, &mut transcript, &record);
    }
    settle(
        &mut c,
        &mut transcript,
        &[source, tool_call, tool_result, assistant],
    );
    assert_eq!(
        replies(&transcript),
        [(
            "Nested child response",
            Some(ProjectReplyContext {
                project,
                source_id: "one-call".to_owned(),
            })
        )]
    );
}

#[test]
fn wait_source_allows_routine_tools_but_requires_one_standalone_wait_turn() {
    let digest = format!("{:x}", Sha256::digest(BODY.as_bytes()));
    let marker = wait_marker(&digest);
    for scenario in [
        "pure",
        "dispatch before wait",
        "read after wait",
        "result after wait",
        "mixed",
        "parallel mixed",
        "another input",
        "changed tool message",
        "wrong digest",
        "duplicate",
        "missing",
        "combined with relay",
    ] {
        let cmd = if scenario == "combined with relay" {
            delivery()
        } else {
            send(Origin::Human)
        };
        let (mut c, mut transcript, user) = witnessed_opening(&cmd);
        let mut manifest = vec![user];
        if scenario == "dispatch before wait" {
            manifest.extend(tool_turn(&mut c, &mut transcript, "dispatch", &[]));
        }
        let markers = match scenario {
            "wrong digest" => vec![wait_marker("invalid")],
            "duplicate" => vec![marker.clone(), marker.clone()],
            "missing" => vec![],
            _ => vec![marker.clone()],
        };
        let [mut tool_call, mut tool_result] = tool_turn(&mut c, &mut transcript, "wait", &markers);
        let tool_source = transcript.entries().iter().find_map(|entry| {
            let SessionUpdate::ToolCall(tool) = &entry.update else {
                return None;
            };
            DemiMeta::read(tool.meta.as_ref())
                .project_result
                .map(|project| (tool.tool_call_id.to_string(), project))
        });
        let valid_source = !matches!(scenario, "wrong digest" | "duplicate" | "missing");
        assert_eq!(
            tool_source,
            valid_source.then(|| ("one-call".into(), lane())),
            "{scenario}"
        );
        if scenario == "another input" {
            submit(&mut c, &send(Origin::Human));
        }
        if scenario == "changed tool message" {
            tool_result["content"][0]["text"] = json!("rewritten after execution");
        }
        if scenario == "parallel mixed" {
            tool_call["content"]
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"toolCall","id":"two","name":"read","arguments":{}}));
        }
        manifest.extend([tool_call, tool_result]);
        if matches!(scenario, "mixed" | "parallel mixed") {
            manifest.push(json!({"role":"toolResult","toolName":"read","toolCallId":"two","isError":false,"content":[]}));
        }
        if scenario == "read after wait" {
            manifest.extend(tool_turn(&mut c, &mut transcript, "read", &[]));
        }
        if scenario == "result after wait" {
            manifest.extend(tool_turn(&mut c, &mut transcript, "result", &[]));
        }
        let assistant = complete_assistant("Director summary");
        for record in assistant_records(&assistant) {
            apply(&mut c, &mut transcript, &record);
        }
        manifest.push(assistant);
        settle(&mut c, &mut transcript, &manifest);
        assert_eq!(
            replies(&transcript),
            [(
                "Director summary",
                matches!(
                    scenario,
                    "pure" | "dispatch before wait" | "read after wait"
                )
                .then(|| ProjectReplyContext {
                    source_id: "one-call".to_owned(),
                    project: lane()
                })
            )],
            "{scenario}"
        );
    }
}
