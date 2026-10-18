//! Explicit, unsandboxed native Process adapter. Eligibility is not consent.
//! Private policy/reviews must never enter provider context, events or logs.
//! Linux only; no ambient executable lookup, shell fallback or inherited environment.
pub mod model;
pub use model::NativeProcessProposalHost;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(all(test, target_os = "linux"))]
mod tests;

use anyhow::{Result, anyhow, ensure};
use demi_core::process::{
    ProcessArguments, ProcessCompletionFailure, ProcessObservation, ProcessStop,
};
use demi_core::{ApprovalRequest, ApprovedProcessHost, EffectKind, ParkedDispatch, Store};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const VERSION: &str = "native-process-v1";
pub const OPERATION: &str = "run_process";
pub const LIMITS_VERSION: &str = "process-limits-v1";
pub const MAX_POLICY_BYTES: usize = 16 * 1024;
pub const REQUIRED_ACKNOWLEDGMENTS: [&str; 3] = [
    "ambient_authority",
    "unrestricted_network",
    "provider_output",
];
/// Required owner warning. These are limitations, not implemented isolation.
pub const AUTHORITY_WARNING: &str = "UNSANDBOXED: same-user filesystem and child-process authority outside cwd; repository/build/test code is executable code. Network and local-service authority is unrestricted. Potentially sensitive output is stored in conversation/search and may reach a separately started provider turn. Processes can escape the process group and outlive cancellation; supervisor crash can leave orphans. Uninterruptible kernel work can block joined cleanup. Cwd, allowlists, offline flags and no_new_privs are not a filesystem/network or credential sandbox.";

/// Immutable owner-selected startup snapshot, never repository-discovered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessPolicyV1 {
    pub version: u32,
    pub executables: Vec<String>,
    pub path: Vec<String>,
    pub home: String,
    pub cargo_home: String,
    pub tmpdir: String,
    pub authority: String,
    pub network: String,
    pub output: String,
}

/// Identity of the same pinned ELF handle used for execution. Not a content hash,
/// dynamic-loader identity, repository snapshot or protection against same-user writes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutableIdentityV1 {
    pub boot: String,
    pub dev_major: u32,
    pub dev_minor: u32,
    pub mount: u64,
    pub inode: u64,
    pub birth_seconds: i64,
    pub birth_nanos: u32,
    pub size: u64,
    pub mtime_seconds: i64,
    pub mtime_nanos: u32,
    pub ctime_seconds: i64,
    pub ctime_nanos: u32,
    pub owner: u32,
    pub group: u32,
    pub mode: u32,
    pub elf: bool,
    pub file_capabilities_absent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessParametersV1 {
    pub policy: ProcessPolicyV1,
    pub registration_root: String,
    pub registration_descriptor: String,
    pub executable_identity: ExecutableIdentityV1,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub timeout_ms: u32,
    pub limits_version: String,
    pub required_acknowledgments: [String; 3],
}

/// Owner-private exact inspection. Never derive a public projection from this type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessReview {
    pub request: ApprovalRequest,
    pub parameters: ProcessParametersV1,
}

fn denied() -> anyhow::Error {
    anyhow!("native process unavailable or denied")
}
fn field(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}
fn absolute(value: &str, max: usize) -> bool {
    value.len() <= max
        && value.starts_with('/')
        && !value.chars().any(char::is_control)
        && !value.contains('\0')
        && (value == "/"
            || !value[1..]
                .split('/')
                .any(|v| v.is_empty() || v == "." || v == ".."))
}
impl ProcessPolicyV1 {
    /// Strict bounded JSON object parser; errors never echo local configuration.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        (|| {
            ensure!(
                bytes.len() <= MAX_POLICY_BYTES
                    && bytes.iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'{'),
                "invalid policy"
            );
            let policy: Self = serde_json::from_slice(bytes)?;
            policy.validate()?;
            Ok(policy)
        })()
        .map_err(|_: anyhow::Error| denied())
    }
    pub fn validate(&self) -> Result<()> {
        let valid = self.version == 1
            && self.authority == "same-user-unconfined"
            && self.network == "ambient-unrestricted"
            && self.output == "provider-context"
            && (1..=8).contains(&self.executables.len())
            && (1..=8).contains(&self.path.len())
            && self.executables.iter().all(|p| absolute(p, 128))
            && self
                .executables
                .iter()
                .enumerate()
                .all(|(i, p)| !self.executables[..i].contains(p))
            && self
                .path
                .iter()
                .all(|p| absolute(p, 1024) && !p.contains(':'))
            && [&self.home, &self.cargo_home, &self.tmpdir]
                .iter()
                .all(|p| absolute(p, 1024));
        ensure!(valid, "native process unavailable or denied");
        Ok(())
    }
}

/// Absolute explicitly selected file only, bounded read on a joined blocking stage.
/// No repository discovery, canonicalize, environment expansion or credential lookup.
pub async fn load_policy(path: &Path) -> Result<ProcessPolicyV1> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        {
            linux::load_policy(&path)
        }
        #[cfg(target_os = "macos")]
        {
            let _ = path;
            Err(denied())
        }
    })
    .await
    .map_err(|_| denied())?
    .map_err(|_| denied())
}

fn environment(policy: &ProcessPolicyV1) -> Vec<(String, String)> {
    [
        ("PATH", policy.path.join(":")),
        ("HOME", policy.home.clone()),
        ("CARGO_HOME", policy.cargo_home.clone()),
        ("TMPDIR", policy.tmpdir.clone()),
        ("LANG", "C".into()),
        ("LC_ALL", "C".into()),
        ("TERM", "dumb".into()),
        ("CARGO_TERM_COLOR", "never".into()),
        ("GIT_TERMINAL_PROMPT", "0".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v))
    .collect()
}
fn validate_arguments(args: &ProcessArguments) -> Result<()> {
    ensure!(
        absolute(&args.executable, 128)
            && field(&args.executable)
            && args.argv.len() <= 32
            && args
                .argv
                .iter()
                .all(|v| v.len() <= 512 && !v.contains('\0'))
            && args.argv.iter().map(String::len).sum::<usize>() <= 1024
            && (1..=300_000).contains(&args.timeout_ms),
        "invalid process arguments"
    );
    Ok(())
}

/// Pure strict inspection: canonical bytes, exact fixed terms and recomputed env.
/// No current filesystem or grant/decision check occurs here.
pub fn inspect(request: &ApprovalRequest) -> Result<ProcessReview> {
    (|| {
        ensure!(
            request.kind == EffectKind::Process
                && request.operation == OPERATION
                && request.version == VERSION
                && field(&request.invocation_id)
                && field(&request.scope)
                && request.parameters.len() <= MAX_POLICY_BYTES
                && request.parameters.first() == Some(&b'{'),
            "invalid process request"
        );
        let params: ProcessParametersV1 = serde_json::from_slice(&request.parameters)?;
        ensure!(
            serde_json::to_vec(&params)? == request.parameters,
            "noncanonical request"
        );
        params.policy.validate()?;
        validate_arguments(&ProcessArguments {
            executable: request.target.clone(),
            argv: params.argv.clone(),
            timeout_ms: params.timeout_ms,
        })?;
        let id = &params.executable_identity;
        ensure!(
            params.policy.executables.contains(&request.target)
                && params.env == environment(&params.policy)
                && params.required_acknowledgments == REQUIRED_ACKNOWLEDGMENTS.map(str::to_owned)
                && params.limits_version == LIMITS_VERSION
                && Path::new(&params.registration_root).is_absolute()
                && !params.registration_descriptor.is_empty()
                && id.boot.len() == 36
                && id
                    .boot
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| if [8, 13, 18, 23].contains(&i) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    })
                && id.mount != 0
                && id.inode != 0
                && id.birth_seconds > 0
                && id.birth_nanos < 1_000_000_000
                && id.mtime_nanos < 1_000_000_000
                && id.ctime_nanos < 1_000_000_000
                && id.size >= 16
                && id.mode & 0o170000 == 0o100000
                && id.mode & 0o6000 == 0
                && id.mode & 0o111 != 0
                && id.elf
                && id.file_capabilities_absent,
            "invalid process parameters"
        );
        Ok(ProcessReview {
            request: request.clone(),
            parameters: params,
        })
    })()
    .map_err(|_: anyhow::Error| denied())
}

/// Joined observation only: no approval, persistence, process or grant mutation.
pub async fn preflight(
    store: &Store,
    scope: &str,
    approval_id: &str,
    args: &ProcessArguments,
    policy: &ProcessPolicyV1,
) -> Result<ApprovalRequest> {
    async {
        ensure!(field(scope) && field(approval_id), "invalid process scope");
        validate_arguments(args)?;
        policy.validate()?;
        let reg = store.registered_workspace(scope).await?;
        let args = args.clone();
        let policy = policy.clone();
        let approval_id = approval_id.to_owned();
        tokio::task::spawn_blocking(move || {
            #[cfg(target_os = "linux")]
            {
                let prepared = linux::prepare(&reg, &policy, &args.executable)?;
                let params = ProcessParametersV1 {
                    env: environment(&policy),
                    policy,
                    registration_root: reg.root,
                    registration_descriptor: reg.descriptor,
                    executable_identity: prepared.identity,
                    argv: args.argv,
                    timeout_ms: args.timeout_ms,
                    limits_version: LIMITS_VERSION.into(),
                    required_acknowledgments: REQUIRED_ACKNOWLEDGMENTS.map(str::to_owned),
                };
                let request = ApprovalRequest {
                    invocation_id: approval_id,
                    kind: EffectKind::Process,
                    operation: OPERATION.into(),
                    target: args.executable,
                    parameters: serde_json::to_vec(&params)?,
                    version: VERSION.into(),
                    scope: reg.scope,
                };
                inspect(&request)?;
                Ok(request)
            }
            #[cfg(target_os = "macos")]
            {
                let _ = (reg, args, policy, approval_id);
                Err(denied())
            }
        })
        .await
        .map_err(|_| denied())?
    }
    .await
    .map_err(|_: anyhow::Error| denied())
}

/// Validate all startup paths and required platform capabilities, without execution.
pub async fn validate_policy(store: &Store, scope: &str, policy: &ProcessPolicyV1) -> Result<()> {
    policy.validate()?;
    preflight(
        store,
        scope,
        "startup-process-check",
        &ProcessArguments {
            executable: policy.executables[0].clone(),
            argv: vec![],
            timeout_ms: 1,
        },
        policy,
    )
    .await
    .map(|_| ())
}

/// Runtime borrows the receipt and owns finalization; this host always joins its
/// blocking worker on Store errors, cancellation and stop. Direct callers must await.
#[derive(Default)]
pub struct ApprovedNativeProcessHost;
#[async_trait::async_trait]
impl ApprovedProcessHost for ApprovedNativeProcessHost {
    async fn execute(
        &self,
        store: &Store,
        dispatch: &ParkedDispatch,
        stop: ProcessStop,
    ) -> Result<ProcessObservation> {
        async {
            ensure!(dispatch.request().kind == EffectKind::Process && store.parked_dispatch_live(dispatch).await?, "process dispatch fenced");
            let review = model::revalidate_parked(store, &dispatch.request().invocation_id).await?;
            ensure!(&review.request == dispatch.request(), "process receipt mismatch");
            #[cfg(target_os = "linux")]
            {
                use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
                let reg = store.registered_workspace(&review.request.scope).await?;
                let copy = review.clone();
                let prepared = tokio::task::spawn_blocking(move || linux::prepare_review(&reg, &copy)).await.map_err(|_| denied())??;
                ensure!(!stop.is_requested() && store.parked_dispatch_live(dispatch).await?, "process dispatch fenced");
                let monitor_stop = Arc::new(AtomicBool::new(false));
                let worker_stop = monitor_stop.clone();
                let worker_token = stop.clone();
                let mut worker = tokio::task::spawn_blocking(move || linux::execute(prepared, &review, || worker_token.is_requested() || worker_stop.load(Ordering::Acquire)));
                let mut monitor_failed = false;
                let result = loop {
                    tokio::select! {
                        result = &mut worker => break result.map_err(|_| denied()).and_then(|v| v),
                        _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {
                            if stop.is_requested() { monitor_stop.store(true, Ordering::Release); }
                            let live = store.parked_dispatch_live(dispatch).await;
                            #[cfg(test)]
                            let live = if tests::inject_monitor_error() { Err(denied()) } else { live };
                            match live {
                                Ok(true) => {},
                                Ok(false) => { monitor_stop.store(true, Ordering::Release); }
                                Err(_) => { monitor_failed = true; monitor_stop.store(true, Ordering::Release); }
                            }
                        }
                    }
                };
                // Runtime owns final fencing. Completely observed late results
                // remain evidence only; no output/pair may cross a durable fence.
                // A monitor error forbids publication, but must not erase known
                // execution after successful cleanup/EOF/reap. The typed fixed
                // error requires runtime fencing before evidence-only completion.
                match result {
                    Ok(observation) if monitor_failed => Err(ProcessCompletionFailure::new(observation)?.into()),
                    result => result,
                }
            }
            #[cfg(target_os = "macos")]
            { let _ = (review, stop); Err(denied()) }
        }.await.map_err(|error: anyhow::Error| match error.downcast::<ProcessCompletionFailure>() {
            Ok(failure) => failure.into(),
            Err(_) => denied(),
        })
    }
}
