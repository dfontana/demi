//! Test-only whole-application process/Store boundaries; never one process per agent.
pub(crate) use super::owner_cli::open;
use super::owner_cli::{run, wait_unlocked};
use super::*;
use std::process::Command as ProcessCommand;

pub const WAIT: Duration = Duration::from_secs(10);
pub const TARGET: &str = "answer.txt";
pub const BEFORE: &str = "privateBeforeMvpSentinel739\n";
pub const AFTER: &str = "fixtureEditedCorrectly271\n";
pub const GUARD: &str = "isolated-mvp-native-test-v1";
pub const WRITE_CALL: &str = "independent write wire !19";
pub const PROCESS_CALL: &str = "independent process wire !43";
pub const OWNER_MAIL: &str = "ordered deferred owner instruction";
pub const CHILD_MAIL: &str = "ordered deferred child completion";

pub struct Fixture {
    pub temp: tempfile::TempDir,
    pub db: PathBuf,
    pub root: PathBuf,
    pub agent: String,
    pub scope: String,
    pub policy: ProcessPolicyV1,
}
impl Fixture {
    pub async fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("demi-mvp-offline-")
            .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
            .unwrap();
        let root = temp.path().join("privateRootMvpSentinel913");
        fs::create_dir(&root).unwrap();
        fs::write(root.join(TARGET), BEFORE).unwrap();
        fs::write(
            root.join("task.txt"),
            "fixtureNeedle: change answer.txt, then test the replacement\n",
        )
        .unwrap();
        fs::write(root.join(".mvp-helper-guard"), GUARD).unwrap();
        let executable = temp.path().join("helper-elf");
        fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        for name in [
            ".privateHomeMvpSentinel",
            ".privateCacheMvpSentinel",
            ".privateTmpMvpSentinel",
        ] {
            fs::create_dir(root.join(name)).unwrap();
        }
        let policy = ProcessPolicyV1 {
            version: 1,
            executables: vec![executable.to_str().unwrap().into()],
            path: vec![temp.path().to_str().unwrap().into()],
            home: root
                .join(".privateHomeMvpSentinel")
                .to_str()
                .unwrap()
                .into(),
            cargo_home: root
                .join(".privateCacheMvpSentinel")
                .to_str()
                .unwrap()
                .into(),
            tmpdir: root.join(".privateTmpMvpSentinel").to_str().unwrap().into(),
            authority: "same-user-unconfined".into(),
            network: "ambient-unrestricted".into(),
            output: "provider-context".into(),
        };
        policy.validate().unwrap();
        let db = temp.path().join("workflow.sqlite");
        let store = open(&db).await;
        let scope = registration::register(&store, &root, vec![])
            .await
            .unwrap()
            .scope;
        let agent = root_agent(&store, "workflow-root").await;
        registration::grant(&store, &agent, &scope).await.unwrap();
        registration::grant_write(&store, &agent, &scope)
            .await
            .unwrap();
        assert_eq!(
            store
                .effect_grant(&agent, EffectKind::Process)
                .await
                .unwrap()
                .scope,
            None
        );
        drop(store);
        Self {
            temp,
            db,
            root,
            agent,
            scope,
            policy,
        }
    }
    pub fn args(&self) -> demi_core::process::ProcessArguments {
        demi_core::process::ProcessArguments {
            executable: self.policy.executables[0].clone(),
            argv: vec![
                "--exact",
                "mvp_native_test_helper",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            timeout_ms: 10_000,
        }
    }
    pub fn cli(&self, args: &[&str], input: &[u8]) -> String {
        wait_unlocked(&self.db);
        let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_demi"));
        command
            .env_clear()
            .current_dir(self.temp.path())
            .arg("--db")
            .arg(&self.db)
            .args(args);
        let output = run(command, input);
        assert!(
            output.status.success(),
            "CLI {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
    pub fn files(&self) -> BTreeMap<String, Vec<u8>> {
        fn visit(
            root: &std::path::Path,
            directory: &std::path::Path,
            files: &mut BTreeMap<String, Vec<u8>>,
        ) {
            assert!(files.len() < 32, "bounded fixture tree");
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                if path.is_dir() {
                    files.insert(format!("{name}/"), Vec::new());
                    visit(root, &path, files);
                } else {
                    files.insert(name, fs::read(path).unwrap());
                }
            }
        }
        let mut files = BTreeMap::new();
        visit(&self.root, &self.root, &mut files);
        files
    }
}

// Reuse the product fixture's bounded Store-lock, concurrent drains and RAII
// kill/wait helpers; this suite adds no second subprocess/crash framework.
pub async fn root_agent(store: &Store, key: &str) -> String {
    store
        .execute(key, Command::CreateRoot { name: key.into() })
        .await
        .unwrap()
        .agent_id
}
pub async fn send(store: &Store, agent: &str, key: &str, text: &str) {
    store
        .local_client()
        .submit(
            key,
            ClientCommand::Send {
                target_id: agent.into(),
                text: text.into(),
            },
        )
        .await
        .unwrap();
}
pub fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 2,
        poll_interval: Duration::from_millis(1),
    }
}
pub async fn state(store: &Store, agent: &str, wanted: AgentState) {
    tokio::time::timeout(WAIT, async {
        loop {
            if store.snapshot(agent).await.unwrap().agent.state == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("durable state deadline: {agent} -> {wanted:?}"));
}
pub async fn shutdown(runtime: Runtime) {
    tokio::time::timeout(WAIT, runtime.shutdown())
        .await
        .unwrap()
        .unwrap();
}
pub fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "offline-mvp-fixture".into(),
        model: "deterministic-not-live".into(),
    }
}
pub fn call(id: &str, name: &str, arguments: Value) -> ProposedToolCall {
    ProposedToolCall {
        id: id.into(),
        name: name.into(),
        arguments_json: arguments.to_string(),
    }
}
pub fn reply(text: &str, calls: Vec<ProposedToolCall>) -> TurnResult {
    TurnResult {
        outcome: TurnOutcome::Reply(text.into()),
        response: Some(ProviderResponse {
            text: text.into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: calls,
        }),
    }
}
pub fn tool_results(request: &ProviderRequest) -> Vec<ToolResult> {
    request
        .context
        .iter()
        .filter(|m| m.role == ContextRole::ToolResult)
        .map(|m| serde_json::from_str(&m.text).unwrap())
        .collect()
}
pub fn private_free(text: &str) {
    for private in [
        "privateBeforeMvpSentinel739",
        "privateRootMvpSentinel913",
        "privateHomeMvpSentinel",
        "privateCacheMvpSentinel",
        "privateTmpMvpSentinel",
        "registration_descriptor",
        "required_acknowledgments",
        "same-user-unconfined",
        "ambient-unrestricted",
        "provider-context",
        "file_capabilities_absent",
        "birth_nanos",
        "limits_version",
        "ack-ambient-authority",
        "ack-unrestricted-network",
        "ack-provider-output",
        "Stored validated whole-file diff",
    ] {
        assert!(
            !text.contains(private),
            "private review field leaked: {private}"
        );
    }
    assert!(!text.contains(&serde_json::to_string(BEFORE.as_bytes()).unwrap()));
}
pub async fn privacy(store: &Store, agent: &str, requests: &[ProviderRequest]) {
    let requests = serde_json::to_string(requests).unwrap();
    let events = store.events(0, 1000).await.unwrap();
    assert!(events.len() < 1000, "all fixture events inspected");
    let public = json!({"snapshot": store.snapshot(agent).await.unwrap(), "events": events, "effects": store.invocations(agent, 0, 100).await.unwrap()}).to_string();
    private_free(&requests);
    private_free(&public);
    for approval in store.approvals(agent, 0, 100).await.unwrap() {
        let numeric = serde_json::to_string(&approval.request.parameters).unwrap();
        let quoted =
            serde_json::to_string(std::str::from_utf8(&approval.request.parameters).unwrap())
                .unwrap();
        for text in [&requests, &public] {
            assert!(
                !text.contains(&numeric),
                "opaque private request bytes leaked as numeric array"
            );
            assert!(
                !text.contains(&quoted),
                "opaque private request bytes leaked as encoded JSON"
            );
        }
    }
    for query in [
        "privateBeforeMvpSentinel739",
        "privateRootMvpSentinel913",
        "privateHomeMvpSentinel",
        "privateCacheMvpSentinel",
        "privateTmpMvpSentinel",
        "registration_descriptor",
        "required_acknowledgments",
        "same-user-unconfined",
        "ambient-unrestricted",
        "provider-context",
        "file_capabilities_absent",
        "birth_nanos",
        "limits_version",
        "ack-ambient-authority",
        "ack-unrestricted-network",
        "ack-provider-output",
        "Stored validated whole-file diff",
    ] {
        assert!(
            store.search(agent, query, 100).await.unwrap().is_empty(),
            "private FTS: {query}"
        );
    }
}
pub async fn parked(store: &Store, agent: &str, kind: EffectKind) -> ParkedApproval {
    let rows: Vec<_> = store
        .approvals(agent, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|row| row.request.kind == kind)
        .collect();
    assert_eq!(rows.len(), 1);
    let parked = store
        .parked_approval(&rows[0].request.invocation_id)
        .await
        .unwrap();
    assert_eq!(parked.approval.invocation_state, InvocationState::Intent);
    assert_ne!(
        parked.approval.request.invocation_id,
        parked.provider_invocation_id
    );
    assert_ne!(parked.call_id, parked.provider_invocation_id);
    assert_ne!(parked.call_id, parked.approval.request.invocation_id);
    parked
}
pub async fn assert_inert_reopen(
    f: &Fixture,
    expected: &ParkedApproval,
    files: &BTreeMap<String, Vec<u8>>,
) {
    let store = open(&f.db).await;
    let before = json!(
        store
            .local_client()
            .snapshot(&f.agent)
            .await
            .unwrap()
            .snapshot
    );
    assert_eq!(store.recover().await.unwrap(), 0);
    assert_eq!(
        store
            .parked_approval(&expected.approval.request.invocation_id)
            .await
            .unwrap(),
        *expected
    );
    assert_eq!(json!(store.snapshot(&f.agent).await.unwrap()), before);
    assert_eq!(
        store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert_eq!(f.files(), *files);
    assert!(
        !f.temp.path().join("native-executed.json").exists(),
        "proposal/review/reopen must never execute the native test"
    );
}

pub struct Scripted {
    pub plans: Mutex<BTreeMap<String, VecDeque<TurnResult>>>,
    pub requests: Arc<Mutex<Vec<ProviderRequest>>>,
}
#[async_trait]
impl Provider for Scripted {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!("typed offline requests only")
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        assert_eq!(request.selection, selection());
        assert_eq!(request.agent_id, work.agent.id);
        assert_eq!(request.run_id, work.run_id);
        assert!(!request.invocation_id.is_empty());
        let mut requests = self.requests.lock().unwrap();
        assert!(requests.len() < 32);
        requests.push(request);
        Ok(self
            .plans
            .lock()
            .unwrap()
            .get_mut(&work.agent.id)
            .expect("only explicitly planned agents run")
            .pop_front()
            .expect("no echo/unplanned provider turn"))
    }
}
pub fn scripted(
    plans: Vec<(String, Vec<TurnResult>)>,
) -> (Arc<Scripted>, Arc<Mutex<Vec<ProviderRequest>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    (
        Arc::new(Scripted {
            requests: requests.clone(),
            plans: Mutex::new(
                plans
                    .into_iter()
                    .map(|(id, steps)| (id, steps.into()))
                    .collect(),
            ),
        }),
        requests,
    )
}
pub async fn start(f: &Fixture, store: &Store, provider: Arc<dyn Provider>) -> Runtime {
    let prepared = startup::prepare_with_process(
        store,
        Some(&f.scope),
        Some(&f.scope),
        Some((&f.scope, &f.policy)),
        || Ok(provider),
    )
    .await
    .unwrap();
    Runtime::start_with_process_proposals(
        store.clone(),
        prepared.startup.provider,
        config(),
        prepared
            .startup
            .read_host
            .map(|h| h as Arc<dyn demi_core::native::NativeToolHost>),
        prepared
            .startup
            .write_proposal_host
            .map(|h| h as Arc<dyn demi_core::WriteProposalHost>),
        prepared.process_proposal_host.unwrap(),
    )
    .await
    .unwrap()
}
