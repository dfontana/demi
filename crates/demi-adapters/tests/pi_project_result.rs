use std::path::Path;

use demi_adapters::command::{HarnessCommand, SendMode};
use demi_adapters::pi::{Decoded, PiCodec, hydrate_entries};
use demi_protocol::acp::{ContentBlock, SessionUpdate};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::Timestamp;
use demi_protocol::meta::{DemiMeta, Origin, ProjectResultProvenance};
use serde_json::{Value, json};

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
    message["_meta"] = json!({"demi":{"origin":"demi","projectResult":lane()}});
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
    assert_eq!(DemiMeta::read(chunk.meta.as_ref()).project_result, None);
}
