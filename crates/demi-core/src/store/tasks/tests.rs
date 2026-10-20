//! Host-neutral assignment/run-pin regressions; fake paths never reach a filesystem host.
use super::*;
use crate::{native_policy::*, tasks::*, *};

fn execution(path: &str) -> TaskExecution {
    TaskExecution { cwd: path.into() }
}
fn tools() -> Vec<NativeTool> {
    vec![NativeTool {
        definition: ToolDefinition {
            name: "shell".into(),
            description: "fixture only; never executes".into(),
            parameters_json: r#"{"type":"object"}"#.into(),
        },
        access: NativeAccess::Work,
    }]
}
async fn root(store: &Store, name: &str) -> String {
    store
        .execute(name, Command::CreateRoot { name: name.into() })
        .await
        .unwrap()
        .agent_id
}
async fn send(store: &Store, id: &str) {
    store
        .execute(
            &format!("input-{id}"),
            Command::Send {
                target_id: id.into(),
                source_id: None,
                text: "task".into(),
            },
        )
        .await
        .unwrap();
}

#[test]
fn execution_paths_reserve_encoded_metadata_budget_without_restricting_normal_paths() {
    assert!(
        execution(&format!("/{}", "a".repeat(1023)))
            .validate()
            .is_ok()
    );
    assert!(
        execution(&format!("/{}a", "\u{1}".repeat(584)))
            .validate()
            .is_ok()
    );
    assert!(
        execution(&format!("/{}aa", "\u{1}".repeat(584)))
            .validate()
            .is_err()
    );
    assert!(
        execution(&format!("/{}", "a".repeat(1024)))
            .validate()
            .is_err()
    );
    // Mixed escaping can cost more on the final wire than all-control input
    // with the same first-serialization budget.
    assert!(
        execution(&format!("/{}{}", "\u{1}".repeat(250), "\\".repeat(770)))
            .validate()
            .is_err()
    );
    assert!(execution("relative").validate().is_err());
    assert!(execution("/nul\0path").validate().is_err());
}

#[tokio::test]
async fn rejected_foreign_binding_cannot_pin_the_real_runs_role() {
    let store = Store::memory().await.unwrap();
    let first = root(&store, "first").await;
    let second = root(&store, "second").await;
    let policy = store
        .native_policy(&first, tools(), execution("/fixture/first"))
        .await
        .unwrap();
    let foreign = store
        .native_policy(&second, tools(), execution("/fixture/second"))
        .await
        .unwrap();
    send(&store, &first).await;
    let (_, authority) = store.claim_authorized(&first).await.unwrap().unwrap();
    assert!(store.bind_native_run(&foreign, &authority).await.is_err());
    let original = store.bind_native_run(&policy, &authority).await.unwrap();
    assert_eq!(original.context().role, NativeRole::Emissary);
    assert_eq!(original.context().execution, execution("/fixture/first"));
    // A new policy and role toggle still cannot rewrite this already-bound run.
    let fresh = store
        .native_policy(&first, tools(), execution("/fixture/reopened"))
        .await
        .unwrap();
    fresh.set_direct_work(true);
    assert_eq!(
        store
            .bind_native_run(&fresh, &authority)
            .await
            .unwrap()
            .context(),
        original.context()
    );
}

#[tokio::test]
async fn exact_run_assignment_never_reads_a_newer_role_model_or_directory() {
    let store = Store::memory().await.unwrap();
    let root = root(&store, "root").await;
    let policy = store
        .native_policy(&root, tools(), execution("/fixture/root"))
        .await
        .unwrap();
    send(&store, &root).await;
    let (work, authority) = store.claim_authorized(&root).await.unwrap().unwrap();
    let origin = store
        .bind_native_run(&policy, &authority)
        .await
        .unwrap()
        .context()
        .clone();
    assert!(store.finish(&work, "done", false).await.unwrap());
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: root.clone(),
                name: "child".into(),
                prompt: "task".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let old_model = TaskModel {
        selection: ProviderSelection {
            provider: "fixture".into(),
            model: "old".into(),
        },
        thinking: None,
        minimum_context_window: None,
    };
    let new_model = TaskModel {
        selection: ProviderSelection {
            provider: "fixture".into(),
            model: "new".into(),
        },
        thinking: Some("high".into()),
        minimum_context_window: Some(100_000),
    };
    let actor = child.clone();
    let expected_old = old_model.clone();
    let expected_new = new_model.clone();
    // Fixture-only durable rows model two accepted assignments. A future epoch's
    // row must never become the identity of an older run, even if it already exists.
    store
        .db
        .call_raw(move |db| -> Result<()> {
            for (epoch, role, model, cwd) in [
                (1, NativeRole::Advisor, old_model, "/fixture/old"),
                (2, NativeRole::Worker, new_model, "/fixture/new"),
            ] {
                db.execute(
                    "INSERT INTO task_assignments VALUES (?1,?2,?3,?4,?5,'fixture-call',?6)",
                    params![
                        actor,
                        epoch,
                        serde_json::to_string(&role)?,
                        serde_json::to_string(&model)?,
                        root,
                        serde_json::to_string(&origin)?
                    ],
                )?;
                db.execute(
                    "INSERT INTO task_executions VALUES (?1,?2,?3)",
                    params![actor, epoch, serde_json::to_string(&execution(cwd))?],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap()
        .unwrap();
    let (old_work, old_authority) = store.claim_authorized(&child).await.unwrap().unwrap();
    let old_run = store
        .bind_native_run(&policy, &old_authority)
        .await
        .unwrap();
    assert_eq!(old_run.context().role, NativeRole::Advisor);
    assert_eq!(old_run.context().execution, execution("/fixture/old"));
    assert_eq!(
        store.task_model_for_work(&old_work).await.unwrap(),
        Some(expected_old.clone())
    );
    assert!(
        store
            .finish(&old_work, "old completed", false)
            .await
            .unwrap()
    );
    let actor = child.clone();
    store.db.call_raw(move |db| -> Result<()> {
        db.execute("UPDATE agents SET task_epoch=2,task_attempt=1,generation=generation+1,state='ready' WHERE id=?1", [actor])?;
        Ok(())
    }).await.unwrap().unwrap();
    let (new_work, new_authority) = store.claim_authorized(&child).await.unwrap().unwrap();
    let new_run = store
        .bind_native_run(&policy, &new_authority)
        .await
        .unwrap();
    assert_eq!(new_run.context().role, NativeRole::Worker);
    assert_eq!(new_run.context().execution, execution("/fixture/new"));
    assert_eq!(
        store.task_model_for_work(&new_work).await.unwrap(),
        Some(expected_new)
    );
    assert!(
        store
            .bind_native_run(&policy, &old_authority)
            .await
            .is_err()
    );
    assert!(!store.finish(&old_work, "late", false).await.unwrap());
    assert_eq!(
        store.task_model_for_work(&old_work).await.unwrap(),
        Some(expected_old)
    );
    assert_eq!(old_run.context().execution, execution("/fixture/old"));
}

#[tokio::test]
async fn unsupported_old_task_storage_is_rejected_without_reconstructing_or_deleting_it() {
    // Run the production initializer on an owned old-format fixture, not an
    // upgrade/conversion path. The sentinel table and rows must remain untouched.
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE task_assignments(sentinel TEXT); INSERT INTO task_assignments VALUES ('preserve me');").unwrap();
    let error = init(&db).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported task execution storage")
    );
    assert_eq!(
        db.query_row("SELECT sentinel FROM task_assignments", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "preserve me"
    );
    assert!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='task_executions')",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap()
    );
}
