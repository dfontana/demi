use super::*;
use crate::daemon::test_support::{director_record, record, scratch_daemon};
use demi_adapters::pi::PiHarness;
use demi_protocol::project::ProjectCreateStatusParams;

mod mcp;

fn setup() -> (tempfile::TempDir, Arc<Daemon>, AgentId) {
    let (dir, mut d) = scratch_daemon();
    let data = d.cfg.paths.data.clone();
    // Only the pure launcher validator is exercised. No process starts.
    Arc::get_mut(&mut d).unwrap().cfg.harness = Arc::new(PiHarness {
        command: vec!["pi".into()],
        data,
    });
    std::fs::create_dir_all(d.cfg.paths.state.join("agents")).unwrap();
    let mut director = director_record("director".into());
    director.cwd = dir.path().join("general-fixture");
    std::fs::create_dir(&director.cwd).unwrap();
    director.spec.cwd = director.cwd.clone();
    d.reg.insert_agent(&director).unwrap();
    (dir, d, director.id)
}

#[test]
fn options_show_actual_default_chain_and_only_scoped_valid_hints() {
    use crate::registry::Reported;
    let (_dir, mut d, root_id) = setup();
    let absent = d.project_launch_options(&root_id).unwrap();
    assert_eq!(
        (absent.default_model, absent.default_thinking),
        (None, None)
    );
    assert!(absent.observed_models.is_empty());
    assert_eq!(
        absent.thinking_levels,
        ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
    );
    let cfg = &mut Arc::get_mut(&mut d).unwrap().cfg;
    cfg.defaults.model = Some("config/fallback".into());
    cfg.defaults.thinking = Some("high".into());
    d.reg.set_reported(
        &root_id,
        Reported {
            model: Some("root/native".into()),
            thinking: Some("max".into()),
        },
    );
    assert_eq!(
        d.project_launch_options(&root_id)
            .unwrap()
            .default_model
            .as_deref(),
        Some("config/fallback")
    );
    d.reg.set_lifecycle(&root_id, &Lifecycle::Running).unwrap();
    let mut worker = record("within".into());
    worker.parent_id = Some(root_id.clone());
    worker.model = Some("recorded/nested/id".into());
    worker.spec.model = worker.model.clone();
    d.reg.insert_agent(&worker).unwrap();
    d.reg.set_reported(
        &worker.id,
        Reported {
            model: Some("unsafe/with*".into()),
            thinking: None,
        },
    );
    let mut outsider = director_record("unrelated".into());
    outsider.spec.model = Some("other/root".into());
    d.reg.insert_agent(&outsider).unwrap();
    let choices = d.project_launch_options(&root_id).unwrap();
    assert_eq!(choices.default_model.as_deref(), Some("root/native"));
    assert_eq!(choices.default_thinking.as_deref(), Some("high"));
    assert_eq!(
        choices
            .observed_models
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        ["config/fallback", "recorded/nested/id", "root/native"]
            .map(str::to_owned)
            .into()
    );
    assert!(d.project_launch_options(&worker.id).is_err());
    assert!(d.project_launch_options(&"missing".into()).is_err());
    assert_eq!(d.reg.agents().unwrap().len(), 3);
    assert!(d.reg.queue().unwrap().is_empty());
    assert!(!d.cfg.paths.data.join("pi-sessions").exists());
}

#[tokio::test]
async fn invalid_options_or_launcher_conflict_refuse_before_birth() {
    let (_dir, mut d, director_id) = setup();
    for (model, thinking) in [
        (Some("--provider/fixture"), None),
        (Some("fixture/model*"), None),
        (None, Some("High")),
    ] {
        let p = ProjectCreateParams {
            files: None,
            director_id: director_id.clone(),
            operation_id: ulid(),
            text: "Discuss it".into(),
            model: model.map(str::to_owned),
            thinking: thinking.map(str::to_owned),
            repository: None,
            mcp: None,
        };
        assert!(matches!(
            d.create_lightweight_project(p.clone()).await,
            Err(TxError::Refused(_))
        ));
        assert_eq!(
            d.reg
                .project_create_status(ProjectCreateStatusParams {
                    director_id: p.director_id,
                    operation_id: p.operation_id,
                })
                .unwrap(),
            None
        );
    }
    let cfg = &mut Arc::get_mut(&mut d).unwrap().cfg;
    cfg.harness = Arc::new(PiHarness {
        command: vec!["pi".into(), "--api-key=synthetic".into()],
        data: cfg.paths.data.clone(),
    });
    assert!(d.cfg.harness.supports_lightweight());
    assert!(d.project_launch_options(&director_id).is_err());
    let p = ProjectCreateParams {
        files: None,
        director_id,
        operation_id: ulid(),
        text: "Discuss it".into(),
        model: Some("fixture/model".into()),
        thinking: None,
        repository: None,
        mcp: None,
    };
    let err = d.create_lightweight_project(p).await.unwrap_err();
    assert!(
        matches!(err, TxError::Refused(reason) if !reason.contains("synthetic") && reason.contains("overrides are unavailable"))
    );
    assert_eq!(d.reg.agents().unwrap().len(), 1);
    assert!(d.reg.queue().unwrap().is_empty());
}

#[tokio::test]
async fn state_inside_repository_refuses_before_birth_but_not_an_exact_historical_receipt() {
    let (dir, d, director_id) = setup();
    std::fs::create_dir(dir.path().join(".jj")).unwrap();
    let p = ProjectCreateParams {
        files: None,
        director_id,
        operation_id: ulid(),
        text: "/tmp/a target is conversation text".into(),
        model: None,
        thinking: None,
        repository: None,
        mcp: None,
    };
    let error = d.create_lightweight_project(p.clone()).await.unwrap_err();
    assert!(matches!(error, TxError::Refused(reason) if reason.contains("inside a repository")));
    let status = ProjectCreateStatusParams {
        director_id: p.director_id.clone(),
        operation_id: p.operation_id.clone(),
    };
    assert_eq!(d.reg.project_create_status(status.clone()).unwrap(), None);
    assert_eq!(d.reg.agents().unwrap().len(), 1);
    assert!(d.reg.queue().unwrap().is_empty());
    assert!(
        d.cfg
            .paths
            .state
            .join("agents")
            .read_dir()
            .unwrap()
            .next()
            .is_none()
    );
    assert!(!d.cfg.paths.data.join("pi-sessions").exists());
    let db = rusqlite::Connection::open(d.cfg.paths.db()).unwrap();
    let schema: String = db
        .query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(schema, "2");

    // Freeze an already-confirmed receipt; retry still returns that receipt
    // even if current location/profile prerequisites cannot launch again.
    let mut lead = record("previous-lead".into());
    lead.parent_id = Some(p.director_id.clone());
    lead.cwd = d.cfg.paths.agent_dir(&lead.id).join("planning");
    lead.spec.cwd = lead.cwd.clone();
    let (saved, _) = d
        .reg
        .insert_lightweight_project(&p, &mut lead, &LaunchIntent::default(), None, None)
        .unwrap();
    assert_eq!(
        d.reg.project_create_status(status).unwrap(),
        Some(saved.clone())
    );
    assert_eq!(d.create_lightweight_project(p).await.unwrap(), saved);
    assert!(
        d.prepare_planning_cwd(&lead)
            .unwrap_err()
            .contains("inside a repository")
    );
    assert!(!lead.cwd.exists());
}

#[tokio::test]
async fn new_project_requires_a_prompt_not_another_sessions_command() {
    let (_dir, d, director_id) = setup();
    for text in ["  /model", "/review input", "/skill:fixture/nested"] {
        let opening = ProjectCreateParams {
            files: None,
            director_id: director_id.clone(),
            operation_id: ulid(),
            text: text.into(),
            model: None,
            thinking: None,
            repository: None,
            mcp: None,
        };
        assert!(
            matches!(d.create_lightweight_project(opening).await, Err(TxError::Refused(reason)) if reason.contains("not a command"))
        );
    }
    assert!(
        d.validate_lightweight_opening("/home/example/repo is the target", false)
            .is_ok()
    );
    assert!(
        d.validate_lightweight_opening("!echo not a turn", false)
            .is_err()
    );
}

fn setup_repository() -> (tempfile::TempDir, Arc<Daemon>, AgentId, AgentId) {
    let (temp, mut d, director) = setup();
    let cfg = &mut Arc::get_mut(&mut d).unwrap().cfg;
    cfg.limits = Arc::new(crate::config::LiveLimits::fixed(crate::config::Limits {
        max_running: std::num::NonZeroU32::new(1).unwrap(),
        ..crate::config::Limits::default()
    }));
    let home = temp.path().join("jj-home");
    std::fs::create_dir(&home).unwrap();
    cfg.jj.env = ["HOME", "XDG_CONFIG_HOME", "JJ_CONFIG"]
        .map(|name| (name.into(), home.to_str().unwrap().into()))
        .into();
    cfg.jj.env.extend([
        ("JJ_USER".into(), "Demi Fixture".into()),
        ("JJ_EMAIL".into(), "fixture@example.invalid".into()),
    ]);
    let mut blocker = record("blocker".into());
    blocker.lifecycle = Lifecycle::Starting;
    d.reg.insert_agent(&blocker).unwrap();
    (temp, d, director, blocker.id)
}

fn init_repository(d: &Daemon, path: &Path) {
    let init = std::process::Command::new(&d.cfg.jj.program)
        .envs(d.cfg.jj.env.iter().map(|(k, v)| (k, v)))
        .args(["git", "init"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
}

#[tokio::test]
async fn only_one_exact_operation_can_adopt_the_files_and_queue_an_opening() {
    use demi_protocol::attachment::{
        AttachmentDraft, AttachmentFile, AttachmentWriteParams, ProjectAttachmentBeginParams,
        ProjectAttachments,
    };

    // Keep the launch queued: the creation receipt must precede any writer.
    let (temp, d, other, _) = setup_repository();
    let root = director_record(AgentId(ulid()));
    d.reg.insert_agent(&root).unwrap();
    let draft = AttachmentDraft {
        id: root.id.clone(),
        draft_id: ulid(),
        cache_generation: d.attachments.generation.clone(),
        authority: None,
    };
    let batch = Hub::project_begin(
        &d,
        ProjectAttachmentBeginParams {
            draft: draft.clone(),
            files: ["one.txt", "two.txt"]
                .into_iter()
                .map(|name| AttachmentFile {
                    name: name.to_owned(),
                })
                .collect(),
        },
    )
    .unwrap();
    for file in 0..2 {
        Hub::write(
            &d,
            AttachmentWriteParams {
                import_id: batch.import_id.clone(),
                file,
                data: "eA==".into(),
            },
        )
        .unwrap();
    }
    let refs = Hub::commit(&d, batch.clone()).unwrap();
    let repo = temp.path().join("project source");
    init_repository(&d, &repo);
    let opening = ProjectCreateParams {
        director_id: root.id.clone(),
        operation_id: ulid(),
        text: String::new(),
        files: Some(ProjectAttachments {
            draft,
            attachments: refs.into_iter().map(|r| r.id).collect(),
        }),
        model: Some("fixture/model".into()),
        thinking: Some("high".into()),
        repository: Some(repo.to_str().unwrap().into()),
        mcp: None,
    };
    let status = ProjectCreateStatusParams {
        director_id: root.id.clone(),
        operation_id: opening.operation_id.clone(),
    };
    for bad in [
        ProjectCreateParams {
            director_id: other,
            ..opening.clone()
        },
        ProjectCreateParams {
            text: "/help".into(),
            ..opening.clone()
        },
        ProjectCreateParams {
            repository: Some("relative".into()),
            ..opening.clone()
        },
        ProjectCreateParams {
            model: Some("bad".into()),
            ..opening.clone()
        },
    ] {
        assert!(matches!(
            d.create_lightweight_project(bad).await,
            Err(TxError::Refused(_))
        ));
        assert_eq!(d.reg.project_create_status(status.clone()).unwrap(), None);
        assert!(d.reg.queue().unwrap().is_empty());
    }

    // Duplicate operations agree; another operation cannot acquire the same
    // references even when both were sent before either receipt was read.
    let (first, duplicate, racing) = tokio::join!(
        biased;
        d.create_lightweight_project(opening.clone()),
        d.create_lightweight_project(opening.clone()),
        d.create_lightweight_project(ProjectCreateParams { operation_id: ulid(), ..opening.clone() })
    );
    let created = first.unwrap();
    assert_eq!(created, duplicate.unwrap());
    assert!(matches!(racing, Err(TxError::Refused(_))));
    assert_eq!(
        d.reg.project_create_status(status).unwrap(),
        Some(created.clone())
    );
    assert_eq!(created.name, "Project");
    let mut changed = opening.clone();
    changed.files.as_mut().unwrap().attachments.reverse();
    for mismatch in [
        changed,
        ProjectCreateParams {
            files: None,
            ..opening.clone()
        },
        ProjectCreateParams {
            text: "other".into(),
            ..opening.clone()
        },
        ProjectCreateParams {
            repository: None,
            ..opening.clone()
        },
        ProjectCreateParams {
            thinking: None,
            ..opening.clone()
        },
    ] {
        assert!(matches!(
            d.create_lightweight_project(mismatch).await,
            Err(TxError::Refused(reason)) if reason.contains("different intent")
        ));
    }
    // A late aborted transfer must not revoke the committed opening.
    Hub::cancel(&d, batch).unwrap();
    let mut pending = d.reg.queue().unwrap();
    assert_eq!(pending.len(), 1);
    let (lead, _, intent) = pending.pop().unwrap();
    assert_eq!(lead, created.lead_id);
    assert!(d.reg.matches_opening(&lead, &intent).unwrap());
    let prompt = intent.prompt.unwrap();
    let witnesses = prompt.files.as_ref().unwrap();
    assert_eq!(witnesses.lead_id, lead);
    assert_eq!(witnesses.files, opening.files.clone().unwrap());
    assert!(prompt.text.is_empty());
    assert!(
        Hub::project_prompt(&d, witnesses, &prompt.text)
            .unwrap()
            .contains("Attached files")
    );
    assert_eq!(
        d.create_lightweight_project(opening).await.unwrap(),
        created
    );
}

#[tokio::test]
async fn shared_auxiliary_work_does_not_inherit_a_checkout_or_bypass_a_bound_source() {
    let (tmp, d, director, _blocker) = setup_repository();
    let repo = tmp.path().canonicalize().unwrap().join("bound");
    init_repository(&d, &repo);
    let project = d
        .create_lightweight_project(bound_params(&director, &repo))
        .await
        .unwrap();
    let lead = d.reg.require_agent(&project.lead_id).unwrap();
    d.prepare_planning_cwd(&lead).unwrap();
    let general = d.reg.require_agent(&director).unwrap();
    assert!(general.workspace_id.is_none());
    let spec = |cwd: &Path, workspace: Option<serde_json::Value>| {
        serde_json::from_value(serde_json::json!({
            "role":"worker", "cwd":cwd, "task":"Read and coordinate",
            "workspace":workspace,
        }))
        .unwrap()
    };
    for cwd in [&lead.cwd, &general.cwd, &repo] {
        let spawned = d.spawn(spec(cwd, None), Some(&lead.id)).await.unwrap();
        let child = d.reg.require_agent(&spawned.id).unwrap();
        assert_eq!(child.cwd, cwd.canonicalize().unwrap());
        assert!(
            child.workspace_id.is_none(),
            "a cwd is not a workspace grant"
        );
    }
    assert!(d.reg.workspaces().unwrap().is_empty());
    // A repo later initialized inside the actual scratch location still
    // cannot make that application directory a placement source.
    init_repository(&d, &lead.cwd);
    let alias = tmp.path().join("linked scratch checkout");
    link_repository(&d, &lead.cwd.canonicalize().unwrap(), alias.clone());
    assert!(
        d.spawn(spec(&lead.cwd, None), Some(&lead.id))
            .await
            .unwrap_err()
            .contains("inside a repository")
    );
    for cwd in [&lead.cwd, &alias] {
        assert!(
            d.spawn(
                spec(
                    cwd,
                    Some(serde_json::json!({"kind":"isolated", "base":"@"}))
                ),
                Some(&lead.id)
            )
            .await
            .unwrap_err()
            .contains("private agent state")
        );
    }
    assert!(d.reg.workspaces().unwrap().is_empty());
}

fn link_repository(d: &Daemon, repo: &Path, path: PathBuf) {
    let pin = d.cfg.jj.resolve(repo, "@").unwrap();
    d.cfg
        .jj
        .create_from(
            &crate::workspace::Plan {
                repo: repo.to_owned(),
                path,
                name: "external-linked".into(),
            },
            repo,
            &pin,
        )
        .unwrap();
}

fn bound_params(director: &AgentId, source: &Path) -> ProjectCreateParams {
    ProjectCreateParams {
        files: None,
        director_id: director.clone(),
        operation_id: ulid(),
        text: "  Owner prompt only  \n".into(),
        model: None,
        thinking: None,
        repository: Some(source.to_str().unwrap().into()),
        mcp: None,
    }
}

#[tokio::test]
async fn binding_rejects_subdirs_unregistered_checkouts_and_managed_store_owners() {
    let (tmp, d, director, _blocker) = setup_repository();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    let external_link = root.join("external from managed");
    let managed_owner = crate::util::canonical_with_missing_tail(&d.cfg.paths.workspaces())
        .unwrap()
        .join("managed");
    std::fs::create_dir_all(managed_owner.parent().unwrap()).unwrap();
    init_repository(&d, &managed_owner);
    link_repository(&d, &managed_owner, external_link.clone());
    assert!(d.cfg.jj.exact_board_store(&external_link).is_some());
    init_repository(&d, &repo);
    let unregistered = root.join("copied workspace");
    let linked = root.join("linked");
    link_repository(&d, &repo, linked.clone());
    std::fs::rename(linked, &unregistered).unwrap();
    let subdir = repo.join("nested");
    std::fs::create_dir(&subdir).unwrap();
    for (path, expected) in [
        (Path::new("relative"), "absolute"),
        (&subdir, "exact root"),
        (&unregistered, "registered JJ checkout"),
        (&managed_owner, "outside Demi-managed"),
        (&external_link, "outside Demi-managed"),
    ] {
        let p = bound_params(&director, path);
        assert!(
            matches!(d.create_lightweight_project(p.clone()).await, Err(TxError::Refused(msg)) if msg.contains(expected)),
            "{path:?}"
        );
        assert!(d.reg.replayed_lightweight_create(&p).unwrap().is_none());
    }
    assert!(d.reg.queue().unwrap().is_empty());
    assert!(d.reg.known_board_stores().unwrap().is_empty());
}

#[tokio::test]
async fn queued_direct_workspace_rechecks_bound_store_even_at_the_same_path() {
    let (tmp, d, director, blocker) = setup_repository();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("repo with spaces");
    init_repository(&d, &repo);
    let linked = root.join("other checkout in same store");
    link_repository(&d, &repo, linked.clone());
    let nested = repo.join("nested");
    std::fs::create_dir(&nested).unwrap();
    let through = root.join("alias through subdirectory");
    std::os::unix::fs::symlink(&nested, &through).unwrap();
    let alias = through.join("..");
    let other_nested = linked.join("nested");
    std::fs::create_dir(&other_nested).unwrap();
    let substitute = repo.join("substitute");
    std::os::unix::fs::symlink(&other_nested, &substitute).unwrap();
    // Lexically this is the bound root; after following the symlink it is not.
    let substitute = substitute.join("..");
    let before = d.cfg.jj.resolve(&repo, "@").unwrap();
    std::fs::write(nested.join("unsnapshotted"), "owner's change").unwrap();
    let p = bound_params(&director, &alias);
    let created = d.create_lightweight_project(p.clone()).await.unwrap();
    let lead = d.reg.require_agent(&created.lead_id).unwrap();
    let binding = d.reg.project_repository(&lead.id).unwrap().unwrap();
    assert_eq!(Path::new(&binding.source), repo);
    assert_eq!(
        d.reg.queue().unwrap()[0].2.prompt.as_ref().unwrap().text,
        p.text
    );
    assert_eq!(d.cfg.jj.resolve(&repo, "@").unwrap(), before);
    assert_eq!(
        d.owner_row(&lead).unwrap().project_repository.as_deref(),
        Some(binding.source.as_str())
    );
    assert_eq!(d.reg.row(&lead).unwrap().project_repository, None);
    assert!(lead.workspace_id.is_none());
    assert!(!lead.cwd.exists());
    assert!(d.reg.known_board_stores().unwrap().is_empty());

    let implementation = |source: &Path| {
        serde_json::from_value(serde_json::json!({
            "role":"worker", "cwd":source, "task":"Implement the plan",
            "workspace":{"kind":"isolated", "base":"@"},
        }))
        .unwrap()
    };
    for wrong in [&linked, &nested, &substitute] {
        assert!(
            d.spawn(implementation(wrong), Some(&lead.id))
                .await
                .unwrap_err()
                .contains("exact bound repository"),
            "{wrong:?}"
        );
    }
    assert_eq!(d.cfg.jj.resolve(&repo, "@").unwrap(), before);
    let queued = d
        .spawn(implementation(&alias), Some(&lead.id))
        .await
        .unwrap();
    let worker = d.reg.require_agent(&queued.id).unwrap();
    assert_eq!(worker.lifecycle, Lifecycle::Queued);
    let ws = d
        .reg
        .workspace(worker.workspace_id.as_ref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(ws.source_root.as_deref(), Some(repo.as_path()));
    assert_eq!(ws.creator_id.as_ref(), Some(&worker.id));
    assert_eq!(ws.project_lead_id.as_ref(), Some(&lead.id));
    assert!(!ws.path.exists());

    std::fs::rename(&repo, root.join("old checkout to keep its inode live")).unwrap();
    init_repository(&d, &repo);
    let replacement = d.cfg.jj.exact_board_store(&repo).unwrap();
    assert_eq!(replacement.root, binding.store.root);
    assert_ne!(replacement.inode, binding.store.inode);
    let head = d.cfg.jj.resolve(&repo, "@").unwrap();
    std::fs::write(repo.join("unsnapshotted"), "new source change").unwrap();
    // Pending and new requests both refuse the replacement, but the exact
    // create receipt (including the now-dangling alias spelling) still replays.
    assert_eq!(
        d.create_lightweight_project(p.clone()).await.unwrap(),
        created
    );
    let changed = ProjectCreateParams {
        repository: Some(binding.source.clone()),
        ..p
    };
    assert!(
        matches!(d.create_lightweight_project(changed).await, Err(TxError::Refused(reason)) if reason.contains("different intent"))
    );
    assert!(
        d.spawn(implementation(&repo), Some(&lead.id))
            .await
            .unwrap_err()
            .contains("no longer matches")
    );
    // Hold the opening so freeing capacity exercises only the queued worker.
    assert!(
        d.cancel_queued(&lead.id, demi_protocol::daemon::StopMode::Park)
            .unwrap()
    );
    d.reg
        .set_lifecycle(&blocker, &Lifecycle::Parked { auto: None })
        .unwrap();
    d.drain_queue();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Lifecycle::Failed { message } =
                d.reg.require_agent(&worker.id).unwrap().lifecycle
            {
                assert!(message.contains("no longer matches"), "{message}");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!ws.path.exists());
    assert!(d.reg.latest_launch(&worker.id).unwrap().is_none());
    assert_eq!(d.cfg.jj.resolve(&repo, "@").unwrap(), head);
    assert!(
        d.prepare_planning_cwd(&lead).is_ok(),
        "drift cannot stop planning"
    );
}

#[tokio::test]
async fn nested_placement_keeps_the_implementation_lineage_in_the_bound_store() {
    let (tmp, mut d, director, _blocker) = setup_repository();
    let root = tmp.path().canonicalize().unwrap();
    let data = root.join("real-data");
    std::fs::create_dir_all(data.join("workspaces")).unwrap();
    let alias = root.join("data-alias");
    std::os::unix::fs::symlink(&data, &alias).unwrap();
    Arc::get_mut(&mut d).unwrap().cfg.paths.data = alias;
    let repo = root.join("bound store");
    let other = root.join("different store");
    init_repository(&d, &repo);
    init_repository(&d, &other);
    let bound = d
        .create_lightweight_project(bound_params(&director, &repo))
        .await
        .unwrap();
    let spec = |cwd: &Path| {
        serde_json::from_value(serde_json::json!({
            "role":"worker", "cwd":cwd, "task":"Implement",
            "workspace":{"kind":"isolated", "base":"@"},
        }))
        .unwrap()
    };
    let child = d.spawn(spec(&repo), Some(&bound.lead_id)).await.unwrap();
    let child_ws = d
        .reg
        .require_agent(&child.id)
        .unwrap()
        .workspace_id
        .unwrap();
    let ws = d.reg.workspace(&child_ws).unwrap().unwrap();
    // Materialize normal placement in the fixture without starting a writer.
    let colocated = d
        .cfg
        .jj
        .create_from(
            &crate::workspace::Plan::from(&ws),
            &repo,
            ws.base_commit.as_deref().unwrap(),
        )
        .unwrap();
    d.reg.set_workspace_created(&child_ws, colocated).unwrap();
    let implementation = d.reg.require_agent(&child.id).unwrap();
    assert!(
        d.review_target(&implementation, Some(child_ws.clone()))
            .await
            .unwrap()
            .is_none()
    );
    let lead = d.reg.require_agent(&bound.lead_id).unwrap();
    assert!(d.can_join_workspace(Some(&lead), &ws).is_err());
    assert!(
        d.spawn(spec(&other), Some(&child.id))
            .await
            .unwrap_err()
            .contains("exact bound repository")
    );
    let grandchild = d.spawn(spec(&ws.path), Some(&child.id)).await.unwrap();
    let nested = d
        .reg
        .require_agent(&grandchild.id)
        .unwrap()
        .workspace_id
        .unwrap();
    let nested_ws = d.reg.workspace(&nested).unwrap().unwrap();
    assert_eq!(nested_ws.repo_root, repo);
    assert_eq!(nested_ws.source_root.as_ref(), Some(&ws.path));
    assert_eq!(nested_ws.project_lead_id.as_ref(), Some(&bound.lead_id));
    assert_eq!(nested_ws.creator_id.as_ref(), Some(&grandchild.id));
    let colocated = d
        .cfg
        .jj
        .create_from(
            &crate::workspace::Plan::from(&nested_ws),
            &ws.path,
            nested_ws.base_commit.as_deref().unwrap(),
        )
        .unwrap();
    d.reg.set_workspace_created(&nested, colocated).unwrap();
    let fork = d.reg.require_agent(&grandchild.id).unwrap();
    assert!(
        d.review_target(&fork, Some(nested))
            .await
            .unwrap_err()
            .contains("original managed project lead")
    );
}
