use super::*;
use crate::daemon::test_support::{director_record, record, scratch_daemon};
use demi_adapters::pi::PiHarness;
use demi_protocol::project::ProjectCreateStatusParams;

fn setup() -> (tempfile::TempDir, Arc<Daemon>, AgentId) {
    let (dir, mut d) = scratch_daemon();
    let data = d.cfg.paths.data.clone();
    // Only the pure launcher validator is exercised. No process starts.
    Arc::get_mut(&mut d).unwrap().cfg.harness = Arc::new(PiHarness {
        command: vec!["pi".into()],
        data,
    });
    std::fs::create_dir_all(d.cfg.paths.state.join("agents")).unwrap();
    let director = director_record("director".into());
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
            director_id: director_id.clone(),
            operation_id: ulid(),
            text: "Discuss it".into(),
            model: model.map(str::to_owned),
            thinking: thinking.map(str::to_owned),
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
        director_id,
        operation_id: ulid(),
        text: "Discuss it".into(),
        model: Some("fixture/model".into()),
        thinking: None,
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
        director_id,
        operation_id: ulid(),
        text: "/tmp/a target is conversation text".into(),
        model: None,
        thinking: None,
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
        .insert_lightweight_project(&p, &mut lead, &LaunchIntent::default(), None)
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
async fn only_a_native_command_not_an_absolute_path_is_refused_as_an_opening() {
    let (_dir, d, director_id) = setup();
    let opening = ProjectCreateParams {
        director_id,
        operation_id: ulid(),
        text: "  /model".into(),
        model: None,
        thinking: None,
    };
    assert!(
        matches!(d.create_lightweight_project(opening).await, Err(TxError::Refused(reason)) if reason.contains("not a command"))
    );
    assert!(
        d.validate_lightweight_opening("/home/example/repo is the target")
            .is_ok()
    );
    assert!(d.validate_lightweight_opening("!echo not a turn").is_err());
}
