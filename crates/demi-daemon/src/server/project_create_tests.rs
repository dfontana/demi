use super::*;
use crate::daemon::test_support::{director_record, scratch_daemon};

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
            let info: DaemonInfo = serde_json::from_value(hello(&d, request).unwrap().0).unwrap();
            let has = |capability: &str| info.capabilities.iter().any(|s| s == capability);
            assert_eq!(has(project::LIGHTWEIGHT_PROJECTS_CAPABILITY), is_owner);
            assert_eq!(has(project::PROJECT_REPOSITORY_CAPABILITY), is_owner);
            assert_eq!(has(project::PROJECT_MCP_CAPABILITY), is_owner);
            assert_eq!(has(attachment::PROJECT_CAPABILITY), is_owner);
            assert_eq!(
                has(project::PROJECT_LAUNCH_OPTIONS_CAPABILITY),
                is_owner && !conflict
            );
        }
        let lookup = json!({"directorId":root.id});
        assert!(
            call(
                &d,
                rpc_method::PROJECT_MCP_CATALOG,
                lookup.clone(),
                None,
                Some(ClientKind::Tui)
            )
            .await
            .is_ok()
        );
        assert!(
            call(
                &d,
                rpc_method::PROJECT_MCP_CATALOG,
                lookup.clone(),
                Some(root.id.clone()),
                Some(ClientKind::Bridge)
            )
            .await
            .is_err()
        );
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
