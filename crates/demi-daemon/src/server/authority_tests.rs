use super::*;
use crate::daemon::test_support::{
    director_record, install_handle, question, record, scratch_daemon, settle,
};
use demi_protocol::authority::{
    ProjectAuthorityResult, ProjectHandler, ReturnNoteStatus, TransferDisposition, TransferReceipt,
};
use demi_protocol::daemon::Disposition;
use demi_protocol::delivery::{BridgeClaimKind, TurnStatus, WaitResult};
use demi_protocol::ids::RequestId;

struct Peer(BufReader<UnixStream>);
impl Peer {
    async fn new(d: &Arc<Daemon>, kind: &str, agent: Option<&AgentId>) -> Self {
        let (server, client) = UnixStream::pair().unwrap();
        tokio::spawn(connection(d.clone(), server));
        let mut peer = Self(BufReader::new(client));
        let response = peer
            .call(
                rpc_method::HELLO,
                json!({"client":kind,"protocolVersion":PROTOCOL_VERSION,"agentId":agent}),
            )
            .await;
        assert!(response.error.is_none(), "{:?}", response.error);
        if agent.is_none() {
            assert!(
                response.result.unwrap()["capabilities"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(authority::AUTHORITY_CAPABILITY))
            );
        }
        peer
    }
    async fn write(&mut self, method: &str, params: Value) {
        let mut data =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
                .unwrap();
        data.push(b'\n');
        self.0.get_mut().write_all(&data).await.unwrap();
    }
    async fn call(&mut self, method: &str, params: Value) -> RpcResponse {
        self.write(method, params).await;
        self.read().await
    }
    async fn read<T: DeserializeOwned>(&mut self) -> T {
        let mut line = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.0.read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        serde_json::from_str(&line).unwrap()
    }
    async fn result<T: DeserializeOwned>(&mut self, method: &str, params: Value) -> T {
        let out = self.call(method, params).await;
        assert!(out.error.is_none(), "{method}: {:?}", out.error);
        serde_json::from_value(out.result.unwrap_or(Value::Null)).unwrap()
    }
    async fn refusal(&mut self, method: &str, params: Value) {
        let e = self.call(method, params).await.error.unwrap();
        assert_eq!(e.no_effect(), Some(NoEffect::Refused), "{method}: {e:?}");
    }
}

#[tokio::test]
async fn dormant_owner_recovery_is_exact_non_replaying_and_separate_from_live_dequeue() {
    use crate::admission::Prompt;
    use crate::daemon::test_support::{daemon, lightweight_opening};
    use demi_protocol::daemon::{InterruptResult, SendMode};

    let (tmp, d) = scratch_daemon();
    let (lead, _) = lightweight_opening(&d, "planning", "first opening");
    let id = lead.id;
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut bound = Peer::new(&d, "bridge", Some(&id)).await;
    let target = json!({"id":id});
    let _: Value = owner
        .result(rpc_method::AGENTS_STOP, json!({"id":id,"mode":"park"}))
        .await;
    let parked: AgentDetail = owner.result(rpc_method::AGENTS_GET, target.clone()).await;
    assert_eq!(parked.row.held, 1);
    let batch = parked.row.held_recovery.unwrap();
    let unowned_view: AgentDetail = bound.result(rpc_method::AGENTS_GET, target.clone()).await;
    assert!(unowned_view.row.held_recovery.is_none());
    let request = |batch: &str, revision| json!({"id":id,"authority":{"leadId":id,"revision":revision},"expectedHeldRecovery":batch});
    bound
        .refusal(rpc_method::PROJECT_RECOVER_HELD, request(&batch, 1))
        .await;
    owner
        .refusal(rpc_method::PROJECT_RECOVER_HELD, request(&batch, 0))
        .await;
    assert!(
        owner
            .call(rpc_method::AGENTS_DEQUEUE, target.clone())
            .await
            .error
            .is_some()
    );
    assert_eq!(d.reg.held_prompts(&id).unwrap()[0].text, "first opening");

    // An old dormant action can't clear live input, even with a matching
    // batch. The writer fence also wins when the public row looks dormant.
    d.reg.set_lifecycle(&id, &Lifecycle::Running).unwrap();
    owner
        .refusal(rpc_method::PROJECT_RECOVER_HELD, request(&batch, 1))
        .await;
    d.reg
        .set_lifecycle(&id, &Lifecycle::Parked { auto: None })
        .unwrap();
    let dir = d.cfg.paths.agent_dir(&id);
    crate::util::private_dirs(&dir).unwrap();
    let lock = crate::writer::try_lock(&dir).unwrap();
    crate::writer::arm(&lock, &dir, "headless-1").unwrap();
    drop(lock);
    owner
        .refusal(rpc_method::PROJECT_RECOVER_HELD, request(&batch, 1))
        .await;
    let lock = crate::writer::try_lock(&dir).unwrap();
    crate::writer::resolve(&lock, &dir, "headless-1", crate::writer::Proof::NoSpawn).unwrap();
    drop(lock);

    let prompt = |text: &str, origin| Prompt {
        text: text.into(),
        mode: SendMode::Auto,
        origin,
    };
    d.reg
        .set_held_prompts(&id, &[prompt("same count, different batch", Origin::Human)])
        .unwrap();
    owner
        .refusal(rpc_method::PROJECT_RECOVER_HELD, request(&batch, 1))
        .await;
    d.reg
        .set_held_prompts(
            &id,
            &[
                prompt("  verbatim owner\n", Origin::Human),
                prompt("keep other held mail", Origin::Director),
            ],
        )
        .unwrap();
    let parked: AgentDetail = owner.result(rpc_method::AGENTS_GET, target).await;
    let token = parked.row.held_recovery.unwrap();
    let now = request(&token, 1);
    let absent: Option<InterruptResult> = owner
        .result(rpc_method::PROJECT_RECOVER_HELD_STATUS, now.clone())
        .await;
    assert!(absent.is_none());
    assert_eq!(d.reg.held_prompts(&id).unwrap().len(), 2);
    // Send an admitted action, wait for the durable commit, then lose its
    // reply deliberately. The reconnect status check cannot mutate anything.
    owner
        .write(rpc_method::PROJECT_RECOVER_HELD, now.clone())
        .await;
    let exact = serde_json::from_value(now.clone()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while d.reg.held_recovery_status(&exact).unwrap().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(owner);
    let reloaded = daemon(tmp.path());
    let mut owner = Peer::new(&reloaded, "tui", None).await;
    let mut bound = Peer::new(&reloaded, "bridge", Some(&id)).await;
    let detail: Value = owner.result(rpc_method::AGENTS_GET, json!({"id":id})).await;
    assert_eq!(detail["row"]["lastHeldRecovery"], now);
    let agent_detail: Value = bound.result(rpc_method::AGENTS_GET, json!({"id":id})).await;
    assert!(agent_detail["row"].get("lastHeldRecovery").is_none());
    bound
        .refusal(rpc_method::PROJECT_RECOVER_HELD_STATUS, now.clone())
        .await;
    let absent: Option<InterruptResult> = owner
        .result(rpc_method::PROJECT_RECOVER_HELD_STATUS, request(&token, 0))
        .await;
    assert!(absent.is_none());
    let absent: Option<InterruptResult> = owner
        .result(rpc_method::PROJECT_RECOVER_HELD_STATUS, request(&batch, 1))
        .await;
    assert!(absent.is_none());
    for _ in 0..2 {
        let result: Option<InterruptResult> = owner
            .result(rpc_method::PROJECT_RECOVER_HELD_STATUS, now.clone())
            .await;
        assert_eq!(result.unwrap().cleared, ["  verbatim owner\n"]);
    }
    owner.refusal(rpc_method::PROJECT_RECOVER_HELD, now).await;
    let held = d.reg.held_prompts(&id).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].text, "keep other held mail");
    assert_eq!(held[0].origin, Origin::Director);
    assert!(d.reg.latest_launch(&id).unwrap().is_none());
    assert!(d.reg.queue().unwrap().is_empty());
}

struct Tree {
    root: AgentRecord,
    lead: AgentRecord,
    worker: AgentRecord,
    sibling: AgentRecord,
}
fn tree(d: &Daemon) -> Tree {
    let root = director_record("root".into());
    let child = |name, parent: &AgentRecord| {
        let mut a = record(AgentId::from(name));
        a.parent_id = Some(parent.id.clone());
        a.spec.parent_id = a.parent_id.clone();
        a.depth = parent.depth + 1;
        a
    };
    let lead = child("lead", &root);
    let worker = child("child", &lead);
    let sibling = child("other", &root);
    for a in [&root, &lead, &worker, &sibling] {
        d.reg.insert_agent(a).unwrap();
    }
    Tree {
        root,
        lead,
        worker,
        sibling,
    }
}
impl Tree {
    fn take(&self, revision: u64, req: Option<&RequestId>) -> TakeParams {
        TakeParams {
            lead_id: self.lead.id.clone(),
            director_id: self.root.id.clone(),
            expected_revision: revision,
            operation_id: crate::util::ulid(),
            expected_open_request_id: req.cloned(),
        }
    }
    fn handback(&self, revision: u64, req: Option<&RequestId>) -> HandbackParams {
        HandbackParams {
            lead_id: self.lead.id.clone(),
            director_id: self.root.id.clone(),
            expected_revision: revision,
            operation_id: crate::util::ulid(),
            expected_outcome_id: req.cloned(),
            note: "Continue at noon (no release).".into(),
        }
    }
    fn fence(&self, revision: u64) -> Value {
        json!({"leadId":self.lead.id,"revision":revision})
    }
}

#[tokio::test]
async fn take_handback_and_authority_are_owner_only_with_idempotent_exact_receipts() {
    let (tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let mut input = t.take(0, None);
    root.refusal(rpc_method::PROJECT_TAKE, json!(input)).await;
    root.refusal(rpc_method::PROJECT_AUTHORITY, json!({"leadId": t.lead.id}))
        .await;
    let row: AgentDetail = owner
        .result(rpc_method::AGENTS_GET, json!({"id":t.worker.id}))
        .await;
    assert_eq!(row.row.project_authority.unwrap().revision, 0);
    owner
        .refusal(
            rpc_method::AGENTS_SEND,
            json!({"id":t.worker.id,"text":"look is not ownership","authority":t.fence(0)}),
        )
        .await;
    // Identical names, untrusted IDs, or deeper worker rows do not prove the lead edge.
    let mut wrong_target = input.clone();
    wrong_target.lead_id = t.worker.id.clone();
    owner
        .refusal(rpc_method::PROJECT_TAKE, json!(wrong_target))
        .await;
    let taken: TransferReceipt = owner.result(rpc_method::PROJECT_TAKE, json!(input)).await;
    let same: TransferReceipt = owner.result(rpc_method::PROJECT_TAKE, json!(input)).await;
    assert_eq!(taken, same);
    assert_eq!(taken.authority.revision, 1);
    input.expected_revision = 1;
    owner.refusal(rpc_method::PROJECT_TAKE, json!(input)).await;
    let stale: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    assert!(matches!(
        stale.disposition,
        TransferDisposition::Refused { .. }
    ));
    let latest: ProjectAuthorityResult = owner
        .result(rpc_method::PROJECT_AUTHORITY, json!({"leadId":t.lead.id}))
        .await;
    assert_eq!(
        latest.authority.as_ref().unwrap().handler,
        ProjectHandler::Owner
    );
    assert_eq!(latest.receipt, Some(taken.clone()));
    let missing: ProjectAuthorityResult = owner
        .result(
            rpc_method::PROJECT_AUTHORITY,
            json!({"leadId":t.lead.id,"operationId":crate::util::ulid()}),
        )
        .await;
    assert!(missing.receipt.is_none());

    // Query a fresh registry and a fresh socket against the same durable hold.
    drop(owner);
    drop(root);
    let restarted = crate::daemon::test_support::daemon(tmp.path());
    let mut owner = Peer::new(&restarted, "tui", None).await;
    let q: ProjectAuthorityResult = owner
        .result(
            rpc_method::PROJECT_AUTHORITY,
            json!({"leadId":t.lead.id,"operationId":taken.operation_id}),
        )
        .await;
    assert_eq!(q.authority, Some(taken.authority.clone()));
    assert_eq!(q.receipt, Some(taken));
    owner
        .refusal(
            rpc_method::AGENTS_SEND,
            json!({"id":t.lead.id,"text":"stale","authority":t.fence(0)}),
        )
        .await;
    owner
        .refusal(
            rpc_method::AGENTS_SEND,
            json!({"id":t.lead.id,"text":"unfenced"}),
        )
        .await;
}

#[tokio::test]
async fn held_descendants_are_inaccessible_to_director_but_remain_connected_inside_the_branch() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let req = question("canonical", &t.worker.id, 20);
    d.reg.open_request(&req, 1).unwrap();
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let mut lead = Peer::new(&d, "mcp", Some(&t.lead.id)).await;
    let mut worker = Peer::new(&d, "mcp", Some(&t.worker.id)).await;
    let answered = json!({"kind":"elicitation","response":{"action":"decline"}});
    let taken: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, Some(&req.id))))
        .await;
    assert_eq!(taken.disposition, TransferDisposition::Applied);
    for (method, p) in [
        (rpc_method::AGENTS_GET, json!({"id":t.worker.id})),
        (
            rpc_method::AGENTS_RESULT,
            json!({"id":t.lead.id,"full":true}),
        ),
        (rpc_method::TRANSCRIPT_GET, json!({"id":t.worker.id})),
        (
            rpc_method::AGENTS_SEND,
            json!({"id":t.lead.id,"text":"do not deliver"}),
        ),
        (
            rpc_method::AGENTS_STOP,
            json!({"id":t.worker.id,"mode":"park"}),
        ),
        (rpc_method::AGENTS_RESUME, json!({"id":t.lead.id})),
        (rpc_method::AGENTS_REMOVE, json!({"id":t.worker.id})),
        (rpc_method::ATTACH_BEGIN, json!({"id":t.lead.id})),
        (
            rpc_method::REQUESTS_RESPOND,
            json!({"requestId":req.id,"response":answered}),
        ),
        (
            rpc_method::AGENTS_WAIT,
            json!({"ids":[t.worker.id],"timeoutMs":0}),
        ),
    ] {
        root.refusal(method, p).await;
    }
    lead.refusal(
        rpc_method::AGENTS_SEND,
        json!({"id":t.root.id,"text":"outside branch"}),
    )
    .await;
    let root_list: Vec<demi_protocol::agent::AgentRow> =
        root.result(rpc_method::AGENTS_LIST, json!({})).await;
    assert_eq!(root_list.len(), 2);
    assert!(root_list.iter().any(|row| row.id == t.sibling.id));
    let open: Vec<demi_protocol::interaction::InteractionRequest> =
        root.result(rpc_method::REQUESTS_LIST, json!({})).await;
    assert!(open.is_empty());
    let open: Vec<demi_protocol::interaction::InteractionRequest> =
        lead.result(rpc_method::REQUESTS_LIST, json!({})).await;
    assert_eq!(open, vec![req.clone()]);
    owner
        .refusal(
            rpc_method::AGENTS_SEND,
            json!({"id":t.lead.id,"text":"not until branch decision","authority":t.fence(1)}),
        )
        .await;
    let parent: AgentDetail = worker
        .result(rpc_method::AGENTS_GET, json!({"id":t.lead.id}))
        .await;
    assert_eq!(parent.row.id, t.lead.id);
    let refused: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert!(
        matches!(refused.disposition,TransferDisposition::Refused{ ref reason } if reason.contains("pending owner decisions"))
    );
    d.reg.claim_request_answer(&req.id).unwrap();
    let refused: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert!(
        matches!(refused.disposition,TransferDisposition::Refused{ ref reason } if reason.contains("pending owner decisions"))
    );
    d.reg.finish_request_answer(&req.id, false).unwrap();
    owner
        .refusal(
            rpc_method::REQUESTS_RESPOND,
            json!({"requestId":req.id,"response":answered,"authority":t.fence(0)}),
        )
        .await;
    owner
        .refusal(
            rpc_method::REQUESTS_RESPOND,
            json!({"requestId":req.id,"response":answered}),
        )
        .await;
}

#[tokio::test]
async fn admitted_director_send_outlives_socket_loss_and_drains_before_take() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut initial = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let mut other_socket = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut h = crate::agent::start(d.clone(), t.lead.id.clone(), crate::agent::Boot::Dormant);
    let (tx, mut rx) = mpsc::unbounded_channel();
    h.tx = tx;
    install_handle(&d, t.lead.id.clone(), h);
    initial
        .write(
            rpc_method::AGENTS_SEND,
            json!({"id":t.lead.id,"text":"already admitted"}),
        )
        .await;
    let Cmd::Rpc { command, .. } = rx.recv().await.unwrap() else {
        panic!("missing actor admission")
    };
    let Cmd::Send { reply, .. } = *command else {
        panic!("missing actor send")
    };
    drop(initial);
    let op = t.take(0, None);
    let attempt = tokio::spawn(async move {
        owner
            .result::<TransferReceipt>(rpc_method::PROJECT_TAKE, json!(op))
            .await
    });
    // The switch closes new admissions but the old permit survives EOF.
    for _ in 0..25 {
        if !d
            .reg
            .coordination
            .can_read(&d.reg, Some(&t.root.id), &t.lead.id)
            .unwrap()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!attempt.is_finished());
    other_socket
        .refusal(
            rpc_method::AGENTS_SEND,
            json!({"id":t.lead.id,"text":"too late"}),
        )
        .await;
    let other: AgentDetail = other_socket
        .result(rpc_method::AGENTS_GET, json!({"id":t.sibling.id}))
        .await;
    assert_eq!(other.row.id, t.sibling.id);
    assert!(rx.try_recv().is_err());
    reply.send(Ok(Disposition::Sent)).unwrap();
    assert_eq!(
        attempt.await.unwrap().disposition,
        TransferDisposition::Applied
    );
}

#[tokio::test]
async fn request_bound_take_loses_to_answer_once_and_handback_checks_confirmed_outcome() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let q = question("first", &t.lead.id, 1);
    d.reg.open_request(&q, 1).unwrap();
    d.reg.claim_request_answer(&q.id).unwrap();
    d.reg.finish_request_answer(&q.id, true).unwrap();
    let stale: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, Some(&q.id))))
        .await;
    assert!(
        matches!(stale.disposition,TransferDisposition::Refused{ ref reason } if reason.contains("no longer open"))
    );
    assert_eq!(stale.authority.handler, ProjectHandler::Director);
    let next = question("direct", &t.lead.id, 2);
    d.reg.open_request(&next, 1).unwrap();
    let taken: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, Some(&next.id))))
        .await;
    assert_eq!(taken.disposition, TransferDisposition::Applied);
    d.reg.claim_request_answer(&next.id).unwrap();
    let outcome = ConfirmedOutcome {
        request_id: next.id.clone(),
        agent_id: t.lead.id.clone(),
        text: "Keep both <owner>headers</owner>.".into(),
    };
    d.reg
        .finish_request_answer_with_outcome(&next.id, true, Some(&outcome))
        .unwrap();
    let current: ProjectAuthorityResult = owner
        .result(rpc_method::PROJECT_AUTHORITY, json!({"leadId":t.lead.id}))
        .await;
    assert_eq!(current.confirmed_outcome, Some(outcome));
    let stale: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert!(
        matches!(stale.disposition,TransferDisposition::Refused{ref reason} if reason.contains("confirmed decision changed"))
    );
    let returned: TransferReceipt = owner
        .result(
            rpc_method::PROJECT_HANDBACK,
            json!(t.handback(1, Some(&next.id))),
        )
        .await;
    assert_eq!(returned.disposition, TransferDisposition::Applied);
    assert_eq!(returned.authority.revision, 2);
    assert_eq!(returned.note_status, Some(ReturnNoteStatus::Queued));
}

#[tokio::test]
async fn direct_results_are_never_replayed_to_the_director_and_return_note_is_one_shot() {
    use crate::delivery::tests::{attach_parent, pump_once};
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    attach_parent(&d, &t.root);
    let (_bridge, mut root_rx, _) = crate::delivery::bridge(d.clone(), t.root.id.clone());
    attach_parent(&d, &t.lead);
    let (_lead_bridge, mut lead_rx, _) = crate::delivery::bridge(d.clone(), t.lead.id.clone());
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let previous = t.take(0, None);
    // The release of the lead's own attach is independent of branch authority.
    // Seed no live lead lease at Take/Handback, but use it to test intra-branch push.
    let mut lease = d.reg.lease(&t.lead.id).unwrap().unwrap();
    lease.status.state = demi_protocol::attach::LeaseState::Completed;
    d.reg.save_lease(&t.lead.id, &lease).unwrap();
    settle(
        &d.reg,
        &t.lead,
        1,
        TurnStatus::Done,
        "before take, not yet routed",
    );
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(previous))
        .await;
    lease.status.state = demi_protocol::attach::LeaseState::Attached;
    d.reg.save_lease(&t.lead.id, &lease).unwrap();
    settle(&d.reg, &t.lead, 2, TurnStatus::Done, "private lead answer");
    let direct: WaitResult = owner
        .result(
            rpc_method::AGENTS_WAIT,
            json!({"timeoutMs":0,"ids":[t.lead.id]}),
        )
        .await;
    assert_eq!(direct.deliveries.len(), 1);
    assert_eq!(direct.deliveries[0].text, "private lead answer");
    assert!(direct.deliveries[0].parent_id.is_none());
    settle(&d.reg, &t.worker, 3, TurnStatus::Done, "inside result");
    settle(&d.reg, &t.sibling, 4, TurnStatus::Done, "unrelated result");
    pump_once(&d);
    let mut internal = lead_rx.try_recv().unwrap();
    let claim = internal.admit(&d, "a".into()).unwrap().unwrap();
    assert!(claim.text.contains("inside result"));
    internal.accept();
    let mut unrelated = root_rx.try_recv().unwrap();
    let claim = unrelated.admit(&d, "b".into()).unwrap().unwrap();
    assert!(claim.text.contains("unrelated result"));
    unrelated.accept();
    assert!(root_rx.try_recv().is_err());
    // Leave both a lead and a child's result pending over handback.
    settle(
        &d.reg,
        &t.worker,
        5,
        TurnStatus::Done,
        "internal result remains private",
    );
    settle(
        &d.reg,
        &t.lead,
        6,
        TurnStatus::Done,
        "private lead answer remains pending",
    );
    lease.status.state = demi_protocol::attach::LeaseState::Completed;
    d.reg.save_lease(&t.lead.id, &lease).unwrap();
    let p = t.handback(1, None);
    let txn: TransferReceipt = owner.result(rpc_method::PROJECT_HANDBACK, json!(p)).await;
    assert_eq!(txn.note_status, Some(ReturnNoteStatus::Queued));
    let wait: WaitResult = root
        .result(rpc_method::AGENTS_WAIT, json!({"timeoutMs":0}))
        .await;
    assert!(wait.deliveries.is_empty());
    let empty: Option<demi_protocol::delivery::AgentResult> = root
        .result(
            rpc_method::AGENTS_RESULT,
            json!({"id":t.lead.id,"full":true}),
        )
        .await;
    assert!(empty.is_none());
    pump_once(&d);
    let mut note = root_rx.try_recv().unwrap();
    let claim = note.admit(&d, "c".into()).unwrap().unwrap();
    assert_eq!(claim.kind, BridgeClaimKind::Handback);
    assert!(claim.text.contains("Continue at noon"));
    for private in [
        "before take",
        "private lead answer",
        "inside result",
        "internal result remains private",
    ] {
        assert!(!claim.text.contains(private));
    }
    note.accept();
    pump_once(&d);
    assert!(root_rx.try_recv().is_err());
    let pending: WaitResult = owner
        .result(
            rpc_method::AGENTS_WAIT,
            json!({"timeoutMs":0,"ids":[t.lead.id]}),
        )
        .await;
    assert_eq!(
        pending.deliveries.len(),
        1,
        "no replay or loss over handback"
    );
    assert_eq!(
        pending.deliveries[0].text,
        "private lead answer remains pending"
    );
    assert!(pending.deliveries[0].parent_id.is_none());
    let latest: ProjectAuthorityResult = owner
        .result(rpc_method::PROJECT_AUTHORITY, json!({"leadId":t.lead.id}))
        .await;
    assert_eq!(
        latest.receipt.unwrap().note_status,
        Some(ReturnNoteStatus::Acknowledged)
    );
    let duplicate: TransferReceipt = owner.result(rpc_method::PROJECT_HANDBACK, json!(p)).await;
    assert_eq!(duplicate.note_status, Some(ReturnNoteStatus::Acknowledged));
}

#[tokio::test]
async fn handback_refuses_held_queued_and_consumed_descendant_input_until_settlement() {
    use crate::admission::Prompt;
    use demi_adapters::driver::Settlement;
    use demi_protocol::agent::RunStatus;
    use demi_protocol::delivery::AgentResult;
    use demi_protocol::event::{AgentEvent, QueuedMessage};
    use demi_protocol::ids::Timestamp;

    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let take: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    assert_eq!(take.authority.handler, ProjectHandler::Owner);
    let (h, mut commands) = crate::agent::Handle::stub_live_writer();
    install_handle(&d, t.worker.id.clone(), h);
    d.reg
        .set_lifecycle(&t.worker.id, &Lifecycle::Running)
        .unwrap();

    let text = "owner's descendant-only prompt";
    owner
        .write(
            rpc_method::AGENTS_SEND,
            json!({"id":t.worker.id,"text":text,"authority":t.fence(1)}),
        )
        .await;
    let Cmd::Rpc { command, .. } = commands.recv().await.unwrap() else {
        panic!("missing actor admission")
    };
    let Cmd::Send {
        text: sent,
        mode,
        origin,
        reply,
    } = *command
    else {
        panic!("missing owner send")
    };
    assert_eq!(sent, text);
    assert_eq!(origin, Origin::Human);
    // Model the actor holding the input during compaction, then passing it
    // into Pi's queue and Pi consuming it. Handback runs after Send's permit
    // is released, without a separate active lead or open request to stop it.
    d.reg
        .set_held_prompts(
            &t.worker.id,
            &[Prompt {
                text: sent,
                mode,
                origin,
            }],
        )
        .unwrap();
    reply.send(Ok(Disposition::Sent)).unwrap();
    assert!(owner.read::<RpcResponse>().await.error.is_none());
    let check = async |owner: &mut Peer, op: &HandbackParams, expected: &str| {
        let refusal: TransferReceipt = owner.result(rpc_method::PROJECT_HANDBACK, json!(op)).await;
        assert!(
            matches!(&refusal.disposition, TransferDisposition::Refused { reason } if reason.contains(expected)),
            "expected {expected}, got {:?}",
            refusal.disposition
        );
        assert_eq!(refusal.authority, take.authority);
        assert_eq!(refusal.note_status, None);
        assert!(d.reg.queued_returns().unwrap().is_empty());
    };
    check(&mut owner, &t.handback(1, None), "held branch input").await;
    d.reg.set_held_prompts(&t.worker.id, &[]).unwrap();
    d.reg.apply_live_event(
        &t.worker.id,
        &AgentEvent::Queue(vec![QueuedMessage {
            text: text.into(),
            follow_up: true,
            origin: Some(Origin::Human),
        }]),
    );
    check(&mut owner, &t.handback(1, None), "queued in a writer").await;
    d.reg
        .apply_live_event(&t.worker.id, &AgentEvent::Queue(vec![]));
    d.reg.set_status(&t.worker.id, RunStatus::Thinking).unwrap();
    let active_attempt = t.handback(1, None);
    check(&mut owner, &active_attempt, "branch's live turns").await;

    d.reg
        .settle(
            &t.worker,
            1,
            1,
            Timestamp(1),
            Settlement {
                source_message_id: None,
                status: TurnStatus::Done,
                text: "descendant-only answer".into(),
                error: None,
                usage: None,
            },
            Some(text.into()),
        )
        .unwrap();
    d.reg.set_status(&t.worker.id, RunStatus::Idle).unwrap();
    let refused_again: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(active_attempt))
        .await;
    assert!(matches!(
        refused_again.disposition,
        TransferDisposition::Refused { .. }
    ));
    let returned: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert_eq!(returned.disposition, TransferDisposition::Applied);
    assert_eq!(returned.authority.revision, 2);
    assert!(
        commands.try_recv().is_err(),
        "handback must not replay the prompt"
    );

    let result_params = json!({"id":t.worker.id,"full":true});
    let visible_to_root: Option<AgentResult> = root
        .result(rpc_method::AGENTS_RESULT, result_params.clone())
        .await;
    assert!(visible_to_root.is_none());
    let wait: WaitResult = root
        .result(
            rpc_method::AGENTS_WAIT,
            json!({"timeoutMs":0,"ids":[t.worker.id]}),
        )
        .await;
    assert!(wait.deliveries.is_empty());
    let visible_to_owner: AgentResult =
        owner.result(rpc_method::AGENTS_RESULT, result_params).await;
    assert_eq!(visible_to_owner.text, "descendant-only answer");
    assert_eq!(visible_to_owner.owner_prompt.as_deref(), Some(text));
}

#[tokio::test]
async fn director_wait_suppresses_only_results_it_can_claim_after_handback() {
    use crate::delivery::tests::{attach_parent, pump_once};
    use demi_protocol::delivery::WaitParams;

    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    attach_parent(&d, &t.root);
    let (_root_bridge, mut root_rx, _) = crate::delivery::bridge(d.clone(), t.root.id.clone());
    let mut owner = Peer::new(&d, "tui", None).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    settle(
        &d.reg,
        &t.worker,
        1,
        TurnStatus::Done,
        "private branch result",
    );
    let returned: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert_eq!(returned.disposition, TransferDisposition::Applied);
    attach_parent(&d, &t.lead);
    let (_bridge, mut lead_rx, _) = crate::delivery::bridge(d.clone(), t.lead.id.clone());
    let wait = crate::delivery::wait(
        d.clone(),
        Some(t.root.id.clone()),
        WaitParams {
            ids: Some(vec![t.worker.id.clone()]),
            timeout_ms: Some(5_000),
        },
    );
    tokio::pin!(wait);
    // Register a fresh current-revision wait without allowing it to claim the
    // exact public result below before the push pump has considered both.
    tokio::select! {
        biased;
        result = &mut wait => panic!("private result unexpectedly resolved the wait: {:?}", result.unwrap().deliveries()),
        _ = std::future::ready(()) => {}
    }
    assert!(d.deliveries.waiting(&t.root.id));
    settle(
        &d.reg,
        &t.worker,
        2,
        TurnStatus::Done,
        "ordinary delegated result",
    );
    pump_once(&d);
    let mut batch = lead_rx
        .try_recv()
        .expect("director wait must not stall private in-branch mail");
    let claim = batch.admit(&d, "inside".into()).unwrap().unwrap();
    assert_eq!(claim.kind, BridgeClaimKind::Deliveries);
    assert!(claim.text.contains("private branch result"));
    assert!(!claim.text.contains("ordinary delegated result"));
    batch.accept();
    let mut note = root_rx.try_recv().unwrap();
    let claim = note.admit(&d, "return".into()).unwrap().unwrap();
    assert_eq!(claim.kind, BridgeClaimKind::Handback);
    assert!(!claim.text.contains("private branch result"));
    note.accept();
    let claimed = wait.await.unwrap();
    assert_eq!(claimed.deliveries().len(), 1);
    assert_eq!(claimed.deliveries()[0].text, "ordinary delegated result");
    claimed.commit().unwrap();
    settle(
        &d.reg,
        &t.worker,
        3,
        TurnStatus::Done,
        "routine same-branch push",
    );
    pump_once(&d);
    let mut batch = lead_rx.try_recv().unwrap();
    let claim = batch.admit(&d, "routine".into()).unwrap().unwrap();
    assert_eq!(claim.kind, BridgeClaimKind::Deliveries);
    assert!(claim.text.contains("routine same-branch push"));
    assert!(!claim.text.contains("private branch result"));
    assert!(!claim.text.contains("ordinary delegated result"));
    batch.accept();
    assert!(
        root_rx.try_recv().is_err(),
        "no result crosses with the note"
    );
}

#[tokio::test]
async fn dormant_return_can_be_superseded_before_attempt_and_restart_never_reoffers() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    let first: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert_eq!(first.note_status, Some(ReturnNoteStatus::Queued));
    let superseding: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(2, None)))
        .await;
    assert_eq!(superseding.disposition, TransferDisposition::Applied);
    let old: ProjectAuthorityResult = owner
        .result(
            rpc_method::PROJECT_AUTHORITY,
            json!({"leadId":t.lead.id,"operationId":first.operation_id}),
        )
        .await;
    assert_eq!(
        old.receipt.unwrap().note_status,
        Some(ReturnNoteStatus::Unconfirmed)
    );
    let second: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(3, None)))
        .await;
    let note = d.reg.queued_returns().unwrap().pop().unwrap();
    assert!(d.reg.begin_return_note(&note).unwrap());
    assert!(d.reg.queued_returns().unwrap().is_empty());
    d.reg.reconcile_return_notes().unwrap();
    let old: ProjectAuthorityResult = owner
        .result(
            rpc_method::PROJECT_AUTHORITY,
            json!({"leadId":t.lead.id,"operationId":second.operation_id}),
        )
        .await;
    assert_eq!(
        old.receipt.unwrap().note_status,
        Some(ReturnNoteStatus::Unconfirmed)
    );
    assert!(!d.reg.begin_return_note(&note).unwrap());
}

#[tokio::test]
async fn interrupted_historical_turn_does_not_force_a_resume_to_hand_back() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    for member in [&t.lead, &t.worker] {
        d.reg
            .set_lifecycle(&member.id, &Lifecycle::Interrupted { reason: None })
            .unwrap();
        d.reg
            .set_status(&member.id, demi_protocol::agent::RunStatus::WaitingInput)
            .unwrap();
    }
    let returned: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert_eq!(returned.disposition, TransferDisposition::Applied);
    assert!(d.existing_handle(&t.lead.id).is_none());
    assert!(d.existing_handle(&t.worker.id).is_none());
}

#[tokio::test]
async fn legacy_bridge_never_attempts_unknown_coordination_claim() {
    use crate::delivery::tests::{attach_parent, pump_once};
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    attach_parent(&d, &t.root);
    let (_legacy, mut rx, _) =
        crate::delivery::register_bridge(d.clone(), t.root.id.clone(), false);
    let returned: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    settle(
        &d.reg,
        &t.sibling,
        1,
        TurnStatus::Done,
        "legacy supports routine mail",
    );
    pump_once(&d);
    let mut batch = rx.try_recv().unwrap();
    let claim = batch.admit(&d, "x".into()).unwrap().unwrap();
    assert_eq!(claim.kind, BridgeClaimKind::Deliveries);
    batch.accept();
    assert!(rx.try_recv().is_err());
    assert_eq!(d.reg.queued_returns().unwrap().len(), 1);
    let again: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(2, None)))
        .await;
    assert_eq!(again.disposition, TransferDisposition::Applied);
    let latest: ProjectAuthorityResult = owner
        .result(
            rpc_method::PROJECT_AUTHORITY,
            json!({"leadId":t.lead.id,"operationId":returned.operation_id}),
        )
        .await;
    assert_eq!(
        latest.receipt.unwrap().note_status,
        Some(ReturnNoteStatus::Unconfirmed)
    );
}

#[tokio::test]
async fn descendant_capacity_staging_and_exit_drain_fence_handback() {
    use crate::admission::{LaunchIntent, Prompt};
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    let mut h = crate::agent::start(d.clone(), t.worker.id.clone(), crate::agent::Boot::Dormant);
    let (tx, mut rx) = mpsc::unbounded_channel();
    h.tx = tx;
    install_handle(&d, t.worker.id.clone(), h);
    let intent = LaunchIntent {
        prompt: Some(Prompt {
            text: "already queued owner input".into(),
            mode: demi_protocol::daemon::SendMode::FollowUp,
            origin: Origin::Human,
        }),
        followups: vec![],
    };
    d.reg
        .schedule(&t.worker.id, None, Some(&intent), false)
        .unwrap();
    let queued: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert!(
        matches!(queued.disposition, TransferDisposition::Refused { reason } if reason.contains("queued for capacity"))
    );
    assert_eq!(queued.note_status, None);
    // The refusal releases the switch gate and kicks normal capacity admission.
    let Cmd::Admitted {
        intent,
        boundary: Some(boundary),
    } = rx.recv().await.unwrap()
    else {
        panic!("cross input lost its admission permit")
    };
    assert_eq!(intent.prompt.unwrap().text, "already queued owner input");
    assert!(d.reg.queue().unwrap().is_empty());
    // The staging permit must veto the transfer even with no queued intent
    // and before any live writer or status exists.
    d.reg
        .set_lifecycle(&t.worker.id, &Lifecycle::Parked { auto: None })
        .unwrap();
    let handback = t.handback(1, None);
    let pending = tokio::spawn(async move {
        owner
            .result::<TransferReceipt>(rpc_method::PROJECT_HANDBACK, json!(handback))
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    assert!(!pending.is_finished());
    assert_eq!(
        d.reg.authority(&t.lead.id).unwrap().unwrap().handler,
        ProjectHandler::Owner
    );
    // Reap has closed RPC and proved the writer gone, but its final
    // settlement can still be buffered until the actor finishes draining.
    d.reg
        .set_lifecycle(&t.worker.id, &Lifecycle::Running)
        .unwrap();
    drop(boundary);
    let draining = pending.await.unwrap();
    assert!(
        matches!(draining.disposition, TransferDisposition::Refused { reason } if reason.contains("still draining"))
    );
    assert_eq!(draining.note_status, None);
    assert_eq!(draining.authority.handler, ProjectHandler::Owner);
    let stopped = Lifecycle::Stopped(demi_protocol::agent::StopReason::User);
    d.reg.set_lifecycle(&t.worker.id, &stopped).unwrap();
    // An immediate relaunch may already have taken held input out of durable
    // storage (e.g. through a Send from the descendant's in-branch parent).
    d.reg.schedule(&t.worker.id, None, None, false).unwrap();
    let mut owner = Peer::new(&d, "tui", None).await;
    let starting: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert!(
        matches!(starting.disposition, TransferDisposition::Refused { reason } if reason.contains("still starting"))
    );
    d.reg.clear_admission(&t.worker.id, &stopped).unwrap();
    let returned: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK, json!(t.handback(1, None)))
        .await;
    assert_eq!(returned.disposition, TransferDisposition::Applied);
}

#[tokio::test]
async fn answer_once_routes_one_typed_decision_and_never_an_already_closed_question() {
    use crate::delivery::tests::{attach_parent, pump_once};
    use demi_protocol::interaction::{InteractionRequest, InteractionResponse};
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    attach_parent(&d, &t.root);
    let (_bridge, mut rx, _) = crate::delivery::bridge(d.clone(), t.root.id.clone());
    let request: InteractionRequest = serde_json::from_value(json!({"id":"once","agentId":t.lead.id,"createdAt":1,"nativeId":"once",
        "body":{"kind":"elicitation","request":{"mode":"form","sessionId":"p","message":"private request body",
            "requestedSchema":{"properties":{"answer":{"type":"string","enum":["<tag>Keep both</tag>","No"]}}}}}})).unwrap();
    d.reg.open_request(&request, 1).unwrap();
    pump_once(&d);
    let mut pending = rx.try_recv().unwrap(); // planned, not yet offered across the socket
    assert!(d.reg.claim_request_answer(&request.id).unwrap());
    let response: InteractionResponse = serde_json::from_value(json!({"kind":"elicitation","response":{"action":"accept","content":{"answer":"<tag>Keep both</tag>"}}})).unwrap();
    let outcome = confirmed_outcome(&request, &response).unwrap();
    assert_eq!(outcome.text, "<tag>Keep both</tag>");
    d.reg
        .finish_request_answer_with_outcome(&request.id, true, Some(&outcome))
        .unwrap();
    assert!(pending.admit(&d, "stale".into()).unwrap().is_none());
    // A second identical write receipt cannot enqueue another decision.
    d.reg
        .finish_request_answer_with_outcome(&request.id, true, Some(&outcome))
        .unwrap();
    drop(pending);
    tokio::time::sleep(std::time::Duration::from_millis(230)).await;
    pump_once(&d);
    let mut note = rx.try_recv().unwrap();
    let claim = note.admit(&d, "decision".into()).unwrap().unwrap();
    assert_eq!(claim.kind, BridgeClaimKind::OwnerDecision);
    assert!(claim.text.contains("&lt;tag&gt;Keep both&lt;/tag&gt;"));
    assert!(!claim.text.contains("private request body"));
    assert!(claim.text.contains("not a pending request"));
    note.accept();
    pump_once(&d);
    assert!(rx.try_recv().is_err());
    assert_eq!(
        d.reg.authority(&t.lead.id).unwrap().unwrap().handler,
        ProjectHandler::Director
    );

    let secret: InteractionResponse = serde_json::from_value(json!({"kind":"elicitation","response":{"action":"accept","content":{"answer":"secret API key"}}})).unwrap();
    assert!(
        !confirmed_outcome(&request, &secret)
            .unwrap()
            .text
            .contains("secret API key")
    );
}

#[tokio::test]
async fn headless_return_notes_carry_only_the_exact_coordination_source_and_original_prompt() {
    use crate::agent::{Cmd, DeliverySource, Handle};
    use crate::delivery::tests::pump_once;
    use demi_protocol::authority::ConfirmedOutcome;
    use demi_protocol::meta::{CoordinationNotice, CoordinationNoticeKind};

    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let (handle, mut rx) = Handle::stub_live_writer();
    install_handle(&d, t.root.id.clone(), handle);
    let mut owner = Peer::new(&d, "tui", None).await;
    let within = std::time::Duration::from_secs(5);
    for (kind, id) in [
        (CoordinationNoticeKind::AnsweredOnce, "once"),
        (CoordinationNoticeKind::Handback, "held"),
    ] {
        let handback = kind == CoordinationNoticeKind::Handback;
        if handback {
            let taken: TransferReceipt = owner
                .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
                .await;
            assert_eq!(taken.disposition, TransferDisposition::Applied);
        }
        let request = question(id, &t.worker.id, 1);
        d.reg.open_request(&request, 1).unwrap();
        assert!(d.reg.claim_request_answer(&request.id).unwrap());
        d.reg
            .finish_request_answer_with_outcome(
                &request.id,
                true,
                Some(&ConfirmedOutcome {
                    request_id: request.id.clone(),
                    agent_id: request.agent_id,
                    text: "Keep both & verify".into(),
                }),
            )
            .unwrap();
        if handback {
            let returned: TransferReceipt = owner
                .result(
                    rpc_method::PROJECT_HANDBACK,
                    json!(t.handback(1, Some(&request.id))),
                )
                .await;
            assert_eq!(returned.disposition, TransferDisposition::Applied);
        }
        let [original] = d.reg.queued_returns().unwrap().try_into().unwrap();
        let decision = format!(
            "<project-decision request=\"{id}\" agent=\"child\">Keep both &amp; verify</project-decision>"
        );
        assert!(original.text.contains(&decision));
        pump_once(&d);
        let Cmd::Deliver {
            text,
            requests,
            source: Some(DeliverySource::Coordination(notice)),
            reply,
        } = tokio::time::timeout(within, rx.recv())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("expected exactly one headless coordination note");
        };
        assert!(requests.is_empty());
        assert_eq!(text, original.text);
        assert_eq!(
            notice,
            CoordinationNotice {
                director_id: t.root.id.clone(),
                lead_id: t.lead.id.clone(),
                kind,
            }
        );
        reply.send(Ok(())).unwrap();
        tokio::time::timeout(within, async {
            while d.reg.lead_has_pending_note(&t.lead.id).unwrap() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    pump_once(&d);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn a_mixed_director_wait_keeps_the_unheld_sibling_and_never_claims_held_results() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let _: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    settle(&d.reg, &t.lead, 1, TurnStatus::Done, "owner only");
    settle(&d.reg, &t.sibling, 2, TurnStatus::Done, "untouched project");
    let wait: WaitResult = root
        .result(
            rpc_method::AGENTS_WAIT,
            json!({"timeoutMs":0,"ids":[t.sibling.id,t.lead.id]}),
        )
        .await;
    assert_eq!(wait.deliveries.len(), 1);
    assert_eq!(wait.deliveries[0].worker_id, t.sibling.id);
}

#[tokio::test]
async fn lost_bridge_receipt_keeps_exact_lease_fence_until_writer_returns() {
    use crate::delivery::tests::{attach_parent, pump_once};
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    attach_parent(&d, &t.root);
    let (_bridge, mut rx, _) = crate::delivery::bridge(d.clone(), t.root.id.clone());
    settle(
        &d.reg,
        &t.lead,
        1,
        TurnStatus::Done,
        "mail that may already be in attached Pi",
    );
    pump_once(&d);
    let mut batch = rx.try_recv().unwrap();
    assert!(
        batch
            .admit(&d, "lost-socket-token".into())
            .unwrap()
            .is_some()
    );
    drop(batch);
    let refused: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    assert!(
        matches!(refused.disposition,TransferDisposition::Refused{ ref reason } if reason.contains("bridge delivery is unconfirmed"))
    );
    let mut lease = d.reg.lease(&t.root.id).unwrap().unwrap();
    lease.status.state = demi_protocol::attach::LeaseState::Completed;
    d.reg.save_lease(&t.root.id, &lease).unwrap();
    let taken: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    assert_eq!(taken.disposition, TransferDisposition::Applied);
}

#[tokio::test]
async fn split_bridge_claims_ack_one_project_without_fencing_it_on_other_projects_loss() {
    use crate::delivery::tests::{attach_parent, pump_once};
    use demi_protocol::delivery::BridgeClaim;
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    attach_parent(&d, &t.root);
    let (server, client) = UnixStream::pair().unwrap();
    let connection = tokio::spawn(connection(d.clone(), server));
    let mut bridge = Peer(BufReader::new(client));
    let _: Value = bridge
        .result(
            rpc_method::HELLO,
            json!({"client":"bridge","protocolVersion":PROTOCOL_VERSION,"agentId":t.root.id}),
        )
        .await;
    let mut owner = Peer::new(&d, "tui", None).await;
    let request = question("open-in-lead", &t.lead.id, 1);
    d.reg.open_request(&request, 1).unwrap();
    settle(
        &d.reg,
        &t.sibling,
        1,
        TurnStatus::Done,
        "other-project-mail",
    );
    pump_once(&d);
    let mut claims = HashMap::new();
    for _ in 0..2 {
        let push: Value = bridge.read().await;
        assert_eq!(push["method"], notification::BRIDGE_CLAIM);
        let claim: BridgeClaim = serde_json::from_value(push["params"].clone()).unwrap();
        assert!(claims.insert(claim.token.clone(), claim).is_none());
    }
    let results = claims
        .values()
        .find(|c| c.kind == BridgeClaimKind::Deliveries)
        .unwrap();
    assert!(results.text.contains("other-project-mail"));
    assert!(!results.text.contains(&request.id.0));
    let requests = claims
        .values()
        .find(|c| c.kind == BridgeClaimKind::Requests)
        .unwrap();
    assert!(requests.text.contains(&request.id.0));
    assert!(!requests.text.contains("other-project-mail"));
    let _: Value = bridge
        .result(rpc_method::BRIDGE_ACK, json!({"token":requests.token}))
        .await;
    drop(bridge); // Only the result receipt is lost; the director lease stays active.
    tokio::time::timeout(std::time::Duration::from_secs(5), connection)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !d.reg
            .unresolved_bridge_offer(&t.lead.id, &t.root.id)
            .unwrap()
    );
    assert!(
        d.reg
            .unresolved_bridge_offer(&t.sibling.id, &t.root.id)
            .unwrap()
    );
    let taken: TransferReceipt = owner
        .result(
            rpc_method::PROJECT_TAKE,
            json!(t.take(0, Some(&request.id))),
        )
        .await;
    assert_eq!(taken.disposition, TransferDisposition::Applied);
    let mut take_sibling = t.take(0, None);
    take_sibling.lead_id = t.sibling.id;
    let refused: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(take_sibling))
        .await;
    assert!(
        matches!(refused.disposition, TransferDisposition::Refused { reason } if reason.contains("bridge delivery is unconfirmed"))
    );
}

#[tokio::test]
async fn closed_row_is_neither_rendered_nor_fenced_in_a_mixed_request_claim() {
    use crate::delivery::tests::{attach_parent, pump_once};
    use demi_protocol::interaction::CloseOutcome;
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    attach_parent(&d, &t.root);
    let (_bridge, mut rx, _) = crate::delivery::bridge(d.clone(), t.root.id.clone());
    let mut owner = Peer::new(&d, "tui", None).await;
    let closed = question("closes-before-offer", &t.lead.id, 1);
    let open = question("remains-open", &t.sibling.id, 2);
    d.reg.open_request(&closed, 1).unwrap();
    d.reg.open_request(&open, 1).unwrap();
    pump_once(&d);
    let mut batch = rx.try_recv().unwrap();
    d.reg
        .close_request(&closed.id, CloseOutcome::Cancelled)
        .unwrap();
    let claim = batch
        .admit(&d, "mixed-requests-token".into())
        .unwrap()
        .unwrap();
    assert_eq!(claim.kind, BridgeClaimKind::Requests);
    assert!(!claim.text.contains(&closed.id.0));
    assert!(claim.text.contains(&open.id.0));
    assert!(
        !d.reg
            .unresolved_bridge_offer(&t.lead.id, &t.root.id)
            .unwrap()
    );
    assert!(
        d.reg
            .unresolved_bridge_offer(&t.sibling.id, &t.root.id)
            .unwrap()
    );
    // Take works while the open sibling claim is still outstanding, not
    // merely after dropping both in-memory permits on disconnect.
    let taken: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    assert_eq!(taken.disposition, TransferDisposition::Applied);
    batch.accept();
    assert!(
        !d.reg
            .unresolved_bridge_offer(&t.sibling.id, &t.root.id)
            .unwrap()
    );
    assert!(d.reg.pending_request_routes().unwrap().is_empty());
}

#[tokio::test]
async fn isolated_dispatch_fences_its_effective_managed_source_before_pin_and_create() {
    use crate::registry::{WorkspaceRecord, WorkspaceState};
    use demi_protocol::daemon::SpawnResult;
    use demi_protocol::ids::WorkspaceId;
    use std::path::Path;
    use std::time::Duration;

    let (tmp, mut d) = scratch_daemon();
    let cfg = &mut Arc::get_mut(&mut d).unwrap().cfg;
    cfg.defaults.workspace = Some(crate::config::DefaultWorkspace::Isolated);
    cfg.limits = Arc::new(crate::config::LiveLimits::fixed(crate::config::Limits {
        max_running: std::num::NonZeroU32::new(1).unwrap(),
        ..crate::config::Limits::default()
    }));
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    cfg.jj.env = vec![
        ("HOME".into(), home.to_str().unwrap().into()),
        ("XDG_CONFIG_HOME".into(), home.to_str().unwrap().into()),
        ("JJ_CONFIG".into(), home.to_str().unwrap().into()),
        ("JJ_USER".into(), "Demi Fixture".into()),
        ("JJ_EMAIL".into(), "fixture@example.invalid".into()),
    ];
    let repo = tmp.path().canonicalize().unwrap().join("repo");
    let init = std::process::Command::new(&cfg.jj.program)
        .envs(cfg.jj.env.iter().map(|(k, v)| (k, v)))
        .args(["git", "init"])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let t = tree(&d);
    let fixture_workspace = |lead: &AgentRecord| {
        let id = WorkspaceId(lead.id.0.clone());
        let plan = crate::workspace::plan(&d.cfg.paths.workspaces(), &repo, &id.0, id.0.clone());
        let pin = d.cfg.jj.resolve(&repo, "@").unwrap();
        let colocated = d.cfg.jj.create_from(&plan, &repo, &pin).unwrap();
        d.reg
            .insert_workspace(&WorkspaceRecord {
                id: id.clone(),
                repo_root: repo.clone(),
                path: plan.path.clone(),
                jj_name: plan.name,
                base: "@".into(),
                base_commit: Some(pin),
                colocated: None,
                source_root: Some(repo.clone()),
                creator_id: Some(lead.id.clone()),
                project_lead_id: Some(lead.id.clone()),
                owned: false,
                state: WorkspaceState::Creating,
            })
            .unwrap();
        d.reg.set_workspace_created(&id, colocated).unwrap();
        // Exercise durable lineage: these fixture checkouts have no active
        // member and no agent row even reporting workspaceId.
        plan.path
    };
    let lead_path = fixture_workspace(&t.lead);
    let sibling_path = fixture_workspace(&t.sibling);
    let subdir = lead_path.join("nested");
    std::fs::create_dir(&subdir).unwrap();
    let alias = tmp.path().join("checkout-alias");
    std::os::unix::fs::symlink(&subdir, &alias).unwrap();
    let spec = |name: &str, cwd: &Path| json!({"name":name,"role":"worker","cwd":cwd,"workspace":{"kind":"isolated","base":"@"}});
    let mut capacity_blocker = record("capacity-blocker".into());
    capacity_blocker.lifecycle = Lifecycle::Starting;
    d.reg.insert_agent(&capacity_blocker).unwrap();
    let mut director = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let mut owner = Peer::new(&d, "tui", None).await;
    let head_before = d.cfg.jj.resolve(&lead_path, "@").unwrap();
    std::fs::write(subdir.join("before-take"), "only admitted pin can snapshot").unwrap();

    // Pause after the snapshot but before durable dispatch, without supplying
    // timing hooks to production code. The actual jj commit proves the stage.
    let cache_guard = d.cache_gate.lock().await;
    director
        .write(rpc_method::AGENTS_SPAWN, spec("before-take", &alias))
        .await;
    let pin = tokio::select! {
        result = director.read::<RpcResponse>() => panic!("dispatch finished before the admission gate: {result:?}"),
        pin = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let pin = d.cfg.jj.resolve(&lead_path, "@").unwrap();
                if pin != head_before {
                    break pin;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }) => pin.expect("dispatch did not snapshot its selected checkout"),
    };
    assert!(d.reg.queue().unwrap().is_empty());
    owner
        .write(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while d
            .reg
            .coordination
            .can_read(&d.reg, Some(&t.root.id), &t.lead.id)
            .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("Take did not reach the authority fence");
    assert_eq!(
        d.reg.authority(&t.lead.id).unwrap().unwrap().handler,
        ProjectHandler::Director
    );
    drop(cache_guard);
    let response: RpcResponse = director.read().await;
    assert!(response.error.is_none(), "{:?}", response.error);
    let spawned: SpawnResult = serde_json::from_value(response.result.unwrap()).unwrap();
    let response: RpcResponse = owner.read().await;
    assert!(response.error.is_none(), "{:?}", response.error);
    let taken: TransferReceipt = serde_json::from_value(response.result.unwrap()).unwrap();
    assert_eq!(taken.disposition, TransferDisposition::Applied);
    let planned = d
        .reg
        .workspace(
            &d.reg
                .require_agent(&spawned.id)
                .unwrap()
                .workspace_id
                .unwrap(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(planned.base_commit.as_deref(), Some(pin.as_str()));
    assert!(!planned.path.exists());

    // While held, neither an explicit @ nor the configured default Isolated
    // placement can use this source. The alias resolves to the registered root.
    std::fs::write(subdir.join("during-hold"), "must stay unsnapshotted").unwrap();
    for input in [
        spec("denied-explicit", &alias),
        json!({"role":"worker","cwd":&alias}),
    ] {
        let error = director
            .call(rpc_method::AGENTS_SPAWN, input)
            .await
            .error
            .unwrap();
        assert!(error.message.contains("owner is handling"), "{error:?}");
    }
    assert_eq!(d.cfg.jj.resolve(&lead_path, "@").unwrap(), pin);
    assert_eq!(d.reg.queue().unwrap().len(), 1);

    // Running the previously admitted plan still cannot snapshot the now-held
    // source indirectly via jj workspace add. No harness is started.
    d.reg
        .set_lifecycle(&capacity_blocker.id, &Lifecycle::Parked { auto: None })
        .unwrap();
    d.drain_queue();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Lifecycle::Failed { message } =
                d.reg.require_agent(&spawned.id).unwrap().lifecycle
            {
                assert!(message.contains("owner is handling"), "{message}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!planned.path.exists());
    assert_eq!(d.cfg.jj.resolve(&lead_path, "@").unwrap(), pin);

    // Unmanaged/default checkout and a different managed project still
    // dispatch normally. Keep them queued so this test never starts a harness.
    d.reg
        .set_lifecycle(&capacity_blocker.id, &Lifecycle::Starting)
        .unwrap();
    for (name, path) in [("root-allowed", &repo), ("sibling-allowed", &sibling_path)] {
        let spawned: SpawnResult = director
            .result(rpc_method::AGENTS_SPAWN, spec(name, path))
            .await;
        assert_eq!(
            d.reg.require_agent(&spawned.id).unwrap().lifecycle,
            Lifecycle::Queued
        );
    }
}
