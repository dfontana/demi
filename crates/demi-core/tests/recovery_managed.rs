//! Recovery cannot turn missing TEMP holds into durable managed join proof.
use demi_core::{
    managed_workspace::{
        DirectoryIdentity, ManagedRepository, WorkspaceAction, WorkspaceOperation,
    },
    native_policy::{NativeRole, NativeTaskContext},
    recovery::RecoveryChoice,
    tasks::TaskExecution,
    *,
};
use serde_json::json;
#[tokio::test]
async fn managed_unknown_lease_and_missing_join_proof_block_pinned_fresh_recovery_without_reset() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("owned.sqlite");
    let store = Store::open(&path).await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let client = store.local_client();
    let token = client.conversation(&root).await.unwrap().token;
    let origin = NativeTaskContext {
        root_id: root.clone(),
        branch_id: token.branch_id.clone(),
        activation_epoch: token.activation_epoch,
        agent_id: root.clone(),
        run_id: "old-run".into(),
        generation: 0,
        task_epoch: 1,
        task_attempt: 1,
        role: NativeRole::Worker,
        execution: TaskExecution {
            cwd: "/fake/repository/task".into(),
        },
    };
    let repository = ManagedRepository {
        root: "/fake/repository".into(),
        store: "/fake/repository/.jj/repo".into(),
        identity: DirectoryIdentity {
            device: 1,
            inode: 2,
        },
    };
    // Private current-version crash fixture: no OS work, lease reset or real jj.
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let (root2, origin2, repository2) = (root.clone(), origin.clone(), repository.clone());
    db.call(move |db|->tokio_rusqlite::rusqlite::Result<()> {
  db.execute("UPDATE agents SET state='needs_attention',generation=1,task_epoch=1,task_attempt=1 WHERE id=?1",[&root2])?;
  db.execute("INSERT INTO runs(id,agent_id,generation,state,task_epoch,task_attempt) VALUES('old-run',?1,0,'interrupted',1,1)",[&root2])?;
  db.execute("INSERT INTO native_run_contexts VALUES('old-run',?1)",[serde_json::to_string(&origin2).unwrap()])?;
  for (id,class,state) in [("old-provider",EffectClass::ProviderBillable,"succeeded"),("old-effect",EffectClass::Unsafe,"unknown")] {
   let intent=InvocationIntent{id:id.into(),run_id:"old-run".into(),agent_id:root2.clone(),generation:0,class,version:"ordinary-native-v1".into(),target:"fixture".into(),scope:root2.clone(),policy:"fixture".into(),operation_fingerprint:id.into(),recipient_key:None,retry_of:None};
   db.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES(?1,'old-run',?2,0,?3,?4)",tokio_rusqlite::rusqlite::params![id,root2,serde_json::to_string(&intent).unwrap(),state])?;
  }
  db.execute("INSERT INTO provider_turns(invocation_id,provider,model) VALUES('old-provider','fixture','pinned')",[])?;
  db.execute("INSERT INTO managed_jj_repositories VALUES('fixture-repo',?1,NULL)",[serde_json::to_string(&repository2).unwrap()])?;
  Ok(())
 }).await.unwrap();
    let original =
        serde_json::to_value(client.recovery_view(&root).await.unwrap().operations).unwrap();
    for choice in [RecoveryChoice::Retry, RecoveryChoice::Investigate] {
        let error = client
            .recover_operation("missing-proof", token.clone(), &root, "old-effect", choice)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("missing join proof"));
        assert!(error.to_string().contains("directory outside"));
    }
    assert_eq!(
        serde_json::to_value(client.recovery_view(&root).await.unwrap().operations).unwrap(),
        original
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    let request = client
        .prepare_recovery_directory(
            token.clone(),
            &root,
            "old-effect",
            RecoveryChoice::Investigate,
            1,
            "/fake/outside-missing-proof",
        )
        .await
        .unwrap();
    let missing_proof_outside = recovery::RecoveryDirectory {
        request,
        execution: TaskExecution {
            cwd: "/fake/outside-missing-proof".into(),
        },
        repository: None,
    };
    let first = client
        .recover_operation_in_directory("outside-missing-proof", missing_proof_outside)
        .await
        .unwrap();
    assert_eq!(
        store
            .task_record(&first.agent_id)
            .await
            .unwrap()
            .unwrap()
            .execution
            .cwd,
        std::path::Path::new("/fake/outside-missing-proof")
    );
    assert_eq!(
        serde_json::to_value(client.recovery_view(&root).await.unwrap().operations).unwrap(),
        original
    );
    db.call(|db| -> tokio_rusqlite::rusqlite::Result<()> {
        assert_eq!(
            db.query_row::<i64, _, _>("SELECT count(*) FROM managed_jj_joined_users", [], |r| r
                .get(0))?,
            0
        );
        Ok(())
    })
    .await
    .unwrap();
    // A lease remains blocking even with separate positive join proof. It is not
    // cleared by Stop/Retry/investigation, a receipt, or a missing in-memory worker.
    let (origin2, repository2) = (origin.clone(), repository.clone());
    db.call(move |db| -> tokio_rusqlite::rusqlite::Result<()> {
        db.execute("INSERT INTO managed_jj_joined_users VALUES('old-run')", [])?;
        let op = WorkspaceOperation {
            invocation_id: "old-effect".into(),
            origin: origin2,
            repository: repository2,
            action: WorkspaceAction::Collect {
                workspace_id: "fixture-workspace".into(),
                validation: "unknown fixture".into(),
            },
            state: "unknown".into(),
            observations: vec![json!({"uncertain":true})],
        };
        db.execute(
            "INSERT INTO managed_jj_operations VALUES('old-effect','fixture-repo',?1)",
            [serde_json::to_string(&op).unwrap()],
        )?;
        db.execute("UPDATE managed_jj_repositories SET lease='old-effect'", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let original =
        serde_json::to_value(client.recovery_view(&root).await.unwrap().operations).unwrap();
    for choice in [RecoveryChoice::Retry, RecoveryChoice::Investigate] {
        assert!(
            client
                .recover_operation("held-lease", token.clone(), &root, "old-effect", choice)
                .await
                .unwrap_err()
                .to_string()
                .contains("Unknown lease")
        );
    }
    // Host-neutral core checks the actual shared repository identity, not just
    // the alternate lexical path. A linked workspace cannot disguise membership.
    let request = client
        .prepare_recovery_directory(
            token.clone(),
            &root,
            "old-effect",
            RecoveryChoice::Retry,
            store.snapshot(&root).await.unwrap().agent.generation,
            "/fake/alternate",
        )
        .await
        .unwrap();
    let same_repo = recovery::RecoveryDirectory {
        request: request.clone(),
        execution: TaskExecution {
            cwd: "/fake/alternate".into(),
        },
        repository: Some(repository.clone()),
    };
    assert!(
        client
            .recover_operation_in_directory("same-repo", same_repo)
            .await
            .unwrap_err()
            .to_string()
            .contains("same blocked")
    );
    let outside = recovery::RecoveryDirectory {
        request,
        execution: TaskExecution {
            cwd: "/fake/alternate".into(),
        },
        repository: None,
    };
    let receipt = client
        .recover_operation_in_directory("confirmed", outside.clone())
        .await
        .unwrap();
    assert_ne!(receipt.agent_id, root);
    assert_eq!(
        client
            .recover_operation_in_directory("confirmed", outside.clone())
            .await
            .unwrap()
            .event_id,
        receipt.event_id
    );
    assert!(
        client
            .recover_operation_in_directory("stale", outside.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("stale")
    );
    let mut changed = outside;
    changed.execution.cwd = "/fake/different".into();
    assert!(
        client
            .recover_operation_in_directory("confirmed", changed)
            .await
            .is_err()
    );
    let task = store.task_record(&receipt.agent_id).await.unwrap().unwrap();
    assert_eq!(task.execution.cwd, std::path::Path::new("/fake/alternate"));
    assert_eq!(task.origin, origin);
    assert_eq!(task.model.selection.model, "pinned");
    assert_eq!(store.agents().await.unwrap().len(), 3);
    client
        .recover_operation("stop", token, &root, "old-effect", RecoveryChoice::Stop)
        .await
        .unwrap();
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::Cancelled
    );
    assert_eq!(
        serde_json::to_value(client.recovery_view(&root).await.unwrap().operations).unwrap(),
        original
    );
    db.call(|db| -> tokio_rusqlite::rusqlite::Result<()> {
        assert_eq!(
            db.query_row::<String, _, _>("SELECT lease FROM managed_jj_repositories", [], |r| r
                .get(0))?,
            "old-effect"
        );
        let record: String =
            db.query_row("SELECT record FROM managed_jj_operations", [], |r| r.get(0))?;
        let op: WorkspaceOperation = serde_json::from_str(&record).unwrap();
        assert_eq!(op.state, "unknown");
        assert_eq!(op.observations, vec![json!({"uncertain":true})]);
        Ok(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
}
