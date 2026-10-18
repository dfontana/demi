//! Host-neutral offline Process fixtures. No OS process, provider network or user DB.
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use demi_core::process::{self, OUTPUT_LIMIT_BYTES, SATURATED_COUNT};
use demi_core::{
    AgentState, ApprovalDecision, ApprovalProposal, ApprovalProposalAdvertisement,
    ApprovalProposalHost, ApprovalRequest, ApprovedProcessHost, ApprovedWriteHost, Command,
    EffectClass, EffectKind, InvocationIntent, InvocationState, ParkedDispatch, ProcessArguments,
    ProcessObservation, ProcessStop, ProcessStream, ProcessTermination, ProposedToolCall, Provider,
    ProviderRequest, ProviderResponse, ProviderSelection, ProviderUsage, Resolution, RootPolicy,
    Runtime, RuntimeConfig, Store, ToolDefinition, ToolResult, TurnOutcome, TurnResult, Work,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Semaphore, broadcast, mpsc},
    time::{sleep, timeout},
};

fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(2),
    }
}
fn dispatch_config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_secs(3600),
    }
}
fn arguments() -> String {
    r#"{"executable":"/owner/tool","argv":["test","; literal"],"timeout_ms":120000}"#.into()
}
fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "offline".into(),
        model: "process-fixture".into(),
    }
}
fn response() -> ProviderResponse {
    ProviderResponse {
        text: "request exact process review".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: "independent provider call 🍰".into(),
            name: "run_process".into(),
            arguments_json: arguments(),
        }],
    }
}
fn request(proposal: &ApprovalProposal) -> ApprovalRequest {
    ApprovalRequest {
        invocation_id: proposal.approval_id().into(),
        kind: EffectKind::Process,
        operation: "run_process".into(),
        target: "/owner/tool".into(),
        parameters: b"PRIVATE_POLICY_ENV_ROOT_ACK_IDENTITY".to_vec(),
        version: "native-process-v1".into(),
        scope: proposal.scope().into(),
    }
}
fn stream(bytes: &[u8], total: u64) -> ProcessStream {
    assert_eq!(bytes.len() as u64, total.min(4096));
    let split = bytes.len().min(2048);
    ProcessStream {
        head: bytes[..split].to_vec(),
        tail: bytes[split..].to_vec(),
        total_bytes: total,
        count_saturated: total == SATURATED_COUNT,
    }
}
fn observation(termination: ProcessTermination) -> ProcessObservation {
    ProcessObservation {
        termination,
        stdout: stream(b"observed stdout", 15),
        stderr: stream(b"nonsecret stderr", 16),
    }
}
fn empty_observation() -> ProcessObservation {
    ProcessObservation {
        termination: ProcessTermination::Exited { code: 0 },
        stdout: stream(b"", 0),
        stderr: stream(b"", 0),
    }
}
async fn root(store: &Store, name: &str, ready: bool) -> String {
    let id = store
        .execute(
            &format!("root-{name}"),
            Command::CreateRoot { name: name.into() },
        )
        .await
        .unwrap()
        .agent_id;
    if ready {
        send(store, &id, "start").await;
    }
    id
}
async fn send(store: &Store, id: &str, text: &str) {
    store
        .execute(
            &format!("send-{id}-{text}"),
            Command::Send {
                target_id: id.into(),
                source_id: None,
                text: text.into(),
            },
        )
        .await
        .unwrap();
}
async fn child(store: &Store, parent: &str, name: &str) -> String {
    store
        .execute(
            &format!("spawn-{name}"),
            Command::Spawn {
                parent_id: parent.into(),
                name: name.into(),
                prompt: "work".into(),
            },
        )
        .await
        .unwrap()
        .agent_id
}
async fn provider_start(store: &Store, id: &str, provider_id: &str) -> demi_core::RunAuthority {
    let (work, authority) = store.claim_authorized(id).await.unwrap().unwrap();
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: provider_id.into(),
                agent_id: id.into(),
                run_id: work.run_id,
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "v1".into(),
                target: "offline".into(),
                scope: "provider".into(),
                policy: "explicit".into(),
                operation_fingerprint: provider_id.into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(selection()),
        )
        .await
        .unwrap();
    assert!(store.start_invocation(provider_id).await.unwrap());
    authority
}
async fn park(store: &Store, id: &str, provider_id: &str, approve: bool) -> ApprovalRequest {
    store
        .set_effect_grant(id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    let authority = provider_start(store, id, provider_id).await;
    let proposal = store
        .begin_approval_proposal(&authority, provider_id, response(), EffectKind::Process)
        .await
        .unwrap();
    let request = request(&proposal);
    store
        .park_bound_approval_proposal(&proposal, request.clone())
        .await
        .unwrap();
    if approve {
        store.approve_parked_approval(&request).await.unwrap();
    }
    request
}
async fn state(store: &Store, id: &str, expected: AgentState) {
    timeout(Duration::from_secs(5), async {
        loop {
            if store.snapshot(id).await.unwrap().agent.state == expected {
                return;
            }
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
async fn stopped(stop: &ProcessStop) {
    timeout(Duration::from_secs(5), async {
        while !stop.is_requested() {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}
async fn result(store: &Store, request: &ApprovalRequest) -> String {
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(result) = store
                .parked_approval(&request.invocation_id)
                .await
                .unwrap()
                .result
            {
                return result;
            }
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap()
}

#[test]
fn process_arguments_strict_object_duplicates_types_and_trailing_data() {
    let parsed = ProcessArguments::parse(&arguments()).unwrap();
    assert_eq!(parsed.argv, ["test", "; literal"]);
    for bad in [
        "[]",
        "null",
        "{}",
        r#"{"executable":"/bin/tool","argv":[],"timeout_ms":1,"extra":true}"#,
        r#"{"executable":"/bin/tool","executable":"/bin/other","argv":[],"timeout_ms":1}"#,
        r#"{"executable":"/bin/tool","argv":[],"timeout_ms":1,"timeout_\u006ds":2}"#,
        r#"{"executable":"/bin/tool","argv":{},"timeout_ms":1}"#,
        r#"{"executable":"/bin/tool","argv":[1],"timeout_ms":1}"#,
        r#"{"executable":"/bin/tool","argv":[],"timeout_ms":1.0}"#,
        r#"{"executable":"/bin/tool","argv":[],"timeout_ms":"1"}"#,
        r#"{"executable":"/bin/tool","argv":[],"timeout_ms":1} true"#,
    ] {
        assert!(ProcessArguments::parse(bad).is_err(), "accepted {bad}");
        assert!(
            serde_json::from_str::<ProcessArguments>(bad).is_err(),
            "public deserialize accepted {bad}"
        );
    }
}
#[test]
fn process_arguments_lexical_and_byte_boundaries() {
    let mut a = ProcessArguments::parse(&arguments()).unwrap();
    for path in ["relative", "/", "/x/.", "/../x", "/x//y", "/x/", "/x\n"] {
        a.executable = path.into();
        assert!(a.validate().is_err());
    }
    a.executable = format!("/{}", "x".repeat(127));
    assert!(a.validate().is_ok());
    a.executable.push('x');
    assert!(a.validate().is_err());
    a.executable = "/tool".into();
    for time in [0, 300001, u32::MAX] {
        a.timeout_ms = time;
        assert!(a.validate().is_err());
    }
    a.timeout_ms = 300000;
    a.argv = vec!["".into(); 32];
    assert!(a.validate().is_ok());
    a.argv.push("".into());
    assert!(a.validate().is_err());
    a.argv = vec!["é".repeat(256); 2];
    assert!(a.validate().is_ok());
    a.argv.push("x".into());
    assert!(a.validate().is_err());
    a.argv = vec!["x".repeat(513)];
    assert!(a.validate().is_err());
    a.argv = vec!["a\0b".into()];
    assert!(a.validate().is_err());
    a.argv = vec!["\n\r\t${literal} ;".into()];
    assert!(a.validate().is_ok());
    assert!(ProcessArguments::parse(&format!("{}{}", arguments(), " ".repeat(2048))).is_err());
}
#[test]
fn process_wire_objects_reject_fully_populated_positional_arrays() {
    let array_args = r#"["/owner/tool",[],1]"#;
    assert!(ProcessArguments::parse(array_args).is_err());
    assert!(serde_json::from_str::<ProcessArguments>(array_args).is_err());
    assert!(serde_json::from_str::<ProcessArguments>(&arguments()).is_ok());
}

#[test]
fn process_result_objects_reject_arrays_at_every_boundary_including_large_context() {
    let mut o = empty_observation();
    o.stdout = stream(&vec![0; 4096], 4096);
    o.stderr = stream(&vec![0; 4096], 4096);
    let call = response();
    let text = process::result_text(&o, &call.tool_calls[0].id).unwrap();
    let object: serde_json::Value = serde_json::from_str(&text).unwrap();
    let context = |text: String| {
        vec![
            demi_core::ContextMessage {
                role: demi_core::ContextRole::AssistantCalls,
                text: serde_json::to_string(&call).unwrap(),
            },
            demi_core::ContextMessage {
                role: demi_core::ContextRole::ToolResult,
                text: serde_json::to_string(&ToolResult {
                    call_id: call.tool_calls[0].id.clone(),
                    text,
                })
                .unwrap(),
            },
        ]
    };
    assert!(demi_core::valid_context(&context(text.clone())));
    let mut array_call = call.clone();
    array_call.tool_calls[0].arguments_json = r#"["/owner/tool",[],1]"#.into();
    let mut array_context = context(text.clone());
    array_context[0].text = serde_json::to_string(&array_call).unwrap();
    assert!(!demi_core::valid_context(&array_context));
    for (pointer, fields) in [
        ("", vec!["untrusted", "data"]),
        (
            "/data",
            vec![
                "version",
                "termination",
                "command_succeeded",
                "stdout",
                "stderr",
            ],
        ),
        (
            "/data/stdout",
            vec![
                "encoding",
                "head",
                "tail",
                "total_bytes",
                "count_saturated",
                "omitted",
                "display_truncated",
            ],
        ),
        (
            "/data/stderr",
            vec![
                "encoding",
                "head",
                "tail",
                "total_bytes",
                "count_saturated",
                "omitted",
                "display_truncated",
            ],
        ),
        ("/data/termination", vec!["kind", "code"]),
    ] {
        let mut invalid = object.clone();
        let node = invalid.pointer_mut(pointer).unwrap();
        *node = serde_json::Value::Array(fields.iter().map(|key| node[*key].clone()).collect());
        let text = invalid.to_string();
        let pair = context(text.clone());
        assert!(pair[1].text.len() > 12288);
        assert!(
            !process::valid_result(&text),
            "accepted positional array at {pointer}"
        );
        assert!(
            !demi_core::valid_context(&pair),
            "accepted large array pair at {pointer}"
        );
    }
    for (field, duplicate) in [
        (
            "\"untrusted\":true",
            "\"untrusted\":true,\"untrus\\u0074ed\":true",
        ),
        (
            "\"version\":\"process-result-v1\"",
            "\"version\":\"process-result-v1\",\"ver\\u0073ion\":\"process-result-v1\"",
        ),
        (
            "\"encoding\":\"utf-8-lossy\"",
            "\"encoding\":\"utf-8-lossy\",\"enco\\u0064ing\":\"utf-8-lossy\"",
        ),
        (
            "\"kind\":\"exited\"",
            "\"kind\":\"exited\",\"ki\\u006ed\":\"exited\"",
        ),
    ] {
        assert!(!process::valid_result(&text.replacen(field, duplicate, 1)));
    }
}

#[test]
fn process_observations_reject_incoherent_captures_and_terminations() {
    for count in [0, 1, 2048, 2049, 4096, 4097, OUTPUT_LIMIT_BYTES] {
        let mut o = empty_observation();
        o.stdout = stream(&vec![b'a'; count.min(4096) as usize], count);
        assert!(o.validate().is_ok());
        o.stdout.head.push(b'x');
        assert!(o.validate().is_err());
    }
    let mut o = empty_observation();
    o.stdout = stream(&vec![0; 4096], SATURATED_COUNT);
    assert!(o.validate().is_err());
    o.termination = ProcessTermination::OutputLimit;
    assert!(o.validate().is_ok());
    o.stdout.count_saturated = false;
    assert!(o.validate().is_err());
    o.stdout.count_saturated = true;
    o.stdout.total_bytes += 1;
    assert!(o.validate().is_err());
    let mut o = empty_observation();
    o.termination = ProcessTermination::OutputLimit;
    assert!(o.validate().is_err());
    o.termination = ProcessTermination::Signaled { signal: 0 };
    assert!(o.validate().is_err());
    o.termination = ProcessTermination::Signaled { signal: 65 };
    assert!(o.validate().is_err());
    o.termination = ProcessTermination::Signaled { signal: 9 };
    assert!(o.validate().is_ok());
}
#[test]
fn process_renderer_bounds_controls_invalid_utf8_and_explicit_omissions() {
    let mut o = observation(ProcessTermination::TimedOut);
    o.stdout = stream(&vec![0; 4096], 65536);
    o.stderr = stream(&vec![0xff; 4096], 4096);
    let text = process::result_text(&o, "independent 🍰 call").unwrap();
    assert!(process::valid_result(&text));
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(serde_json::to_vec(&value["data"]).unwrap().len() <= 16384);
    assert_eq!(value["data"]["stdout"]["omitted"], true);
    assert_eq!(value["data"]["stdout"]["total_bytes"], 65536);
    assert_eq!(value["data"]["stderr"]["encoding"], "utf-8-lossy");
    assert_eq!(value["data"]["command_succeeded"], false);
    assert!(text.contains('�'));
    let envelope = serde_json::to_string(&ToolResult {
        call_id: "id".into(),
        text,
    })
    .unwrap();
    assert!(envelope.len() <= 36864);
}
#[test]
fn process_provider_large_pair_is_narrow_strict_and_exact() {
    let mut o = empty_observation();
    o.stdout = stream(&vec![0; 4096], 4096);
    o.stderr = stream(&vec![0; 4096], 4096);
    let call = response();
    let text = process::result_text(&o, &call.tool_calls[0].id).unwrap();
    let mut context = vec![
        demi_core::ContextMessage {
            role: demi_core::ContextRole::AssistantCalls,
            text: serde_json::to_string(&call).unwrap(),
        },
        demi_core::ContextMessage {
            role: demi_core::ContextRole::ToolResult,
            text: serde_json::to_string(&ToolResult {
                call_id: call.tool_calls[0].id.clone(),
                text: text.clone(),
            })
            .unwrap(),
        },
    ];
    assert!(context[1].text.len() > 12288);
    assert!(demi_core::valid_context(&context));
    let original = context[0].text.clone();
    let mut other = call.clone();
    other.tool_calls[0].name = "ordinary_host".into();
    context[0].text = serde_json::to_string(&other).unwrap();
    assert!(!demi_core::valid_context(&context));
    other.tool_calls[0].name = "run_process".into();
    other.tool_calls[0].arguments_json = "{}".into();
    context[0].text = serde_json::to_string(&other).unwrap();
    assert!(!demi_core::valid_context(&context));
    context[0].text = original;
    context[1].text = serde_json::to_string(&ToolResult {
        call_id: "wrong".into(),
        text: text.clone(),
    })
    .unwrap();
    assert!(!demi_core::valid_context(&context));
    let mut invalid: serde_json::Value = serde_json::from_str(&text).unwrap();
    invalid["data"]["command_succeeded"] = false.into();
    assert!(!process::valid_result(&invalid.to_string()));
    invalid["data"]["command_succeeded"] = true.into();
    invalid["data"]["stdout"]["total_bytes"] = u64::MAX.into();
    assert!(!process::valid_result(&invalid.to_string()));
    assert!(!process::valid_result(&text.replace(
        "\"untrusted\":true",
        "\"untrusted\":true,\"untrusted\":true"
    )));
}

#[tokio::test]
async fn independent_grants_genuine_authority_cross_store_and_write_compatibility() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "grants", true).await;
    let auth = provider_start(&s, &id, "independent provider").await;
    s.set_workspace_grant(&id, Some("scope")).await.unwrap();
    s.set_effect_grant(&id, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
    assert!(
        s.begin_approval_proposal(
            &auth,
            "independent provider",
            response(),
            EffectKind::Process
        )
        .await
        .is_err()
    );
    s.set_effect_grant(&id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    let foreign = Store::memory().await.unwrap();
    assert!(
        foreign
            .begin_approval_proposal(
                &auth,
                "independent provider",
                response(),
                EffectKind::Process
            )
            .await
            .is_err()
    );
    assert!(
        s.begin_approval_proposal(&auth, "provider:forged", response(), EffectKind::Process)
            .await
            .is_err()
    );
    assert!(
        s.begin_write_proposal(&auth, "independent provider", response())
            .await
            .is_err()
    );
    let p = s
        .begin_approval_proposal(
            &auth,
            "independent provider",
            response(),
            EffectKind::Process,
        )
        .await
        .unwrap();
    assert_eq!(p.kind(), EffectKind::Process);
    assert!(s.approval_proposal_live(&p).await.unwrap());
    assert!(s.write_proposal_live(&p).await.is_err());
    assert!(s.park_write_proposal(&p, request(&p)).await.is_err());
    assert!(foreign.approval_proposal_live(&p).await.is_err());
    s.set_effect_grant(&id, EffectKind::Write, None)
        .await
        .unwrap();
    s.set_workspace_grant(&id, None).await.unwrap();
    assert!(s.approval_proposal_live(&p).await.unwrap());
    s.set_effect_grant(&id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    assert!(!s.approval_proposal_live(&p).await.unwrap());
    assert!(
        s.park_bound_approval_proposal(&p, request(&p))
            .await
            .is_err()
    );
}
#[tokio::test]
async fn process_grant_is_not_inherited_and_provider_identity_is_not_spelling() {
    let s = Store::memory().await.unwrap();
    let parent = root(&s, "parent", false).await;
    s.set_effect_grant(&parent, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    let id = child(&s, &parent, "child").await;
    let auth = provider_start(&s, &id, "unprefixed provider").await;
    assert!(
        s.begin_approval_proposal(
            &auth,
            "unprefixed provider",
            response(),
            EffectKind::Process
        )
        .await
        .is_err()
    );
    s.set_effect_grant(&id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    let proposal = s
        .begin_approval_proposal(
            &auth,
            "unprefixed provider",
            response(),
            EffectKind::Process,
        )
        .await
        .unwrap();
    assert_ne!(proposal.approval_id(), "unprefixed provider");
    assert_ne!(proposal.approval_id(), response().tool_calls[0].id);
    let mut wrong = request(&proposal);
    wrong.kind = EffectKind::Write;
    assert!(
        s.park_bound_approval_proposal(&proposal, wrong)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn process_completion_is_kind_bound_exact_and_mail_ordered_for_nonzero_timeout_and_limit() {
    for termination in [
        ProcessTermination::Exited { code: 7 },
        ProcessTermination::TimedOut,
        ProcessTermination::OutputLimit,
        ProcessTermination::Signaled { signal: 15 },
    ] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "outcome", true).await;
        let req = park(&s, &id, "opaque provider", true).await;
        send(&s, &id, "deferred input").await;
        let child = child(&s, &id, "completed-child").await;
        let work = s.claim(&child).await.unwrap().unwrap();
        assert!(s.finish(&work, "child result", false).await.unwrap());
        let dispatch = s.start_parked_effect(&req).await.unwrap().unwrap();
        assert!(s.complete_parked_effect(&dispatch).await.is_err());
        let foreign = Store::memory().await.unwrap();
        assert!(
            foreign
                .complete_parked_process(&dispatch, observation(termination.clone()))
                .await
                .is_err()
        );
        let mut output = observation(termination.clone());
        if termination == ProcessTermination::OutputLimit {
            output.stdout = stream(&vec![b'a'; 4096], SATURATED_COUNT);
        }
        assert!(s.complete_parked_process(&dispatch, output).await.unwrap());
        let parked = s.parked_approval(&req.invocation_id).await.unwrap();
        assert_eq!(parked.approval.invocation_state, InvocationState::Succeeded);
        assert!(process::valid_result(parked.result.as_deref().unwrap()));
        let snap = s.snapshot(&id).await.unwrap();
        assert_eq!(snap.agent.state, AgentState::Ready);
        let pair = snap
            .messages
            .iter()
            .position(|m| m.role == "tool_result")
            .unwrap();
        assert_eq!(snap.messages[pair + 1].content, "deferred input");
        assert!(snap.messages[pair + 2].content.contains("child result"));
        let wire: ToolResult = serde_json::from_str(&snap.messages[pair].content).unwrap();
        assert_eq!(wire.call_id, response().tool_calls[0].id);
        assert!(
            !snap
                .messages
                .iter()
                .any(|m| m.content.contains("PRIVATE_POLICY"))
        );
        assert!(
            s.search(&id, "PRIVATE_POLICY", 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            !s.search(&id, "observed stdout", 10)
                .await
                .unwrap()
                .is_empty()
                || termination == ProcessTermination::OutputLimit
        );
        assert!(
            !s.complete_parked_process(
                &dispatch,
                observation(ProcessTermination::Exited { code: 1 })
            )
            .await
            .unwrap()
        );
    }
}
#[tokio::test]
async fn malformed_process_capture_cannot_complete_or_bypass_ledger() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "malformed", true).await;
    s.set_effect_grant(&id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    let authority = provider_start(&s, &id, "p").await;
    let proposal = s
        .begin_approval_proposal(&authority, "p", response(), EffectKind::Process)
        .await
        .unwrap();
    let req = request(&proposal);
    s.park_bound_approval_proposal(&proposal, req.clone())
        .await
        .unwrap();
    s.approve_parked_approval(&req).await.unwrap();
    assert!(s.start_invocation(&req.invocation_id).await.is_err());
    assert!(
        s.decide_approval(&authority, &req.invocation_id, ApprovalDecision::Approved)
            .await
            .is_err()
    );
    assert!(s.start_approved_effect(&authority, &req).await.is_err());
    let d = s.start_parked_effect(&req).await.unwrap().unwrap();
    assert!(s.complete_invocation(&req.invocation_id).await.is_err());
    assert!(
        s.fail_invocation(&req.invocation_id, "forged failure")
            .await
            .is_err()
    );
    assert!(
        s.finish_invocation(&req.invocation_id, "forged", false)
            .await
            .is_err()
    );
    let mut invalid = empty_observation();
    invalid.stdout.total_bytes = 1;
    assert!(s.complete_parked_process(&d, invalid).await.is_err());
    assert!(
        s.parked_approval(&req.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
    s.fail_parked_effect(&d).await.unwrap();
    assert_eq!(
        s.parked_approval(&req.invocation_id)
            .await
            .unwrap()
            .approval
            .invocation_state,
        InvocationState::Unknown
    );
}
#[tokio::test]
async fn process_late_execution_evidence_is_monotonic_without_output_pair_or_wakeup() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "late", true).await;
    let req = park(&s, &id, "p", true).await;
    let d = s.start_parked_effect(&req).await.unwrap().unwrap();
    s.set_effect_grant(&id, EffectKind::Process, None)
        .await
        .unwrap();
    s.fail_parked_effect(&d).await.unwrap();
    assert!(
        !s.complete_parked_process(&d, observation(ProcessTermination::TimedOut))
            .await
            .unwrap()
    );
    s.fail_parked_effect(&d).await.unwrap();
    let inv = s
        .invocations(&id, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.intent.id == req.invocation_id)
        .unwrap();
    assert!(inv.evidence.unwrap().starts_with("late successful"));
    assert!(
        s.reconcile_invocation(&req.invocation_id, Resolution::NotStarted, "owner evidence")
            .await
            .is_err()
    );
    assert!(
        s.reconcile_invocation(&req.invocation_id, Resolution::Failed, "owner evidence")
            .await
            .is_err()
    );
    assert!(
        s.parked_approval(&req.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
    let snap = s.snapshot(&id).await.unwrap();
    assert_eq!(snap.agent.state, AgentState::NeedsAttention);
    assert!(
        !snap
            .messages
            .iter()
            .any(|m| m.role == "tool_result" || m.content.contains("observed stdout"))
    );
}
#[tokio::test]
async fn pending_and_approved_process_intents_survive_reopen_and_recover_inert() {
    for approved in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let s = Store::open(&path).await.unwrap();
        let id = root(&s, "recover", true).await;
        let req = park(&s, &id, "p", approved).await;
        drop(s);
        let s = timeout(Duration::from_secs(5), async {
            loop {
                match Store::open(&path).await {
                    Ok(s) => return s,
                    Err(e) if e.to_string().contains("already open") => {
                        sleep(Duration::from_millis(2)).await
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(s.recover().await.unwrap(), 0);
        let p = s.parked_approval(&req.invocation_id).await.unwrap();
        assert_eq!(p.approval.request, req);
        assert_eq!(p.approval.invocation_state, InvocationState::Intent);
        assert_eq!(
            p.approval.decision,
            approved.then_some(ApprovalDecision::Approved)
        );
        assert_eq!(
            s.snapshot(&id).await.unwrap().agent.state,
            AgentState::WaitingApproval
        );
        if !approved {
            s.approve_parked_approval(&req).await.unwrap();
        }
        let d = s.start_parked_effect(&req).await.unwrap().unwrap();
        assert!(s.start_parked_effect(&req).await.unwrap().is_none());
        s.complete_parked_process(&d, empty_observation())
            .await
            .unwrap();
    }
}

struct Mapper {
    calls: AtomicUsize,
    entered: Option<mpsc::UnboundedSender<()>>,
    gate: Option<Arc<Semaphore>>,
}
#[async_trait]
impl ApprovalProposalHost for Mapper {
    fn kind(&self) -> EffectKind {
        EffectKind::Process
    }
    fn operation(&self) -> &str {
        "run_process"
    }
    fn advertisement(&self) -> Option<ApprovalProposalAdvertisement> {
        Some(ApprovalProposalAdvertisement {
            kind: EffectKind::Process,
            scope: "scope".into(),
            definition: ToolDefinition {
                name: "run_process".into(),
                description: "Request process approval, not execution".into(),
                parameters_json: r#"{"type":"object"}"#.into(),
            },
        })
    }
    async fn preflight(&self, store: &Store, p: &ApprovalProposal) -> Result<ApprovalRequest> {
        assert_eq!(p.kind(), EffectKind::Process);
        assert!(store.approval_proposal_live(p).await?);
        ProcessArguments::parse(&p.response().tool_calls[0].arguments_json)?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(entered) = &self.entered {
            entered.send(()).unwrap();
        }
        if let Some(gate) = &self.gate {
            gate.acquire().await.unwrap().forget();
        }
        Ok(request(p))
    }
}
struct FixtureProvider {
    calls: AtomicUsize,
    requests: mpsc::UnboundedSender<ProviderRequest>,
    invalid: bool,
}
#[async_trait]
impl Provider for FixtureProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        _: Work,
        request: Option<ProviderRequest>,
        _: broadcast::Sender<demi_core::ProviderProgress>,
    ) -> std::result::Result<TurnResult, demi_core::ProviderFailure> {
        let req = request.unwrap();
        assert!(demi_core::valid_context(&req.context));
        self.requests.send(req).unwrap();
        let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
        if first {
            let mut r = response();
            if self.invalid {
                r.tool_calls[0].arguments_json = "{}".into();
            }
            Ok(TurnResult {
                outcome: TurnOutcome::Reply(r.text.clone()),
                response: Some(r),
            })
        } else {
            Ok(TurnResult {
                outcome: TurnOutcome::Reply("observed follow-up".into()),
                response: None,
            })
        }
    }
}
fn provider(
    invalid: bool,
) -> (
    Arc<FixtureProvider>,
    mpsc::UnboundedReceiver<ProviderRequest>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        Arc::new(FixtureProvider {
            calls: AtomicUsize::new(0),
            requests: tx,
            invalid,
        }),
        rx,
    )
}
fn mapper() -> Arc<Mapper> {
    Arc::new(Mapper {
        calls: AtomicUsize::new(0),
        entered: None,
        gate: None,
    })
}

#[tokio::test]
async fn genuine_runtime_proposal_private_park_large_pair_and_direct_provider_followup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("loopback.db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s, "loopback", true).await;
    s.set_effect_grant(&id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    let (p, mut requests) = provider(false);
    let m = mapper();
    let runtime = Runtime::start_with_process_proposals(
        s.clone(),
        p.clone(),
        config(),
        None,
        None,
        m.clone(),
    )
    .await
    .unwrap();
    let request = timeout(Duration::from_secs(5), requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(request.tools.iter().any(|t| t.name == "run_process"));
    state(&s, &id, AgentState::WaitingApproval).await;
    assert_eq!(m.calls.load(Ordering::SeqCst), 1);
    runtime.shutdown().await.unwrap();
    let req = s.approvals(&id, 0, 100).await.unwrap()[0].request.clone();
    assert_ne!(req.invocation_id, response().tool_calls[0].id);
    s.approve_parked_approval(&req).await.unwrap();
    let mut large = empty_observation();
    large.stdout = stream(&vec![0; 4096], 4096);
    large.stderr = stream(&vec![0; 4096], 4096);
    let (host, mut entered) = fake(large, false);
    let runtime = Runtime::start_process_dispatch(s.clone(), dispatch_config(), host.clone())
        .await
        .unwrap();
    assert!(
        runtime
            .dispatch_approved_process(req.clone())
            .await
            .unwrap()
    );
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!stop.is_requested());
    host.gate.add_permits(1);
    result(&s, &req).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(p.calls.load(Ordering::SeqCst), 1); // provider-free does not follow up
    drop(s);
    let s = timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Ok(s) => return s,
                Err(e)
                    if matches!(
                        e.downcast_ref::<std::fs::TryLockError>(),
                        Some(std::fs::TryLockError::WouldBlock)
                    ) =>
                {
                    sleep(Duration::from_millis(2)).await
                }
                Err(e) => panic!("reopen failed: {e}"),
            }
        }
    })
    .await
    .unwrap();
    let runtime =
        Runtime::start_with_process_proposals(s.clone(), p.clone(), config(), None, None, mapper())
            .await
            .unwrap();
    let followup = timeout(Duration::from_secs(5), requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        followup
            .context
            .iter()
            .any(|m| m.role == demi_core::ContextRole::ToolResult && m.text.len() > 12288)
    );
    assert!(
        followup
            .context
            .iter()
            .any(|m| m.role == demi_core::ContextRole::ToolResult
                && m.text.contains("process-result-v1"))
    );
    assert!(
        !serde_json::to_string(&followup)
            .unwrap()
            .contains("PRIVATE_POLICY")
    );
    state(&s, &id, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
}
#[tokio::test]
async fn runtime_advertisement_requires_current_process_grant_and_malformed_is_prehost_denial() {
    for kind in [None, Some(EffectKind::Write), Some(EffectKind::Process)] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "offer", true).await;
        s.set_workspace_grant(&id, Some("scope")).await.unwrap();
        if let Some(kind) = kind {
            s.set_effect_grant(&id, kind, Some("scope")).await.unwrap();
        }
        let (p, mut requests) = provider(true);
        let m = mapper();
        let runtime =
            Runtime::start_with_process_proposals(s.clone(), p, config(), None, None, m.clone())
                .await
                .unwrap();
        let req = timeout(Duration::from_secs(5), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            req.tools.iter().any(|t| t.name == "run_process"),
            kind == Some(EffectKind::Process)
        );
        state(&s, &id, AgentState::NeedsAttention).await;
        assert_eq!(m.calls.load(Ordering::SeqCst), 0);
        assert!(s.approvals(&id, 0, 100).await.unwrap().is_empty());
        runtime.shutdown().await.unwrap();
    }
}
#[tokio::test]
async fn proposal_same_scope_regrant_fences_transactional_park_and_retains_lease_through_join() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "preflight", true).await;
    s.set_effect_grant(&id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    let (p, _requests) = provider(false);
    let (tx, mut entered) = mpsc::unbounded_channel();
    let gate = Arc::new(Semaphore::new(0));
    let m = Arc::new(Mapper {
        calls: AtomicUsize::new(0),
        entered: Some(tx),
        gate: Some(gate.clone()),
    });
    let runtime = Runtime::start_with_process_proposals(s.clone(), p, config(), None, None, m)
        .await
        .unwrap();
    timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    s.set_effect_grant(&id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    state(&s, &id, AgentState::NeedsAttention).await;
    let (h, _) = fake(empty_observation(), false);
    assert!(
        Runtime::start_process_dispatch(s.clone(), config(), h)
            .await
            .is_err()
    );
    gate.add_permits(1);
    runtime.shutdown().await.unwrap();
    assert!(s.approvals(&id, 0, 100).await.unwrap().is_empty());
}

struct FakeHost {
    gate: Arc<Semaphore>,
    entered: mpsc::UnboundedSender<ProcessStop>,
    output: ProcessObservation,
    error: bool,
    calls: AtomicUsize,
}
#[async_trait]
impl ApprovedProcessHost for FakeHost {
    async fn execute(
        &self,
        store: &Store,
        d: &ParkedDispatch,
        stop: ProcessStop,
    ) -> Result<ProcessObservation> {
        assert_eq!(d.request().kind, EffectKind::Process);
        assert!(store.parked_dispatch_live(d).await?);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.send(stop).unwrap();
        self.gate.acquire().await.unwrap().forget();
        if self.error {
            Err(anyhow!("SENSITIVE_HOST_ERROR"))
        } else {
            Ok(self.output.clone())
        }
    }
}
fn fake(
    output: ProcessObservation,
    error: bool,
) -> (Arc<FakeHost>, mpsc::UnboundedReceiver<ProcessStop>) {
    let (entered, rx) = mpsc::unbounded_channel();
    (
        Arc::new(FakeHost {
            gate: Arc::new(Semaphore::new(0)),
            entered,
            output,
            error,
            calls: AtomicUsize::new(0),
        }),
        rx,
    )
}
async fn fixture() -> (
    Store,
    String,
    ApprovalRequest,
    Arc<FakeHost>,
    mpsc::UnboundedReceiver<ProcessStop>,
    Runtime,
) {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "execution", true).await;
    let req = park(&s, &id, "p", true).await;
    let (h, rx) = fake(observation(ProcessTermination::Exited { code: 9 }), false);
    let runtime = Runtime::start_process_dispatch(s.clone(), dispatch_config(), h.clone())
        .await
        .unwrap();
    assert!(
        runtime
            .dispatch_approved_process(req.clone())
            .await
            .unwrap()
    );
    (s, id, req, h, rx, runtime)
}
#[tokio::test]
async fn dispatch_only_revoke_requests_stop_without_provider_tick_and_preserves_late_evidence() {
    let (s, id, req, host, mut entered, runtime) = fixture().await;
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    s.set_effect_grant(&id, EffectKind::Process, None)
        .await
        .unwrap();
    stopped(&stop).await;
    host.gate.add_permits(1);
    runtime.shutdown().await.unwrap();
    let p = s.parked_approval(&req.invocation_id).await.unwrap();
    assert!(p.result.is_none());
    let inv = s
        .invocations(&id, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.intent.id == req.invocation_id)
        .unwrap();
    assert!(inv.evidence.unwrap().starts_with("late successful"));
    assert_eq!(inv.state, InvocationState::Unknown);
}
#[tokio::test]
async fn dispatch_only_same_scope_regrant_stops_but_read_write_mutation_does_not() {
    let (s, id, req, host, mut entered, runtime) = fixture().await;
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    s.set_effect_grant(&id, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
    s.set_workspace_grant(&id, Some("scope")).await.unwrap();
    assert!(s.snapshot(&id).await.unwrap().agent.state == AgentState::Running);
    assert!(!stop.is_requested());
    s.set_effect_grant(&id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    stopped(&stop).await;
    host.gate.add_permits(1);
    runtime.shutdown().await.unwrap();
    assert!(
        s.parked_approval(&req.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
}
#[tokio::test]
async fn cancellation_requests_stop_and_never_publishes_output() {
    let (s, id, req, host, mut entered, runtime) = fixture().await;
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    s.execute(
        "cancel",
        Command::Cancel {
            target_id: id.clone(),
        },
    )
    .await
    .unwrap();
    stopped(&stop).await;
    host.gate.add_permits(1);
    runtime.shutdown().await.unwrap();
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::Cancelled
    );
    assert!(
        s.parked_approval(&req.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
}
#[tokio::test]
async fn shutdown_requests_stop_retains_supervisor_lease_and_joins_host() {
    let (s, id, req, host, mut entered, runtime) = fixture().await;
    let ready = root(&s, "shutdown-quota", true).await;
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    let shutdown = tokio::spawn(runtime.shutdown());
    stopped(&stop).await;
    state(&s, &id, AgentState::NeedsAttention).await;
    assert!(s.claim(&ready).await.unwrap().is_none());
    let (other, _) = fake(empty_observation(), false);
    assert!(
        Runtime::start_process_dispatch(s.clone(), config(), other)
            .await
            .is_err()
    );
    assert!(!shutdown.is_finished());
    host.gate.add_permits(1);
    shutdown.await.unwrap().unwrap();
    assert!(s.claim(&ready).await.unwrap().is_some());
    assert!(
        s.parked_approval(&req.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
}
#[tokio::test]
async fn runtime_drop_requests_stop_and_lease_waits_for_join() {
    let (s, id, req, host, mut entered, runtime) = fixture().await;
    let ready = root(&s, "drop-quota", true).await;
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    drop(runtime);
    stopped(&stop).await;
    state(&s, &id, AgentState::NeedsAttention).await;
    assert!(s.claim(&ready).await.unwrap().is_none());
    let (other, _) = fake(empty_observation(), false);
    assert!(
        Runtime::start_process_dispatch(s.clone(), config(), other)
            .await
            .is_err()
    );
    host.gate.add_permits(1);
    let runtime = timeout(Duration::from_secs(5), async {
        loop {
            let (h, _) = fake(empty_observation(), false);
            if let Ok(r) = Runtime::start_process_dispatch(s.clone(), config(), h).await {
                return r;
            }
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        s.parked_approval(&req.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
    runtime.shutdown().await.unwrap();
    assert!(s.claim(&ready).await.unwrap().is_some());
}
#[tokio::test]
async fn root_capacity_reject_is_event_free_not_queued_and_fenced_worker_holds_slot() {
    let s = Store::memory().await.unwrap();
    let first = root(&s, "first", true).await;
    let one = park(&s, &first, "p1", true).await;
    let second = root(&s, "second", true).await;
    let two = park(&s, &second, "p2", true).await;
    let (host, mut entered) = fake(empty_observation(), false);
    let runtime = Runtime::start_process_dispatch(s.clone(), dispatch_config(), host.clone())
        .await
        .unwrap();
    assert!(
        runtime
            .dispatch_approved_process(one.clone())
            .await
            .unwrap()
    );
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    s.set_effect_grant(&first, EffectKind::Process, None)
        .await
        .unwrap();
    stopped(&stop).await;
    let before = s.events(0, 1000).await.unwrap().len();
    assert!(
        !runtime
            .dispatch_approved_process(two.clone())
            .await
            .unwrap()
    );
    assert_eq!(before, s.events(0, 1000).await.unwrap().len());
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    host.gate.add_permits(1);
    timeout(Duration::from_secs(5), async {
        loop {
            if runtime
                .dispatch_approved_process(two.clone())
                .await
                .unwrap()
            {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    host.gate.add_permits(1);
    result(&s, &two).await;
    let before = s.events(0, 1000).await.unwrap().len();
    assert!(!runtime.dispatch_approved_process(two).await.unwrap());
    assert_eq!(before, s.events(0, 1000).await.unwrap().len());
    runtime.shutdown().await.unwrap();
}
#[tokio::test]
async fn dispatch_only_leaves_unrelated_running_ready_and_provider_records_untouched() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "process", true).await;
    let req = park(&s, &id, "p", true).await;
    let ready = root(&s, "ready", true).await;
    let running_parent = root(&s, "parent", false).await;
    let running = child(&s, &running_parent, "running").await;
    provider_start(&s, &running, "unrelated-provider").await;
    let before = s.snapshot(&running).await.unwrap();
    let inv_before = s.invocations(&running, 0, 100).await.unwrap();
    let (host, mut entered) = fake(empty_observation(), false);
    let runtime = Runtime::start_process_dispatch(s.clone(), dispatch_config(), host.clone())
        .await
        .unwrap();
    assert!(
        runtime
            .dispatch_approved_process(req.clone())
            .await
            .unwrap()
    );
    timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    host.gate.add_permits(1);
    result(&s, &req).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(
        s.snapshot(&ready).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_eq!(
        serde_json::to_value(s.snapshot(&running).await.unwrap()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert_eq!(
        serde_json::to_value(s.invocations(&running, 0, 100).await.unwrap()).unwrap(),
        serde_json::to_value(inv_before).unwrap()
    );
}
#[tokio::test]
async fn malformed_or_error_host_results_are_unknown_unpaired_and_sanitized() {
    for error in [false, true] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "badhost", true).await;
        let req = park(&s, &id, "p", true).await;
        let mut output = empty_observation();
        output.stdout.total_bytes = 1;
        let (host, mut entered) = fake(output, error);
        let runtime = Runtime::start_process_dispatch(s.clone(), config(), host.clone())
            .await
            .unwrap();
        assert!(
            runtime
                .dispatch_approved_process(req.clone())
                .await
                .unwrap()
        );
        timeout(Duration::from_secs(5), entered.recv())
            .await
            .unwrap()
            .unwrap();
        host.gate.add_permits(1);
        state(&s, &id, AgentState::NeedsAttention).await;
        runtime.shutdown().await.unwrap();
        assert!(
            s.parked_approval(&req.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        assert!(
            !format!("{:?}", s.events(0, 1000).await.unwrap()).contains("SENSITIVE_HOST_ERROR")
        );
    }
}
struct NoWrite;
#[async_trait]
impl ApprovedWriteHost for NoWrite {
    async fn execute(&self, _: &Store, _: &ParkedDispatch) -> Result<()> {
        panic!("wrong kind entered writer")
    }
}
#[tokio::test]
async fn wrong_runtime_kind_rejects_before_durable_start_and_single_winner_is_not_replayed() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "kind", true).await;
    let req = park(&s, &id, "p", true).await;
    let runtime = Runtime::start_write_dispatch(s.clone(), config(), Arc::new(NoWrite))
        .await
        .unwrap();
    assert!(runtime.dispatch_approved_write(req.clone()).await.is_err());
    assert!(
        runtime
            .dispatch_approved_process(req.clone())
            .await
            .is_err()
    );
    assert_eq!(
        s.parked_approval(&req.invocation_id)
            .await
            .unwrap()
            .approval
            .invocation_state,
        InvocationState::Intent
    );
    runtime.shutdown().await.unwrap();
    let (host, mut entered) = fake(empty_observation(), false);
    let runtime = Runtime::start_process_dispatch(s.clone(), config(), host.clone())
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        runtime.dispatch_approved_process(req.clone()),
        runtime.dispatch_approved_process(req.clone())
    );
    assert_eq!(usize::from(a.unwrap()) + usize::from(b.unwrap()), 1);
    timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    host.gate.add_permits(1);
    result(&s, &req).await;
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn child_capacity_retains_fenced_process_and_root_keeps_reserved_slot() {
    let s = Store::memory().await.unwrap();
    let parent = root(&s, "child-parent", false).await;
    let first = child(&s, &parent, "first-child").await;
    let one = park(&s, &first, "p-one", true).await;
    let second = child(&s, &parent, "second-child").await;
    let two = park(&s, &second, "p-two", true).await;
    let root_id = root(&s, "reserved-root", true).await;
    let root_request = park(&s, &root_id, "p-root", true).await;
    let (host, mut entered) = fake(empty_observation(), false);
    let runtime = Runtime::start_process_dispatch(s.clone(), dispatch_config(), host.clone())
        .await
        .unwrap();
    assert!(runtime.dispatch_approved_process(one).await.unwrap());
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    s.set_effect_grant(&first, EffectKind::Process, None)
        .await
        .unwrap();
    stopped(&stop).await;
    let before = s.events(0, 1000).await.unwrap().len();
    assert!(
        !runtime
            .dispatch_approved_process(two.clone())
            .await
            .unwrap()
    );
    assert_eq!(before, s.events(0, 1000).await.unwrap().len());
    assert!(
        runtime
            .dispatch_approved_process(root_request.clone())
            .await
            .unwrap()
    );
    timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 2);
    host.gate.add_permits(2);
    result(&s, &root_request).await;
    timeout(Duration::from_secs(5), async {
        loop {
            if runtime
                .dispatch_approved_process(two.clone())
                .await
                .unwrap()
            {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    host.gate.add_permits(1);
    result(&s, &two).await;
    runtime.shutdown().await.unwrap();
}

// Use max_workers=2 so the runtime-local child counter cannot mask the SQL quota.
// The global case deliberately competes across roots/parents; the parent case
// shares a parent but leaves the Store-global child quota unsaturated.
async fn retained_store_quota(global: bool, cancel: bool) {
    let s = Store::memory().await.unwrap();
    let parent = root(&s, "retained-parent", false).await;
    let other_parent = if global {
        root(&s, "other-quota-root", false).await
    } else {
        parent.clone()
    };
    s.set_root_policy(
        &parent,
        RootPolicy {
            max_agents: 64,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 8,
            max_child_turns: if global { 1 } else { 4 },
            max_parent_turns: if global { 4 } else { 1 },
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let first = child(&s, &parent, "retained-first").await;
    let one = park(&s, &first, "retained-p1", true).await;
    let second = child(&s, &other_parent, "retained-second").await;
    let two = park(&s, &second, "retained-p2", true).await;
    let writer = child(&s, &other_parent, "retained-writer").await;
    s.set_effect_grant(&writer, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
    let authority = provider_start(&s, &writer, "retained-write-provider").await;
    let mut write_response = response();
    write_response.tool_calls[0].name = "replace_file".into();
    write_response.tool_calls[0].arguments_json = r#"{"path":"target"}"#.into();
    let proposal = s
        .begin_write_proposal(&authority, "retained-write-provider", write_response)
        .await
        .unwrap();
    let mut write = request(&proposal);
    write.kind = EffectKind::Write;
    write.operation = "replace_file".into();
    s.park_write_proposal(&proposal, write.clone())
        .await
        .unwrap();
    s.approve_parked_approval(&write).await.unwrap();
    let ready = child(&s, &other_parent, "retained-provider").await;
    let (host, mut entered) = fake(empty_observation(), false);
    let runtime = Runtime::start_process_dispatch(
        s.clone(),
        RuntimeConfig {
            max_workers: 2,
            ..dispatch_config()
        },
        host.clone(),
    )
    .await
    .unwrap();
    assert!(
        runtime
            .dispatch_approved_process(one.clone())
            .await
            .unwrap()
    );
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !runtime
            .dispatch_approved_process(two.clone())
            .await
            .unwrap()
    );
    if cancel {
        s.execute(
            "retained-cancel",
            Command::Cancel {
                target_id: first.clone(),
            },
        )
        .await
        .unwrap();
    } else {
        s.set_effect_grant(&first, EffectKind::Process, None)
            .await
            .unwrap();
    }
    stopped(&stop).await;
    assert_eq!(
        s.snapshot(&first).await.unwrap().agent.state,
        if cancel {
            AgentState::Cancelled
        } else {
            AgentState::NeedsAttention
        }
    );
    let before = s.events(0, 1000).await.unwrap().len();
    assert!(
        !runtime
            .dispatch_approved_process(two.clone())
            .await
            .unwrap(),
        "fenced but unjoined Process freed the Store quota"
    );
    assert!(
        s.start_parked_effect(&write).await.unwrap().is_none(),
        "Write admission bypassed the retained shared quota"
    );
    assert_eq!(s.events(0, 1000).await.unwrap().len(), before);
    assert!(
        s.claim_authorized(&ready).await.unwrap().is_none(),
        "provider claim bypassed the retained shared quota"
    );
    assert_eq!(
        s.snapshot(&ready).await.unwrap().agent.state,
        AgentState::Ready
    );
    // Another Store has independent quotas, even while this worker retains its hold.
    let independent = Store::memory().await.unwrap();
    let p = root(&independent, "independent", false).await;
    let c = child(&independent, &p, "independent-child").await;
    assert!(independent.claim(&c).await.unwrap().is_some());
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    host.gate.add_permits(1);
    timeout(Duration::from_secs(5), async {
        loop {
            if s.invocations(&first, 0, 100)
                .await
                .unwrap()
                .iter()
                .any(|i| {
                    i.intent.id == one.invocation_id
                        && i.evidence
                            .as_deref()
                            .is_some_and(|e| e.starts_with("late successful"))
                })
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // A command processed after the join handler is a barrier, not a resubmission
    // of the denied request. No queued second effect may have started.
    assert!(!runtime.dispatch_approved_process(one).await.unwrap());
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    assert!(entered.try_recv().is_err());
    assert_eq!(
        s.parked_approval(&two.invocation_id)
            .await
            .unwrap()
            .approval
            .invocation_state,
        InvocationState::Intent
    );
    let work = s
        .claim(&ready)
        .await
        .unwrap()
        .expect("provider quota released after join");
    assert!(s.finish(&work, "provider finished", false).await.unwrap());
    let dispatch = s
        .start_parked_effect(&write)
        .await
        .unwrap()
        .expect("Write quota released after join");
    assert!(s.complete_parked_effect(&dispatch).await.unwrap());
    // Only this NEW explicit dispatch may enter the second host.
    assert!(
        runtime
            .dispatch_approved_process(two.clone())
            .await
            .unwrap()
    );
    timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    host.gate.add_permits(1);
    result(&s, &two).await;
    runtime.shutdown().await.unwrap();
    // Normal completion also releases its hold; no supervisor lease/SQL quota leak.
    let fresh = child(&s, &other_parent, "after-join").await;
    assert!(s.claim(&fresh).await.unwrap().is_some());
    let next = Runtime::start_process_dispatch(s, dispatch_config(), host)
        .await
        .unwrap();
    next.shutdown().await.unwrap();
}

#[tokio::test]
async fn retained_live_runs_count_once_but_fenced_runs_still_occupy_sql_quota() {
    let s = Store::memory().await.unwrap();
    let parent = root(&s, "union-parent", false).await;
    s.set_root_policy(
        &parent,
        RootPolicy {
            max_agents: 64,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 8,
            max_child_turns: 2,
            max_parent_turns: 2,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let first = child(&s, &parent, "union-first").await;
    let one = park(&s, &first, "union-p1", true).await;
    let second = child(&s, &parent, "union-second").await;
    let two = park(&s, &second, "union-p2", true).await;
    let ready = child(&s, &parent, "union-provider").await;
    let (host, mut entered) = fake(empty_observation(), false);
    let runtime = Runtime::start_process_dispatch(
        s.clone(),
        RuntimeConfig {
            max_workers: 3,
            ..dispatch_config()
        },
        host.clone(),
    )
    .await
    .unwrap();
    for request in [one, two.clone()] {
        assert!(
            runtime.dispatch_approved_process(request).await.unwrap(),
            "live SQL row plus hold counted twice"
        );
        timeout(Duration::from_secs(5), entered.recv())
            .await
            .unwrap()
            .unwrap();
    }
    assert!(s.claim(&ready).await.unwrap().is_none());
    s.set_effect_grant(&first, EffectKind::Process, None)
        .await
        .unwrap();
    assert!(s.claim(&ready).await.unwrap().is_none());
    host.gate.add_permits(2);
    result(&s, &two).await;
    runtime.shutdown().await.unwrap();
    assert!(s.claim(&ready).await.unwrap().is_some());
}

#[tokio::test]
async fn retained_old_run_and_new_run_for_same_agent_are_distinct_quota_occupants() {
    let s = Store::memory().await.unwrap();
    let parent = root(&s, "new-run-parent", false).await;
    s.set_root_policy(
        &parent,
        RootPolicy {
            max_agents: 64,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 8,
            max_child_turns: 2,
            max_parent_turns: 2,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let id = child(&s, &parent, "old-and-new-run").await;
    let req = park(&s, &id, "old-provider", true).await;
    let ready = child(&s, &parent, "new-run-competitor").await;
    let (host, mut entered) = fake(empty_observation(), false);
    let runtime = Runtime::start_process_dispatch(
        s.clone(),
        RuntimeConfig {
            max_workers: 3,
            ..dispatch_config()
        },
        host.clone(),
    )
    .await
    .unwrap();
    assert!(
        runtime
            .dispatch_approved_process(req.clone())
            .await
            .unwrap()
    );
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    s.set_effect_grant(&id, EffectKind::Process, None)
        .await
        .unwrap();
    stopped(&stop).await;
    // Trusted owner methods can close/reconcile and explicitly Retry independently
    // of a runtime. Even this does not prove that the old external work has joined.
    s.close_interrupted_approval(&req.invocation_id, "owner closure")
        .await
        .unwrap();
    s.reconcile_invocation(
        &req.invocation_id,
        Resolution::Succeeded,
        "owner inspection",
    )
    .await
    .unwrap();
    s.execute(
        "new-run-retry",
        Command::Retry {
            target_id: id.clone(),
        },
    )
    .await
    .unwrap();
    let work = s
        .claim(&id)
        .await
        .unwrap()
        .expect("one slot remains for a distinct run");
    assert!(
        s.claim(&ready).await.unwrap().is_none(),
        "old hold was deduplicated by agent instead of run"
    );
    host.gate.add_permits(1);
    runtime.shutdown().await.unwrap();
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::Running
    );
    assert!(
        s.claim(&ready).await.unwrap().is_some(),
        "joined old run retained its quota"
    );
    assert!(s.finish(&work, "new run only", false).await.unwrap());
}

#[tokio::test]
async fn retained_parent_quota_survives_process_revoke_until_join() {
    retained_store_quota(false, false).await;
}
#[tokio::test]
async fn retained_parent_quota_survives_process_cancel_until_join() {
    retained_store_quota(false, true).await;
}
#[tokio::test]
async fn retained_global_quota_survives_process_revoke_until_join() {
    retained_store_quota(true, false).await;
}
#[tokio::test]
async fn retained_global_quota_survives_process_cancel_until_join() {
    retained_store_quota(true, true).await;
}

#[tokio::test]
async fn dropped_admission_caller_and_runtime_retain_file_store_until_process_join() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("joined.db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s, "drop-caller", true).await;
    let req = park(&s, &id, "p", true).await;
    let (host, mut entered) = fake(empty_observation(), false);
    let runtime = Arc::new(
        Runtime::start_process_dispatch(s.clone(), dispatch_config(), host.clone())
            .await
            .unwrap(),
    );
    let caller = tokio::spawn({
        let runtime = runtime.clone();
        let req = req.clone();
        async move { runtime.dispatch_approved_process(req).await }
    });
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    caller.abort();
    let _ = caller.await;
    drop(runtime);
    stopped(&stop).await;
    drop(s);
    let error = match Store::open(&path).await {
        Ok(_) => panic!("store released before join"),
        Err(error) => error,
    };
    assert!(matches!(
        error.downcast_ref::<std::fs::TryLockError>(),
        Some(std::fs::TryLockError::WouldBlock)
    ));
    host.gate.add_permits(1);
    let s = timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Ok(s) => return s,
                Err(e)
                    if matches!(
                        e.downcast_ref::<std::fs::TryLockError>(),
                        Some(std::fs::TryLockError::WouldBlock)
                    ) =>
                {
                    sleep(Duration::from_millis(2)).await
                }
                Err(e) => panic!("reopen failed: {e}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert!(
        s.parked_approval(&req.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
}

struct BadMapper {
    kind: EffectKind,
    operation: &'static str,
    advertised_kind: EffectKind,
}
#[async_trait]
impl ApprovalProposalHost for BadMapper {
    fn kind(&self) -> EffectKind {
        self.kind
    }
    fn operation(&self) -> &str {
        self.operation
    }
    fn advertisement(&self) -> Option<ApprovalProposalAdvertisement> {
        Some(ApprovalProposalAdvertisement {
            kind: self.advertised_kind,
            scope: "scope".into(),
            definition: ToolDefinition {
                name: self.operation.into(),
                description: "request approval".into(),
                parameters_json: r#"{"type":"object"}"#.into(),
            },
        })
    }
    async fn preflight(&self, _: &Store, _: &ApprovalProposal) -> Result<ApprovalRequest> {
        panic!("invalid host entered")
    }
}
#[tokio::test]
async fn invalid_process_route_kind_operation_or_advertisement_fails_before_recovery() {
    for (kind, operation, advertised_kind) in [
        (EffectKind::Write, "run_process", EffectKind::Write),
        (EffectKind::Process, "not_run_process", EffectKind::Process),
        (EffectKind::Process, "run_process", EffectKind::Write),
    ] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "invalid-route", true).await;
        provider_start(&s, &id, "unrelated-started").await;
        let before = serde_json::to_value(s.snapshot(&id).await.unwrap()).unwrap();
        let (provider, _requests) = provider(false);
        assert!(
            Runtime::start_with_process_proposals(
                s.clone(),
                provider,
                config(),
                None,
                None,
                Arc::new(BadMapper {
                    kind,
                    operation,
                    advertised_kind
                })
            )
            .await
            .is_err()
        );
        assert_eq!(
            serde_json::to_value(s.snapshot(&id).await.unwrap()).unwrap(),
            before
        );
        assert_eq!(
            s.invocations(&id, 0, 100).await.unwrap()[0].state,
            InvocationState::Started
        );
    }
}

#[tokio::test]
async fn process_denial_pairs_fixed_error_before_deferred_input_and_child_mail() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "denial", true).await;
    let req = park(&s, &id, "p", false).await;
    send(&s, &id, "queued input").await;
    let child = child(&s, &id, "denial-child").await;
    let work = s.claim(&child).await.unwrap().unwrap();
    assert!(s.finish(&work, "child terminal", false).await.unwrap());
    let denied = s.deny_parked_approval(&req.invocation_id).await.unwrap();
    assert_eq!(denied.result.as_deref(), Some(r#"{"error":"denied"}"#));
    assert_eq!(
        denied.approval.invocation_state,
        InvocationState::NotStarted
    );
    assert!(s.approve_parked_approval(&req).await.is_err());
    let snap = s.snapshot(&id).await.unwrap();
    assert_eq!(
        snap.messages
            .iter()
            .map(|m| m.role.as_str())
            .collect::<Vec<_>>(),
        ["user", "assistant_calls", "tool_result", "user", "user"]
    );
    let result: ToolResult = serde_json::from_str(&snap.messages[2].content).unwrap();
    assert_eq!(result.call_id, response().tool_calls[0].id);
    assert_eq!(snap.messages[3].content, "queued input");
    assert!(snap.messages[4].content.contains("child terminal"));
}

#[test]
fn process_completion_failure_validates_and_never_formats_output() {
    let failure =
        process::ProcessCompletionFailure::new(observation(ProcessTermination::TimedOut)).unwrap();
    let fixed = "process completion unavailable; execution observed";
    assert_eq!(format!("{failure}"), fixed);
    assert_eq!(format!("{failure:?}"), fixed);
    assert_eq!(format!("{failure:#?}"), fixed);
    let error = anyhow::Error::new(failure);
    assert_eq!(format!("{error:#}"), fixed);
    assert!(!format!("{error:?}").contains("observed stdout"));
    assert!(std::error::Error::source(error.root_cause()).is_none());
    let mut invalid = empty_observation();
    invalid.stdout.total_bytes = 1;
    assert!(process::ProcessCompletionFailure::new(invalid).is_err());
}

struct CompletionFaultHost(bool);
#[async_trait]
impl ApprovedProcessHost for CompletionFaultHost {
    async fn execute(
        &self,
        _: &Store,
        _: &ParkedDispatch,
        _: ProcessStop,
    ) -> Result<ProcessObservation> {
        if self.0 {
            Err(
                process::ProcessCompletionFailure::new(observation(ProcessTermination::Exited {
                    code: 17,
                }))?
                .into(),
            )
        } else {
            // Identical text is not a typed disposition and must not gain authority.
            Err(anyhow!(
                "process completion unavailable; execution observed"
            ))
        }
    }
}
#[tokio::test]
async fn process_completion_failure_is_fence_only_and_cannot_be_spoofed_by_error_text() {
    for typed in [true, false] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "completion-failure", true).await;
        let req = park(&s, &id, "p", true).await;
        send(&s, &id, "deferred input").await;
        let before = s.snapshot(&id).await.unwrap();
        let runtime = Runtime::start_process_dispatch(
            s.clone(),
            dispatch_config(),
            Arc::new(CompletionFaultHost(typed)),
        )
        .await
        .unwrap();
        assert!(
            runtime
                .dispatch_approved_process(req.clone())
                .await
                .unwrap()
        );
        state(&s, &id, AgentState::NeedsAttention).await;
        runtime.shutdown().await.unwrap();
        let inv = s
            .invocations(&id, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.id == req.invocation_id)
            .unwrap();
        assert_eq!(inv.state, InvocationState::Unknown);
        assert_eq!(inv.evidence.is_some(), typed);
        if typed {
            for resolution in [Resolution::NotStarted, Resolution::Failed] {
                assert!(
                    s.reconcile_invocation(&req.invocation_id, resolution, "owner evidence")
                        .await
                        .is_err()
                );
            }
        }
        let after = s.snapshot(&id).await.unwrap();
        assert_eq!(
            serde_json::to_value(&after.messages).unwrap(),
            serde_json::to_value(&before.messages).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&after.mailbox).unwrap(),
            serde_json::to_value(&before.mailbox).unwrap()
        );
        assert!(
            s.parked_approval(&req.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        assert!(
            s.search(&id, "observed stdout", 100)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn process_result_transaction_failure_retains_completed_execution_evidence_without_pair() {
    for termination in [
        ProcessTermination::Exited { code: 0 },
        ProcessTermination::Exited { code: 17 },
        ProcessTermination::TimedOut,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("result-fault.db");
        let s = Store::open(&path).await.unwrap();
        let id = root(&s, "result-fault", true).await;
        let req = park(&s, &id, "p", true).await;
        send(&s, &id, "deferred input").await;
        let child = child(&s, &id, "result-fault-child").await;
        let work = s.claim(&child).await.unwrap().unwrap();
        s.finish(&work, "deferred child terminal", false)
            .await
            .unwrap();
        let before = s.snapshot(&id).await.unwrap();
        let fault = tokio_rusqlite::Connection::open(&path).await.unwrap();
        fault.call(|db| db.execute_batch(
            "CREATE TRIGGER reject_process_result BEFORE INSERT ON messages
             WHEN NEW.role='tool_result' BEGIN SELECT RAISE(ABORT,'injected result insert failure'); END"
        )).await.unwrap();
        let (host, mut entered) = fake(observation(termination), false);
        let runtime = Runtime::start_process_dispatch(s.clone(), dispatch_config(), host.clone())
            .await
            .unwrap();
        assert!(
            runtime
                .dispatch_approved_process(req.clone())
                .await
                .unwrap()
        );
        let stop = timeout(Duration::from_secs(5), entered.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!stop.is_requested());
        host.gate.add_permits(1);
        state(&s, &id, AgentState::NeedsAttention).await;
        assert!(runtime.shutdown().await.is_err()); // the real result transaction failed
        let ready = root(&s, "after-result-failure", true).await;
        assert!(
            s.claim(&ready).await.unwrap().is_some(),
            "joined error leaked its root hold"
        );
        let next = Runtime::start_process_dispatch(s.clone(), dispatch_config(), host)
            .await
            .unwrap();
        next.shutdown().await.unwrap();
        let inv = s
            .invocations(&id, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|v| v.intent.id == req.invocation_id)
            .unwrap();
        assert_eq!(inv.state, InvocationState::Unknown);
        assert_eq!(
            inv.evidence.as_deref(),
            Some(
                "late successful process observation after fence; execution observed, not command success"
            )
        );
        for resolution in [Resolution::NotStarted, Resolution::Failed] {
            assert!(
                s.reconcile_invocation(&req.invocation_id, resolution, "owner evidence")
                    .await
                    .is_err()
            );
        }
        assert!(
            s.parked_approval(&req.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        let after = s.snapshot(&id).await.unwrap();
        assert_eq!(
            serde_json::to_value(&after.messages).unwrap(),
            serde_json::to_value(&before.messages).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&after.mailbox).unwrap(),
            serde_json::to_value(&before.mailbox).unwrap()
        );
        assert!(
            s.search(&id, "observed stdout", 100)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            s.search(&id, "nonsecret stderr", 100)
                .await
                .unwrap()
                .is_empty()
        );
        let events = s.events(0, 1000).await.unwrap();
        assert!(
            !serde_json::to_string(&events)
                .unwrap()
                .contains("observed stdout")
        );
        assert!(!events.iter().any(|e| e.payload["id"] == req.invocation_id
            && (e.kind == "approval_call_closed" || e.kind == "invocation_succeeded")));
        // The fault connection also observes that this root's claimed mail was not consumed.
        fault
            .call(move |db| {
                let consumed: i64 = db.query_row(
                    "SELECT count(*) FROM mail WHERE status='consumed' AND target_id=?1",
                    [id],
                    |r| r.get(0),
                )?;
                assert_eq!(consumed, 0);
                Ok::<_, tokio_rusqlite::rusqlite::Error>(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn monitor_store_error_stops_and_never_publishes_even_when_first_durable_fence_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("monitor-error.db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s, "monitor", true).await;
    let req = park(&s, &id, "p", true).await;
    let (host, mut entered) = fake(observation(ProcessTermination::Exited { code: 0 }), false);
    let runtime = Runtime::start_process_dispatch(s.clone(), dispatch_config(), host.clone())
        .await
        .unwrap();
    assert!(
        runtime
            .dispatch_approved_process(req.clone())
            .await
            .unwrap()
    );
    let stop = timeout(Duration::from_secs(5), entered.recv())
        .await
        .unwrap()
        .unwrap();
    // Fault injection on a separate SQLite worker, never blocking the async thread.
    // Renaming prevents both live lookup and the first conservative receipt fence.
    let fault = tokio_rusqlite::Connection::open(&path).await.unwrap();
    fault
        .call(|db| db.execute_batch("ALTER TABLE approvals RENAME TO unavailable_approvals"))
        .await
        .unwrap();
    stopped(&stop).await;
    // FIFO Store-worker barrier: the first receipt-fence lookup has now run
    // while approvals is absent, not merely after we repair the injected fault.
    s.agents().await.unwrap();
    // The host remains joined/owned while the Store is temporarily unavailable.
    let (other, _) = fake(empty_observation(), false);
    assert!(
        Runtime::start_process_dispatch(s.clone(), config(), other)
            .await
            .is_err()
    );
    fault
        .call(|db| db.execute_batch("ALTER TABLE unavailable_approvals RENAME TO approvals"))
        .await
        .unwrap();
    host.gate.add_permits(1);
    assert!(runtime.shutdown().await.is_err());
    let ready = root(&s, "after-monitor-failure", true).await;
    assert!(s.claim(&ready).await.unwrap().is_some());
    let parked = s.parked_approval(&req.invocation_id).await.unwrap();
    assert!(parked.result.is_none());
    assert_eq!(parked.approval.invocation_state, InvocationState::Unknown);
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert!(
        !s.snapshot(&id)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.role == "tool_result" || m.content.contains("observed stdout"))
    );
}
