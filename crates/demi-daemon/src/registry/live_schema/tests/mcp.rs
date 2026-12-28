//! Compatibility is structural in both directions, not a marker rewrite.

use super::*;
use crate::registry::{TxError, project_mcp::PREDECESSOR};

fn preliminary(reg: &Registry) {
    reg.exec(&format!("CREATE TABLE IF NOT EXISTS {PREDECESSOR}"), [])
        .unwrap();
}

fn has_predecessor(reg: &Registry) -> bool {
    reg.with(|c| {
        c.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='conversation_branches')",
            [],
            |r| r.get(0),
        )
    })
    .unwrap()
}

fn create(reg: &Registry, id: &str, explicit: bool) -> std::result::Result<(), TxError> {
    let mut lead = record(id.into());
    lead.parent_id = Some("root".into());
    lead.depth = 1;
    let p = ProjectCreateParams {
        director_id: "root".into(),
        operation_id: ulid(),
        text: id.into(),
        files: None,
        model: None,
        thinking: None,
        repository: None,
        mcp: explicit.then_some(ProjectMcpSelection {
            global_sha256: None,
            servers: Vec::new(),
        }),
    };
    reg.insert_lightweight_project(&p, &mut lead, &LaunchIntent::default(), None, None)
        .map(drop)
}

#[test]
fn activation_retires_only_unused_ddl_in_either_opening_order() {
    // Registry 9 can also be completely untouched or see both additive
    // ledgers in the opposite order. Neither installation activates anything.
    for (version, earlier, later) in [
        ("2", true, false),
        ("3", true, false),
        ("4", true, false),
        ("5", true, false),
        ("6", true, false),
        ("7", true, false),
        ("8", true, false),
        ("9", true, false),
        ("9", false, true),
        ("9", false, false),
    ] {
        let (dir, reg) = temp_registry();
        let db = dir.path().join("demi.db");
        let root = director_record("root".into());
        reg.insert_agent(&root).unwrap();
        let rotated = matches!(version, "6" | "8");
        if rotated {
            rotate(&reg, &root);
        }
        if version == "9" {
            activate_on(&reg);
        } else {
            set_marker(&reg, version);
        }
        reg.exec("DROP TABLE lightweight_create_mcp", []).unwrap();
        if earlier {
            preliminary(&reg);
        }
        drop(reg);
        let reg = Registry::open(&db).unwrap();
        assert_eq!(marker(&reg), version);
        assert_eq!(has_predecessor(&reg), earlier);
        if later {
            preliminary(&reg);
        }
        drop(reg);
        let reg = Registry::open(&db).unwrap();
        assert_eq!(marker(&reg), version);
        create(&reg, "ordinary", false).unwrap();
        assert_eq!(has_predecessor(&reg), earlier || later);
        // An unrelated outstanding panel edit neither blocks activation nor
        // gets resolved by it.
        assert!(reg.begin_panel_intent(&root.id, 1, "panel-1").unwrap());
        create(&reg, "explicit", true).unwrap();
        drop(reg);
        let reg = Registry::open(&db).unwrap();
        assert_eq!(marker(&reg), "10");
        // The other version-10 reader requires this table before any DDL.
        assert!(!has_predecessor(&reg));
        assert_eq!(reg.with(rotation_state).unwrap(), Some(rotated));
        assert_eq!(reg.panel_intent().unwrap().unwrap().2, "panel-1");
        assert!(reg.project_mcp(&"explicit".into()).unwrap().is_some());
    }
}

#[test]
fn refuse_incompatible_ten_with_or_without_unused_mcp_ddl_and_mixed_ten() {
    for (mcp_ddl, mcp_active) in [(false, false), (true, false), (true, true)] {
        let (dir, reg) = temp_registry();
        let db = dir.path().join("demi.db");
        reg.insert_agent(&director_record("root".into())).unwrap();
        activate_on(&reg);
        if mcp_active {
            create(&reg, "explicit", true).unwrap();
        } else {
            set_marker(&reg, "10");
        }
        if !mcp_ddl {
            reg.exec("DROP TABLE lightweight_create_mcp", []).unwrap();
        }
        preliminary(&reg);
        drop(reg);
        Connection::open(&db)
            .unwrap()
            .execute_batch("PRAGMA journal_mode=DELETE")
            .unwrap();
        refused_unchanged(
            &db,
            "different or mixed registry 10",
            "incompatible registry schema",
        );
    }
}

#[test]
fn changed_predecessor_or_pending_work_stops_even_an_already_open_writer() {
    for change in [
        "INSERT INTO conversation_branches(agent_id,ordinal,launch,settled) VALUES('root',1,1,1)",
        "ALTER TABLE conversation_branches ADD COLUMN unknown TEXT",
        "CREATE INDEX by_launch ON conversation_branches(launch)",
        "CREATE TRIGGER extra AFTER INSERT ON conversation_branches BEGIN SELECT 1; END;",
        "CREATE TRIGGER elsewhere AFTER INSERT ON meta BEGIN SELECT * FROM conversation_branches; END;",
        "CREATE VIEW observer AS SELECT * FROM [CONVERSATION_BRANCHES]",
        "CREATE TABLE dependent(id TEXT REFERENCES conversation_branches(job))",
        "DROP TABLE conversation_branches; CREATE VIEW conversation_branches AS SELECT 1",
        "INSERT INTO panel_intent VALUES(1,'root',1,'tree-1')",
        "DROP TABLE conversation_branches; INSERT INTO panel_intent VALUES(1,'root',1,'tree-1')",
        "UPDATE meta SET value='10' WHERE key='schema_version'",
    ] {
        let (dir, reg) = temp_registry();
        let db = dir.path().join("demi.db");
        reg.insert_agent(&director_record("root".into())).unwrap();
        activate_on(&reg);
        preliminary(&reg);
        drop(reg);
        let reg = Registry::open(&db).unwrap();
        Connection::open(&db)
            .unwrap()
            .execute_batch(change)
            .unwrap();
        let before = marker(&reg);
        assert!(
            matches!(create(&reg, "refused", true), Err(TxError::Refused(message)) if message.contains("incompatible registry schema")),
            "{change}"
        );
        assert_eq!(marker(&reg), before);
        assert!(reg.agent(&"refused".into()).unwrap().is_none());
        assert!(reg.queue().unwrap().is_empty());
        drop(reg);
        Connection::open(&db)
            .unwrap()
            .execute_batch("PRAGMA journal_mode=DELETE")
            .unwrap();
        refused_unchanged(&db, change, "incompatible registry schema");
    }
}
