//! The planning bridge exposes a deliberately small coordination surface.
//! Enforce it on the bound identity, independently of the loaded Pi tools.
use super::*;
use demi_protocol::agent::WorkspaceReq;

pub(super) fn admit(
    d: &Daemon,
    caller: Option<&AgentId>,
    method: &str,
    payload: &Value,
) -> Result<(), RpcError> {
    let Some(lead) = caller else { return Ok(()) };
    if !d.reg.is_lightweight_lead(lead).map_err(refused)? {
        return Ok(());
    }
    match method {
        rpc_method::HELLO
        | rpc_method::BRIDGE_ACK
        | rpc_method::BRIDGE_MODEL_SCOPE_REPLY
        | rpc_method::BRIDGE_PANEL_REPLY
        | rpc_method::BRIDGE_PANEL_SETTLE
        | rpc_method::AGENTS_LIST
        | rpc_method::AGENTS_RESOLVE
        | rpc_method::AGENTS_WAIT => Ok(()),
        rpc_method::AGENTS_GET => {
            let p: IdParams = params(payload.clone())?;
            if &p.id == lead {
                return Ok(());
            }
            target(d, lead, &p.id)
        }
        rpc_method::AGENTS_SEND => {
            let p: SendParams = params(payload.clone())?;
            target(d, lead, &p.id)
        }
        rpc_method::AGENTS_RESULT => {
            let p: ResultParams = params(payload.clone())?;
            target(d, lead, &p.id)
        }
        rpc_method::AGENTS_SPAWN => {
            // SpawnSpec is lenient for ordinary callers. Keep the planning
            // request narrow even for fields it would silently ignore.
            if payload.as_object().is_some_and(|keys| {
                keys.keys()
                    .all(|k| matches!(k.as_str(), "role" | "cwd" | "task" | "workspace" | "env"))
                    && keys.get("env").is_none_or(|env| {
                        env.as_object().is_some_and(|env| {
                            env.len() == 1 && env.contains_key(crate::attach::MCP_SNAPSHOT_ENV)
                        })
                    })
            }) && payload
                .get("workspace")
                .and_then(Value::as_object)
                .is_some_and(|keys| keys.keys().all(|k| matches!(k.as_str(), "kind" | "base")))
            {
                let spec: SpawnSpec = params(payload.clone())?;
                crate::daemon::validate_implementation_spec(&spec)
                    .map_err(|error| no_effect(NoEffect::Refused, error))
            } else {
                Err(no_effect(
                    NoEffect::Refused,
                    "request_workspace takes a task, absolute JJ source, isolated workspace with optional base, and an optional MCP snapshot",
                ))
            }
        }
        _ => Err(no_effect(
            NoEffect::Refused,
            "this operation is unavailable to a lightweight planning lead",
        )),
    }
}

fn is_implementer(d: &Daemon, lead: &AgentId, agent: &AgentRecord) -> Result<bool, RpcError> {
    if agent.parent_id.as_ref() != Some(lead)
        || agent.role != Role::Worker
        || !matches!(agent.spec.workspace, Some(WorkspaceReq::Isolated { .. }))
    {
        return Ok(false);
    }
    let Some(id) = &agent.workspace_id else {
        return Ok(false);
    };
    Ok(d.reg.workspace(id).map_err(refused)?.is_some_and(|w| {
        w.creator_id.as_ref() == Some(&agent.id) && w.project_lead_id.as_ref() == Some(&agent.id)
    }))
}

fn target(d: &Daemon, lead: &AgentId, id: &AgentId) -> Result<(), RpcError> {
    if let Some(agent) = d.reg.agent(id).map_err(refused)?
        && is_implementer(d, lead, &agent)?
    {
        return Ok(());
    }
    Err(no_effect(
        NoEffect::Refused,
        "select an implementation worker dispatched directly by this planning lead",
    ))
}

pub(super) fn visible(d: &Daemon, lead: &AgentId, agent: &AgentRecord) -> Result<bool, RpcError> {
    Ok(&agent.id == lead || is_implementer(d, lead, agent)?)
}

pub(super) fn scope_wait(
    d: &Daemon,
    caller: Option<&AgentId>,
    mut p: WaitParams,
) -> Result<WaitParams, RpcError> {
    let Some(lead) = caller else { return Ok(p) };
    if !d.reg.is_lightweight_lead(lead).map_err(refused)? {
        return Ok(p);
    }
    if let Some(ids) = &p.ids {
        for id in ids {
            target(d, lead, id)?;
        }
    } else {
        let mut ids = Vec::new();
        for candidate in d.reg.agents().map_err(refused)? {
            if is_implementer(d, lead, &candidate)? {
                ids.push(candidate.id);
            }
        }
        p.ids = Some(ids);
    }
    // An empty selection has nothing to claim. Return promptly instead of
    // holding a capacity slot exclusion for the default wait timeout.
    if p.ids.as_ref().is_some_and(Vec::is_empty)
        && p.timeout_ms
            .is_none_or(|ms| ms <= demi_protocol::delivery::MAX_WAIT_MS)
    {
        p.timeout_ms = Some(0);
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::test_support::{director_record, record, scratch_daemon};
    use crate::registry::WorkspaceState;

    #[tokio::test]
    async fn opts_capability_is_owner_only_and_does_not_replace_legacy_creation() {
        use demi_adapters::pi::PiHarness;
        let (_temp, mut d) = scratch_daemon();
        let root = director_record("root".into());
        d.reg.insert_agent(&root).unwrap();
        for argv in [vec!["pi"], vec!["pi", "--provider=selected"]] {
            let conflict = argv.len() > 1;
            let cfg = &mut Arc::get_mut(&mut d).unwrap().cfg;
            cfg.harness = Arc::new(PiHarness {
                command: argv.into_iter().map(str::to_owned).collect(),
                data: cfg.paths.data.clone(),
            });
            for client in [
                json!({"client":"tui"}),
                json!({"client":"bridge","agentId":root.id}),
            ] {
                let is_owner = client["client"] == "tui";
                let mut request = client;
                request["protocolVersion"] = json!(PROTOCOL_VERSION);
                let info: DaemonInfo =
                    serde_json::from_value(hello(&d, request).unwrap().0).unwrap();
                let has = |capability: &str| info.capabilities.iter().any(|s| s == capability);
                assert_eq!(has(project::LIGHTWEIGHT_PROJECTS_CAPABILITY), is_owner);
                assert_eq!(has(project::PROJECT_REPOSITORY_CAPABILITY), is_owner);
                assert_eq!(
                    has(project::PROJECT_LAUNCH_OPTIONS_CAPABILITY),
                    is_owner && !conflict
                );
            }
            let lookup = json!({"directorId":root.id});
            assert_eq!(
                call(
                    &d,
                    rpc_method::PROJECT_LAUNCH_OPTIONS,
                    lookup.clone(),
                    None,
                    Some(ClientKind::Tui)
                )
                .await
                .is_ok(),
                !conflict
            );
            assert!(
                call(
                    &d,
                    rpc_method::PROJECT_LAUNCH_OPTIONS,
                    lookup,
                    Some(root.id.clone()),
                    Some(ClientKind::Bridge)
                )
                .await
                .is_err()
            );
        }
        let denied = call(
            &d,
            rpc_method::PROJECT_CREATE,
            json!({"directorId":root.id, "operationId":crate::util::ulid(), "text":"bind a repo", "repository":"/absolute"}),
            Some(root.id.clone()),
            Some(ClientKind::Bridge),
        )
        .await
        .unwrap_err();
        assert_eq!(denied.no_effect, Some(NoEffect::Refused));
        assert_eq!(d.reg.agents().unwrap().len(), 1);
        assert!(d.reg.queue().unwrap().is_empty());
    }

    #[tokio::test]
    async fn lightweight_guard_allows_only_the_fixed_spawn_shape_and_bound_coordination() {
        let (_temp, d) = scratch_daemon();
        let director = director_record("director".into());
        d.reg.insert_agent(&director).unwrap();
        let mut planning = record("planning".into());
        planning.parent_id = Some(director.id.clone());
        planning.cwd = d.cfg.paths.agent_dir(&planning.id).join("planning");
        planning.spec.cwd = planning.cwd.clone();
        assert!(crate::attach::lightweight_profile(&d, &planning).is_err());
        d.reg
            .insert_lightweight_project(
                &demi_protocol::project::ProjectCreateParams {
                    director_id: director.id.clone(),
                    operation_id: crate::util::ulid(),
                    text: "Plan this project".into(),
                    model: None,
                    thinking: None,
                    repository: None,
                },
                &mut planning,
                &crate::admission::LaunchIntent::default(),
                None,
                None,
            )
            .unwrap();
        assert!(crate::attach::lightweight_profile(&d, &planning).unwrap());
        assert!(crate::attach::argv(&d.cfg, &planning, false, true).is_err());
        assert!(crate::attach::argv(&d.cfg, &planning, true, true).is_err());
        let marked =
            crate::attach::env(&d.cfg, &planning, true, &Default::default(), true).unwrap();
        // Legacy persisted values and daemon-inherited values are not
        // trusted launch context. Both headless and attach use these helpers.
        let mut director = director;
        let repository_env = demi_protocol::env::PROJECT_REPOSITORY;
        director
            .spec
            .env
            .insert(repository_env.into(), "/legacy/spoof".into());
        let places = Default::default();
        let ordinary = crate::attach::env(&d.cfg, &director, true, &places, false).unwrap();
        assert_eq!(marked[demi_protocol::env::LIGHTWEIGHT_LEAD], "1");
        // The legacy lead has no stored MCP selection. An empty environment
        // value clears the daemon's inherited snapshot without suppressing
        // the extension's own active-branch restore.
        assert_eq!(marked[crate::attach::MCP_SNAPSHOT_ENV], "");
        assert_eq!(ordinary[demi_protocol::env::LIGHTWEIGHT_LEAD], "");
        for launch_env in [&ordinary, &marked] {
            assert!(!launch_env.contains_key(repository_env));
            assert!(
                crate::attach::unset(&d.cfg, &places, launch_env)
                    .iter()
                    .any(|n| n == repository_env)
            );
        }
        let spawn =
            |payload: Value| admit(&d, Some(&planning.id), rpc_method::AGENTS_SPAWN, &payload);
        let request = json!({"role":"worker", "cwd":"/repo", "task":"implement plan",
            "workspace":{"kind":"isolated", "base":"trunk()"}});
        assert!(spawn(request.clone()).is_ok());
        let key = crate::attach::MCP_SNAPSHOT_ENV;
        let snapshot =
            r#"{"version":1,"servers":[{"name":"fixture","identity":"0123456789abcdef"}]}"#;
        let mut inherited = request.clone();
        inherited["env"] = json!({(key): snapshot});
        assert!(spawn(inherited).is_ok());
        for method in [
            rpc_method::BRIDGE_PANEL_REPLY,
            rpc_method::BRIDGE_PANEL_SETTLE,
        ] {
            assert!(admit(&d, Some(&planning.id), method, &json!({})).is_ok());
        }
        assert!(admit(&d, Some(&planning.id), rpc_method::PANEL_CALL, &json!({})).is_err());
        for env in [
            json!({(key): snapshot, "OTHER": "not an override"}),
            json!({"PATH": "/not-an-override"}),
            json!({(key): "x".repeat(16 * 1024 + 1)}),
            json!({(key): r#"{"version":1,"servers":[{"name":"fixture","identity":"0123456789abcdef","token":"unexpected"}]}"#}),
            json!({(key): r#"{"version":2,"servers":[]}"#}),
            json!({(key): "not-json"}),
        ] {
            let mut spec = request.clone();
            spec["env"] = env;
            assert!(spawn(spec).is_err());
        }
        for (field, invalid) in [
            ("parentId", json!(director.id)),
            ("name", json!("override")),
            ("env", json!({})),
            ("tools", json!("bash")),
            ("noQueue", json!(false)),
            ("unknown", json!(true)),
            ("cwd", json!("relative")),
            ("task", json!("   ")),
            ("role", json!("director")),
            ("workspace", json!({"kind":"shared"})),
            (
                "workspace",
                json!({"kind":"join", "workspace_id":"unrelated"}),
            ),
            ("workspace", json!(null)),
            ("workspace", json!({"kind":"isolated", "unknown":true})),
        ] {
            let mut spec = request.clone();
            spec[field] = invalid;
            assert!(spawn(spec).unwrap_err().no_effect.is_some(), "{field}");
        }

        let mut implementation = record("implementation".into());
        implementation.depth = 2;
        implementation.parent_id = Some(planning.id.clone());
        implementation.spec.workspace = Some(WorkspaceReq::Isolated { base: None });
        implementation.workspace_id = Some("implementation".into());
        d.reg
            .insert_workspace(&WorkspaceRecord {
                id: implementation.workspace_id.clone().unwrap(),
                repo_root: "/repo".into(),
                path: "/placed".into(),
                jj_name: "implementation".into(),
                base: "trunk()".into(),
                base_commit: Some("pin".into()),
                colocated: None,
                source_root: Some("/repo".into()),
                creator_id: Some(implementation.id.clone()),
                project_lead_id: Some(implementation.id.clone()),
                owned: false,
                state: WorkspaceState::Creating,
            })
            .unwrap();
        d.reg.insert_agent(&implementation).unwrap();
        let mut grandchild = record("grandchild".into());
        grandchild.parent_id = Some(implementation.id.clone());
        d.reg.insert_agent(&grandchild).unwrap();
        assert!(d.lock_launch_workspace(&grandchild).await.is_err());
        for target in [&director.id, &grandchild.id, &planning.id] {
            assert!(
                admit(
                    &d,
                    Some(&planning.id),
                    rpc_method::AGENTS_SEND,
                    &json!({"id":target, "text":"do work"})
                )
                .is_err()
            );
            assert!(
                scope_wait(
                    &d,
                    Some(&planning.id),
                    WaitParams {
                        ids: Some(vec![target.clone()]),
                        timeout_ms: None
                    }
                )
                .is_err()
            );
        }
        assert!(
            admit(
                &d,
                Some(&planning.id),
                rpc_method::AGENTS_SEND,
                &json!({"id":implementation.id, "text":"do work"})
            )
            .is_ok()
        );
        assert!(
            admit(
                &d,
                Some(&planning.id),
                rpc_method::AGENTS_RESUME,
                &json!({"id":implementation.id})
            )
            .is_err()
        );
        assert_eq!(
            scope_wait(&d, Some(&planning.id), WaitParams::default())
                .unwrap()
                .ids,
            Some(vec![implementation.id.clone()])
        );
        assert!(!visible(&d, &planning.id, &grandchild).unwrap());
        assert!(visible(&d, &planning.id, &implementation).unwrap());
    }
}
