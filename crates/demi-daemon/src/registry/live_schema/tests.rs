mod mcp;

use super::*;
use crate::{
    admission::LaunchIntent,
    daemon::test_support::{director_record, record, temp_registry},
    registry::{AgentRecord, Registry, Transfer},
    util::ulid,
    workspace::{BoardStore, ProjectRepository},
};
use demi_protocol::{
    agent::{Lifecycle, SessionRef, StopReason},
    authority::{
        HandbackParams, HandbackQuietParams, ReturnNoteStatus, TakeArchiveParams, TakeParams,
    },
    conversation::FreshParams,
    project::{ProjectCreateParams, ProjectMcpSelection},
};
use std::path::Path;

fn marker(reg: &Registry) -> String {
    reg.with(|c| {
        c.query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
    })
    .unwrap()
}

fn set_marker(reg: &Registry, version: &str) {
    reg.exec(
        "UPDATE meta SET value=?1 WHERE key='schema_version'",
        [version],
    )
    .unwrap();
}

fn rotate(reg: &Registry, director: &AgentRecord) -> FreshParams {
    let p = FreshParams {
        id: director.id.clone(),
        name: director.name.clone(),
        operation_id: ulid(),
        expected: reg.conversation(&director.id).unwrap(),
    };
    reg.rotate_conversation(
        &p,
        &director.session_ref,
        &SessionRef::Pi {
            session_file: "/unused/rotated.jsonl".into(),
        },
    )
    .unwrap();
    p
}

fn activate_on(reg: &Registry) {
    reg.with_tx(|tx| Ok(activate(tx)?)).unwrap();
}

#[test]
fn upgrade_from_two_through_eight_only_with_committed_live_write() {
    for version in ["2", "3", "4", "5", "6", "7", "8"] {
        let (dir, reg) = temp_registry();
        let db = dir.path().join("demi.db");
        let root = director_record("root".into());
        reg.insert_agent(&root).unwrap();
        let fresh = matches!(version, "6" | "8").then(|| rotate(&reg, &root));
        set_marker(&reg, version);
        reg.with(|c| {
            c.execute_batch("DROP TABLE project_live_work; DROP TABLE project_private_requests")
        })
        .unwrap();
        drop(reg);

        // An older daemon created neither live table. Open installs both,
        // but additive installation is not a one-way marker change.
        let reg = Registry::open(&db).unwrap();
        assert_eq!(marker(&reg), version);
        assert_eq!(reg.with(rotation_state).unwrap(), None);
        assert!(reg.with(activate).is_err());
        let aborted = reg.with_tx::<()>(|tx| {
            activate(tx)?;
            tx.execute(
                "INSERT INTO project_private_requests VALUES('request', 'lead')",
                [],
            )?;
            Err("test transfer rollback".into())
        });
        assert_eq!(aborted.unwrap_err(), "test transfer rollback");
        drop(reg);

        let reg = Registry::open(&db).unwrap();
        assert_eq!(marker(&reg), version);
        assert_eq!(reg.with(rotation_state).unwrap(), None);
        reg.with_tx(|tx| {
            activate(tx)?;
            activate(tx)?; // idempotent even in the activation transaction
            tx.execute(
                "INSERT INTO project_live_work VALUES('root', 'root', 2, 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO project_private_requests VALUES('request', 'lead')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        drop(reg);

        let reg = Registry::open(&db).unwrap();
        assert_eq!(marker(&reg), SCHEMA_VERSION);
        assert_eq!(reg.with(rotation_state).unwrap(), Some(fresh.is_some()));
        if let Some(p) = fresh {
            assert!(reg.fresh_receipt(&p).unwrap().is_some());
        }
        assert_eq!(
            reg.with(|c| c.query_row(
                "SELECT lead_id FROM project_private_requests WHERE request_id='request'",
                [],
                |r| r.get::<_, String>(0)
            ))
            .unwrap(),
            "lead"
        );
        assert!(reg.protected_work(&root.id).unwrap());
        reg.exec("DELETE FROM agents WHERE id='root'", []).unwrap();
        assert!(
            !reg.protected_work(&root.id).unwrap(),
            "agent deletion cascades"
        );
        reg.exec("DELETE FROM project_private_requests", [])
            .unwrap();
        drop(reg);
        assert_eq!(marker(&Registry::open(&db).unwrap()), SCHEMA_VERSION);
    }
}

#[test]
fn binding_and_first_rotation_after_live_activation_keep_marker() {
    for binding_first in [true, false] {
        let (dir, reg) = temp_registry();
        let db = dir.path().join("demi.db");
        let root = director_record("root".into());
        reg.insert_agent(&root).unwrap();
        activate_on(&reg);
        assert_eq!(reg.conversation(&root.id).unwrap().generation, 0);
        let rotate_early = (!binding_first).then(|| rotate(&reg, &root));

        let mut lead = record("lead".into());
        lead.session_ref = SessionRef::Pi {
            session_file: "/unused/lead.jsonl".into(),
        };
        lead.parent_id = Some(root.id.clone());
        lead.spec.parent_id.clone_from(&lead.parent_id);
        lead.lifecycle = Lifecycle::Queued;
        let create = ProjectCreateParams {
            files: None,
            director_id: root.id.clone(),
            operation_id: ulid(),
            text: "opening".into(),
            model: None,
            thinking: None,
            repository: Some("/fake/requested".into()),
            mcp: None,
        };
        let repo = ProjectRepository {
            source: "/fake/bound".into(),
            store: BoardStore {
                root: "/fake/store".into(),
                device: 1,
                inode: 2,
            },
        };
        let intent = LaunchIntent {
            prompt: None,
            followups: Vec::new(),
        };
        reg.insert_lightweight_project(&create, &mut lead, &intent, None, Some(&repo))
            .unwrap();
        assert_eq!(marker(&reg), SCHEMA_VERSION);
        assert_eq!(reg.with(rotation_state).unwrap(), Some(!binding_first));
        drop(reg);

        let reg = Registry::open(&db).unwrap();
        let p = rotate_early.unwrap_or_else(|| rotate(&reg, &root));
        drop(reg);
        let reg = Registry::open(&db).unwrap();
        assert_eq!(marker(&reg), SCHEMA_VERSION);
        assert_eq!(reg.with(rotation_state).unwrap(), Some(true));
        assert_eq!(reg.conversation(&root.id).unwrap().generation, 1);
        assert!(reg.fresh_receipt(&p).unwrap().is_some());
        assert_eq!(reg.project_repository(&lead.id).unwrap(), Some(repo));
    }
}

#[test]
fn explicit_mcp_fence_composes_with_binding_rotation_and_live_activation() {
    use crate::registry::project_mcp;

    for (live_first, rotation_first) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let (dir, reg) = temp_registry();
        let db = dir.path().join("demi.db");
        let root = director_record("root".into());
        reg.insert_agent(&root).unwrap();
        let mut fresh = rotation_first.then(|| rotate(&reg, &root));
        if live_first {
            activate_on(&reg);
        }
        let mut lead = record("explicit lead".into());
        lead.parent_id = Some(root.id.clone());
        lead.depth = 1;
        let p = ProjectCreateParams {
            director_id: root.id.clone(),
            operation_id: ulid(),
            text: "explicit opening".into(),
            files: None,
            model: None,
            thinking: None,
            repository: None,
            mcp: Some(ProjectMcpSelection {
                global_sha256: None,
                servers: Vec::new(),
            }),
        };
        let intent = LaunchIntent::default();
        reg.insert_lightweight_project(&p, &mut lead, &intent, None, None)
            .unwrap();
        assert_eq!(marker(&reg), project_mcp::VERSION);
        assert_eq!(reg.with(rotation_state).unwrap(), Some(rotation_first));
        drop(reg);

        let reg = Registry::open(&db).unwrap();
        let mut later = record("later lead".into());
        later.parent_id = Some(root.id.clone());
        later.depth = 1;
        let repo = ProjectRepository {
            source: "/fake/bound".into(),
            store: BoardStore {
                root: "/fake/store".into(),
                device: 1,
                inode: 2,
            },
        };
        let later_create = ProjectCreateParams {
            operation_id: ulid(),
            model: Some("provider/model".into()),
            repository: Some("/fake/requested".into()),
            mcp: None,
            ..p.clone()
        };
        reg.insert_lightweight_project(&later_create, &mut later, &intent, None, Some(&repo))
            .unwrap();
        assert_eq!(marker(&reg), project_mcp::VERSION);
        if !rotation_first {
            fresh = Some(rotate(&reg, &root));
        }
        // Exercise a later ordinary activation and its idempotent base write.
        activate_on(&reg);
        activate_on(&reg);
        assert_eq!(marker(&reg), project_mcp::VERSION);
        drop(reg);

        let reg = Registry::open(&db).unwrap();
        assert_eq!(reg.with(rotation_state).unwrap(), Some(true));
        assert_eq!(reg.conversation(&root.id).unwrap().generation, 1);
        assert!(reg.fresh_receipt(&fresh.unwrap()).unwrap().is_some());
        assert_eq!(
            reg.project_mcp(&lead.id)
                .unwrap()
                .map(|(_, selection)| selection),
            p.mcp
        );
        assert_eq!(reg.project_repository(&later.id).unwrap(), Some(repo));
        assert_eq!(
            reg.explicit_project_model_check(&later.id).unwrap(),
            Some(true)
        );
    }
}

#[test]
fn live_handback_retains_stopped_history_without_active_work() {
    for (state, retain) in [
        (Lifecycle::Stopped(StopReason::User), true),
        (
            Lifecycle::Stopped(StopReason::RateLimited { resets_at: None }),
            true,
        ),
        (Lifecycle::Interrupted { reason: None }, true),
        (
            Lifecycle::Failed {
                message: "test".into(),
            },
            true,
        ),
        (Lifecycle::Parked { auto: None }, false),
        (Lifecycle::Exited, false),
    ] {
        let (dir, reg) = temp_registry();
        let root = director_record("root".into());
        reg.insert_agent(&root).unwrap();
        let worker = |id: &str, parent: &AgentRecord, lifecycle| {
            let mut a = record(id.into());
            a.parent_id = Some(parent.id.clone());
            a.spec.parent_id.clone_from(&a.parent_id);
            a.lifecycle = lifecycle;
            reg.insert_agent(&a).unwrap();
            a
        };
        let lead = worker("lead", &root, Lifecycle::Parked { auto: None });
        let child = worker("child", &lead, state.clone());
        let other = worker("other", &root, Lifecycle::Stopped(StopReason::User));
        let take = TakeParams {
            lead_id: lead.id.clone(),
            director_id: root.id.clone(),
            expected_revision: 0,
            operation_id: ulid(),
            expected_open_request_id: None,
        };
        let (held, applied) = reg
            .transfer_authority(&Transfer::TakeQuiet(&take), None)
            .unwrap();
        assert!(applied);
        assert_eq!(marker(&reg), "3");
        let handback = HandbackQuietParams {
            lead_id: lead.id.clone(),
            director_id: root.id.clone(),
            expected_revision: held.authority.revision,
            operation_id: ulid(),
        };
        assert!(
            reg.transfer_with_work(&Transfer::HandbackLive(&handback), None, &[])
                .unwrap()
                .1
        );
        drop(reg);

        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        assert_eq!(marker(&reg), if retain { SCHEMA_VERSION } else { "3" });
        assert_eq!(
            reg.protected_history(&child.id).unwrap(),
            retain,
            "{state:?}"
        );
        assert!(!reg.protected_work(&child.id).unwrap());
        assert!(!reg.accepts_private(&child.id, &lead.id).unwrap());
        assert!(!reg.protected_history(&lead.id).unwrap());
        assert!(!reg.protected_history(&other.id).unwrap());
    }
}

#[test]
fn archived_handoff_receipt_alone_activates_schema_nine() {
    let (dir, reg) = temp_registry();
    let db = dir.path().join("demi.db");
    let root = director_record("root".into());
    reg.insert_agent(&root).unwrap();
    let mut lead = record("lead".into());
    lead.parent_id = Some(root.id.clone());
    lead.spec.parent_id.clone_from(&lead.parent_id);
    reg.insert_agent(&lead).unwrap();
    let take = TakeParams {
        lead_id: lead.id.clone(),
        director_id: root.id.clone(),
        expected_revision: 0,
        operation_id: ulid(),
        expected_open_request_id: None,
    };
    let (held, applied) = reg
        .transfer_authority(&Transfer::TakeQuiet(&take), None)
        .unwrap();
    assert!(applied);
    let old_handback = HandbackParams {
        lead_id: lead.id.clone(),
        director_id: root.id.clone(),
        expected_revision: held.authority.revision,
        operation_id: ulid(),
        expected_outcome_id: None,
        note: "queued without being sent".into(),
    };
    let queued = reg.seed_historical_handback(&old_handback);
    assert_eq!(marker(&reg), "3");
    let archive = TakeArchiveParams {
        take: TakeParams {
            expected_revision: queued.authority.revision,
            operation_id: ulid(),
            ..take
        },
        expected_notice_ids: vec![old_handback.operation_id.clone()],
        expected_request_ids: Vec::new(),
    };
    let (_, changed) = reg
        .transfer_authority(&Transfer::TakeArchive(&archive), None)
        .unwrap();
    assert!(changed);
    assert!(reg.queued_returns().unwrap().is_empty());
    drop(reg);

    let reg = Registry::open(&db).unwrap();
    assert_eq!(marker(&reg), SCHEMA_VERSION);
    assert_eq!(reg.with(rotation_state).unwrap(), Some(false));
    assert!(!reg.protected_work(&lead.id).unwrap());
    assert_eq!(
        reg.historical_handback(&old_handback).unwrap().note_status,
        Some(ReturnNoteStatus::Archived)
    );
    assert_eq!(reg.with(|c| c.query_row(
        "SELECT (SELECT COUNT(*) FROM project_live_work) + (SELECT COUNT(*) FROM project_private_requests)",
        [], |r| r.get::<_, i64>(0),
    )).unwrap(), 0);
    drop(reg);

    // An archived receipt remains unsafe for earlier binaries even if no
    // live member or private request existed and the new tables are gone.
    let c = Connection::open(&db).unwrap();
    c.execute_batch(
        "PRAGMA journal_mode=DELETE;
        UPDATE meta SET value='3' WHERE key='schema_version';
        DELETE FROM meta WHERE key='live_conversation_rotations';
        DROP TABLE project_live_work; DROP TABLE project_private_requests;",
    )
    .unwrap();
    drop(c);
    refused_unchanged(
        &db,
        "archived receipt under old marker",
        "archived handoff receipt without activation",
    );
}

fn refused_unchanged(path: &Path, defect: &str, error_contains: &str) {
    let snapshot = || {
        let c = Connection::open(path).unwrap();
        let journal: String = c
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal, "delete", "{defect}");
        let objects: Vec<(String, Option<String>)> = c
            .prepare("SELECT name, sql FROM sqlite_schema ORDER BY name")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let meta: Vec<(String, String)> = c
            .prepare("SELECT key, value FROM meta ORDER BY key")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        (objects, meta)
    };
    let before = snapshot();
    let error = Registry::open(path).err().expect("must refuse defect");
    assert!(error.contains(error_contains), "{defect}: {error}");
    assert_eq!(snapshot(), before, "{defect}");
}

#[test]
fn refuse_partial_and_malformed_live_ledgers_before_changes() {
    for (version, defect, expected) in [
        (
            "2",
            "DROP TABLE project_live_work",
            "missing live handoff ledger",
        ),
        (
            "7",
            "INSERT INTO project_private_requests VALUES('request','lead')",
            "without activation",
        ),
        (
            "8",
            "INSERT INTO meta VALUES('live_conversation_rotations','1')",
            "inconsistent live rotation marker",
        ),
        (
            "9",
            "DROP TABLE project_private_requests",
            "missing live handoff ledger",
        ),
        (
            "9",
            "DELETE FROM meta WHERE key='live_conversation_rotations'",
            "inconsistent live rotation marker",
        ),
        (
            "9",
            "UPDATE meta SET value='bad' WHERE key='live_conversation_rotations'",
            "live rotation marker",
        ),
        (
            "9",
            "DROP TABLE project_live_work; CREATE TABLE project_live_work(agent_id TEXT PRIMARY KEY NOT NULL REFERENCES agents(id) ON DELETE CASCADE, lead_id TEXT NOT NULL, revision INTEGER NOT NULL, active INTEGER NOT NULL)",
            "malformed project_live_work",
        ),
        (
            "9",
            "DROP TABLE project_private_requests; CREATE VIEW project_private_requests AS SELECT 'request' as request_id, 'lead' as lead_id",
            "malformed project_private_requests",
        ),
        (
            "9",
            "INSERT INTO project_private_requests VALUES('request',X'1234')",
            "malformed live handoff records",
        ),
        (
            "9",
            "INSERT INTO project_live_work VALUES('missing','lead',3,1)",
            "malformed live handoff records",
        ),
        (
            "9",
            "DROP TABLE lightweight_create_repositories",
            "missing project repository ledger",
        ),
    ] {
        let (dir, reg) = temp_registry();
        let db = dir.path().join("demi.db");
        if version == SCHEMA_VERSION {
            activate_on(&reg);
        } else {
            set_marker(&reg, version);
        }
        drop(reg);
        let c = Connection::open(&db).unwrap();
        c.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA foreign_keys=OFF; DROP TABLE panel_intent;",
        )
        .unwrap();
        c.execute_batch(defect).unwrap();
        drop(c);
        refused_unchanged(&db, defect, expected);
    }
}

#[test]
fn removing_the_entire_rotation_footprint_still_refuses_schema_nine() {
    let (dir, reg) = temp_registry();
    let db = dir.path().join("demi.db");
    let root = director_record("root".into());
    reg.insert_agent(&root).unwrap();
    rotate(&reg, &root);
    activate_on(&reg);
    drop(reg);
    let c = Connection::open(&db).unwrap();
    c.execute_batch(
        "PRAGMA journal_mode=DELETE;
         DROP TRIGGER retire_project_topics_v6;
         DROP TRIGGER retire_director_topics_v6;
         DROP TABLE conversation_rotations;
         ALTER TABLE agents DROP COLUMN conversation_generation;",
    )
    .unwrap();
    drop(c);
    refused_unchanged(
        &db,
        "missing rotation footprint",
        "inconsistent conversation ledger or topic fences",
    );
}
