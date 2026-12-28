use super::*;

mod live;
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
        let result = response.result.unwrap();
        let caps = result["capabilities"].as_array().unwrap();
        let owner = agent.is_none() && matches!(kind, "tui" | "cli");
        assert_eq!(
            caps.contains(&json!(demi_protocol::daemon::WRITER_REVIEW_CAPABILITY)),
            owner
        );
        assert_eq!(
            caps.contains(&json!(authority::AUTHORITY_CAPABILITY)),
            owner
        );
        assert_eq!(
            caps.contains(&json!(authority::QUIET_TAKE_CAPABILITY)),
            owner
        );
        assert_eq!(
            caps.contains(&json!(authority::QUIET_HANDBACK_CAPABILITY)),
            owner
        );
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
async fn attachments_commit_requires_original_authority_and_send_never_wakes() {
    let (_tmp, d) = scratch_daemon();
    let root = director_record("attachment-test-director".into());
    let mut lead = record(AgentId(crate::util::ulid()));
    lead.parent_id = Some(root.id.clone());
    lead.spec.parent_id = Some(root.id.clone());
    d.reg.insert_agent(&root).unwrap();
    d.reg.insert_agent(&lead).unwrap();
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut bound = Peer::new(&d, "tui", Some(&lead.id)).await;
    let draft = json!({"id":lead.id,"draftId":crate::util::ulid(),"cacheGeneration":d.attachments.generation,"authority":{"leadId":lead.id,"revision":1}});
    let begin = json!({"writerLaunch":1,"conversationGeneration":0,"draft":draft,"files":[{"name":"report.txt"}]});
    bound
        .refusal(rpc_method::ATTACHMENTS_BEGIN, begin.clone())
        .await;
    owner
        .refusal(rpc_method::ATTACHMENTS_BEGIN, begin.clone())
        .await;
    let _: TransferReceipt = owner.result(rpc_method::PROJECT_TAKE_QUIET, json!({
        "leadId":lead.id,"directorId":root.id,"expectedRevision":0,"operationId":crate::util::ulid(),
    })).await;
    // Even a current owner fence cannot admit an import to a dormant actor.
    owner
        .refusal(rpc_method::ATTACHMENTS_BEGIN, begin.clone())
        .await;
    assert!(d.existing_handle(&lead.id).is_none());
    d.reg.set_lifecycle(&lead.id, &Lifecycle::Running).unwrap();
    d.reg.insert_launch(&lead.id, 1).unwrap();
    let (handle, mut commands) = crate::agent::Handle::stub_live_writer();
    install_handle(&d, lead.id.clone(), handle);
    let stage = || crate::attachments::Hub::begin(&d, params(begin.clone()).unwrap()).unwrap();
    let batch = stage();
    let _: Value = owner
        .result(
            rpc_method::ATTACHMENTS_WRITE,
            json!({"importId":batch.import_id,"file":0,"data":"eA=="}),
        )
        .await;
    let refs: Vec<attachment::AttachmentRef> = owner
        .result(rpc_method::ATTACHMENTS_COMMIT, json!(batch))
        .await;
    let partial = stage();
    d.reg
        .set_lifecycle(&lead.id, &Lifecycle::Parked { auto: None })
        .unwrap();
    owner
        .refusal(
            rpc_method::ATTACHMENTS_SEND,
            json!({"writerLaunch":1,"conversationGeneration":0,"draft":draft,"text":"","attachments":[refs[0].id]}),
        )
        .await;
    assert!(
        commands.try_recv().is_err(),
        "Send must not wake a parked writer"
    );
    d.reg.set_lifecycle(&lead.id, &Lifecycle::Running).unwrap();

    let _: TransferReceipt = owner.result(rpc_method::PROJECT_HANDBACK_QUIET, json!({
        "leadId":lead.id,"directorId":root.id,"expectedRevision":1,"operationId":crate::util::ulid(),
    })).await;
    assert!(
        owner
            .call(rpc_method::ATTACHMENTS_COMMIT, json!(partial))
            .await
            .error
            .is_some()
    );
    assert!(
        !d.cfg
            .paths
            .cache
            .join("terminal-imports-v1")
            .join(&lead.id.0)
            .join(partial.import_id)
            .exists()
    );
    owner
        .refusal(
            rpc_method::ATTACHMENTS_SEND,
            json!({"writerLaunch":1,"conversationGeneration":0,"draft":draft,"text":"","attachments":[refs[0].id]}),
        )
        .await;
}

#[tokio::test]
async fn director_attachments_require_an_unbound_tui_and_exact_attempt_before_the_actor() {
    let (_tmp, d) = scratch_daemon();
    let mut root = director_record(AgentId(crate::util::ulid()));
    root.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&root).unwrap();
    d.reg.insert_launch(&root.id, 1).unwrap();
    let (handle, mut commands) = crate::agent::Handle::stub_live_writer();
    install_handle(&d, root.id.clone(), handle);
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut cli = Peer::new(&d, "cli", None).await;
    let mut bound = Peer::new(&d, "tui", Some(&root.id)).await;
    let draft = json!({"id":root.id,"draftId":crate::util::ulid(),"cacheGeneration":d.attachments.generation});
    for (method, mut p) in [
        (
            rpc_method::ATTACHMENTS_BEGIN,
            json!({"draft":draft,"files":[{"name":"report.txt"}]}),
        ),
        (
            rpc_method::ATTACHMENTS_SEND,
            json!({"draft":draft,"text":"","attachments":["ref"]}),
        ),
    ] {
        p["writerLaunch"] = json!(1);
        assert!(
            owner.call(method, p.clone()).await.error.is_some(),
            "missing generation"
        );
        p["conversationGeneration"] = json!(0);
        drop(admit_rpc(&d, method, &p, None, Some(ClientKind::Tui)).unwrap());
        cli.refusal(method, p.clone()).await;
        bound.refusal(method, p.clone()).await;
        p["conversationGeneration"] = json!(1);
        owner.refusal(method, p.clone()).await;
        p["conversationGeneration"] = json!(0);
        p["writerLaunch"] = json!(2);
        owner.refusal(method, p).await;
    }
    assert!(commands.try_recv().is_err());
}

#[tokio::test]
async fn terminal_tui_notifications_cannot_begin_an_import_or_hand_back_live() {
    let (_tmp, d) = scratch_daemon();
    let root = director_record("notification-test-director".into());
    let mut lead = record(AgentId(crate::util::ulid()));
    lead.parent_id = Some(root.id.clone());
    lead.spec.parent_id = Some(root.id.clone());
    d.reg.insert_agent(&root).unwrap();
    lead.lifecycle = Lifecycle::Running;
    d.reg.insert_agent(&lead).unwrap();
    d.reg.insert_launch(&lead.id, 1).unwrap();
    let (handle, mut commands) = crate::agent::Handle::stub_live_writer();
    install_handle(&d, lead.id.clone(), handle);

    let (server, client) = UnixStream::pair().unwrap();
    let task = tokio::spawn(connection(d.clone(), server));
    let mut owner = Peer(BufReader::new(client));
    let _: DaemonInfo = owner
        .result(
            rpc_method::HELLO,
            json!({
                "client":"terminal_tui","protocolVersion":PROTOCOL_VERSION,
            }),
        )
        .await;
    let taken: TransferReceipt = owner.result(rpc_method::PROJECT_TAKE_QUIET, json!({
        "leadId":lead.id,"directorId":root.id,"expectedRevision":0,"operationId":crate::util::ulid(),
    })).await;
    assert_eq!(taken.disposition, TransferDisposition::Applied);

    let op = crate::util::ulid();
    let begin = json!({"writerLaunch":1,"conversationGeneration":0,"draft":{
        "id":lead.id,"draftId":crate::util::ulid(),"cacheGeneration":d.attachments.generation,
        "authority":{"leadId":lead.id,"revision":1},
    },"files":[{"name":"report.txt"}]});
    // Verify the draft would pass the daemon's socket admission if sent as a request.
    drop(
        admit_rpc(
            &d,
            rpc_method::ATTACHMENTS_BEGIN,
            &begin,
            None,
            Some(ClientKind::Tui),
        )
        .unwrap(),
    );
    for (method, params) in [
        (rpc_method::ATTACHMENTS_BEGIN, begin),
        (
            rpc_method::PROJECT_HANDBACK_LIVE,
            json!({
                "leadId":lead.id,"directorId":root.id,"expectedRevision":1,"operationId":op,
            }),
        ),
    ] {
        let notice = format!(
            "{}\n",
            json!({"jsonrpc":"2.0","method":method,"params":params})
        );
        owner
            .0
            .get_mut()
            .write_all(notice.as_bytes())
            .await
            .unwrap();
    }
    drop(owner);
    task.await.unwrap();
    // An erroneously dispatched mutation outlives the connection. Drain its
    // daemon reference before reading the receipt, or fail if it reached the actor.
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while Arc::strong_count(&d) > 1 {
            assert!(
                commands.try_recv().is_err(),
                "notification reached the actor"
            );
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        commands.try_recv().is_err(),
        "notification reached the actor"
    );
    let status = d.reg.authority_status(&lead.id, Some(&op)).unwrap();
    assert_eq!(status.authority, Some(taken.authority));
    assert!(status.receipt.is_none());
}

// Observe the actor's durable launch intent without ever invoking a harness.
fn fill_capacity(d: &Daemon) {
    for n in 0..d.cfg.limits.current().max_running.get() {
        let mut blocker = record(AgentId(format!("blocker-{n}")));
        blocker.lifecycle = Lifecycle::Starting;
        d.reg.insert_agent(&blocker).unwrap();
    }
}

#[tokio::test]
async fn writer_review_is_opt_in_and_only_for_targeted_owner_resume() {
    use demi_protocol::daemon::{ResumeResult, WriterReview};
    let (_tmp, d) = scratch_daemon();
    let mut target = record("review".into());
    target.lifecycle = Lifecycle::Interrupted { reason: None };
    d.reg.insert_agent(&target).unwrap();
    let id = &target.id;
    let (handle, mut commands) = crate::agent::Handle::stub_live_writer();
    install_handle(&d, id.clone(), handle);
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut agent = Peer::new(&d, "cli", Some(id)).await;
    let review = WriterReview {
        launch: 5,
        token: "opaque".into(),
    };
    let method = rpc_method::AGENTS_RESUME;
    for confirm in [None, Some(&review)] {
        let params =
            json!({"id":id,"repair":true,"reviewWriter":true,"confirmWriterStopped":confirm});
        agent.refusal(method, params.clone()).await;
        let mut tree = params;
        tree["requireEligible"] = json!(true);
        owner.refusal(method, tree).await;
    }
    owner
        .refusal(
            method,
            json!({"id":id,"repair":true,"confirmWriterStopped":review}),
        )
        .await;
    assert!(commands.try_recv().is_err());
    for opted_in in [false, true] {
        owner
            .write(
                method,
                json!({"id":id,"repair":true,"reviewWriter":opted_in}),
            )
            .await;
        let Cmd::Rpc {
            command, rejected, ..
        } = tokio::time::timeout(std::time::Duration::from_secs(5), commands.recv())
            .await
            .expect("resume never reached the actor")
            .unwrap()
        else {
            panic!("expected actor RPC")
        };
        drop(rejected);
        let Cmd::Resume {
            confirm: None,
            repair: true,
            reply,
            ..
        } = *command
        else {
            panic!("expected targeted resume")
        };
        let receipt = ResumeResult {
            writer_review: Some(review.clone()),
            ..Default::default()
        };
        reply.send(Ok(receipt.clone())).unwrap();
        let response: RpcResponse = owner.read().await;
        if opted_in {
            assert_eq!(response.result, Some(json!(receipt)));
        } else {
            assert_eq!(response.error.unwrap().no_effect(), Some(NoEffect::Refused));
        }
    }
}

#[tokio::test]
async fn only_owner_resume_can_release_a_held_file_opening_into_the_fifo() {
    for (kind, caption, guarded) in [("cli", "", false), ("tui", "private caption", true)] {
        let (tmp, d) = scratch_daemon();
        let (id, _) = crate::agent::queued_file_opening(&d, caption);
        let lifecycle = if guarded {
            Lifecycle::Interrupted { reason: None }
        } else {
            Lifecycle::Failed {
                message: "session mismatch".into(),
            }
        };
        {
            let _gate = d.admission.lock().unwrap();
            assert!(
                d.reg
                    .hold_opening(&id, &Lifecycle::Queued, &lifecycle)
                    .unwrap()
            );
        }
        let token = d.reg.held_batch_token(&id).unwrap().unwrap();
        drop(d);
        let d = crate::daemon::test_support::daemon(tmp.path());
        let mut bound = Peer::new(&d, kind, Some(&id)).await;
        // A bound lead may ordinarily resume itself. Neither the client kind
        // nor a repair request gives that operation the owner's authority.
        bound
            .refusal(rpc_method::AGENTS_RESUME, json!({"id":id,"repair":true}))
            .await;
        assert_eq!(d.reg.held_batch_token(&id).unwrap(), Some(token));
        assert_eq!(d.reg.require_agent(&id).unwrap().lifecycle, lifecycle);
        assert!(d.reg.latest_launch(&id).unwrap().is_none());
        assert!(d.reg.queue().unwrap().is_empty());

        fill_capacity(&d);
        let mut owner = Peer::new(&d, kind, None).await;
        let _: Value = owner
            .result(
                rpc_method::AGENTS_RESUME,
                json!({"id":id,"repair":!guarded,"requireEligible":guarded}),
            )
            .await;
        assert!(d.reg.held_prompts(&id).unwrap().is_empty());
        let queue = d.reg.queue().unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].0, id);
        assert!(d.reg.matches_opening(&id, &queue[0].2).unwrap());
    }
}

#[tokio::test]
async fn bound_resume_still_admits_a_text_only_opening() {
    let (_tmp, d) = scratch_daemon();
    let (lead, _) = crate::daemon::test_support::lightweight_opening(&d, "planning", "text");
    let id = lead.id;
    assert!(d.cancel_queued(&id, StopMode::Park).unwrap());
    fill_capacity(&d);
    let mut bound = Peer::new(&d, "cli", Some(&id)).await;
    let _: Value = bound
        .result(rpc_method::AGENTS_RESUME, json!({"id":id}))
        .await;
    let queue = d.reg.queue().unwrap();
    assert_eq!(queue.len(), 1);
    assert!(d.reg.matches_opening(&id, &queue[0].2).unwrap());
}

#[tokio::test]
async fn child_send_cannot_claim_held_project_files_before_or_after_unpark() {
    let (_tmp, d) = scratch_daemon();
    let (id, _) = crate::agent::queued_file_opening(&d, "");
    d.reg.insert_launch(&id, 1).unwrap();
    d.reg.set_launch_exit(&id, 1, &json!({})).unwrap();
    assert!(d.cancel_queued(&id, StopMode::Park).unwrap());
    // The recovery token is intentionally hidden while a wake is queued.
    let held = json!(d.reg.held_prompts(&id).unwrap());
    let mut child = record("child".into());
    child.parent_id = Some(id.clone());
    child.spec.parent_id = child.parent_id.clone();
    child.depth = 2;
    d.reg.insert_agent(&child).unwrap();
    fill_capacity(&d);
    let mut bound = Peer::new(&d, "cli", Some(&child.id)).await;
    let mut owner = Peer::new(&d, "tui", None).await;
    for queued in [false, true] {
        if queued {
            let _: Value = owner
                .result(rpc_method::AGENTS_UNPARK, json!({"id":id}))
                .await;
        }
        let reply = bound
            .call(rpc_method::AGENTS_SEND, json!({"id":id,"text":"follow-up"}))
            .await;
        assert!(reply.error.unwrap().message.contains("held project"));
        assert_eq!(json!(d.reg.held_prompts(&id).unwrap()), held);
    }
    let queue = d.reg.queue().unwrap();
    assert_eq!(queue.len(), 1);
    assert!(queue[0].2.prompt.is_none() && queue[0].2.followups.is_empty());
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
        files: None,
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
    fn quiet(&self, revision: u64) -> HandbackQuietParams {
        HandbackQuietParams {
            lead_id: self.lead.id.clone(),
            director_id: self.root.id.clone(),
            expected_revision: revision,
            operation_id: crate::util::ulid(),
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
            json!({"id":t.worker.id,"text":"unfenced TUI input"}),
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
async fn duplicate_worker_names_only_identify_visible_agents_without_failure_text() {
    let (tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut failed = record("failed-worker-id".into());
    failed.name = "scout".into();
    failed.parent_id = Some(t.lead.id.clone());
    failed.lifecycle = Lifecycle::Failed {
        message: "private launch detail".into(),
    };
    d.reg.insert_agent(&failed).unwrap();
    assert_eq!(d.reg.primary_director().unwrap().unwrap().id, t.root.id);
    let other = director_record("unrelated".into());
    d.reg.insert_agent(&other).unwrap();
    let mut owner = Peer::new(&d, "cli", None).await;
    let mut director = Peer::new(&d, "bridge", Some(&t.root.id)).await;
    let mut lead = Peer::new(&d, "bridge", Some(&t.lead.id)).await;
    let mut outsider = Peer::new(&d, "bridge", Some(&other.id)).await;
    let spec = json!({"name":failed.name, "role":"worker", "cwd":tmp.path(), "workspace":{"kind":"shared"}});
    let conflict = async |peer: &mut Peer| {
        let e = peer
            .call(rpc_method::AGENTS_SPAWN, spec.clone())
            .await
            .error
            .unwrap();
        assert_eq!(e.code, RpcError::REFUSED);
        assert!(!e.message.contains("private launch detail") && !e.message.contains("UNIQUE"));
        assert!(e.message.contains("choose another name"), "{e:?}");
        e.message
    };
    let visible = conflict(&mut owner).await;
    assert!(visible.contains("failed-worker-id (failed)"), "{visible}");
    assert_eq!(conflict(&mut director).await, visible);
    let hidden = conflict(&mut outsider).await;
    assert!(!hidden.contains("failed"), "{hidden}");

    let taken: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    assert_eq!(taken.disposition, TransferDisposition::Applied);
    assert_eq!(conflict(&mut director).await, hidden);
    assert_eq!(conflict(&mut lead).await, visible);
    assert_eq!(conflict(&mut owner).await, visible);
    assert_eq!(d.reg.resolve_agent("scout").unwrap().id, failed.id);
    assert_eq!(d.reg.agents().unwrap().len(), 6);
}

#[tokio::test]
async fn existing_self_led_failed_child_still_requires_owner_cleanup() {
    use crate::registry::{WorkspaceRecord, WorkspaceState};
    let (tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut old = record("pre-upgrade-child".into());
    old.parent_id = Some(t.lead.id.clone());
    old.spec.workspace = Some(demi_protocol::agent::WorkspaceReq::Isolated { base: None });
    old.lifecycle = Lifecycle::Failed {
        message: "workspace add".into(),
    };
    let ws = WorkspaceRecord {
        id: "pre-upgrade-child".into(),
        repo_root: tmp.path().into(),
        path: tmp.path().join("never-created"),
        jj_name: "demi-old".into(),
        base: "main".into(),
        base_commit: Some("a".repeat(40)),
        colocated: None,
        source_root: Some(tmp.path().into()),
        creator_id: Some(old.id.clone()),
        project_lead_id: Some(old.id.clone()),
        owned: false,
        state: WorkspaceState::Failed,
    };
    old.workspace_id = Some(ws.id.clone());
    d.reg.insert_workspace(&ws).unwrap();
    d.reg.insert_agent(&old).unwrap();

    let mut lead = Peer::new(&d, "bridge", Some(&t.lead.id)).await;
    let mut owner = Peer::new(&d, "cli", None).await;
    let remove = json!({"id":old.id,"workspace":"forget"});
    let refused = lead
        .call(rpc_method::AGENTS_REMOVE, remove.clone())
        .await
        .error
        .unwrap();
    assert!(
        refused
            .message
            .contains("only the workspace's project lead")
    );
    assert_eq!(d.reg.workspace(&ws.id).unwrap().unwrap(), ws);
    let _: Value = owner.result(rpc_method::AGENTS_REMOVE, remove).await;
    assert!(!d.reg.agent_exists(&old.id).unwrap());
    assert_eq!(
        d.reg.workspace(&ws.id).unwrap().unwrap().state,
        WorkspaceState::Forgotten
    );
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
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
        .await;
    assert!(
        matches!(refused.disposition,TransferDisposition::Refused{ ref reason } if reason.contains("pending owner decisions"))
    );
    d.reg.claim_request_answer(&req.id).unwrap();
    let refused: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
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
async fn artifact_feedback_reaches_exact_worker_under_either_handler() {
    use std::time::Duration;

    async fn outcome(d: &Arc<Daemon>, id: &AgentId, text: &str) -> &'static str {
        tokio::time::timeout(
            Duration::from_secs(5),
            artifact_feedback(d, id, text.into(), None),
        )
        .await
        .expect("feedback did not return a status")
    }

    async fn offer(
        d: &Arc<Daemon>,
        id: &AgentId,
        mailbox: &mut mpsc::UnboundedReceiver<Cmd>,
    ) -> (
        tokio::task::JoinHandle<&'static str>,
        oneshot::Sender<Result<Disposition, String>>,
    ) {
        let (d, id) = (d.clone(), id.clone());
        let delivery =
            tokio::spawn(async move { artifact_feedback(&d, &id, "review".into(), None).await });
        let Cmd::Rpc { command, .. } = tokio::time::timeout(Duration::from_secs(5), mailbox.recv())
            .await
            .expect("feedback did not reach the publisher")
            .unwrap()
        else {
            panic!("missing actor admission")
        };
        let Cmd::ArtifactFeedback {
            text,
            reply,
            revision: None,
            conversation_generation: None,
        } = *command
        else {
            panic!("feedback must not enter as generic Send")
        };
        assert_eq!(text, "review");
        (delivery, reply)
    }

    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let (h, mut mailbox) = crate::agent::Handle::stub_live_writer();
    install_handle(&d, t.worker.id.clone(), h);
    let mut owner = Peer::new(&d, "tui", None).await;
    owner
        .refusal(
            rpc_method::AGENTS_SEND,
            json!({"id":t.worker.id,"text":"no implicit owner Send"}),
        )
        .await;
    assert!(mailbox.try_recv().is_err());

    let (director_delivery, reply) = offer(&d, &t.worker.id, &mut mailbox).await;
    assert!(d.reg.coordination.replace(&d.reg, &t.root.id).is_err());
    let op = t.take(0, None);
    let take = tokio::spawn(async move {
        owner
            .result::<TransferReceipt>(rpc_method::PROJECT_TAKE, json!(op))
            .await
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while d
            .reg
            .coordination
            .can_read(&d.reg, Some(&t.root.id), &t.worker.id)
            .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("Take did not begin draining the feedback permit");
    assert!(!take.is_finished());
    assert_eq!(outcome(&d, &t.worker.id, "during Take").await, "held");
    assert!(mailbox.try_recv().is_err());
    reply.send(Ok(Disposition::Queued)).unwrap();
    assert_eq!(director_delivery.await.unwrap(), "accepted");
    assert_eq!(take.await.unwrap().authority.handler, ProjectHandler::Owner);

    let (owner_delivery, reply) = offer(&d, &t.worker.id, &mut mailbox).await;
    drop(reply);
    assert_eq!(owner_delivery.await.unwrap(), "received");
    assert!(d.existing_handle(&t.lead.id).is_none());
    assert!(d.existing_handle(&t.root.id).is_none());

    d.reg
        .open_request(&question("needs answer", &t.lead.id, 20), 1)
        .unwrap();
    assert_eq!(
        outcome(&d, &t.worker.id, "decision outstanding").await,
        "held"
    );
    assert!(mailbox.try_recv().is_err());
    let stopped = Lifecycle::Stopped(demi_protocol::agent::StopReason::User);
    d.reg.set_lifecycle(&t.sibling.id, &stopped).unwrap();
    assert_eq!(outcome(&d, &t.sibling.id, "must not resume").await, "held");
    assert_eq!(
        d.reg.require_agent(&t.sibling.id).unwrap().lifecycle,
        stopped
    );
}

#[test]
fn artifact_revision_requires_the_owner_tui_and_its_exact_painted_audience() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let request = json!({
        "target":{
            "creator": t.worker.id, "key":"report",
            "publication":{"instance":"demo","edition":1},
            "scope":t.lead.id, "scope_kind":"subtree",
            "lineage":[t.worker.id,t.lead.id,t.root.id],
        },
        "request":"Change the last paragraph.",
        "conversation_generation":0,
        "authority":t.fence(0),
    });
    let admit = |kind, caller, params: &Value| {
        admit_rpc(
            &d,
            rpc_method::ARTIFACTS_REQUEST_REVISION,
            params,
            caller,
            Some(kind),
        )
    };
    assert!(admit(ClientKind::Tui, None, &request).is_ok());
    for (kind, caller) in [
        (ClientKind::Cli, None),
        (ClientKind::Tui, Some(&t.worker.id)),
        (ClientKind::Bridge, Some(&t.worker.id)),
        (ClientKind::Mcp, Some(&t.root.id)),
    ] {
        assert!(admit(kind, caller, &request).is_err());
    }
    for fence in [
        Value::Null,
        t.fence(1),
        json!({"leadId":t.sibling.id,"revision":0}),
    ] {
        let mut changed = request.clone();
        changed["authority"] = fence;
        assert!(admit(ClientKind::Tui, None, &changed).is_err());
    }
    d.reg
        .open_request(&question("decision", &t.worker.id, 100), 1)
        .unwrap();
    assert!(admit(ClientKind::Tui, None, &request).is_err());
}

#[test]
fn artifact_feedback_requires_current_exact_fence_and_excludes_replacement() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let admit = |caller, target, fence| {
        d.reg
            .coordination
            .admit(&d.reg, caller, target, Action::ArtifactFeedback { fence })
    };
    let current = authority::AuthorityFence {
        lead_id: t.lead.id.clone(),
        revision: 0,
    };
    let stale = authority::AuthorityFence {
        revision: 1,
        ..current.clone()
    };
    let wrong_branch = authority::AuthorityFence {
        lead_id: t.sibling.id.clone(),
        ..current.clone()
    };
    assert!(admit(Some(&t.root.id), &t.worker.id, Some(&current)).is_err());
    assert!(admit(None, &t.worker.id, None).is_err());
    assert!(admit(None, &t.worker.id, Some(&stale)).is_err());
    assert!(admit(None, &t.worker.id, Some(&wrong_branch)).is_err());
    assert!(admit(None, &t.root.id, Some(&current)).is_err());
    assert_eq!(
        admit(None, &t.worker.id, Some(&current)).unwrap().leads(),
        std::slice::from_ref(&t.lead.id)
    );

    assert!(admit(None, &t.root.id, None).is_ok());
    let replacement = d.reg.coordination.replace(&d.reg, &t.root.id).unwrap();
    assert!(admit(None, &t.worker.id, Some(&current)).is_err());
    drop(replacement);
    assert!(admit(None, &t.worker.id, Some(&current)).is_ok());
}

#[tokio::test]
async fn quiet_take_requires_fresh_exact_empty_or_reviewed_branch_and_preserves_input() {
    use crate::admission::{LaunchIntent, Prompt};
    use crate::daemon::test_support::daemon;
    use crate::registry::RequestState;

    let (tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut director = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let method = rpc_method::PROJECT_TAKE_QUIET;
    director.refusal(method, json!(t.take(0, None))).await;

    // Simulate both a newly pending decision after paint and unrelated input
    // at the global queue head that could be admitted if a transfer drained it.
    let queued = LaunchIntent {
        prompt: Some(Prompt {
            files: None,
            text: "unrelated input".into(),
            mode: demi_protocol::daemon::SendMode::Auto,
            origin: Origin::Human,
        }),
        followups: vec![],
    };
    d.reg
        .schedule(&t.sibling.id, None, Some(&queued), false)
        .unwrap();
    let request = question("new-pending", &t.worker.id, 1);
    let outside = question("elsewhere", &t.sibling.id, 1);
    d.reg.open_request(&request, 1).unwrap();
    d.reg.open_request(&outside, 1).unwrap();
    let unreviewed = t.take(0, None);
    let rejected = async |owner: &mut Peer, p: &TakeParams, expected: &str| {
        let receipt: TransferReceipt = owner.result(method, json!(p)).await;
        assert!(
            matches!(&receipt.disposition, TransferDisposition::Refused { reason } if reason.contains(expected)),
            "{receipt:?}"
        );
        assert_eq!(receipt.authority.revision, 0);
        assert_eq!(receipt.authority.handler, ProjectHandler::Director);
        assert_eq!(receipt.note_status, None);
        receipt
    };
    rejected(&mut owner, &t.take(1, None), "director or revision changed").await;
    let pending = rejected(&mut owner, &unreviewed, "decision is pending").await;
    rejected(
        &mut owner,
        &t.take(0, Some(&outside.id)),
        "no longer open in this project",
    )
    .await;
    assert!(d.reg.claim_request_answer(&request.id).unwrap());
    rejected(&mut owner, &t.take(0, None), "decision is pending").await;
    rejected(
        &mut owner,
        &t.take(0, Some(&request.id)),
        "no longer open in this project",
    )
    .await;
    d.reg.finish_request_answer(&request.id, false).unwrap();

    let review = t.take(0, Some(&request.id));
    owner.write(method, json!(review)).await;
    let original = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(receipt) = d
                .reg
                .authority_status(&t.lead.id, Some(&review.operation_id))
                .unwrap()
                .receipt
            {
                break receipt;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(owner); // deliberately lose the response
    assert_eq!(original.disposition, TransferDisposition::Applied);
    assert_eq!(original.authority.revision, 1);
    assert_eq!(original.authority.handler, ProjectHandler::Owner);
    assert_eq!(original.note_status, None);
    assert_eq!(
        d.reg.request(&request.id).unwrap().unwrap().1,
        RequestState::Open
    );
    assert!(d.reg.queued_returns().unwrap().is_empty());
    assert!(d.existing_handle(&t.root.id).is_none());
    assert!(d.existing_handle(&t.worker.id).is_none());
    assert!(d.existing_handle(&t.sibling.id).is_none());
    assert_eq!(d.reg.queue().unwrap()[0].0, t.sibling.id);

    let restarted = daemon(tmp.path());
    let mut owner = Peer::new(&restarted, "tui", None).await;
    let lookup = async |owner: &mut Peer, operation: &str| {
        owner
            .result::<ProjectAuthorityResult>(
                rpc_method::PROJECT_AUTHORITY,
                json!({"leadId":t.lead.id,"operationId":operation}),
            )
            .await
    };
    assert_eq!(
        lookup(&mut owner, &review.operation_id).await.receipt,
        Some(original.clone())
    );
    let retry: TransferReceipt = owner.result(method, json!(review)).await;
    assert_eq!(retry, original);
    owner.refusal(rpc_method::PROJECT_TAKE, json!(review)).await;
    assert_eq!(
        lookup(&mut owner, &unreviewed.operation_id).await.receipt,
        Some(pending)
    );

    let blocked_return: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
        .await;
    assert!(matches!(
        blocked_return.disposition,
        TransferDisposition::Refused { .. }
    ));
    assert!(restarted.reg.claim_request_answer(&request.id).unwrap());
    restarted
        .reg
        .finish_request_answer(&request.id, true)
        .unwrap();
    let returned: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
        .await;
    assert_eq!(returned.disposition, TransferDisposition::Applied);
    let clean: TransferReceipt = owner.result(method, json!(t.take(2, None))).await;
    assert_eq!(clean.disposition, TransferDisposition::Applied);
    assert_eq!(clean.authority.revision, 3);
    assert_eq!(
        lookup(&mut owner, &review.operation_id).await.receipt,
        Some(original)
    );
    assert_eq!(restarted.reg.queue().unwrap()[0].0, t.sibling.id);
    assert!(restarted.reg.queued_returns().unwrap().is_empty());
}

#[tokio::test]
async fn retired_noted_handback_is_read_only_and_requires_the_exact_historical_intent() {
    use crate::admission::{LaunchIntent, Prompt};
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let method = rpc_method::PROJECT_HANDBACK;
    let taken: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;
    let legacy = t.handback(1, None);
    for note in [&legacy.note, "", "  "] {
        let params = HandbackParams {
            note: note.into(),
            ..legacy.clone()
        };
        let error = owner.call(method, json!(params)).await.error.unwrap();
        assert_eq!(error.no_effect(), Some(NoEffect::Refused));
        assert!(error.message.contains("no longer supported"));
        assert!(error.message.contains("Space p h"));
    }
    let lookup = json!({"leadId":t.lead.id,"operationId":legacy.operation_id});
    let status: ProjectAuthorityResult = owner
        .result(rpc_method::PROJECT_AUTHORITY, lookup.clone())
        .await;
    assert_eq!(status.authority, Some(taken.authority));
    assert_eq!(status.receipt, None);
    assert!(d.reg.queued_returns().unwrap().is_empty());

    // Model an accepted receipt from an earlier version, then check it
    // without draining unrelated capacity or offering the historical note.
    let old = d.reg.seed_historical_handback(&legacy);
    assert_eq!(old.note_status, Some(ReturnNoteStatus::Queued));
    let unrelated = LaunchIntent {
        prompt: Some(Prompt {
            files: None,
            text: "leave this queued".into(),
            mode: demi_protocol::daemon::SendMode::Auto,
            origin: Origin::Human,
        }),
        followups: vec![],
    };
    d.reg
        .schedule(&t.sibling.id, None, Some(&unrelated), false)
        .unwrap();
    let mut director = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    director.refusal(method, json!(legacy)).await;
    let mut changed = legacy.clone();
    changed.note.push_str(" altered");
    owner.refusal(method, json!(changed)).await;
    let exact: TransferReceipt = owner.result(method, json!(legacy)).await;
    assert_eq!(exact, old);
    let status: ProjectAuthorityResult = owner.result(rpc_method::PROJECT_AUTHORITY, lookup).await;
    assert_eq!(status.receipt, Some(old));
    assert_eq!(d.reg.queue().unwrap()[0].0, t.sibling.id);
    assert!(d.existing_handle(&t.sibling.id).is_none());
    assert!(d.existing_handle(&t.root.id).is_none());
    assert!(
        d.reg.queued_returns().unwrap()[0]
            .text
            .ends_with(&legacy.note)
    );
}

#[tokio::test]
async fn quiet_handback_is_owner_only_and_lost_replies_settle_by_exact_durable_receipt() {
    use crate::daemon::test_support::daemon;
    let (tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let take = t.take(0, None);
    let taken: TransferReceipt = owner.result(rpc_method::PROJECT_TAKE, json!(take)).await;
    assert_eq!(taken.disposition, TransferDisposition::Applied);

    let method = rpc_method::PROJECT_HANDBACK_QUIET;
    let signed = t.quiet(1);
    root.refusal(method, json!(signed)).await;
    let mut wrong_lead = t.quiet(1);
    wrong_lead.lead_id = t.worker.id.clone();
    owner.refusal(method, json!(wrong_lead)).await;

    let mut carrying_note = json!(signed);
    carrying_note["note"] = json!("Do not mistake this for an instruction.");
    let mut carrying_outcome = json!(signed);
    carrying_outcome["expectedOutcomeId"] = Value::Null;
    let mut bad_id = json!(signed);
    bad_id["operationId"] = json!("not a ULID");
    for params in [carrying_note, carrying_outcome, bad_id] {
        let error = owner.call(method, params).await.error.unwrap();
        assert_eq!(error.code, RpcError::INVALID_PARAMS);
    }
    let mut wrong_director = t.quiet(1);
    wrong_director.director_id = t.sibling.id.clone();
    let refused: TransferReceipt = owner.result(method, json!(wrong_director)).await;
    assert!(matches!(
        refused.disposition,
        TransferDisposition::Refused { .. }
    ));
    assert_eq!(refused.authority, taken.authority);
    let mut conflicts_with_take = signed.clone();
    conflicts_with_take.operation_id = take.operation_id;
    owner.refusal(method, json!(conflicts_with_take)).await;

    let lookup = json!({"leadId":t.lead.id,"operationId":signed.operation_id});
    let before: ProjectAuthorityResult = owner
        .result(rpc_method::PROJECT_AUTHORITY, lookup.clone())
        .await;
    assert_eq!(before.authority, Some(taken.authority));
    assert_eq!(before.receipt, None);
    // Drop the originating connection without consuming its reply.
    owner.write(method, json!(signed)).await;
    let original = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(receipt) = d
                .reg
                .authority_status(&t.lead.id, Some(&signed.operation_id))
                .unwrap()
                .receipt
            {
                break receipt;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(owner);
    drop(root);
    assert_eq!(original.disposition, TransferDisposition::Applied);
    assert_eq!(original.authority.revision, 2);
    assert_eq!(original.authority.handler, ProjectHandler::Director);
    assert_eq!(original.note_status, None);

    let restarted = daemon(tmp.path());
    let mut owner = Peer::new(&restarted, "tui", None).await;
    let exact: ProjectAuthorityResult = owner
        .result(rpc_method::PROJECT_AUTHORITY, lookup.clone())
        .await;
    assert_eq!(exact.authority, Some(original.authority.clone()));
    assert_eq!(exact.receipt, Some(original.clone()));
    let other_lead: ProjectAuthorityResult = owner
        .result(
            rpc_method::PROJECT_AUTHORITY,
            json!({"leadId":t.sibling.id,"operationId":signed.operation_id}),
        )
        .await;
    assert_eq!(other_lead.receipt, None);
    let retry: Value = owner.result(method, json!(signed)).await;
    assert_eq!(retry, json!(original));
    assert_eq!(retry.get("noteStatus"), Some(&Value::Null));
    let mut different = signed.clone();
    different.expected_revision = 2;
    owner.refusal(method, json!(different)).await;
    let mut note = t.handback(1, None);
    note.operation_id = signed.operation_id;
    owner
        .refusal(rpc_method::PROJECT_HANDBACK, json!(note))
        .await;

    let retaken: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(2, None)))
        .await;
    let historical: ProjectAuthorityResult =
        owner.result(rpc_method::PROJECT_AUTHORITY, lookup).await;
    assert_eq!(historical.authority, Some(retaken.authority));
    assert_eq!(historical.receipt, Some(original));
    let exact_refusal: TransferReceipt = owner.result(method, json!(wrong_director)).await;
    assert_eq!(exact_refusal, refused);
}

#[tokio::test]
async fn quiet_handback_keeps_branch_fences_without_draining_or_disclosing_work() {
    use crate::admission::{LaunchIntent, Prompt};
    use crate::delivery::tests::{attach_parent, pump_once};
    use demi_protocol::delivery::AgentResult;
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    attach_parent(&d, &t.root);
    let (_bridge, mut bridge_rx, _) = crate::delivery::bridge(d.clone(), t.root.id.clone());
    let mut owner = Peer::new(&d, "tui", None).await;
    let mut root = Peer::new(&d, "mcp", Some(&t.root.id)).await;
    let taken: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(0, None)))
        .await;

    let pending = question("pending", &t.worker.id, 1);
    d.reg.open_request(&pending, 1).unwrap();
    let queued = LaunchIntent {
        prompt: Some(Prompt {
            files: None,
            text: "branch input awaiting admission".into(),
            mode: demi_protocol::daemon::SendMode::Auto,
            origin: Origin::Human,
        }),
        followups: vec![],
    };
    d.reg
        .schedule(&t.worker.id, None, Some(&queued), false)
        .unwrap();
    assert!(d.capacity(None).unwrap());
    let method = rpc_method::PROJECT_HANDBACK_QUIET;
    let refused = async |owner: &mut Peer, params: &HandbackQuietParams, expected: &str| {
        let receipt: TransferReceipt = owner.result(method, json!(params)).await;
        assert!(
            matches!(&receipt.disposition, TransferDisposition::Refused { reason } if reason.contains(expected)),
            "expected {expected}, got {:?}",
            receipt.disposition
        );
        assert_eq!(receipt.authority, taken.authority);
        assert_eq!(receipt.note_status, None);
        receipt
    };

    // Stale CAS first, pending decisions next, then the branch input barrier.
    refused(&mut owner, &t.quiet(0), "director or revision changed").await;
    refused(&mut owner, &t.quiet(1), "pending owner decisions").await;
    d.reg.claim_request_answer(&pending.id).unwrap();
    let blocked = t.quiet(1);
    refused(&mut owner, &blocked, "pending owner decisions").await;
    let outcome = ConfirmedOutcome {
        request_id: pending.id.clone(),
        agent_id: t.worker.id.clone(),
        text: "Do not disclose this accepted decision.".into(),
    };
    d.reg
        .finish_request_answer_with_outcome(&pending.id, true, Some(&outcome))
        .unwrap();
    refused(&mut owner, &t.quiet(1), "queued for capacity").await;
    let queue = d.reg.queue().unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].0, t.worker.id);
    assert!(d.existing_handle(&t.worker.id).is_none());
    d.reg
        .clear_admission(&t.worker.id, &Lifecycle::Starting)
        .unwrap();
    refused(&mut owner, &t.quiet(1), "still starting").await;
    d.reg
        .set_lifecycle(&t.worker.id, &Lifecycle::Running)
        .unwrap();
    refused(&mut owner, &t.quiet(1), "still draining").await;
    d.reg
        .set_lifecycle(&t.worker.id, &Lifecycle::Parked { auto: None })
        .unwrap();

    // Free capacity in another branch must not be consumed at handback.
    d.reg
        .schedule(&t.sibling.id, None, Some(&queued), false)
        .unwrap();
    settle(
        &d.reg,
        &t.worker,
        1,
        TurnStatus::Done,
        "private direct work",
    );
    let current: ProjectAuthorityResult = owner
        .result(rpc_method::PROJECT_AUTHORITY, json!({"leadId":t.lead.id}))
        .await;
    assert_eq!(current.confirmed_outcome, Some(outcome));
    refused(&mut owner, &blocked, "pending owner decisions").await;
    let applied: TransferReceipt = owner.result(method, json!(t.quiet(1))).await;
    assert_eq!(applied.disposition, TransferDisposition::Applied);
    assert_eq!(applied.authority.handler, ProjectHandler::Director);
    assert_eq!(applied.authority.revision, 2);
    assert_eq!(applied.note_status, None);
    assert!(d.reg.queued_returns().unwrap().is_empty());
    assert_eq!(d.reg.queue().unwrap()[0].0, t.sibling.id);
    assert!(d.existing_handle(&t.sibling.id).is_none());

    // Keep the lead from waking for its own legitimate in-branch result.
    attach_parent(&d, &t.lead);
    pump_once(&d);
    assert!(bridge_rx.try_recv().is_err());
    let private = json!({"id":t.worker.id,"full":true});
    let result: Option<AgentResult> = root
        .result(rpc_method::AGENTS_RESULT, private.clone())
        .await;
    assert!(result.is_none());
    let result: AgentResult = owner.result(rpc_method::AGENTS_RESULT, private).await;
    assert_eq!(result.text, "private direct work");
}

#[tokio::test]
async fn request_bound_take_loses_to_answer_once_and_quiet_handback_does_not_share_outcome() {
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
    let returned: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
        .await;
    assert_eq!(returned.disposition, TransferDisposition::Applied);
    assert_eq!(returned.authority.revision, 2);
    assert_eq!(returned.note_status, None);
    assert!(d.reg.queued_returns().unwrap().is_empty());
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
    let txn = d.reg.seed_historical_handback(&p);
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
        ..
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
                files: None,
                text: sent,
                mode,
                origin,
            }],
        )
        .unwrap();
    reply.send(Ok(Disposition::Sent)).unwrap();
    assert!(owner.read::<RpcResponse>().await.error.is_none());
    let check = async |owner: &mut Peer, op: &HandbackQuietParams, expected: &str| {
        let refusal: TransferReceipt = owner
            .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(op))
            .await;
        assert!(
            matches!(&refusal.disposition, TransferDisposition::Refused { reason } if reason.contains(expected)),
            "expected {expected}, got {:?}",
            refusal.disposition
        );
        assert_eq!(refusal.authority, take.authority);
        assert_eq!(refusal.note_status, None);
        assert!(d.reg.queued_returns().unwrap().is_empty());
    };
    check(&mut owner, &t.quiet(1), "held branch input").await;
    d.reg.set_held_prompts(&t.worker.id, &[]).unwrap();
    d.reg.apply_live_event(
        &t.worker.id,
        &AgentEvent::Queue(vec![QueuedMessage {
            text: text.into(),
            follow_up: true,
            origin: Some(Origin::Human),
        }]),
    );
    check(&mut owner, &t.quiet(1), "queued in a writer").await;
    d.reg
        .apply_live_event(&t.worker.id, &AgentEvent::Queue(vec![]));
    d.reg.set_status(&t.worker.id, RunStatus::Thinking).unwrap();
    let active_attempt = t.quiet(1);
    check(&mut owner, &active_attempt, "branch's live turns").await;

    d.reg
        .settle(
            &t.worker,
            1,
            1,
            Timestamp(1),
            Settlement {
                report: None,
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
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(active_attempt))
        .await;
    assert!(matches!(
        refused_again.disposition,
        TransferDisposition::Refused { .. }
    ));
    let returned: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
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
    let returned = d.reg.seed_historical_handback(&t.handback(1, None));
    assert_eq!(returned.disposition, TransferDisposition::Applied);
    attach_parent(&d, &t.lead);
    let (_bridge, mut lead_rx, _) = crate::delivery::bridge(d.clone(), t.lead.id.clone());
    let wait = crate::delivery::wait(
        d.clone(),
        Some(t.root.id.clone()),
        WaitParams {
            ids: Some(vec![t.worker.id.clone()]),
            timeout_ms: Some(5_000),
            ..WaitParams::default()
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
    // The private child result cannot start a new delegated parent turn.
    // It still has a pending route for the owner, not the director's wait.
    assert!(lead_rx.try_recv().is_err());
    let mut note = root_rx.try_recv().unwrap();
    let claim = note.admit(&d, "return".into()).unwrap().unwrap();
    assert_eq!(claim.kind, BridgeClaimKind::Handback);
    assert!(!claim.text.contains("private branch result"));
    note.accept();
    let claimed = wait.await.unwrap();
    assert_eq!(claimed.deliveries().len(), 1);
    assert_eq!(claimed.deliveries()[0].text, "ordinary delegated result");
    claimed.commit().unwrap();
    let private = crate::delivery::wait(
        d.clone(),
        None,
        WaitParams {
            ids: Some(vec![t.worker.id.clone()]),
            timeout_ms: Some(0),
            ..WaitParams::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(private.deliveries().len(), 1);
    assert_eq!(private.deliveries()[0].text, "private branch result");
    private.commit().unwrap();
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
async fn legacy_take_preserves_historical_delivery_and_restart_never_reoffers_an_attempt() {
    let (_tmp, d) = scratch_daemon();
    let t = tree(&d);
    let mut owner = Peer::new(&d, "tui", None).await;
    let original = t.take(0, None);
    let taken: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(original))
        .await;
    assert_eq!(taken.disposition, TransferDisposition::Applied);
    let handback = d.reg.seed_historical_handback(&t.handback(1, None));
    let [note] = d.reg.queued_returns().unwrap().try_into().unwrap();
    let replay: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(original))
        .await;
    assert_eq!(
        replay, taken,
        "historical exact replay never changes its meaning"
    );
    let blocked_while_queued = t.take(2, None);
    let blocked: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(blocked_while_queued))
        .await;
    assert!(
        matches!(&blocked.disposition, TransferDisposition::Refused { reason }
        if reason.contains("earlier delivery is queued") && reason.contains("Do not resend"))
    );
    assert_eq!(d.reg.queued_returns().unwrap()[0].text, note.text);
    let old: ProjectAuthorityResult = owner
        .result(
            rpc_method::PROJECT_AUTHORITY,
            json!({"leadId":t.lead.id,"operationId":handback.operation_id}),
        )
        .await;
    assert_eq!(old.receipt, Some(handback.clone()));
    assert!(d.reg.begin_return_note(&note).unwrap());
    assert!(d.reg.queued_returns().unwrap().is_empty());
    let attempting: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(2, None)))
        .await;
    assert!(
        matches!(attempting.disposition, TransferDisposition::Refused { reason }
        if reason.contains("earlier delivery is in progress") && reason.contains("Do not resend"))
    );
    d.reg.reconcile_return_notes().unwrap();
    let old: ProjectAuthorityResult = owner
        .result(
            rpc_method::PROJECT_AUTHORITY,
            json!({"leadId":t.lead.id,"operationId":handback.operation_id}),
        )
        .await;
    assert_eq!(
        old.receipt.unwrap().note_status,
        Some(ReturnNoteStatus::Unconfirmed)
    );
    assert!(!d.reg.begin_return_note(&note).unwrap());
    let remembered: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(blocked_while_queued))
        .await;
    assert_eq!(remembered, blocked);
    let fresh: TransferReceipt = owner
        .result(rpc_method::PROJECT_TAKE, json!(t.take(2, None)))
        .await;
    assert_eq!(fresh.disposition, TransferDisposition::Applied);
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
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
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
    let returned = d.reg.seed_historical_handback(&t.handback(1, None));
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
    assert!(
        matches!(again.disposition, TransferDisposition::Refused { reason }
        if reason.contains("earlier delivery is queued"))
    );
    let latest: ProjectAuthorityResult = owner
        .result(
            rpc_method::PROJECT_AUTHORITY,
            json!({"leadId":t.lead.id,"operationId":returned.operation_id}),
        )
        .await;
    assert_eq!(latest.receipt, Some(returned));
    assert_eq!(d.reg.queued_returns().unwrap().len(), 1);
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
            files: None,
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
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
        .await;
    assert!(
        matches!(queued.disposition, TransferDisposition::Refused { reason } if reason.contains("queued for capacity"))
    );
    assert_eq!(queued.note_status, None);
    // Quiet refusal leaves queue work for normal admission, which is
    // driven explicitly here because the fixture has no background loop.
    assert_eq!(d.reg.queue().unwrap().len(), 1);
    d.drain_queue();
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
    let handback = t.quiet(1);
    let pending = tokio::spawn(async move {
        owner
            .result::<TransferReceipt>(rpc_method::PROJECT_HANDBACK_QUIET, json!(handback))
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
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
        .await;
    assert!(
        matches!(starting.disposition, TransferDisposition::Refused { reason } if reason.contains("still starting"))
    );
    d.reg.clear_admission(&t.worker.id, &stopped).unwrap();
    let returned: TransferReceipt = owner
        .result(rpc_method::PROJECT_HANDBACK_QUIET, json!(t.quiet(1)))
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
    let check_delete = |expected: Option<&str>| {
        // Exercise RPC admission without actually removing the project.
        let result = admit_rpc(
            &d,
            rpc_method::AGENTS_REMOVE,
            &json!({"id":t.lead.id}),
            None,
            Some(ClientKind::Tui),
        );
        if let Some(expected) = expected {
            let error = result
                .err()
                .expect("unfinished mail must block lead removal");
            assert_eq!(error.no_effect(), Some(NoEffect::Refused));
            assert!(
                error
                    .message
                    .starts_with(&format!("At refusal: {expected}")),
                "{error:?}"
            );
            assert!(
                error
                    .message
                    .contains(&format!("{} ({})", t.root.name, t.root.id))
            );
            assert!(!error.message.contains("Space p c"));
            assert!(error.message.contains("Do not resend"));
        } else {
            assert!(result.is_ok(), "mail must not block lead removal");
        }
    };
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
            let returned = d
                .reg
                .seed_historical_handback(&t.handback(1, Some(&request.id)));
            assert_eq!(returned.disposition, TransferDisposition::Applied);
        }
        let [original] = d.reg.queued_returns().unwrap().try_into().unwrap();
        let decision = format!(
            "<project-decision request=\"{id}\" agent=\"child\">Keep both &amp; verify</project-decision>"
        );
        assert!(original.text.contains(&decision));
        check_delete(handback.then_some("Handback applied. Its earlier delivery is queued for"));
        let revision = if handback { 2 } else { 0 };
        let queued_take = t.take(revision, None);
        let check_take = async |owner: &mut Peer,
                                method: &str,
                                params: &TakeParams,
                                message: &str| {
            let receipt: TransferReceipt = owner.result(method, json!(params)).await;
            assert!(
                matches!(&receipt.disposition, TransferDisposition::Refused { reason }
                if reason.starts_with(&format!("At refusal: {message}"))
                    && reason.contains("Space p c") == (method == rpc_method::PROJECT_TAKE_QUIET && message.contains("queued"))
                    && reason.contains("Do not resend")),
                "{receipt:?}"
            );
            assert_eq!(receipt.authority.handler, ProjectHandler::Director);
            assert_eq!(receipt.authority.revision, revision);
            assert_eq!(receipt.note_status, None);
            receipt
        };
        let queued_message = if handback {
            "Handback applied. Its earlier delivery is queued for"
        } else {
            "Answer recorded. Decision relay queued for"
        };
        let refused_while_queued = check_take(
            &mut owner,
            rpc_method::PROJECT_TAKE_QUIET,
            &queued_take,
            queued_message,
        )
        .await;
        check_take(
            &mut owner,
            rpc_method::PROJECT_TAKE,
            &t.take(revision, None),
            queued_message,
        )
        .await;
        // Neither clean nor explicitly reviewed Take may discard this mail.
        let reviewed = question(&format!("{id}-take-review"), &t.worker.id, 3);
        d.reg.open_request(&reviewed, 1).unwrap();
        check_take(
            &mut owner,
            rpc_method::PROJECT_TAKE_QUIET,
            &t.take(revision, Some(&reviewed.id)),
            queued_message,
        )
        .await;
        assert!(d.reg.claim_request_answer(&reviewed.id).unwrap());
        d.reg.finish_request_answer(&reviewed.id, true).unwrap();
        assert_eq!(d.reg.queued_returns().unwrap()[0].text, original.text);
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
        let delivering_message = if handback {
            "Handback applied. Its earlier delivery is in progress to"
        } else {
            "Answer recorded. Decision relay being delivered to"
        };
        check_delete(Some(delivering_message));
        for method in [rpc_method::PROJECT_TAKE, rpc_method::PROJECT_TAKE_QUIET] {
            check_take(
                &mut owner,
                method,
                &t.take(revision, None),
                delivering_message,
            )
            .await;
        }
        reply.send(Ok(())).unwrap();
        tokio::time::timeout(within, async {
            while d.reg.pending_project_note(&t.lead.id).unwrap().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        check_delete(None);
        let old = check_take(
            &mut owner,
            rpc_method::PROJECT_TAKE_QUIET,
            &queued_take,
            queued_message,
        )
        .await;
        assert_eq!(old, refused_while_queued);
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
