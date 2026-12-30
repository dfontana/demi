use super::*;
use crate::admission::Prompt;
use crate::daemon::test_support::{director_record, record, temp_registry};
use demi_protocol::{agent::Lifecycle, authority::ProjectHandler, daemon::SendMode, meta::Origin};

mod mcp;

fn intent(text: &str) -> LaunchIntent {
    LaunchIntent {
        prompt: Some(Prompt {
            files: None,
            text: text.into(),
            mode: SendMode::Auto,
            origin: Origin::Human,
        }),
        followups: Vec::new(),
    }
}

fn lead(id: &str, director_id: &AgentId) -> AgentRecord {
    let mut a = record(id.into());
    a.parent_id = Some(director_id.clone());
    a.spec.parent_id = a.parent_id.clone();
    a.depth = 1;
    a.lifecycle = Lifecycle::Queued;
    a
}

fn creation(director_id: &AgentId, text: &str) -> ProjectCreateParams {
    ProjectCreateParams {
        files: None,
        director_id: director_id.clone(),
        operation_id: crate::util::ulid(),
        text: text.into(),
        model: None,
        thinking: None,
        repository: None,
        mcp: None,
    }
}

#[test]
fn owner_hold_and_first_intent_are_durable_and_retry_never_readmits() {
    let (dir, reg) = temp_registry();
    let primary = director_record("primary".into());
    reg.insert_scheduled_agent_with_workspace(&primary, None, None, None, true, (None, &[]))
        .unwrap();
    let d = director_record("director".into());
    reg.insert_agent(&d).unwrap();
    let mut a = lead("lead", &d.id);
    let text = "  /tmp/an example\n\nexact text  ";
    let p = creation(&d.id, text);
    let prompt = intent(text);
    let err = reg
        .insert_lightweight_project(&p, &mut a, &prompt, Some(0), None)
        .unwrap_err();
    assert!(matches!(err, TxError::Refused(_)));
    assert!(reg.queue().unwrap().is_empty());
    assert!(reg.agent(&a.id).unwrap().is_none());
    let (receipt, inserted) = reg
        .insert_lightweight_project(&p, &mut a, &prompt, None, None)
        .unwrap();
    assert!(inserted);
    assert_eq!(receipt.name, "/tmp/an example");
    let root = a.parent_id.clone();
    let queue = reg.queue().unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].0, a.id);
    assert!(queue[0].1.is_none());
    let opening = queue[0].2.prompt.as_ref().unwrap();
    assert_eq!(opening.text, text);
    assert_eq!(opening.origin, Origin::Human);
    assert_eq!(root.as_ref(), Some(&d.id));
    assert_eq!(a.spec.task, None);
    let project = reg.authority(&a.id).unwrap().unwrap();
    assert_eq!(project.handler, ProjectHandler::Owner);
    assert_eq!(project.revision, 1);
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    let schema: String = reg
        .with(|c| {
            c.query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(schema, SCHEMA_VERSION);
    assert!(reg.is_lightweight_lead(&a.id).unwrap());
    assert_eq!(reg.row(&a).unwrap().lightweight_name_revision, Some(1));
    assert!(
        reg.remove_agent(&d.id)
            .unwrap_err()
            .contains("still has children")
    );
    let mut retry = lead("would-replay", &d.id);
    assert_eq!(
        reg.insert_lightweight_project(&p, &mut retry, &prompt, Some(0), None)
            .unwrap(),
        (receipt.clone(), false)
    );
    assert!(reg.agent(&retry.id).unwrap().is_none());
    let mismatch = ProjectCreateParams {
        text: "different".into(),
        ..p.clone()
    };
    assert!(
        reg.insert_lightweight_project(&mismatch, &mut retry, &intent(&mismatch.text), None, None)
            .is_err()
    );
    assert_eq!(reg.queue().unwrap().len(), 1);
    reg.remove_agent(&a.id).unwrap();
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert!(!reg.director_has_boundary(&d.id).unwrap());
    assert!(!reg.project_epochs().unwrap().contains_key(&a.id));
    assert!(!reg.is_lightweight_lead(&a.id).unwrap());
    let status = ProjectCreateStatusParams {
        director_id: d.id.clone(),
        operation_id: p.operation_id.clone(),
    };
    assert_eq!(
        reg.project_create_status(status.clone()).unwrap(),
        Some(receipt.clone())
    );
    assert_eq!(
        reg.project_create_status(ProjectCreateStatusParams {
            director_id: "different root".into(),
            ..status
        })
        .unwrap(),
        None
    );
    assert_eq!(
        reg.insert_lightweight_project(&p, &mut retry, &prompt, None, None)
            .unwrap(),
        (receipt, false)
    );
    assert!(reg.queue().unwrap().is_empty());
}

#[test]
fn rename_is_exact_and_never_moves_identity_or_authority() {
    let (_dir, reg) = temp_registry();
    let d = director_record("director".into());
    let peer = director_record("peer".into());
    reg.insert_agent(&d).unwrap();
    reg.insert_agent(&peer).unwrap();
    let mut a = lead("lead", &d.id);
    let mut b = lead("second lead", &d.id);
    let text = "A useful project";
    let (first, _) = reg
        .insert_lightweight_project(&creation(&d.id, text), &mut a, &intent(text), None, None)
        .unwrap();
    let (second, _) = reg
        .insert_lightweight_project(&creation(&d.id, text), &mut b, &intent(text), None, None)
        .unwrap();
    assert_eq!(first.name, text);
    assert_eq!(second.name, "A useful project (2)");
    let rename = ProjectRenameParams {
        director_id: d.id,
        lead_id: a.id.clone(),
        expected_name_revision: 1,
        name: "Research".into(),
    };
    assert!(
        reg.rename_lightweight_project(ProjectRenameParams {
            director_id: peer.id,
            ..rename.clone()
        })
        .is_err()
    );
    assert!(
        reg.rename_lightweight_project(ProjectRenameParams {
            name: second.name,
            ..rename.clone()
        })
        .is_err()
    );
    assert!(
        reg.rename_lightweight_project(ProjectRenameParams {
            name: "spoof\u{202e}admin".into(),
            ..rename.clone()
        })
        .is_err()
    );
    let renamed = reg.rename_lightweight_project(rename.clone()).unwrap();
    assert_eq!(renamed.name_revision, 2);
    assert!(reg.rename_lightweight_project(rename).is_err());
    // Rows may be built from an earlier registry snapshot. The displayed
    // name and CAS baseline must still refer to the same revision.
    let stale = reg.row(&a).unwrap();
    assert_eq!(
        (stale.name.as_str(), stale.lightweight_name_revision),
        ("Research", Some(2))
    );
    let saved = reg.require_agent(&a.id).unwrap();
    assert_eq!(saved.name, "Research");
    assert_eq!(saved.session_ref, a.session_ref);
    assert_eq!(saved.parent_id, a.parent_id);
    assert_eq!(reg.authority(&a.id).unwrap().unwrap().revision, 1);
    assert_eq!(reg.row(&saved).unwrap().lightweight_name_revision, Some(2));
    reg.exec("DELETE FROM lightweight_leads WHERE lead_id=?1", [&a.id.0])
        .unwrap();
    assert!(reg.is_lightweight_lead(&a.id).is_err());
}

#[test]
fn full_id_labels_cannot_shadow_another_agent() {
    let (_tmp, reg) = temp_registry();
    let d = director_record("director".into());
    reg.insert_agent(&d).unwrap();
    let id = crate::util::ulid();
    let existing = lead(&id, &d.id);
    reg.insert_agent(&existing).unwrap();
    let text = id.to_ascii_lowercase();
    let mut lightweight = lead("lightweight", &d.id);
    let (receipt, _) = reg
        .insert_lightweight_project(
            &creation(&d.id, &text),
            &mut lightweight,
            &intent(&text),
            None,
            None,
        )
        .unwrap();
    assert_eq!(receipt.name, format!("Project {text}"));
    assert!(
        reg.rename_lightweight_project(ProjectRenameParams {
            director_id: d.id,
            lead_id: lightweight.id,
            expected_name_revision: 1,
            name: text.clone(),
        })
        .is_err()
    );
    assert_eq!(reg.resolve_agent(&text).unwrap().id, existing.id);
}

#[test]
fn preserve_native_director_model_only_when_observed_and_not_explicitly_selected() {
    let (_tmp, reg) = temp_registry();
    let mut root = director_record("default director".into());
    root.lifecycle = Lifecycle::Running;
    reg.insert_agent(&root).unwrap();
    let mut explicit = director_record("explicit director".into());
    explicit.lifecycle = Lifecycle::Running;
    explicit.spec.model = Some("configured/exact".into());
    reg.insert_agent(&explicit).unwrap();
    for id in [&root.id, &explicit.id] {
        reg.set_reported(
            id,
            crate::registry::Reported {
                model: Some("fixture/native".into()),
                thinking: None,
            },
        );
    }
    for (root, model) in [(root, "fixture/native"), (explicit, "configured/exact")] {
        let mut a = lead(&crate::util::ulid(), &root.id);
        a.spec.model = Some("default/other".into());
        reg.insert_lightweight_project(
            &creation(&root.id, "Keep the model"),
            &mut a,
            &intent("Keep the model"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(a.model.as_deref(), Some(model));
        assert_eq!(a.spec.model.as_deref(), Some(model));
    }
}

#[test]
fn explicit_launch_intent_survives_restart_and_defaults_never_lower_schema() {
    let (dir, reg) = temp_registry();
    let mut root = director_record("director".into());
    root.spec.model = Some("root/default".into());
    root.spec.thinking = Some("high".into());
    reg.insert_agent(&root).unwrap();
    let mut opening = creation(&root.id, "  /tmp/project\n\nexact owner text  ");
    opening.model = Some("router/native/exact".into());
    opening.thinking = Some("off".into());
    let mut first = lead("first", &root.id);
    let prompt = intent(&opening.text);
    let (receipt, created) = reg
        .insert_lightweight_project(&opening, &mut first, &prompt, None, None)
        .unwrap();
    assert!(created);
    assert_eq!(first.model, opening.model);
    assert_eq!(first.spec.model, opening.model);
    assert_eq!(first.spec.thinking, opening.thinking);
    assert_eq!(
        reg.require_agent(&root.id).unwrap().spec.thinking,
        root.spec.thinking
    );
    assert!(reg.matches_opening(&first.id, &prompt).unwrap());
    reg.set_launch_selection(&root.id, Some("changed/default"), Some("medium"))
        .unwrap();
    drop(reg);
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    assert_eq!(
        reg.explicit_project_model_check(&first.id).unwrap(),
        Some(true)
    );
    assert_eq!(reg.require_agent(&first.id).unwrap().model, opening.model);
    let mut second = lead("retry", &root.id);
    assert_eq!(
        reg.insert_lightweight_project(&opening, &mut second, &prompt, None, None)
            .unwrap(),
        (receipt.clone(), false)
    );
    for mismatch in [
        ProjectCreateParams {
            model: None,
            ..opening.clone()
        },
        ProjectCreateParams {
            thinking: None,
            ..opening.clone()
        },
        ProjectCreateParams {
            model: Some("root/default".into()),
            ..opening.clone()
        },
        ProjectCreateParams {
            thinking: Some("high".into()),
            ..opening.clone()
        },
    ] {
        assert!(
            matches!(reg.insert_lightweight_project(&mismatch, &mut second, &prompt, None, None), Err(TxError::Refused(s)) if s.contains("different intent"))
        );
    }
    assert!(reg.agent(&second.id).unwrap().is_none());
    assert_eq!(reg.queue().unwrap().len(), 1);
    let legacy = creation(&root.id, "Separate legacy opening");
    reg.insert_lightweight_project(&legacy, &mut second, &intent(&legacy.text), None, None)
        .unwrap();
    assert_eq!(reg.explicit_project_model_check(&second.id).unwrap(), None);
    assert_eq!(second.model.as_deref(), Some("changed/default"));
    let version: String = reg
        .with(|c| {
            c.query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(version, OPTIONS_SCHEMA_VERSION);
    reg.remove_agent(&first.id).unwrap();
    assert_eq!(
        reg.project_create_status(ProjectCreateStatusParams {
            director_id: root.id,
            operation_id: opening.operation_id.clone()
        })
        .unwrap(),
        Some(receipt.clone())
    );
    assert_eq!(
        reg.replayed_lightweight_create(&opening).unwrap(),
        Some(receipt)
    );
    assert_eq!(reg.queue().unwrap().len(), 1);
}

#[test]
fn v5_requires_its_options_ledger() {
    let (dir, reg) = temp_registry();
    reg.exec(
        "UPDATE meta SET value=?1 WHERE key='schema_version'",
        [OPTIONS_SCHEMA_VERSION],
    )
    .unwrap();
    reg.exec("DROP TABLE lightweight_create_options", [])
        .unwrap();
    assert!(
        matches!(Registry::open(&dir.path().join("demi.db")), Err(error) if error.contains("missing project launch options ledger"))
    );
}

#[test]
fn v4_without_lightweight_ledger_is_refused() {
    let (dir, reg) = temp_registry();
    reg.exec("UPDATE meta SET value='4' WHERE key='schema_version'", [])
        .unwrap();
    reg.exec("DROP TABLE lightweight_creates", []).unwrap();
    assert!(
        matches!(Registry::open(&dir.path().join("demi.db")), Err(error) if error.contains("missing lightweight project ledger"))
    );
}
