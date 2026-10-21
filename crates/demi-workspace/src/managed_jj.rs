//! Managed existing-jj lifecycle under ordinary OS-user authority. This is
//! advisory coordination for harness routes, NOT a shell sandbox/global lock.
//! Unknown effects retain their durable lease. Cleanup forgets registration only;
//! no workspace directory or user file is ever recursively deleted.
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

use anyhow::{Result, anyhow, ensure};
use demi_core::{
    Store,
    managed_workspace::{
        DirectoryIdentity, ManagedRepository, ManagedWorkspace, WorkspaceAction, WorkspaceLease,
        WorkspaceState, valid_commit,
    },
    native::{NativeToolError, NativeToolResult},
    native_policy::{NativeAccess, NativeStop, NativeTool, NativeToolDispatch},
    provider::ToolDefinition,
    tasks::TaskExecution,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{shell, task_execution};

pub(crate) fn tools() -> Vec<NativeTool> {
    let mut tools = vec![NativeTool {
        definition: ToolDefinition {
            name: "jj_workspace_status".into(),
            description: "Inspect durable managed workspace/operation provenance without running jj. Exact workspace_id or operation_id required; observations and unverified validation evidence page with next_offset. An intent/unknown is not success. No automatic retry, lease expiry, or scavenging. Shared-directory work needs no jj. Native cwd/jj workspaces are not confinement.".into(),
            parameters_json: r#"{"type":"object","properties":{"workspace_id":{"type":"string"},"operation_id":{"type":"string"},"offset":{"type":"integer","minimum":0}},"additionalProperties":false}"#.into(),
        }, access:NativeAccess::Inspect,
    }];
    if cfg!(target_os = "linux") {
        tools.push(NativeTool {
            definition:ToolDefinition {
                name:"jj_workspace".into(),
                description:"Managed existing-jj Work only: create from a FULL immutable base_commit into a new private harness location; collect a result with worker-supplied validation evidence; integrate a collected source into an OWNED ready target using expected_target_commit; cleanup forgets registration only, retaining files and results. Delegate workers with the returned working_directory. Shared-directory work needs no jj. All lifecycle work is serialized against active users, including stopped-unjoined workers; shell/external commands can bypass coordination. Unknown operations remain blocked and inspectable, never replayed. Integration needs tests/semantic followup even without text conflicts. Each internal jj command has a 30-second deadline; macOS unavailable.".into(),
                parameters_json:r#"{"type":"object","properties":{"action":{"type":"string","enum":["create","collect","integrate","cleanup"]},"base_commit":{"type":"string"},"workspace_id":{"type":"string"},"target_id":{"type":"string"},"expected_target_commit":{"type":"string"},"validation":{"type":"string"}},"required":["action"],"additionalProperties":false}"#.into(),
            }, access:NativeAccess::Work,
        });
    }
    tools
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Arguments {
    Create {
        base_commit: String,
    },
    Collect {
        workspace_id: String,
        validation: String,
    },
    Integrate {
        workspace_id: String,
        target_id: String,
        expected_target_commit: String,
    },
    Cleanup {
        workspace_id: String,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    workspace_id: Option<String>,
    operation_id: Option<String>,
    #[serde(default)]
    offset: usize,
}
fn output(value: Value) -> NativeToolResult {
    let text = value.to_string();
    // Reserve the normal native-call wire wrapper, including nested escaping.
    if text.len() <= 8192
        && json!({"call_id":"x".repeat(128),"text":text})
            .to_string()
            .len()
            < 32 * 1024
    {
        NativeToolResult::Output(value.to_string())
    } else {
        NativeToolResult::Error(NativeToolError::Limit)
    }
}
fn denied(code: &str) -> NativeToolResult {
    output(
        json!({"error":code,"guidance":"No automatic replay or cleanup. Inspect jj_workspace_status and current working state; use ordinary worker authority for investigation. Shared-directory tasks require no jj."}),
    )
}
fn brief(w: &ManagedWorkspace) -> Value {
    json!({"workspace_id":w.id,"repository":w.repository,"workspace_name":w.name,
        "working_directory":w.path,"base_commit":w.base_commit,"head_commit":w.head_commit,
        "result_commit":w.result_commit,"result_origin":w.result_origin,"conflicts":w.conflicts,"state":w.state,
        "result_retention_bookmark":w.result_commit.as_ref().map(|_|format!("demi-result-{}",w.id)),
        "next_offset":w.validation.as_ref().map(|_|1),
        "validation_evidence_provided":w.validation.is_some(),"validation_not_verified":true,
        "origin":{"root_id":w.origin.root_id,"agent_id":w.origin.agent_id,"run_id":w.origin.run_id,
        "task_epoch":w.origin.task_epoch,"task_attempt":w.origin.task_attempt,"generation":w.origin.generation},
        "not_confinement":true,"cleanup_retains_files":true})
}
async fn status(store: &Store, dispatch: &NativeToolDispatch) -> NativeToolResult {
    let Ok(q) = serde_json::from_str::<Query>(&dispatch.call().arguments_json) else {
        return denied("invalid_arguments");
    };
    if q.offset > 64 || q.workspace_id.is_some() == q.operation_id.is_some() {
        return denied("invalid_arguments");
    }
    let root = &dispatch.context().root_id;
    if let Some(id) = q.workspace_id {
        return match store.managed_workspace(root, &id).await {
            Ok(w) if q.offset == 0 => output(brief(&w)),
            Ok(w) => {
                let evidence = w.validation.as_deref().unwrap_or_default();
                let start = (q.offset - 1) * 256;
                let chunk: String = evidence.chars().skip(start).take(256).collect();
                let next = (evidence.chars().count() > start + 256).then_some(q.offset + 1);
                output(
                    json!({"workspace_id":w.id,"result_commit":w.result_commit,"result_origin":w.result_origin,"validation_evidence":chunk,"next_offset":next,"validation_not_verified":true}),
                )
            }
            Err(_) => denied("managed_workspace_unowned"),
        };
    }
    match store
        .managed_workspace_operation(root, q.operation_id.as_deref().unwrap_or_default())
        .await
    {
        Ok(Some(op)) => {
            let action = match &op.action {
                WorkspaceAction::Create { workspace: w } => {
                    json!({"action":"create","base_commit":w.base_commit,"working_directory":w.path})
                }
                WorkspaceAction::Collect { .. } => {
                    json!({"action":"collect","validation_not_verified":true})
                }
                WorkspaceAction::Integrate {
                    target_id,
                    expected_target_commit,
                    ..
                } => {
                    json!({"action":"integrate","target_id":target_id,"expected_target_commit":expected_target_commit,"requires_validation":true})
                }
                WorkspaceAction::Cleanup { .. } => json!({"action":"cleanup","retains_files":true}),
            };
            let mut value = json!({"operation_id":op.invocation_id,"workspace_id":op.action.workspace_id(),"state":op.state,"action":action,
                "origin":op.origin,"observations":[],"next_offset":null,"not_completion":op.state!="observed","old_processes_may_survive_restart":op.state=="unknown"});
            if let Some(observation) = op.observations.get(q.offset) {
                value["observations"] = json!([observation]);
                if q.offset + 1 < op.observations.len() {
                    value["next_offset"] = json!(q.offset + 1);
                }
                if value.to_string().len() > 7500 {
                    value["observations"] = json!([{"evidence_omitted":"Bounded observation exceeds status envelope; inspect the trusted Store record. Artifact locations are ephemeral."}]);
                }
            }
            output(value)
        }
        _ => denied("managed_operation_unavailable"),
    }
}

fn identity(path: &Path) -> Result<DirectoryIdentity> {
    ensure!(path.is_absolute(), "managed_path_invalid");
    let mut current = PathBuf::new();
    for part in path.components() {
        ensure!(
            !matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            ),
            "managed_path_invalid"
        );
        current.push(part);
        let meta = fs::symlink_metadata(&current)?;
        ensure!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "managed_path_substituted"
        );
    }
    let meta = fs::metadata(path)?;
    Ok(DirectoryIdentity {
        device: meta.dev(),
        inode: meta.ino(),
    })
}
pub(crate) fn repository(cwd: &Path) -> Result<ManagedRepository> {
    identity(cwd)?;
    let root = cwd
        .ancestors()
        .find(|p| p.join(".jj").exists())
        .ok_or_else(|| anyhow!("existing_jj_repository_required"))?;
    identity(&root.join(".jj"))?;
    let repo = root.join(".jj/repo");
    let metadata = fs::symlink_metadata(&repo)?;
    ensure!(
        !metadata.file_type().is_symlink(),
        "managed_repository_substituted"
    );
    let store = if metadata.is_dir() {
        repo
    } else {
        ensure!(
            metadata.is_file() && metadata.len() <= 4096,
            "managed_repository_invalid"
        );
        let reference = fs::read_to_string(&repo)?;
        root.join(".jj").join(reference.trim()).canonicalize()?
    };
    let store = store.canonicalize()?;
    let identity = identity(&store)?;
    // All workspaces of one repository use the same original anchor. A managed
    // workspace's .jj/repo is a reference file, not a second repository identity.
    let anchor = store
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| anyhow!("managed_repository_invalid"))?;
    ensure!(
        anchor.join(".jj/repo") == store,
        "managed_repository_layout_unavailable"
    );
    self::identity(anchor)?;
    Ok(ManagedRepository {
        root: anchor.to_owned(),
        store,
        identity,
    })
}
async fn check_workspace(w: ManagedWorkspace) -> Result<ManagedWorkspace> {
    task_execution::blocking(move || -> Result<_> {
        ensure!(
            identity(&w.repository.store)? == w.repository.identity,
            "managed_repository_substituted"
        );
        ensure!(
            Some(identity(&w.owned_parent)?) == w.parent_identity
                && Some(identity(&w.path)?) == w.identity,
            "managed_workspace_substituted"
        );
        let actual = repository(&w.path)?;
        ensure!(
            actual.store == w.repository.store && actual.identity == w.repository.identity,
            "managed_repository_mismatch"
        );
        Ok(w)
    })
    .await
    .map_err(|_| anyhow!("managed_workspace_unavailable"))?
}
async fn jj(
    store: &Store,
    dispatch: &NativeToolDispatch,
    stop: &NativeStop,
    lease: &WorkspaceLease,
    cwd: &Path,
    args: &[&str],
) -> Result<String> {
    ensure!(
        !stop.is_requested() && store.native_tool_live(dispatch).await?,
        "managed_operation_fenced"
    );
    // Never let inherited jj configuration silently check out a stale working
    // copy, including an unowned anchor. Keep the rest of the launch environment.
    let mut command =
        "exec jj --no-pager --config ui.color=never --config snapshot.auto-update-stale=false"
            .to_owned();
    for arg in args {
        command.push(' ');
        command.push_str(&shell::quote_argument(arg));
    }
    let result = shell::execute_command_at(
        store,
        dispatch,
        stop.clone(),
        TaskExecution {
            cwd: cwd.to_owned(),
        },
        command,
        Some(30),
    )
    .await?;
    let NativeToolResult::Output(text) = result else {
        return Err(anyhow!("managed_jj_unavailable"));
    };
    let report: Value = serde_json::from_str(&text)?;
    store
        .observe_managed_workspace_operation(lease, json!({"argv":args,"process":report}))
        .await?;
    if report["termination"]["exit_code"] == 127 {
        return Err(anyhow!("jj_executable_required"));
    }
    ensure!(
        report["termination"]["exit_code"] == 0
            && report["termination"]["requested"].is_null()
            && report["capture_complete"] == true,
        "managed_jj_command_failed"
    );
    ensure!(
        report["stdout"]["omitted_bytes"] == 0,
        "managed_jj_output_limit"
    );
    Ok(report["stdout"]["excerpt"]
        .as_str()
        .ok_or_else(|| anyhow!("managed_jj_output_invalid"))?
        .trim()
        .to_owned())
}
async fn registered(
    store: &Store,
    dispatch: &NativeToolDispatch,
    stop: &NativeStop,
    lease: &WorkspaceLease,
    w: &ManagedWorkspace,
) -> Result<()> {
    let path = jj(
        store,
        dispatch,
        stop,
        lease,
        &w.repository.root,
        &[
            "--ignore-working-copy",
            "workspace",
            "root",
            "--name",
            &w.name,
        ],
    )
    .await?;
    ensure!(
        Path::new(&path) == w.path,
        "managed_workspace_registration_changed"
    );
    Ok(())
}
async fn snapshot(
    store: &Store,
    dispatch: &NativeToolDispatch,
    stop: &NativeStop,
    lease: &WorkspaceLease,
    cwd: &Path,
    ignore: bool,
) -> Result<(String, bool)> {
    let mut args = vec![];
    if ignore {
        args.push("--ignore-working-copy");
    }
    args.extend([
        "log",
        "--no-graph",
        "--revisions",
        "@",
        "--template",
        "commit_id ++ \" \" ++ conflict",
    ]);
    let text = jj(store, dispatch, stop, lease, cwd, &args).await?;
    let (commit, conflict) = text
        .split_once(' ')
        .ok_or_else(|| anyhow!("managed_jj_output_invalid"))?;
    ensure!(
        valid_commit(commit) && matches!(conflict, "true" | "false"),
        "managed_jj_output_invalid"
    );
    Ok((commit.to_owned(), conflict == "true"))
}

pub(crate) async fn execute(
    store: &Store,
    dispatch: &NativeToolDispatch,
    stop: NativeStop,
) -> Result<NativeToolResult> {
    if stop.is_requested() || !store.native_tool_live(dispatch).await? {
        return Ok(denied("managed_operation_fenced"));
    }
    if dispatch.call().name == "jj_workspace_status" {
        return Ok(status(store, dispatch).await);
    }
    if !cfg!(target_os = "linux") {
        return Ok(NativeToolResult::Error(NativeToolError::Unavailable));
    }
    let Ok(arguments) = serde_json::from_str::<Arguments>(&dispatch.call().arguments_json) else {
        return Ok(denied("invalid_arguments"));
    };
    let root = &dispatch.context().root_id;
    let (repo, action) = match arguments {
        Arguments::Create { base_commit } => {
            if !valid_commit(&base_commit) {
                return Ok(denied("full_immutable_base_commit_required"));
            }
            let cwd = dispatch.context().execution.cwd.clone();
            let prepared = task_execution::blocking(move || -> Result<_> {
                let repo = repository(&cwd)?;
                let temp = std::env::temp_dir().canonicalize()?;
                identity(&temp)?;
                Ok((repo, temp))
            })
            .await;
            let (repo, temp) = match prepared {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => {
                    return Ok(denied(
                        if e.to_string() == "existing_jj_repository_required" {
                            "existing_jj_repository_required"
                        } else {
                            "managed_repository_unavailable"
                        },
                    ));
                }
                _ => return Ok(denied("managed_repository_unavailable")),
            };
            let id = dispatch.context().run_id.clone();
            if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return Ok(denied("managed_identity_invalid"));
            }
            let parent = temp.join(format!("demi-jj-{id}"));
            let w = ManagedWorkspace {
                id: id.clone(),
                repository: repo.clone(),
                name: format!("demi-{id}"),
                path: parent.join("workspace"),
                owned_parent: parent,
                identity: None,
                parent_identity: None,
                origin: dispatch.context().clone(),
                base_commit: base_commit.to_ascii_lowercase(),
                head_commit: None,
                result_commit: None,
                result_origin: None,
                conflicts: None,
                validation: None,
                state: WorkspaceState::Creating,
            };
            (
                repo,
                WorkspaceAction::Create {
                    workspace: Box::new(w),
                },
            )
        }
        Arguments::Collect {
            workspace_id,
            validation,
        } => {
            let Ok(w) = store.managed_workspace(root, &workspace_id).await else {
                return Ok(denied("managed_workspace_unowned"));
            };
            if validation.trim().is_empty() || validation.len() > 2048 || validation.contains('\0')
            {
                return Ok(denied("validation_evidence_required"));
            }
            (
                w.repository,
                WorkspaceAction::Collect {
                    workspace_id,
                    validation,
                },
            )
        }
        Arguments::Integrate {
            workspace_id,
            target_id,
            expected_target_commit,
        } => {
            let Ok(w) = store.managed_workspace(root, &workspace_id).await else {
                return Ok(denied("managed_workspace_unowned"));
            };
            (
                w.repository,
                WorkspaceAction::Integrate {
                    workspace_id,
                    target_id,
                    expected_target_commit,
                },
            )
        }
        Arguments::Cleanup { workspace_id } => {
            let Ok(w) = store.managed_workspace(root, &workspace_id).await else {
                return Ok(denied("managed_workspace_unowned"));
            };
            (w.repository, WorkspaceAction::Cleanup { workspace_id })
        }
    };
    let handoff = if let WorkspaceAction::Integrate { workspace_id, .. } = &action {
        store.managed_workspace(root, workspace_id).await.ok()
    } else {
        None
    };
    let lease = match store
        .begin_managed_workspace_operation(dispatch, repo, action)
        .await
    {
        Ok(lease) => lease,
        Err(e) => {
            let code = match e.to_string().as_str() {
                "managed_integration_requires_owned_target" => {
                    "managed_integration_requires_owned_target"
                }
                "managed_repository_in_use" => "managed_repository_in_use",
                "managed_repository_worker_unjoined" => "managed_repository_worker_unjoined",
                "managed_repository_interrupted_user" => "managed_repository_interrupted_user",
                "managed_target_mismatch" => "managed_target_mismatch",
                "managed_repository_substituted" => "managed_repository_substituted",
                "managed_repository_busy_or_unknown" => "managed_repository_busy_or_unknown",
                _ => "managed_ownership_or_state_denied",
            };
            if let Some(source) = handoff {
                return Ok(output(
                    json!({"error":code,"target_updated":false,"source_workspace_id":source.id,"source_result_commit":source.result_commit,"validation_not_verified":true,"guidance":"Managed integration accepts only an owned Ready target and its exact expected head. Integration checkout was not dispatched. Hand the immutable source result to a worker for deliberate integration/validation under ordinary authority, or create an owned target. Never automatically replay an uncertain operation."}),
                ));
            }
            return Ok(denied(code));
        }
    };
    let mut effect = false;
    // A snapshot may mutate jj metadata without dispatching integration checkout.
    // Track the latter separately so refusal handoff never erases that uncertainty.
    let mut integration_dispatched = false;
    let result = perform(
        store,
        dispatch,
        &stop,
        &lease,
        &mut effect,
        &mut integration_dispatched,
    )
    .await;
    let (updates, mut value, observed) = match result {
        Ok((updates, value)) => (updates, value, !stop.is_requested()),
        Err(e) => {
            let code = match e.to_string().as_str() {
                "jj_executable_required" => "jj_executable_required",
                "managed_target_dirty_or_changed" => "managed_target_dirty_or_changed",
                "managed_workspace_substituted" | "managed_path_substituted" => {
                    "managed_workspace_substituted"
                }
                "managed_result_dirty_or_changed" => "managed_result_dirty_or_changed",
                "managed_result_retention_changed" => "managed_result_retention_changed",
                _ => "managed_operation_failed_inspect_before_retry",
            };
            let mut value = json!({"error":code,"operation_id":dispatch.invocation_id(),"effect_may_have_occurred":effect,"guidance":"Inspect durable operation observations; no automatic replay, cleanup, or success inference."});
            if let Some(source) = &handoff {
                value["source_workspace_id"] = json!(source.id);
                value["source_result_commit"] = json!(source.result_commit);
                value["validation_not_verified"] = json!(true);
                // false means no integration checkout was dispatched, NOT that
                // no jj metadata effect occurred. After possible dispatch, null
                // preserves uncertainty even if the command reported an error.
                value["target_updated"] = json!((!integration_dispatched).then_some(false));
                value["guidance"] = json!(
                    "target_updated describes integration checkout only, not snapshot metadata effects. Null means checkout may have occurred. Preserve the immutable source result for deliberate worker investigation/validation. Inspect durable observations; never automatically replay an uncertain operation."
                );
            }
            (vec![], value, false)
        }
    };
    value["operation_id"] = json!(dispatch.invocation_id());
    let published = store
        .finish_managed_workspace_operation(dispatch, lease, updates, observed, !effect)
        .await?;
    if observed && !published {
        return Ok(denied("managed_operation_fenced_observation_retained"));
    }
    Ok(output(value))
}

async fn perform(
    store: &Store,
    dispatch: &NativeToolDispatch,
    stop: &NativeStop,
    lease: &WorkspaceLease,
    effect: &mut bool,
    integration_dispatched: &mut bool,
) -> Result<(Vec<ManagedWorkspace>, Value)> {
    let op = lease.operation();
    let repo = op.repository.clone();
    task_execution::blocking(move || -> Result<()> {
        ensure!(
            identity(&repo.store)? == repo.identity,
            "managed_repository_substituted"
        );
        Ok(())
    })
    .await
    .map_err(|_| anyhow!("managed_repository_unavailable"))??;
    match &op.action {
        WorkspaceAction::Create { workspace } => {
            let mut w = *workspace.clone();
            // Query with ignored working copy: never snapshot/overwrite user dirt.
            let resolved = jj(
                store,
                dispatch,
                stop,
                lease,
                &w.repository.root,
                &[
                    "--ignore-working-copy",
                    "log",
                    "--no-graph",
                    "--revisions",
                    &w.base_commit,
                    "--template",
                    "commit_id",
                ],
            )
            .await?;
            ensure!(resolved == w.base_commit, "managed_base_commit_missing");
            let parent = w.owned_parent.clone();
            w.parent_identity = Some(
                task_execution::blocking(move || -> Result<_> {
                    fs::DirBuilder::new().mode(0o700).create(&parent)?;
                    identity(&parent)
                })
                .await
                .map_err(|_| anyhow!("managed_location_unavailable"))??,
            );
            // Parent creation is non-destructive; do not reuse any existing path.
            ensure!(
                !stop.is_requested() && store.native_tool_live(dispatch).await?,
                "managed_operation_fenced"
            );
            *effect = true;
            // jj requires working-copy updates for the NEW workspace. Do not use
            // --ignore-working-copy: that creates partial state and then fails.
            // Snapshotting a non-stale anchor may change metadata, not its files;
            // the common launch override refuses stale anchors instead of checkout.
            // The new workspace still uses only the already-resolved exact base.
            jj(
                store,
                dispatch,
                stop,
                lease,
                &w.repository.root,
                &[
                    "workspace",
                    "add",
                    "--no-colocate",
                    "--sparse-patterns",
                    "full",
                    "--name",
                    &w.name,
                    "--revision",
                    &w.base_commit,
                    w.path
                        .to_str()
                        .ok_or_else(|| anyhow!("invalid managed path"))?,
                ],
            )
            .await?;
            let path = w.path.clone();
            w.identity = Some(
                task_execution::blocking(move || identity(&path))
                    .await
                    .map_err(|_| anyhow!("managed_workspace_unavailable"))??,
            );
            check_workspace(w.clone()).await?;
            let (head, conflict) = snapshot(store, dispatch, stop, lease, &w.path, true).await?;
            w.head_commit = Some(head);
            w.conflicts = Some(conflict);
            w.state = WorkspaceState::Ready;
            Ok((vec![w.clone()], brief(&w)))
        }
        WorkspaceAction::Collect {
            workspace_id,
            validation,
        } => {
            let mut w = check_workspace(
                store
                    .managed_workspace(&op.origin.root_id, workspace_id)
                    .await?,
            )
            .await?;
            registered(store, dispatch, stop, lease, &w).await?;
            *effect = true; // jj snapshots files, even though it looks like a read.
            let (commit, conflict) = snapshot(store, dispatch, stop, lease, &w.path, false).await?;
            // Retain the exact object independently of workspace registration.
            // Never move/reuse a preexisting bookmark or rely on this moving name
            // as result identity; the ledger retains the full commit ID.
            let bookmark = format!("demi-result-{}", w.id);
            jj(
                store,
                dispatch,
                stop,
                lease,
                &w.path,
                &[
                    "--ignore-working-copy",
                    "bookmark",
                    "create",
                    "--revision",
                    &commit,
                    &bookmark,
                ],
            )
            .await?;
            w.head_commit = Some(commit.clone());
            w.result_commit = Some(commit);
            w.result_origin = Some(dispatch.context().clone());
            w.conflicts = Some(conflict);
            w.validation = Some(validation.clone());
            w.state = WorkspaceState::Collected;
            Ok((vec![w.clone()], brief(&w)))
        }
        WorkspaceAction::Integrate {
            workspace_id,
            target_id,
            expected_target_commit,
        } => {
            let source = check_workspace(
                store
                    .managed_workspace(&op.origin.root_id, workspace_id)
                    .await?,
            )
            .await?;
            let mut target = check_workspace(
                store
                    .managed_workspace(&op.origin.root_id, target_id)
                    .await?,
            )
            .await?;
            registered(store, dispatch, stop, lease, &source).await?;
            registered(store, dispatch, stop, lease, &target).await?;
            ensure!(
                snapshot(store, dispatch, stop, lease, &target.path, true)
                    .await?
                    .0
                    == *expected_target_commit,
                "managed_target_dirty_or_changed"
            );
            // Snapshot is itself a jj mutation. A mismatch refuses checkout/merge,
            // preserving all dirty bytes; it is not proof that no effect happened.
            *effect = true;
            ensure!(
                snapshot(store, dispatch, stop, lease, &target.path, false)
                    .await?
                    .0
                    == *expected_target_commit,
                "managed_target_dirty_or_changed"
            );
            check_workspace(target.clone()).await?;
            // Conservatively mark before entering the command runner: a failed
            // observation after dispatch cannot prove the target was unchanged.
            *integration_dispatched = true;
            jj(
                store,
                dispatch,
                stop,
                lease,
                &target.path,
                &[
                    "new",
                    expected_target_commit,
                    source
                        .result_commit
                        .as_deref()
                        .ok_or_else(|| anyhow!("result missing"))?,
                    "--message",
                    "Demi integration: requires validation",
                ],
            )
            .await?;
            let (head, conflict) =
                snapshot(store, dispatch, stop, lease, &target.path, true).await?;
            target.head_commit = Some(head);
            target.conflicts = Some(conflict);
            let mut value = brief(&target);
            value["source_result_commit"] = json!(source.result_commit);
            value["requires_validation"] = json!(true);
            value["guidance"] = json!(
                "Text merge is not semantic correctness. Delegate an owned-target worker to inspect conflicts, run appropriate tests and repair if needed, then collect with validation evidence."
            );
            Ok((vec![target], value))
        }
        WorkspaceAction::Cleanup { workspace_id } => {
            let mut w = check_workspace(
                store
                    .managed_workspace(&op.origin.root_id, workspace_id)
                    .await?,
            )
            .await?;
            registered(store, dispatch, stop, lease, &w).await?;
            let retained = jj(
                store,
                dispatch,
                stop,
                lease,
                &w.path,
                &[
                    "--ignore-working-copy",
                    "log",
                    "--no-graph",
                    "--revisions",
                    &format!("demi-result-{}", w.id),
                    "--template",
                    "commit_id",
                ],
            )
            .await?;
            ensure!(
                Some(&retained) == w.result_commit.as_ref(),
                "managed_result_retention_changed"
            );
            // Refuse preexisting dirty snapshots before forgetting registration.
            ensure!(
                snapshot(store, dispatch, stop, lease, &w.path, true)
                    .await?
                    .0
                    == *w
                        .result_commit
                        .as_ref()
                        .ok_or_else(|| anyhow!("result missing"))?,
                "managed_result_dirty_or_changed"
            );
            *effect = true;
            ensure!(
                snapshot(store, dispatch, stop, lease, &w.path, false)
                    .await?
                    .0
                    == *w
                        .result_commit
                        .as_ref()
                        .ok_or_else(|| anyhow!("result missing"))?,
                "managed_result_dirty_or_changed"
            );
            check_workspace(w.clone()).await?;
            jj(
                store,
                dispatch,
                stop,
                lease,
                &w.repository.root,
                &["--ignore-working-copy", "workspace", "forget", &w.name],
            )
            .await?;
            w.state = WorkspaceState::Forgotten;
            Ok((vec![w.clone()], brief(&w)))
        }
    }
}
