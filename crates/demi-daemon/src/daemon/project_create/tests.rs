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

#[tokio::test]
async fn state_inside_repository_refuses_before_birth_but_not_an_exact_historical_receipt() {
    let (dir, d, director_id) = setup();
    std::fs::create_dir(dir.path().join(".jj")).unwrap();
    let p = ProjectCreateParams {
        director_id,
        operation_id: ulid(),
        text: "/tmp/a target is conversation text".into(),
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
