use super::*;
use demi_protocol::{mcp::McpTransport, project::ProjectMcpEntry};

fn selection(empty: bool) -> ProjectMcpSelection {
    ProjectMcpSelection {
        global_sha256: Some("a".repeat(64)),
        servers: if empty {
            Vec::new()
        } else {
            vec![ProjectMcpEntry {
                name: "notes".into(),
                source: "/checkout/.mcp.json".into(),
                repository_id: Some("c".repeat(64)),
                sha256: "b".repeat(64),
                transport: McpTransport::Stdio,
            }]
        },
    }
}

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

#[test]
fn exact_explicit_mcp_survives_restart_and_receipt_outlives_lead() {
    for empty in [false, true] {
        let (dir, reg) = temp_registry();
        let db = dir.path().join("demi.db");
        let mut root = director_record("root".into());
        let inherited = Some(McpSel::Names(vec!["director-only".into()]));
        root.spec.mcp.clone_from(&inherited);
        reg.insert_agent(&root).unwrap();
        assert_eq!(marker(&reg), super::super::super::SCHEMA_VERSION);

        let mut ordinary = lead("ordinary", &root.id);
        let omitted = creation(&root.id, "Ordinary opening");
        reg.insert_lightweight_project(&omitted, &mut ordinary, &intent(&omitted.text), None, None)
            .unwrap();
        assert_eq!(reg.project_mcp(&ordinary.id).unwrap(), None);
        assert_eq!(ordinary.spec.mcp, inherited);
        assert_eq!(marker(&reg), SCHEMA_VERSION);

        let mut a = lead("selected", &root.id);
        let chosen = selection(empty);
        let explicit = ProjectCreateParams {
            mcp: Some(chosen.clone()),
            ..creation(&root.id, "Selected opening")
        };
        let prompt = intent(&explicit.text);
        let global_path = "/synthetic/agent/mcp.json";
        let (receipt, true) = reg
            .insert_scoped_lightweight_project(
                &explicit,
                &mut a,
                &prompt,
                None,
                None,
                Path::new(global_path),
            )
            .unwrap()
        else {
            panic!("explicit open did not commit")
        };
        assert_eq!(a.spec.mcp, Some(McpSel::Inherit));
        assert_eq!(marker(&reg), project_mcp::VERSION);
        let mut child = lead("descendant", &a.id);
        child.depth = 2;
        reg.insert_agent(&child).unwrap();
        drop(reg);

        let reg = Registry::open(&db).unwrap();
        assert_eq!(
            reg.project_mcp(&a.id).unwrap(),
            Some((global_path.into(), chosen.clone()))
        );
        assert_eq!(
            reg.require_agent(&a.id).unwrap().spec.mcp,
            Some(McpSel::Inherit)
        );
        for id in [&root.id, &ordinary.id, &child.id] {
            assert_eq!(reg.project_mcp(id).unwrap(), None);
        }
        reg.remove_agent(&child.id).unwrap();
        reg.remove_agent(&a.id).unwrap();
        drop(reg);
        let reg = Registry::open(&db).unwrap();
        assert_eq!(reg.project_mcp(&a.id).unwrap(), None);
        assert_eq!(
            reg.replayed_lightweight_create(&explicit).unwrap(),
            Some(receipt.clone())
        );
        assert_eq!(
            reg.project_create_status(ProjectCreateStatusParams {
                director_id: root.id.clone(),
                operation_id: explicit.operation_id.clone()
            })
            .unwrap(),
            Some(receipt.clone())
        );
        let mut retry = lead("must not be inserted", &root.id);
        assert_eq!(
            reg.insert_scoped_lightweight_project(
                &explicit,
                &mut retry,
                &prompt,
                None,
                None,
                Path::new("/changed/agent/mcp.json")
            )
            .unwrap(),
            (receipt, false)
        );
        assert!(reg.agent(&retry.id).unwrap().is_none());
        assert_eq!(reg.queue().unwrap().len(), 1);

        let mut variants = vec![
            None,
            Some(selection(!empty)),
            Some(ProjectMcpSelection {
                global_sha256: None,
                ..chosen.clone()
            }),
        ];
        for change in [
            |s: &mut ProjectMcpEntry| s.name = "different".into(),
            |s: &mut ProjectMcpEntry| s.source = "/copied/.mcp.json".into(),
            |s: &mut ProjectMcpEntry| s.sha256 = "c".repeat(64),
            |s: &mut ProjectMcpEntry| s.transport = McpTransport::Http,
        ] {
            let mut changed = chosen.clone();
            if let Some(entry) = changed.servers.first_mut() {
                change(entry);
                variants.push(Some(changed));
            }
        }
        for mcp in variants {
            let changed = ProjectCreateParams {
                mcp,
                ..explicit.clone()
            };
            assert!(
                matches!(reg.replayed_lightweight_create(&changed), Err(TxError::Refused(reason)) if reason.contains("different intent"))
            );
        }
        let explicit_legacy_retry = ProjectCreateParams {
            mcp: Some(chosen),
            ..omitted
        };
        assert!(
            matches!(reg.replayed_lightweight_create(&explicit_legacy_retry), Err(TxError::Refused(reason)) if reason.contains("different intent"))
        );
    }
}

#[test]
fn failed_activation_rolls_back_selection_receipt_and_admission() {
    let (dir, reg) = temp_registry();
    let db = dir.path().join("demi.db");
    let root = director_record("root".into());
    reg.insert_agent(&root).unwrap();
    let p = ProjectCreateParams {
        mcp: Some(selection(true)),
        ..creation(&root.id, "refused")
    };
    let mut a = lead("lead", &root.id);
    reg.with(|c| {
        c.execute_batch(&format!(
            "CREATE TABLE {};
             CREATE TEMP TRIGGER refuse_mcp BEFORE UPDATE OF value ON meta
         WHEN NEW.key='schema_version' AND NEW.value='{}'
         BEGIN SELECT RAISE(ABORT, 'refused MCP fence'); END;",
            project_mcp::PREDECESSOR,
            project_mcp::VERSION,
        ))
    })
    .unwrap();
    assert!(
        reg.insert_lightweight_project(&p, &mut a, &intent(&p.text), None, None)
            .is_err()
    );
    assert_eq!(reg.replayed_lightweight_create(&p).unwrap(), None);
    assert!(reg.agent(&a.id).unwrap().is_none());
    assert!(reg.queue().unwrap().is_empty());
    drop(reg);
    let reg = Registry::open(&db).unwrap();
    assert_eq!(marker(&reg), "2");
    let check = |c: &Connection| {
        c.query_row(
            "SELECT sql FROM sqlite_schema WHERE name='conversation_branches'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
    };
    assert_eq!(
        reg.with(check).unwrap(),
        Some(format!("CREATE TABLE {}", project_mcp::PREDECESSOR))
    );
    // The interrupted operation can now commit exactly once.
    reg.insert_lightweight_project(&p, &mut a, &intent(&p.text), None, None)
        .unwrap();
    assert_eq!(marker(&reg), "10");
    assert_eq!(reg.with(check).unwrap(), None);
    assert_eq!(reg.queue().unwrap().len(), 1);
}

#[test]
fn damaged_mcp_metadata_never_falls_back_to_inheritance() {
    for (damage, expected) in [
        (
            "DROP TABLE lightweight_create_mcp",
            "missing project MCP ledger",
        ),
        (
            "UPDATE lightweight_create_mcp SET selection='{}'",
            "invalid project MCP selection",
        ),
        (
            "UPDATE lightweight_create_mcp SET global_source=CAST('/invalid/path' AS BLOB)",
            "invalid project MCP selection or source",
        ),
        (
            "UPDATE lightweight_create_mcp SET global_source='/invalid/' || char(0) || 'path'",
            "invalid project MCP selection or source",
        ),
        (
            "UPDATE lightweight_create_mcp SET selection=json_set(selection,'$.globalSha256','bad')",
            "invalid project MCP selection",
        ),
        (
            "UPDATE meta SET value='02' WHERE key='project_mcp_receipt_count'",
            "invalid project MCP receipt count",
        ),
        (
            "ALTER TABLE lightweight_create_mcp ADD COLUMN other TEXT",
            "unexpected definition",
        ),
        (
            "DELETE FROM lightweight_create_mcp WHERE operation_id=(SELECT MIN(operation_id) FROM lightweight_create_mcp)",
            "inconsistent project MCP records",
        ),
        (
            "DELETE FROM meta WHERE key='live_conversation_rotations'",
            "inconsistent live rotation marker",
        ),
        (
            "DELETE FROM meta WHERE key='project_mcp_receipt_count'",
            "inconsistent project MCP receipt count",
        ),
        (
            "UPDATE meta SET value='4' WHERE key='schema_version'",
            "inconsistent project MCP receipt count",
        ),
        (
            "UPDATE meta SET value='4' WHERE key='schema_version'; DELETE FROM meta WHERE key='project_mcp_receipt_count'",
            "inconsistent project MCP records",
        ),
    ] {
        let (dir, reg) = temp_registry();
        let db = dir.path().join("demi.db");
        let root = director_record("root".into());
        reg.insert_agent(&root).unwrap();
        let p = ProjectCreateParams {
            mcp: Some(selection(true)),
            ..creation(&root.id, "explicit opening")
        };
        let mut a = lead("lead", &root.id);
        reg.insert_lightweight_project(&p, &mut a, &intent(&p.text), None, None)
            .unwrap();
        let next = ProjectCreateParams {
            operation_id: crate::util::ulid(),
            ..p
        };
        let mut b = lead("second", &root.id);
        reg.insert_lightweight_project(&next, &mut b, &intent(&next.text), None, None)
            .unwrap();
        reg.with(|c| c.execute_batch(damage)).unwrap();
        drop(reg);
        assert!(
            matches!(Registry::open(&db), Err(error) if error.contains(expected)),
            "{damage}"
        );
    }
}
