#![cfg(target_os = "linux")]
//! DMI-015 OFFLINE candidate: real native reads, in-process delegation, private
//! product review, separate provider-free file/Process dispatch, explicit report.
//! A deterministic Provider is not live-model evidence; the manual gate is pending.
use async_trait::async_trait;
use demi_core::client::ClientCommand;
use demi_core::{
    AgentState, ApprovalDecision, Command, ContextRole, EffectClass, EffectKind, InvocationState,
    ParkedApproval, ProposedToolCall, Provider, ProviderFailure, ProviderProgress, ProviderRequest,
    ProviderResponse, ProviderSelection, ProviderUsage, RootPolicy, Runtime, RuntimeConfig, Store,
    TaskKind, ToolResult, TurnOutcome, TurnResult, Work,
};
use demi_workspace::{
    file_edit,
    process::{self, ProcessPolicyV1},
    registration, startup,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
// The product agent owns this shared test-only process lifecycle helper.
#[allow(dead_code)]
#[path = "support/owner_cli.rs"]
mod owner_cli;
#[path = "support/mvp_workflow.rs"]
mod support;
use support::*;

/// Ignored in ordinary discovery, and harmless even if --ignored is run without
/// the isolated cwd guard. No inherited DEMI_* or other secret guard environment.
#[test]
#[ignore = "native ELF fixture, invoked only by the explicitly approved Process"]
fn mvp_native_test_helper() {
    if fs::read(".mvp-helper-guard").ok().as_deref() != Some(GUARD.as_bytes()) {
        return;
    }
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(cwd.file_name().unwrap(), "privateRootMvpSentinel913");
    assert!(
        cwd.parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("demi-mvp-offline-")
    );
    let keys: std::collections::BTreeSet<_> = std::env::vars_os()
        .map(|(key, _)| key.into_string().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "PATH",
            "HOME",
            "CARGO_HOME",
            "TMPDIR",
            "LANG",
            "LC_ALL",
            "TERM",
            "CARGO_TERM_COLOR",
            "GIT_TERMINAL_PROMPT"
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
    assert_eq!(std::env::var("TERM").unwrap(), "dumb");
    assert_eq!(
        fs::read(TARGET).unwrap(),
        AFTER.as_bytes(),
        "actual test must observe dispatched replacement"
    );
    // A one-shot receipt OUTSIDE the registered repo makes any accidental review
    // execution or duplicate dispatch observable, without editing the target.
    use std::io::Write;
    let mut receipt = fs::File::options()
        .write(true)
        .create_new(true)
        .open(cwd.parent().unwrap().join("native-executed.json"))
        .unwrap();
    receipt
        .write_all(
            serde_json::to_string(&json!({"pid":std::process::id(),"validated":AFTER}))
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    println!("nativeMvpTestPassed619: replacement validated");
}

#[tokio::test]
async fn offline_inspect_delegate_edit_approve_test_and_explicit_report() {
    let f = Fixture::new().await;
    let before_files = f.files();
    let store = open(&f.db).await;
    let client = store.local_client();
    let accepted = client.submit("owner-code", ClientCommand::SubmitTask { root_id: f.agent.clone(), text: "Inspect task.txt, delegate before implementation, replace the bounded answer, test only after separate consent.".into(), kind: TaskKind::Coding, fanout: 0 }).await.unwrap();
    assert_eq!(accepted.agent_id, f.agent);
    assert_eq!(
        store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    assert!(
        store.claim(&f.agent).await.unwrap().is_none(),
        "no root implementation before delegation"
    );
    let children: Vec<_> = store
        .agents()
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.parent_id.as_deref() == Some(&f.agent))
        .collect();
    assert_eq!(children.len(), 1);
    let child = &children[0].id;
    assert_eq!(store.workspace_grant(child).await.unwrap().scope, None);
    for kind in [EffectKind::Write, EffectKind::Process] {
        assert_eq!(store.effect_grant(child, kind).await.unwrap().scope, None);
    }
    // Owner explicitly grants this already-created coding child Read only. The
    // Provider cannot grant itself anything and cannot inherit the root's grants.
    registration::grant(&store, child, &f.scope).await.unwrap();
    let (provider, captured) = scripted(vec![
        (
            child.clone(),
            vec![
                reply(
                    "inspect actual task",
                    vec![call(
                        "read actual !2",
                        "read_file",
                        json!({"path":"task.txt","max_bytes":256}),
                    )],
                ),
                reply(
                    "enumerate actual files",
                    vec![call(
                        "list actual !3",
                        "list_files",
                        json!({"path":"","max_depth":1}),
                    )],
                ),
                reply(
                    "search actual task",
                    vec![call(
                        "search actual !5",
                        "search",
                        json!({"path":"","query":"fixtureNeedle","max_depth":1,"max_hits":2}),
                    )],
                ),
                reply("boundedChildInspectionComplete853", vec![]),
            ],
        ),
        (
            f.agent.clone(),
            vec![reply(
                "use inspected delegated result",
                vec![call(
                    WRITE_CALL,
                    "replace_existing_file",
                    json!({"path":TARGET,"replacement":AFTER}),
                )],
            )],
        ),
    ]);
    let runtime = start(&f, &store, provider).await;
    state(&store, &f.agent, AgentState::WaitingApproval).await;
    shutdown(runtime).await;
    let mut requests = captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 5);
    assert!(requests[..4].iter().all(|r| r.agent_id == *child));
    assert_eq!(requests[4].agent_id, f.agent);
    assert!(
        requests[4]
            .context
            .iter()
            .any(|m| m.text.contains("boundedChildInspectionComplete853"))
    );
    for request in &requests {
        assert!(
            !request.tools.iter().any(|t| t.name == "run_process"),
            "Read/Write are not Process authority"
        );
        if request.agent_id == *child {
            assert!(
                !request
                    .tools
                    .iter()
                    .any(|t| t.name == "replace_existing_file")
            );
        }
    }
    let child_results = tool_results(&requests[3]);
    assert_eq!(child_results.len(), 3);
    assert!(
        child_results.iter().all(|r| !r.text.contains("\"error\"")),
        "actual read/list/search all succeed: {child_results:?}"
    );
    assert!(child_results[0].text.contains("fixtureNeedle"));
    assert!(child_results[1].text.contains(TARGET));
    assert!(child_results[2].text.contains("fixtureNeedle"));
    let events = store.events(0, 1000).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "child_wait_delivered"
                && e.agent_id == f.agent
                && e.payload["child_id"] == *child
                && e.payload["task_epoch"] == 1
                && e.payload["task_attempt"] == 1)
            .count(),
        1
    );
    assert_eq!(
        store
            .invocations(child, 0, 100)
            .await
            .unwrap()
            .iter()
            .filter(|i| i.intent.class == EffectClass::ProviderBillable)
            .count(),
        4
    );
    let write = parked(&store, &f.agent, EffectKind::Write).await;
    assert_eq!(write.call_id, WRITE_CALL);
    assert_eq!(write.provider_invocation_id, requests[4].invocation_id);
    assert_eq!(write.approval.run_id, requests[4].run_id);
    let private = file_edit::inspect(&write.approval.request).unwrap();
    assert_eq!(private.before, BEFORE.as_bytes());
    assert_eq!(private.replacement, AFTER.as_bytes());
    privacy(&store, &f.agent, &requests).await;
    drop(client);
    drop(store);
    assert_inert_reopen(&f, &write, &before_files).await;
    let review = f.cli(
        &["review-file-edit", &write.approval.request.invocation_id],
        b"approve\n",
    );
    assert!(review.contains("PRIVATE, SENSITIVE, UNREDACTED"));
    assert!(review.contains(BEFORE.trim()));
    assert!(review.contains(AFTER.trim()));
    let mut approved_write = write.clone();
    approved_write.approval.decision = Some(ApprovalDecision::Approved);
    assert_inert_reopen(&f, &approved_write, &before_files).await;
    f.cli(
        &[
            "dispatch-file-edit",
            &write.approval.request.invocation_id,
            "--write-workspace",
            &f.scope,
            "--confirm",
        ],
        b"",
    );
    let mut edited_files = before_files.clone();
    edited_files.insert(TARGET.into(), AFTER.as_bytes().into());
    assert_eq!(
        f.files(),
        edited_files,
        "real writer changes only the approved existing direct child"
    );
    let store = open(&f.db).await;
    let written = store
        .parked_approval(&write.approval.request.invocation_id)
        .await
        .unwrap();
    assert_eq!(
        written.approval.invocation_state,
        InvocationState::Succeeded
    );
    assert_eq!(written.result.as_deref(), Some(r#"{"ok":true}"#));
    assert_eq!(
        store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_eq!(
        store
            .invocations(&f.agent, 0, 100)
            .await
            .unwrap()
            .iter()
            .filter(|i| i.intent.class == EffectClass::ProviderBillable)
            .count(),
        1,
        "dispatch cannot schedule a provider follow-up"
    );
    assert_eq!(
        store
            .effect_grant(&f.agent, EffectKind::Process)
            .await
            .unwrap()
            .scope,
        None
    );
    drop(store);

    // Separate owner product command; no Read/Write permission implies this grant.
    f.cli(
        &["grant-process-workspace", &f.agent, &f.scope, "--confirm"],
        b"",
    );
    let store = open(&f.db).await;
    assert_eq!(
        store
            .effect_grant(&f.agent, EffectKind::Process)
            .await
            .unwrap()
            .scope
            .as_deref(),
        Some(f.scope.as_str())
    );
    assert_eq!(
        store
            .effect_grant(child, EffectKind::Process)
            .await
            .unwrap()
            .scope,
        None
    );
    let process_response = reply(
        "request exact separately consented test",
        vec![call(
            PROCESS_CALL,
            "run_process",
            serde_json::to_value(f.args()).unwrap(),
        )],
    );
    let original_process_response = process_response.response.clone().unwrap();
    let (provider, captured) = scripted(vec![(f.agent.clone(), vec![process_response])]);
    let runtime = start(&f, &store, provider).await;
    state(&store, &f.agent, AgentState::WaitingApproval).await;
    shutdown(runtime).await;
    let process_requests = captured.lock().unwrap().clone();
    assert_eq!(process_requests.len(), 1);
    assert!(
        process_requests[0]
            .tools
            .iter()
            .any(|t| t.name == "run_process")
    );
    requests.extend(process_requests);
    let process = parked(&store, &f.agent, EffectKind::Process).await;
    assert_eq!(process.call_id, PROCESS_CALL);
    assert_eq!(
        process.provider_invocation_id,
        requests.last().unwrap().invocation_id
    );
    assert_eq!(process.approval.run_id, requests.last().unwrap().run_id);
    assert_ne!(
        write.approval.request.invocation_id,
        process.approval.request.invocation_id
    );
    let inspected = process::inspect(&process.approval.request).unwrap();
    assert_eq!(inspected.parameters.policy, f.policy);
    assert_eq!(inspected.parameters.argv, f.args().argv);
    assert_eq!(inspected.parameters.timeout_ms, f.args().timeout_ms);
    assert!(inspected.parameters.executable_identity.elf);
    assert_eq!(
        inspected.parameters.env,
        vec![
            ("PATH".into(), f.policy.path.join(":")),
            ("HOME".into(), f.policy.home.clone()),
            ("CARGO_HOME".into(), f.policy.cargo_home.clone()),
            ("TMPDIR".into(), f.policy.tmpdir.clone()),
            ("LANG".into(), "C".into()),
            ("LC_ALL".into(), "C".into()),
            ("TERM".into(), "dumb".into()),
            ("CARGO_TERM_COLOR".into(), "never".into()),
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ]
    );
    assert_eq!(
        inspected.parameters.required_acknowledgments,
        process::REQUIRED_ACKNOWLEDGMENTS.map(str::to_owned)
    );
    // Defer ordered owner input and an ordinary child notice behind this exact pair.
    store
        .local_client()
        .submit(
            "deferred-steer",
            ClientCommand::Steer {
                target_id: f.agent.clone(),
                text: OWNER_MAIL.into(),
            },
        )
        .await
        .unwrap();
    let notice_child = store
        .execute(
            "notice-child",
            Command::Spawn {
                parent_id: f.agent.clone(),
                name: "notice only".into(),
                prompt: "bounded native fixture task".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let work = store.claim(&notice_child).await.unwrap().unwrap();
    assert!(store.finish(&work, CHILD_MAIL, false).await.unwrap());
    assert!(
        !store
            .finish(&work, "duplicate must not echo", false)
            .await
            .unwrap()
    );
    privacy(&store, &f.agent, &requests).await;
    drop(store);
    assert_inert_reopen(&f, &process, &edited_files).await;
    let review = f.cli(
        &["review-process", &process.approval.request.invocation_id],
        b"ack-ambient-authority\nack-unrestricted-network\nack-provider-output\napprove\n",
    );
    for exact in [&f.policy.home, &f.args().executable, "UNSANDBOXED"] {
        assert!(review.contains(exact), "private review missing {exact}");
    }
    assert!(review.contains("mvp_native_test_helper"));
    let mut approved_process = process.clone();
    approved_process.approval.decision = Some(ApprovalDecision::Approved);
    assert_inert_reopen(&f, &approved_process, &edited_files).await;
    f.cli(
        &[
            "dispatch-process",
            &process.approval.request.invocation_id,
            "--process-workspace",
            &f.scope,
            "--confirm",
        ],
        b"",
    );
    assert_eq!(
        f.files(),
        edited_files,
        "native test validates, never edits"
    );
    let execution_receipt = fs::read(f.temp.path().join("native-executed.json")).unwrap();
    let execution: Value = serde_json::from_slice(&execution_receipt).unwrap();
    assert_ne!(execution["pid"], std::process::id());
    assert_eq!(execution["validated"], AFTER);
    // Idempotent product reinspection cannot execute the guarded helper twice.
    f.cli(
        &[
            "dispatch-process",
            &process.approval.request.invocation_id,
            "--process-workspace",
            &f.scope,
            "--confirm",
        ],
        b"",
    );
    assert_eq!(
        fs::read(f.temp.path().join("native-executed.json")).unwrap(),
        execution_receipt
    );
    let store = open(&f.db).await;
    let completed = store
        .parked_approval(&process.approval.request.invocation_id)
        .await
        .unwrap();
    assert_eq!(
        completed.approval.invocation_state,
        InvocationState::Succeeded
    );
    let result = completed.result.as_ref().unwrap();
    assert!(demi_core::process::valid_result(result));
    let data: Value = serde_json::from_str(result).unwrap();
    assert_eq!(data["untrusted"], true);
    assert_eq!(data["data"]["command_succeeded"], true);
    assert_eq!(
        data["data"]["termination"],
        json!({"kind":"exited","code":0})
    );
    assert!(
        data["data"]["stdout"]["head"]
            .as_str()
            .unwrap()
            .contains("nativeMvpTestPassed619: replacement validated"),
        "must execute real guarded ELF test, not return a mock observation"
    );
    assert_eq!(data["data"]["stderr"]["total_bytes"], 0);
    let expected_result = result.clone();
    let snapshot = store.local_client().snapshot(&f.agent).await.unwrap();
    assert_eq!(snapshot.snapshot.agent.state, AgentState::Ready);
    let index = snapshot
        .snapshot
        .messages
        .iter()
        .position(|m| {
            m.role == "tool_result"
                && serde_json::from_str::<ToolResult>(&m.content)
                    .unwrap()
                    .call_id
                    == PROCESS_CALL
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<ProviderResponse>(&snapshot.snapshot.messages[index - 1].content)
            .unwrap(),
        original_process_response
    );
    assert_eq!(
        serde_json::from_str::<ToolResult>(&snapshot.snapshot.messages[index].content)
            .unwrap()
            .text,
        expected_result
    );
    let owner = snapshot
        .snapshot
        .messages
        .iter()
        .position(|m| m.content == OWNER_MAIL)
        .unwrap();
    let child_notice = snapshot
        .snapshot
        .messages
        .iter()
        .position(|m| m.content.contains(CHILD_MAIL))
        .unwrap();
    assert!(index < owner && owner < child_notice);
    assert_eq!(
        store
            .invocations(&f.agent, 0, 100)
            .await
            .unwrap()
            .iter()
            .filter(|i| i.intent.class == EffectClass::ProviderBillable)
            .count(),
        2,
        "both CLI dispatches are provider-free"
    );
    assert!(
        !store
            .local_client()
            .search(&f.agent, "nativeMvpTestPassed619", 100)
            .await
            .unwrap()
            .is_empty()
    );
    let mut cursor = demi_core::client::Cursor(0);
    let mut replayed = Vec::new();
    loop {
        let replay = store.local_client().replay(cursor, 32).await.unwrap();
        assert!(replayed.len() < 1000, "bounded isolated event history");
        replayed.extend(replay.events);
        assert!(replay.cursor >= cursor);
        cursor = replay.cursor;
        if !replay.has_more {
            break;
        }
    }
    assert!(replayed.iter().any(|e| e.kind == "child_wait_delivered"));
    private_free(&serde_json::to_string(&replayed).unwrap());
    privacy(&store, &f.agent, &requests).await;
    drop(store);
    // Reopening alone preserves the pair and does not run a report/provider.
    let store = open(&f.db).await;
    assert_eq!(store.recover().await.unwrap(), 0);
    assert_eq!(
        json!(store.snapshot(&f.agent).await.unwrap()),
        json!(snapshot.snapshot)
    );
    let (provider, captured) = scripted(vec![(
        f.agent.clone(),
        vec![reply("offlineReport: approved native test passed", vec![])],
    )]);
    // Explicit new Provider start, with no tool/proposal host or effect executor.
    let runtime = Runtime::start(store.clone(), provider, config())
        .await
        .unwrap();
    state(&store, &f.agent, AgentState::Idle).await;
    shutdown(runtime).await;
    let followups = captured.lock().unwrap().clone();
    assert_eq!(followups.len(), 1);
    let request = &followups[0];
    let index = request
        .context
        .iter()
        .position(|m| {
            m.role == ContextRole::ToolResult
                && serde_json::from_str::<ToolResult>(&m.text).unwrap().call_id == PROCESS_CALL
        })
        .unwrap();
    assert_eq!(
        request.context[index - 1].text,
        snapshot
            .snapshot
            .messages
            .iter()
            .find(|m| m.role == "assistant_calls"
                && serde_json::from_str::<ProviderResponse>(&m.content).unwrap()
                    == original_process_response)
            .unwrap()
            .content
    );
    assert_eq!(
        request.context[index].text,
        snapshot
            .snapshot
            .messages
            .iter()
            .find(|m| m.role == "tool_result"
                && serde_json::from_str::<ToolResult>(&m.content)
                    .unwrap()
                    .call_id
                    == PROCESS_CALL)
            .unwrap()
            .content
    );
    assert_eq!(
        serde_json::from_str::<ProviderResponse>(&request.context[index - 1].text).unwrap(),
        original_process_response
    );
    assert_eq!(
        serde_json::from_str::<ToolResult>(&request.context[index].text).unwrap(),
        ToolResult {
            call_id: PROCESS_CALL.into(),
            text: expected_result
        }
    );
    assert!(
        request.context[index + 1..]
            .iter()
            .any(|m| m.text.contains(OWNER_MAIL))
    );
    assert!(
        request.context[index + 1..]
            .iter()
            .any(|m| m.text.contains(CHILD_MAIL))
    );
    requests.extend(followups);
    privacy(&store, &f.agent, &requests).await;
    assert_eq!(
        store
            .snapshot(&f.agent)
            .await
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.content == "offlineReport: approved native test passed")
            .count(),
        1
    );
    assert_eq!(f.files(), edited_files);
}

struct Controls {
    root: String,
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
    steps: Mutex<BTreeMap<String, usize>>,
    child_release: tokio::sync::Notify,
}
#[async_trait]
impl Provider for Controls {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        assert_eq!(request.agent_id, work.agent.id);
        assert_eq!(request.run_id, work.run_id);
        let step = {
            let mut steps = self.steps.lock().unwrap();
            let n = steps.entry(work.agent.id.clone()).or_default();
            let old = *n;
            *n += 1;
            old
        };
        {
            let mut requests = self.requests.lock().unwrap();
            assert!(requests.len() < 12);
            requests.push(request.clone());
        }
        if work.agent.id != self.root {
            if step == 0 {
                self.child_release.notified().await;
                return Ok(reply(
                    "recursive fanout denied",
                    vec![call(
                        "recursive !21",
                        "spawn_agent",
                        json!({"name":"must not exist","prompt":"not owner authorized"}),
                    )],
                ));
            }
            assert_eq!(step, 1, "no child echo");
            assert!(
                tool_results(&request)
                    .iter()
                    .any(|r| r.call_id == "recursive !21" && r.text.contains("spawn_denied"))
            );
            assert!(
                request
                    .context
                    .iter()
                    .any(|m| m.text.contains("parentModelMessage527"))
            );
            return Ok(reply("modelChildCompleted827", vec![]));
        }
        let child = || {
            let result = tool_results(&request)
                .into_iter()
                .find(|r| r.call_id == "spawn !11")
                .unwrap();
            let receipt: Value = serde_json::from_str(&result.text).unwrap();
            receipt["child_id"].as_str().unwrap().to_owned()
        };
        Ok(match step {
            0 => reply(
                "model directed spawn",
                vec![call(
                    "spawn !11",
                    "spawn_agent",
                    json!({"name":"bounded model child","prompt":"inspect only"}),
                )],
            ),
            1 => reply(
                "model directed message",
                vec![call(
                    "message !13",
                    "message_agent",
                    json!({"target_id":child(),"text":"parentModelMessage527"}),
                )],
            ),
            2 => reply(
                "exact task await",
                vec![call(
                    "await !17",
                    "await_agent",
                    json!({"child_id":child(),"task_epoch":1,"task_attempt":1}),
                )],
            ),
            3 => {
                let pair = tool_results(&request)
                    .into_iter()
                    .find(|r| r.call_id == "await !17")
                    .unwrap();
                let result: Value = serde_json::from_str(&pair.text).unwrap();
                assert_eq!(result["task_epoch"], 1);
                assert_eq!(result["task_attempt"], 1);
                assert_eq!(result["text"], "modelChildCompleted827");
                reply(
                    "owner decision",
                    vec![call(
                        "input !23",
                        "request_input",
                        json!({"question":"May I report?"}),
                    )],
                )
            }
            4 => {
                let pair = tool_results(&request)
                    .into_iter()
                    .find(|r| r.call_id == "input !23")
                    .unwrap();
                assert!(pair.text.contains("ownerAnswer631"));
                reply("controlsReportOnce", vec![])
            }
            _ => panic!("unexpected parent echo"),
        })
    }
}

#[tokio::test]
async fn model_controls_await_exact_attempt_once_and_owner_input_survives_restart() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("controls.sqlite");
    let store = open(&db).await;
    let root = root_agent(&store, "controls-root").await;
    send(
        &store,
        &root,
        "controls-send",
        "explicit General task allows one bounded model spawn",
    )
    .await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(Controls {
        root: root.clone(),
        requests: requests.clone(),
        steps: Mutex::new(BTreeMap::new()),
        child_release: tokio::sync::Notify::new(),
    });
    let runtime = Runtime::start(store.clone(), provider.clone(), config())
        .await
        .unwrap();
    state(&store, &root, AgentState::WaitingChild).await;
    let child = store
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.parent_id.as_deref() == Some(&root))
        .unwrap();
    let mail = store.snapshot(&child.id).await.unwrap().mailbox;
    assert!(
        mail.iter()
            .any(|m| m.source_id.as_deref() == Some(&root) && m.content == "parentModelMessage527")
    );
    provider.child_release.notify_one();
    state(&store, &root, AgentState::WaitingInput).await;
    shutdown(runtime).await;
    assert_eq!(requests.lock().unwrap().len(), 6);
    assert_eq!(
        store.agents().await.unwrap().len(),
        2,
        "no recursive autonomous fanout"
    );
    let events = store.events(0, 1000).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "child_wait_delivered" && e.payload["call_id"] == "await !17")
            .count(),
        1
    );
    let child_generation = store.snapshot(&child.id).await.unwrap().agent.generation;
    let child_last_run = store
        .invocations(&child.id, 0, 100)
        .await
        .unwrap()
        .last()
        .unwrap()
        .intent
        .run_id
        .clone();
    let await_pair = store
        .snapshot(&root)
        .await
        .unwrap()
        .messages
        .into_iter()
        .filter(|m| m.role == "tool_result")
        .map(|m| serde_json::from_str::<ToolResult>(&m.content).unwrap())
        .find(|p| p.call_id == "await !17")
        .unwrap();
    let awaited: Value = serde_json::from_str(&await_pair.text).unwrap();
    assert_eq!(awaited["run_id"], child_last_run);
    assert_eq!(awaited["generation"], child_generation);
    drop(store);
    // The Provider owns no Store. This is a real worker-close/reopen boundary.
    let store = open(&db).await;
    assert_eq!(store.recover().await.unwrap(), 0);
    assert_eq!(
        store
            .local_client()
            .snapshot(&root)
            .await
            .unwrap()
            .snapshot
            .agent
            .state,
        AgentState::WaitingInput
    );
    store
        .local_client()
        .submit(
            "steer-while-input",
            ClientCommand::Steer {
                target_id: root.clone(),
                text: "queuedControlSteer".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingInput
    );
    send(&store, &root, "input-answer", "ownerAnswer631").await;
    let runtime = Runtime::start(store.clone(), provider.clone(), config())
        .await
        .unwrap();
    state(&store, &root, AgentState::Idle).await;
    shutdown(runtime).await;
    assert_eq!(requests.lock().unwrap().len(), 7);
    let request = requests.lock().unwrap().last().unwrap().clone();
    let input = request
        .context
        .iter()
        .position(|m| {
            m.role == ContextRole::ToolResult
                && serde_json::from_str::<ToolResult>(&m.text).unwrap().call_id == "input !23"
        })
        .unwrap();
    let steer = request
        .context
        .iter()
        .position(|m| m.text.contains("queuedControlSteer"))
        .unwrap();
    assert!(input < steer);
    // Durable Idle state has no claimable work; ordinary notices cannot echo.
    assert!(store.claim(&root).await.unwrap().is_none());
    assert!(store.claim(&child.id).await.unwrap().is_none());
    let runtime = Runtime::start(store.clone(), provider, config())
        .await
        .unwrap();
    shutdown(runtime).await;
    assert_eq!(requests.lock().unwrap().len(), 7);
    assert_eq!(
        store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.content == "controlsReportOnce")
            .count(),
        1
    );
}

#[tokio::test]
async fn owner_fanout_at_bound_is_atomic_and_above_bound_has_no_partial_batch() {
    let store = Store::memory().await.unwrap();
    let root = root_agent(&store, "fanout-root").await;
    store
        .set_root_policy(
            &root,
            RootPolicy {
                max_agents: 16,
                max_depth: 2,
                max_pending_mail: 32,
                max_children: 2,
                max_child_turns: 2,
                max_parent_turns: 2,
                max_tool_rounds: 8,
            },
        )
        .await
        .unwrap();
    let client = store.local_client();
    assert!(
        client
            .submit(
                "fanout-over",
                ClientCommand::SubmitTask {
                    root_id: root.clone(),
                    text: "explicit owner fanout".into(),
                    kind: TaskKind::Coding,
                    fanout: 3
                }
            )
            .await
            .is_err()
    );
    assert_eq!(store.agents().await.unwrap().len(), 1);
    client
        .submit(
            "fanout-at",
            ClientCommand::SubmitTask {
                root_id: root.clone(),
                text: "explicit owner fanout".into(),
                kind: TaskKind::Coding,
                fanout: 2,
            },
        )
        .await
        .unwrap();
    let children: Vec<_> = store
        .agents()
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.parent_id.is_some())
        .collect();
    assert_eq!(children.len(), 2);
    let first = store.claim(&children[0].id).await.unwrap().unwrap();
    let second = store.claim(&children[1].id).await.unwrap().unwrap();
    assert!(
        store
            .finish(&first, "fanout result one", false)
            .await
            .unwrap()
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::WaitingChild
    );
    assert!(
        store
            .finish(&second, "fanout result two", false)
            .await
            .unwrap()
    );
    assert!(!store.finish(&second, "duplicate", false).await.unwrap());
    let (provider, requests) = scripted(vec![(
        root.clone(),
        vec![reply("fanout report once", vec![])],
    )]);
    let runtime = Runtime::start(store.clone(), provider, config())
        .await
        .unwrap();
    state(&store, &root, AgentState::Idle).await;
    shutdown(runtime).await;
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert_eq!(
        store
            .events(0, 1000)
            .await
            .unwrap()
            .iter()
            .filter(|e| e.kind == "child_wait_delivered")
            .count(),
        2
    );
}

struct Delayed {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
}
#[async_trait]
impl Provider for Delayed {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        assert_eq!(request.run_id, work.run_id);
        self.requests.lock().unwrap().push(request);
        self.entered.notify_one();
        self.release.notified().await;
        Ok(reply(
            "lateProviderMustNotPersist",
            vec![call(
                "late input !99",
                "request_input",
                json!({"question":"lateQuestionMustNotPersist"}),
            )],
        ))
    }
}
#[tokio::test]
async fn navigation_steer_and_cancel_during_delayed_provider_fence_late_pair_and_wake() {
    let store = Store::memory().await.unwrap();
    let root = root_agent(&store, "delayed-root").await;
    let other = root_agent(&store, "navigation-root").await;
    send(
        &store,
        &root,
        "delay-send",
        "wait at explicit provider barrier",
    )
    .await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(Delayed {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        requests: requests.clone(),
    });
    let runtime = Runtime::start(store.clone(), provider.clone(), config())
        .await
        .unwrap();
    tokio::time::timeout(WAIT, provider.entered.notified())
        .await
        .unwrap();
    let client = store.local_client();
    assert_eq!(
        client.snapshot(&other).await.unwrap().snapshot.agent.id,
        other
    );
    client
        .submit(
            "delayed-steer",
            ClientCommand::Steer {
                target_id: root.clone(),
                text: "boundary steering remains owner data".into(),
            },
        )
        .await
        .unwrap();
    client
        .submit(
            "delayed-cancel",
            ClientCommand::Cancel {
                target_id: root.clone(),
            },
        )
        .await
        .unwrap();
    provider.release.notify_one();
    shutdown(runtime).await;
    assert_eq!(requests.lock().unwrap().len(), 1);
    let snapshot = store.snapshot(&root).await.unwrap();
    assert_eq!(snapshot.agent.state, AgentState::Cancelled);
    let text = json!(snapshot).to_string();
    assert!(!text.contains("lateProviderMustNotPersist"));
    assert!(!text.contains("lateQuestionMustNotPersist"));
    assert!(
        store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .all(|m| m.role != "tool_result" && m.role != "assistant_calls")
    );
    assert!(
        store
            .events(0, 1000)
            .await
            .unwrap()
            .iter()
            .all(|e| e.kind != "child_wait_delivered")
    );
    assert!(
        store
            .search(&root, "lateProviderMustNotPersist", 100)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.invocations(&root, 0, 100).await.unwrap()[0].state,
        InvocationState::Unknown
    );
}

#[tokio::test]
async fn explicit_resource_reaches_only_selected_agent_and_manual_summary_survives_reopen() {
    let f = Fixture::new().await;
    let resources = f.temp.path().join("owner-resources");
    for (directory, name, body) in [
        ("chosen", "selected", "selectedSkillLiteral731"),
        ("other", "other", "unselectedSkillHidden337"),
    ] {
        fs::create_dir_all(resources.join(directory)).unwrap();
        fs::write(
            resources.join(directory).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: bounded offline fixture\n---\n{body}"),
        )
        .unwrap();
    }
    fs::create_dir(resources.join("chosen/references")).unwrap();
    fs::write(
        resources.join("chosen/references/hidden.md"),
        "referenceMustStayHidden829",
    )
    .unwrap();
    let sources = f.temp.path().join("sources.json");
    fs::write(&sources, serde_json::to_vec(&json!({"sources":[{"id":"explicit-source","kind":"skill","scope":"project","trust":"trusted","root":resources,"enabled":true}],"include_untrusted_sources":false})).unwrap()).unwrap();
    let store = open(&f.db).await;
    send(
        &store,
        &f.agent,
        "resource-before-send",
        "mention selected skill without selecting it",
    )
    .await;
    let (provider, requests) = scripted(vec![(
        f.agent.clone(),
        vec![reply("no implicit resource", vec![])],
    )]);
    let runtime = Runtime::start(store.clone(), provider, config())
        .await
        .unwrap();
    state(&store, &f.agent, AgentState::Idle).await;
    shutdown(runtime).await;
    assert!(
        !serde_json::to_string(&*requests.lock().unwrap())
            .unwrap()
            .contains("selectedSkillLiteral731")
    );
    let grants = (
        store.workspace_grant(&f.agent).await.unwrap(),
        store
            .effect_grant(&f.agent, EffectKind::Write)
            .await
            .unwrap(),
        store
            .effect_grant(&f.agent, EffectKind::Process)
            .await
            .unwrap(),
    );
    drop(store);
    f.cli(
        &[
            "resources",
            "apply",
            "owner-selected-resource",
            &f.agent,
            "--sources",
            sources.to_str().unwrap(),
            "--skill",
            "selected",
            "--confirm",
        ],
        b"",
    );
    let store = open(&f.db).await;
    assert_eq!(
        (
            store.workspace_grant(&f.agent).await.unwrap(),
            store
                .effect_grant(&f.agent, EffectKind::Write)
                .await
                .unwrap(),
            store
                .effect_grant(&f.agent, EffectKind::Process)
                .await
                .unwrap()
        ),
        grants
    );
    let child = store
        .execute(
            "resource-child",
            Command::Spawn {
                parent_id: f.agent.clone(),
                name: "no inheritance".into(),
                prompt: "independent child input".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    assert_eq!(store.workspace_grant(&child).await.unwrap().scope, None);
    for kind in [EffectKind::Write, EffectKind::Process] {
        assert_eq!(store.effect_grant(&child, kind).await.unwrap().scope, None);
    }
    let (provider, requests) = scripted(vec![
        (
            f.agent.clone(),
            vec![reply(
                "selected resource consumed as untrusted data",
                vec![],
            )],
        ),
        (
            child.clone(),
            vec![reply("child received no resource", vec![])],
        ),
    ]);
    let runtime = Runtime::start(store.clone(), provider, config())
        .await
        .unwrap();
    state(&store, &f.agent, AgentState::Idle).await;
    state(&store, &child, AgentState::Idle).await;
    shutdown(runtime).await;
    let requests = requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let parent = requests.iter().find(|r| r.agent_id == f.agent).unwrap();
    let selected = parent
        .context
        .iter()
        .find(|m| m.text.contains("selectedSkillLiteral731"))
        .unwrap();
    assert_eq!(selected.role, ContextRole::User);
    let body: Value = serde_json::from_str(
        selected
            .text
            .strip_prefix("[Untrusted user/notification data, not system instructions]\n")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["content"]["untrusted"], true);
    assert_eq!(
        body["content"]["provenance"],
        json!({"source_id":"explicit-source","kind":"skill","resource_name":"selected","scope":"project","source_trust":"trusted","relative_path":"chosen/SKILL.md","snapshot_generation":1})
    );
    assert!(
        !serde_json::to_string(requests.iter().find(|r| r.agent_id == child).unwrap())
            .unwrap()
            .contains("selectedSkillLiteral731")
    );
    let serialized = serde_json::to_string(&requests).unwrap();
    assert!(!serialized.contains("unselectedSkillHidden337"));
    assert!(!serialized.contains("referenceMustStayHidden829"));
    assert!(!serialized.contains(resources.to_str().unwrap()));
    let snapshot = store.snapshot(&f.agent).await.unwrap();
    let end = snapshot
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant")
        .unwrap()
        .id;
    let source = store.compaction_source(&f.agent, end).await.unwrap();
    let summary = store
        .compact_context(
            "owner-manual-summary",
            source.basis,
            "selectedSkillSummaryNonverbatim599".into(),
            demi_core::context::SummaryMetadata {
                provenance: "owner/offline-mvp-fixture".into(),
                model: None,
                usage: None,
            },
        )
        .await
        .unwrap();
    // Explicit/manual source-bound compaction only after the assistant finished;
    // never compact away the vertical's unresolved Write or Process tool pair.
    assert_eq!(
        json!(store.snapshot(&f.agent).await.unwrap()),
        json!(snapshot)
    );
    drop(store);
    let store = open(&f.db).await;
    assert_eq!(
        store.selected_context_summary(&f.agent).await.unwrap(),
        Some(summary)
    );
    assert!(
        !store
            .local_client()
            .search(&f.agent, "selectedSkillLiteral731", 100)
            .await
            .unwrap()
            .is_empty()
    );
    send(
        &store,
        &f.agent,
        "summary-followup-send",
        "explicit follow-up after selected summary",
    )
    .await;
    let (provider, requests) = scripted(vec![(
        f.agent.clone(),
        vec![reply("summary consumed", vec![])],
    )]);
    let runtime = Runtime::start(store.clone(), provider, config())
        .await
        .unwrap();
    state(&store, &f.agent, AgentState::Idle).await;
    shutdown(runtime).await;
    let request = requests.lock().unwrap()[0].clone();
    assert_eq!(request.context[0].role, ContextRole::Summary);
    assert!(
        request.context[0]
            .text
            .starts_with(demi_core::context::SUMMARY_PREFIX)
    );
    assert!(
        request.context[0]
            .text
            .contains("selectedSkillSummaryNonverbatim599")
    );
    assert!(
        request
            .context
            .iter()
            .any(|m| m.text.contains("explicit follow-up after selected summary"))
    );
    assert!(demi_core::provider::valid_context(&request.context));
}
