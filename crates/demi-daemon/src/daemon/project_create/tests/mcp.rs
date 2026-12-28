use super::*;
use crate::attach;
use demi_protocol::{agent::SessionRef, env, mcp::McpTransport, project::ProjectMcpSelection};
use serde_json::{Value, json};
use std::fs;

fn lookup(director: &AgentId, repo: Option<&Path>) -> ProjectMcpCatalogParams {
    ProjectMcpCatalogParams {
        director_id: director.clone(),
        repository: repo.map(|path| path.to_str().unwrap().to_owned()),
    }
}

fn choose(catalog: ProjectMcpCatalog, names: &[&str]) -> ProjectMcpSelection {
    ProjectMcpSelection {
        global_sha256: catalog.global_sha256,
        servers: catalog
            .servers
            .into_iter()
            .filter(|row| names.contains(&row.name.as_str()))
            .collect(),
    }
}

#[tokio::test]
async fn offline_inventory_uses_only_the_verified_source_and_rechecks_the_winner() {
    let (temp, d, director, blocker) = setup_repository();
    let repo = temp.path().canonicalize().unwrap().join("source");
    init_repository(&d, &repo);
    fs::create_dir(&d.cfg.pi_agent_dir).unwrap();
    let global = d.cfg.pi_agent_dir.join("mcp.json");
    let project = repo.join(".mcp.json");
    let bytes = r#"{"mcpServers":{"shared":{"command":"private-command"},"local only":{"url":"https://private.invalid"}}}"#;
    fs::write(&global, bytes).unwrap();
    fs::write(
        &project,
        r#"{"mcpServers":{"other":{"command":"from-repo"}}}"#,
    )
    .unwrap();
    let root = d.reg.require_agent(&director).unwrap();
    fs::write(root.cwd.join(".mcp.json"), "malformed").unwrap();
    let unbound = d
        .project_mcp_catalog(lookup(&director, None))
        .await
        .unwrap();
    assert_eq!(unbound.servers.len(), 2);
    assert_eq!(unbound.default, McpSel::Inherit);
    assert!(d.project_mcp_catalog(lookup(&blocker, None)).await.is_err());
    assert!(
        d.project_mcp_catalog(lookup(&director, Some(&root.cwd)))
            .await
            .is_err()
    );
    let scope = lookup(&director, Some(&repo));
    let inventory = d.project_mcp_catalog(scope.clone()).await.unwrap();
    assert_eq!(inventory.servers.len(), 3);
    assert!(
        !serde_json::to_string(&inventory)
            .unwrap()
            .contains("private-")
    );
    assert!(d.reg.queue().unwrap().is_empty());
    assert_eq!(
        d.reg.require_agent(&director).unwrap().lifecycle,
        root.lifecycle
    );
    assert!(!d.cfg.paths.data.join("pi-sessions").exists());

    let mut create = bound_params(&director, &repo);
    create.mcp = Some(choose(inventory, &["shared"]));
    // An invalid new override must hide the old global definition.
    fs::write(&project, r#"{"mcpServers":{"shared":false}}"#).unwrap();
    let changed = d.project_mcp_catalog(scope).await.unwrap();
    assert_eq!(changed.servers[1].transport, McpTransport::Invalid);
    for choice in [create.mcp.clone(), Some(choose(changed, &["shared"]))] {
        assert!(matches!(d.create_lightweight_project(ProjectCreateParams {
            mcp: choice,
            ..create.clone()
        }).await, Err(TxError::Refused(error)) if error.contains("MCP")));
    }
    fs::remove_file(&project).unwrap();
    fs::write(&global, format!("{bytes}\n")).unwrap();
    assert!(d.create_lightweight_project(create.clone()).await.is_err());
    assert!(
        d.reg
            .replayed_lightweight_create(&create)
            .unwrap()
            .is_none()
    );
    assert!(d.reg.queue().unwrap().is_empty());

    fs::write(&global, bytes).unwrap();
    let created = d.create_lightweight_project(create.clone()).await.unwrap();
    let lead = d.reg.require_agent(&created.lead_id).unwrap();
    // A new shadow before promotion cannot change the queued target.
    fs::write(
        &project,
        r#"{"mcpServers":{"shared":{"command":"substitute"}}}"#,
    )
    .unwrap();
    assert!(
        attach::writer_env(&d, &lead, true, &Default::default())
            .await
            .unwrap_err()
            .contains("MCP")
    );
    fs::remove_file(&project).unwrap();
    let env = attach::writer_env(&d, &lead, true, &Default::default())
        .await
        .unwrap();
    let wire: Value = serde_json::from_str(&env[env::PROJECT_MCP]).unwrap();
    assert_eq!(
        wire["servers"],
        json!([{"name":"shared", "source":"global"}])
    );
    assert_eq!(wire["repository"], Value::Null);
    assert_eq!(wire["repositorySha256"], Value::Null);
    // A later global-only writer never reads that checkout or gains its scope.
    d.reg.insert_launch(&lead.id, 1).unwrap();
    let SessionRef::Pi { session_file } = &lead.session_ref else {
        panic!()
    };
    fs::create_dir_all(session_file.parent().unwrap()).unwrap();
    fs::write(session_file, "{}\n").unwrap();
    fs::write(&project, "not JSON").unwrap();
    let resumed = attach::writer_env(&d, &lead, true, &Default::default())
        .await
        .unwrap();
    assert_eq!(resumed[env::PROJECT_MCP], env[env::PROJECT_MCP]);
    assert_eq!(d.create_lightweight_project(create).await.unwrap(), created);
    assert_eq!(d.reg.queue().unwrap().len(), 1);
}

#[tokio::test]
async fn explicit_off_has_its_own_issuer_and_never_replaces_child_snapshots() {
    let (temp, mut d, director, _) = setup_repository();
    let create = ProjectCreateParams {
        repository: None,
        mcp: Some(ProjectMcpSelection {
            servers: Vec::new(),
            global_sha256: None,
        }),
        ..bound_params(&director, temp.path())
    };
    let created = d.create_lightweight_project(create.clone()).await.unwrap();
    let lead = d.reg.require_agent(&created.lead_id).unwrap();
    d.prepare_planning_cwd(&lead).unwrap();
    let places = Default::default();
    let env = attach::writer_env(&d, &lead, true, &places).await.unwrap();
    let wire: Value = serde_json::from_str(&env[env::PROJECT_MCP]).unwrap();
    assert_eq!(wire["servers"], json!([]));
    assert_eq!(wire["globalSha256"], Value::Null);
    let snapshot = r#"{"version":1,"servers":[{"name":"enabled-later","identity":"new"}]}"#;
    let spec = serde_json::from_value(json!({
        "role":"worker", "cwd":lead.cwd, "task":"Review",
        "env":{(attach::MCP_SNAPSHOT_ENV):snapshot}
    }))
    .unwrap();
    let child = d.spawn(spec, Some(&lead.id)).await.unwrap();
    let child = d.reg.require_agent(&child.id).unwrap();
    let env = attach::writer_env(&d, &child, true, &places).await.unwrap();
    assert_eq!(env[attach::MCP_SNAPSHOT_ENV], snapshot);
    assert!(!env.contains_key(env::PROJECT_MCP));
    let cfg = &mut Arc::get_mut(&mut d).unwrap().cfg;
    cfg.pi_agent_dir = temp.path().join("different");
    assert!(
        attach::writer_env(&d, &lead, true, &places)
            .await
            .unwrap_err()
            .contains("global source")
    );
    let cfg = &mut Arc::get_mut(&mut d).unwrap().cfg;
    cfg.harness = Arc::new(PiHarness {
        command: vec!["pi".into(), "--no-extensions".into()],
        data: cfg.paths.data.clone(),
    });
    assert!(attach::argv(&d, &lead, true).is_err());
    assert!(
        d.project_mcp_catalog(lookup(&director, None))
            .await
            .is_err()
    );
    assert!(
        d.create_lightweight_project(ProjectCreateParams {
            operation_id: ulid(),
            ..create.clone()
        })
        .await
        .is_err()
    );
    assert_eq!(d.create_lightweight_project(create).await.unwrap(), created);
}

#[tokio::test]
async fn same_bytes_in_a_replacement_store_do_not_rebind_the_draft() {
    let (temp, d, director, _) = setup_repository();
    let repo = temp.path().canonicalize().unwrap().join("source");
    let setup = || {
        init_repository(&d, &repo);
        fs::write(
            repo.join(".mcp.json"),
            r#"{"mcpServers":{"shared":{"command":"./server"}}}"#,
        )
        .unwrap();
    };
    setup();
    let lookup = lookup(&director, Some(&repo));
    let before = d.project_mcp_catalog(lookup.clone()).await.unwrap();
    let mut create = bound_params(&director, &repo);
    create.mcp = Some(choose(before.clone(), &["shared"]));
    fs::rename(&repo, temp.path().join("old")).unwrap();
    setup();
    let after = d.project_mcp_catalog(lookup).await.unwrap();
    assert_eq!(before.servers[0].sha256, after.servers[0].sha256);
    assert_ne!(
        before.servers[0].repository_id,
        after.servers[0].repository_id
    );
    assert!(
        matches!(d.create_lightweight_project(create).await, Err(TxError::Refused(reason)) if reason.contains("MCP choices changed"))
    );
    assert!(d.reg.queue().unwrap().is_empty());
}

#[tokio::test]
async fn frozen_scope_is_lead_only_and_checked_at_each_writer_boundary() {
    let (temp, d, director, _) = setup_repository();
    let repo = temp.path().canonicalize().unwrap().join("source");
    init_repository(&d, &repo);
    let config = repo.join(".mcp.json");
    let original =
        r#"{"mcpServers":{"chosen":{"command":"private-command"},"other":{"url":"private-url"}}}"#;
    fs::write(&config, original).unwrap();
    let choices = d
        .project_mcp_catalog(lookup(&director, Some(&repo)))
        .await
        .unwrap();
    let mut create = bound_params(&director, &repo);
    let selection = choose(choices, &["chosen"]);
    create.mcp = Some(selection.clone());
    let created = d.create_lightweight_project(create.clone()).await.unwrap();
    let lead = d.reg.require_agent(&created.lead_id).unwrap();
    assert_eq!(lead.lifecycle, Lifecycle::Queued);
    assert_eq!(lead.spec.mcp, Some(McpSel::Inherit));
    assert_eq!(lead.cwd, d.cfg.paths.agent_dir(&lead.id).join("planning"));
    assert!(lead.spec.env.is_empty());
    let SessionRef::Pi { session_file } = &lead.session_ref else {
        panic!()
    };
    fs::write(&config, format!("{original}\n")).unwrap();
    assert_eq!(d.create_lightweight_project(create).await.unwrap(), created);
    let places = Default::default();
    for headless in [true, false] {
        assert!(
            attach::writer_env(&d, &lead, headless, &places)
                .await
                .unwrap_err()
                .contains("restore")
        );
    }
    fs::write(&config, original).unwrap();
    let env = attach::writer_env(&d, &lead, true, &places).await.unwrap();
    assert!(!env.contains_key(attach::MCP_SNAPSHOT_ENV));
    assert!(
        attach::unset(&d.cfg, &places, &env)
            .iter()
            .any(|name| name == attach::MCP_SNAPSHOT_ENV)
    );
    let raw = &env[env::PROJECT_MCP];
    assert_eq!(
        serde_json::from_str::<Value>(raw).unwrap(),
        json!({
            "version":1, "agentId":lead.id, "seed":lead.id, "sessionFile":session_file,
            "repository": repo, "repositorySha256":selection.servers[0].sha256,
            "globalSha256":null, "servers":[{"name":"chosen","source":"repository"}],
        })
    );
    // Existing Pi history delegates material checks to the extension, not
    // to a daemon-side session parser. Reissue only the original envelope.
    d.reg.insert_launch(&lead.id, 1).unwrap();
    fs::create_dir_all(session_file.parent().unwrap()).unwrap();
    fs::write(session_file, "{}\n").unwrap();
    fs::write(&config, format!("{original}\n")).unwrap();
    for headless in [true, false] {
        let argv = attach::argv(&d, &lead, headless).unwrap();
        assert!(argv.iter().any(|arg| arg == "--no-mcp"));
        assert!(!argv.iter().any(|arg| arg == "--mcp"));
        let env = attach::writer_env(&d, &lead, headless, &places)
            .await
            .unwrap();
        assert_eq!(&env[env::PROJECT_MCP], raw);
        assert!(!env.contains_key(attach::MCP_SNAPSHOT_ENV));
    }
    let root = d.reg.require_agent(&director).unwrap();
    assert!(
        !attach::writer_env(&d, &root, true, &places)
            .await
            .unwrap()
            .contains_key(env::PROJECT_MCP)
    );
    fs::rename(&repo, temp.path().join("previous")).unwrap();
    init_repository(&d, &repo);
    fs::write(&config, original).unwrap();
    assert!(
        attach::writer_env(&d, &lead, true, &places)
            .await
            .unwrap_err()
            .contains("MCP repository changed")
    );
}
