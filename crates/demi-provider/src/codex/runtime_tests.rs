//! Provider-specific ledger/paused restart regression, not the DMI-015 acceptance vertical.
use super::*;
use crate::{
    model_pool::{ModelPoolConfig, ModelPreset, ProviderAvailability},
    routing::RoutedProvider,
};
use demi_core::{
    AgentState, Command, InvocationState, Runtime, RuntimeConfig, Store,
    native::NativeToolResult,
    native_policy::{NativeStop, NativeTaskHost, NativeToolDispatch},
    tasks::TaskExecution,
};
use std::time::Duration;
fn tools() -> Vec<demi_core::native_policy::NativeTool> {
    vec![demi_core::native_policy::NativeTool {
        definition: demi_core::ToolDefinition {
            name: "inspect_fixture".into(),
            description: "unused fixture".into(),
            parameters_json: "{\"type\":\"object\"}".into(),
        },
        access: demi_core::native_policy::NativeAccess::Inspect,
    }]
}
struct NoTools;
#[async_trait]
impl NativeTaskHost for NoTools {
    async fn execute(
        &self,
        _: &Store,
        _: &NativeToolDispatch,
        _: NativeStop,
    ) -> anyhow::Result<NativeToolResult> {
        unreachable!("fixture model never proposes native tools")
    }
}
async fn wait_idle(store: &Store, root: &str) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.snapshot(root).await.unwrap().agent.state != AgentState::Idle {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn routed_codex_paused_login_exact_ledger_usage_and_joined_shutdown_unknown_restart() {
    let mut server = Server::new(vec![
        Reply::Sse(answer("recorded fixture-private-access")),
        Reply::Hold,
    ])
    .await;
    let temp = tempfile::tempdir().unwrap();
    let adapter = provider(&temp, &server, "configured-pro");
    let auth = adapter.auth.clone();
    let mut lite = CodexProvider::new("configured-lite", auth.clone()).unwrap();
    lite.endpoint = adapter.endpoint.clone();
    let mut alt = CodexProvider::new("configured-alt", auth.clone()).unwrap();
    alt.endpoint = adapter.endpoint.clone();
    let config = ModelPoolConfig::from_json(br#"{"version":1,"models":[{"model":"openai-codex/configured-pro"},{"model":"openai-codex/configured-lite"},{"model":"openai-codex/configured-alt"}],"default":"configured-pro","cheap":"configured-lite"}"#).unwrap();
    let router = config
        .build_router(ProviderAvailability {
            openai: false,
            codex: true,
        })
        .unwrap();
    let adapters = std::collections::HashMap::from([
        (
            "openai-codex/configured-pro".into(),
            Arc::new(adapter) as Arc<dyn Provider>,
        ),
        (
            "openai-codex/configured-lite".into(),
            Arc::new(lite) as Arc<dyn Provider>,
        ),
        (
            "openai-codex/configured-alt".into(),
            Arc::new(alt) as Arc<dyn Provider>,
        ),
    ]);
    let provider = Arc::new(
        RoutedProvider::new(router, adapters, ModelPreset::Default, Default::default()).unwrap(),
    );
    let db = temp.path().join("fixture.sqlite");
    let store = Store::open(&db).await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "input",
            Command::Send {
                target_id: root.clone(),
                text: "explicit input".into(),
                source_id: None,
            },
        )
        .await
        .unwrap();
    let policy = store
        .native_policy(
            &root,
            tools(),
            TaskExecution {
                cwd: temp.path().to_str().unwrap().into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider.clone(),
        RuntimeConfig::default(),
        policy.clone(),
        Arc::new(NoTools),
    )
    .await
    .unwrap();
    let mut login = auth.start_login();
    login.join().await;
    assert!(matches!(*login.status.borrow(), auth::LoginStatus::Success));
    assert!(store.invocations(&root, 0, 100).await.unwrap().is_empty());
    assert!(
        tokio::time::timeout(Duration::from_millis(40), server.records.recv())
            .await
            .is_err()
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    policy.activate();
    wait_idle(&store, &root).await;
    let first = server.next().await;
    assert_eq!(
        serde_json::from_slice::<Value>(&first.body).unwrap()["model"],
        "configured-pro"
    );
    let calls = store.invocations(&root, 0, 100).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].state, InvocationState::Succeeded);
    let turn = calls[0].provider_turn.as_ref().unwrap();
    assert_eq!(turn.selection.provider, "openai-codex");
    assert_eq!(turn.selection.model, "configured-pro");
    assert_eq!(turn.response.as_ref().unwrap().usage.total_tokens, Some(13));
    assert!(
        !serde_json::to_string(&calls)
            .unwrap()
            .contains("fixture-private")
    );
    // Subsequent session selection actually routes to the other subscription model.
    provider
        .set_session_override(ModelPreset::Default, "configured-alt")
        .unwrap();
    store
        .execute(
            "second",
            Command::Send {
                target_id: root.clone(),
                text: "hold fixture".into(),
                source_id: None,
            },
        )
        .await
        .unwrap();
    let second = server.next().await;
    assert_eq!(
        serde_json::from_slice::<Value>(&second.body).unwrap()["model"],
        "configured-alt"
    );
    let started = store.invocations(&root, 0, 100).await.unwrap();
    assert_eq!(started.last().unwrap().state, InvocationState::Started);
    assert_eq!(
        started
            .last()
            .unwrap()
            .provider_turn
            .as_ref()
            .unwrap()
            .selection
            .model,
        "configured-alt"
    );
    assert_eq!(
        started
            .last()
            .unwrap()
            .provider_turn
            .as_ref()
            .unwrap()
            .selection
            .provider,
        "openai-codex"
    );
    runtime.shutdown().await.unwrap();
    assert_eq!(
        store
            .invocations(&root, 0, 100)
            .await
            .unwrap()
            .last()
            .unwrap()
            .state,
        InvocationState::Unknown
    );
    drop(policy);
    drop(store);
    let store = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(store) = Store::open(&db).await {
                break store;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    let policy = store
        .native_policy(
            &root,
            tools(),
            TaskExecution {
                cwd: temp.path().to_str().unwrap().into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider,
        RuntimeConfig::default(),
        policy,
        Arc::new(NoTools),
    )
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(40), server.records.recv())
            .await
            .is_err()
    );
    assert_eq!(
        store
            .invocations(&root, 0, 100)
            .await
            .unwrap()
            .last()
            .unwrap()
            .state,
        InvocationState::Unknown
    );
    runtime.shutdown().await.unwrap();
    server.shutdown().await;
}
