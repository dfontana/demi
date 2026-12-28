//! Artifact transport and lifecycle glue; the registry remains authoritative.

use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddrV4;
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex};

use demi_protocol::artifact::{
    ArtifactListResult, ArtifactPublication, ArtifactPublishParams, ArtifactPublishResult,
    ArtifactReceipt, ArtifactRevisionParams, ArtifactRevisionResult, ArtifactStatus,
    ArtifactUnpublishParams, ArtifactUnpublishResult,
};
use demi_protocol::ids::AgentId;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::daemon::{Config, Daemon};
use crate::registry::Registry;
use crate::util::Result;

mod address;
mod http;
mod preview;
mod rounds;
mod store;

const UNAVAILABLE: &str = "artifact viewer unavailable; check the daemon log for store, host or port problems, then restart demid";

#[derive(Clone)]
struct Endpoint {
    bind: SocketAddrV4,
    authority: String,
}

impl Endpoint {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.authority)
    }
}

pub(crate) struct Artifacts {
    store: Option<store::Store>,
    status: ArtifactStatus,
    endpoint: Option<Endpoint>,
    // Taken on blocking threads only, around commits and actual agent removal,
    // not around filesystem reads or rendering.
    mutation: Mutex<()>,
    imports: Arc<Semaphore>,
    rounds: rounds::Rounds,
}

impl Default for Artifacts {
    fn default() -> Self {
        Self {
            store: None,
            status: ArtifactStatus::Off,
            endpoint: None,
            mutation: Mutex::default(),
            imports: Arc::new(Semaphore::new(2)),
            rounds: rounds::Rounds::default(),
        }
    }
}

impl Artifacts {
    #[cfg(test)]
    pub(crate) fn test_with_store(root: &std::path::Path, status: ArtifactStatus) -> Self {
        Self {
            store: Some(store::Store::open(root).unwrap()),
            status,
            endpoint: (status == ArtifactStatus::Ready).then(|| Endpoint {
                bind: "127.0.0.1:0".parse().unwrap(),
                authority: "127.0.0.1:5150".into(),
            }),
            ..Self::default()
        }
    }

    pub(crate) async fn open(cfg: &Config, reg: &Registry) -> (Self, Option<TcpListener>) {
        let mut this = Self::default();
        let root = cfg.paths.data.join("artifacts/v1");
        if cfg.artifacts.is_none()
            && std::fs::symlink_metadata(root.join("artifacts.sqlite"))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return (this, None);
        }
        if cfg.artifacts.is_some() {
            this.status = ArtifactStatus::Unavailable;
        }
        // Never interpret a failed registry read as an empty live set.
        let live = reg
            .agents()
            .map(|agents| agents.into_iter().map(|a| a.id).collect::<HashSet<_>>());
        let data = cfg.paths.data.clone();
        this.store = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let live = live.map_err(anyhow::Error::msg)?;
            std::fs::create_dir_all(&data)?;
            let meta = std::fs::symlink_metadata(&data)?;
            anyhow::ensure!(
                meta.is_dir()
                    && meta.uid() == nix::unistd::getuid().as_raw()
                    && meta.mode() & 0o022 == 0,
                "data directory not private to owner"
            );
            crate::paths::private_dir(&data.join("artifacts")).map_err(anyhow::Error::msg)?;
            let store = store::Store::open(&root)?;
            let deferred = store.reconcile(&live)?;
            if deferred != 0 {
                eprintln!("demid: artifact cleanup deferred for {deferred} staging directories; will retry at restart");
            }
            Ok(store)
        })
        .await
        .ok()
        .and_then(std::result::Result::ok);
        if this.store.is_none() {
            this.status = ArtifactStatus::Unavailable;
            eprintln!(
                "demid: artifact store unavailable; check its directory permissions and restart"
            );
            return (this, None);
        }
        let Some(config) = &cfg.artifacts else {
            return (this, None);
        };
        let endpoint = match Endpoint::resolve(config).await {
            Ok(endpoint) => endpoint,
            Err(error) => {
                eprintln!("demid: artifact viewer unavailable: {error}");
                return (this, None);
            }
        };
        match TcpListener::bind(endpoint.bind).await {
            Ok(listener) => {
                this.endpoint = Some(endpoint);
                this.status = ArtifactStatus::Ready;
                (this, Some(listener))
            }
            Err(e) => {
                eprintln!(
                    "demid: artifact viewer could not bind {}: {}",
                    endpoint.bind,
                    e.kind()
                );
                (this, None)
            }
        }
    }

    pub(crate) async fn serve(d: Arc<Daemon>, listener: TcpListener) {
        let db = d.artifacts.store.clone().expect("ready artifact store");
        let endpoint = d
            .artifacts
            .endpoint
            .clone()
            .expect("ready artifact endpoint");
        let weak = Arc::downgrade(&d);
        let recipient = weak.clone();
        let shutdown = d.shutdown_signal();
        drop(d);
        http::serve(
            listener,
            endpoint,
            db,
            shutdown,
            recipient,
            move |creator| {
                // An orphan is never readable, even if post-delete cleanup failed.
                weak.upgrade()
                    .is_some_and(|d| d.reg.agent_exists(creator).unwrap_or(false))
            },
        )
        .await;
    }

    // Launch and attach run inside the agent actor, as does removal.
    pub(crate) async fn stage_env(&self, creator: &AgentId, env: &mut BTreeMap<String, String>) {
        let Some(db) = self.store.clone().filter(|_| self.endpoint.is_some()) else {
            return;
        };
        let creator = creator.clone();
        match tokio::task::spawn_blocking(move || db.ensure_stage(&creator)).await {
            Ok(Ok(path)) => {
                env.insert(
                    demi_protocol::env::ARTIFACT_STAGE.into(),
                    path.to_string_lossy().into_owned(),
                );
            }
            _ => eprintln!("demid: artifact stage unavailable for a launch"),
        }
    }

    fn review_url(&self, id: &str) -> Option<String> {
        self.endpoint
            .as_ref()
            .map(|ep| ep.url(&format!("/r/{id}/")))
    }

    fn receipt(
        &self,
        row: store::Item,
        publication: Option<ArtifactPublication>,
    ) -> ArtifactReceipt {
        ArtifactReceipt {
            url: self.review_url(&row.id),
            creator: row.creator,
            key: row.key,
            title: row.title,
            entry: row.entry,
            updated_at_ms: row.updated_at_ms,
            publication,
        }
    }

    pub(crate) fn observe_review(
        &self,
        creator: &AgentId,
        pending: &mut std::collections::HashMap<String, ArtifactPublication>,
        witness: demi_adapters::driver::ReviewWitness,
    ) {
        self.rounds.observe(creator, pending, witness);
    }

    /// Owner-only action, under socket admission. The request follows the
    /// same writer gates as viewer feedback; no switch of project handling.
    pub(crate) async fn request_revision(
        d: Arc<Daemon>,
        p: ArtifactRevisionParams,
    ) -> Result<ArtifactRevisionResult> {
        use ArtifactRevisionResult::*;
        if p.request.trim().is_empty() || p.request.chars().count() > 4096 {
            return Err("Enter a revision request of up to 4096 characters".into());
        }
        let a = &d.artifacts;
        let Some(db) = a
            .store
            .clone()
            .filter(|_| a.status == ArtifactStatus::Ready)
        else {
            return Ok(Unavailable);
        };
        let target = p.target;
        let check = d.clone();
        let target = tokio::task::spawn_blocking(move || {
            let _gate = check.artifacts.mutation.lock().unwrap();
            if check.closing() {
                return None;
            }
            db.current_target(&check.reg, &target)
                .ok()
                .map(|current| current.then_some(target))
        })
        .await
        .ok()
        .flatten();
        let Some(target) = target else {
            return Ok(Unavailable);
        };
        let Some(target) = target else {
            return Ok(Stale);
        };
        let text = format!(
            "Revision requested for {}, edition {}.\n{}",
            target.key, target.publication.edition, p.request
        );
        Ok(
            match crate::server::deliver_review(
                &d,
                &target.creator,
                text,
                Some(target.publication),
                Some(p.conversation_generation),
            )
            .await
            {
                "accepted" => Accepted,
                "held" => Held,
                _ => Unconfirmed,
            },
        )
    }

    pub(crate) async fn publish(
        d: Arc<Daemon>,
        creator: AgentId,
        p: ArtifactPublishParams,
    ) -> Result<ArtifactPublishResult> {
        let a = &d.artifacts;
        let Some(db) = a.store.clone().filter(|_| a.endpoint.is_some()) else {
            return Err(if a.status == ArtifactStatus::Off {
                "artifact hosting is off; configure [artifacts].port and restart demid"
            } else {
                UNAVAILABLE
            }
            .into());
        };
        // The permit stays with the blocking operation even on disconnect.
        let permit = a
            .imports
            .clone()
            .try_acquire_owned()
            .map_err(|_| "artifact import busy; retry after another import finishes")?;
        if let Some(execution) = p.execution.as_deref() {
            a.rounds.rendezvous(&creator, execution).await;
        }
        tokio::task::spawn_blocking({
            let d = d.clone();
            move || -> Result<_> {
                let _permit = permit;
                let mut input = db
                    .read_stage(&creator, &p.key, &p.entry, &p.files)
                    .map_err(|e| e.to_string())?;
                // A manifest selects paths, not a rendering order. Generated
                // diagram ordinals and their budget must be stable as well.
                input.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                let bundle = preview::prepare(&p.entry, input).map_err(|e| e.to_string())?;
                let warnings = bundle.warnings.clone();
                let (row, change) = {
                    let _gate = d.artifacts.mutation.lock().unwrap();
                    d.require_open()?;
                    d.reg.require_agent(&creator)?;
                    let intent = d.artifacts.rounds.intent(&creator, p.execution.as_deref());
                    db.publish(&creator, &p.key, &p.title, bundle, intent)
                        .map_err(|e| e.to_string())?
                };
                let receipt = d.artifacts.receipt(row, None);
                // Notify only after the store commits, even if the bridge
                // disconnects before reading its receipt. Never wait for ntfy.
                let unchanged = change == store::PublishChange::Unchanged;
                if !unchanged && let Some(url) = &receipt.url {
                    d.push.artifact_published(&d, url);
                }
                Ok(ArtifactPublishResult {
                    receipt,
                    created: change == store::PublishChange::Created,
                    unchanged,
                    warnings,
                })
            }
        })
        .await
        .map_err(|_| "artifact import did not finish")?
    }

    pub(crate) async fn list(
        d: Arc<Daemon>,
        creator: Option<AgentId>,
        owner: bool,
        owner_tui: bool,
    ) -> Result<ArtifactListResult> {
        tokio::task::spawn_blocking(move || {
            let a = &d.artifacts;
            let mut result = ArtifactListResult {
                status: a.status,
                catalog_url: None,
                receipts: Vec::new(),
            };
            if let Some(db) = &a.store {
                let rows = if owner_tui && a.status == ArtifactStatus::Ready {
                    db.list_publications(creator.as_ref())
                } else {
                    db.list(creator.as_ref())
                        .map(|rows| rows.into_iter().map(|row| (row, None)).collect())
                }
                .map_err(|_| "artifact list unavailable")?;
                result.receipts = rows
                    .into_iter()
                    .filter(|(row, _)| d.reg.agent_exists(&row.creator).unwrap_or(false))
                    .map(|(row, publication)| a.receipt(row, publication))
                    .collect();
                if owner {
                    result.catalog_url = a
                        .endpoint
                        .as_ref()
                        .map(|ep| ep.url(&format!("/i/{}/", db.catalog_key())));
                }
            }
            Ok(result)
        })
        .await
        .map_err(|_| "artifact list unavailable".to_string())?
    }

    pub(crate) async fn remove_key(d: Arc<Daemon>, creator: AgentId, key: String) -> Result<bool> {
        tokio::task::spawn_blocking(move || {
            let a = &d.artifacts;
            let _gate = a.mutation.lock().unwrap();
            d.require_open()?;
            d.reg.require_agent(&creator)?;
            let Some(db) = &a.store else {
                return if a.status == ArtifactStatus::Off {
                    Ok(false)
                } else {
                    Err(UNAVAILABLE.into())
                };
            };
            db.remove(&creator, &key).map_err(|e| e.to_string())
        })
        .await
        .map_err(|_| "artifact removal did not finish".to_string())?
    }

    pub(crate) async fn unpublish(
        d: Arc<Daemon>,
        p: ArtifactUnpublishParams,
    ) -> Result<ArtifactUnpublishResult> {
        const UNCONFIRMED: &str = "artifact unpublish did not confirm its outcome";
        tokio::task::spawn_blocking(move || {
            let a = &d.artifacts;
            let _gate = a.mutation.lock().unwrap();
            let Some(db) = a
                .store
                .as_ref()
                .filter(|_| a.status == ArtifactStatus::Ready)
            else {
                return Ok(ArtifactUnpublishResult::Unavailable);
            };
            if d.closing() {
                return Ok(ArtifactUnpublishResult::Unavailable);
            }
            db.unpublish(&d.reg, &p).map_err(|_| UNCONFIRMED.to_owned())
        })
        .await
        .map_err(|_| UNCONFIRMED.to_owned())?
    }

    pub(crate) async fn delete_creator(d: Arc<Daemon>, creator: AgentId) -> Result<()> {
        tokio::task::spawn_blocking(move || {
            // Keep deletion indivisible with publish's liveness check + upsert.
            // Reclaim owned bytes after the row is gone.
            {
                let _gate = d.artifacts.mutation.lock().unwrap();
                d.reg.remove_agent(&creator)?;
            }
            if let Some(db) = &d.artifacts.store
                && !matches!(db.reap(&creator), Ok(store::StageCleanup::Complete))
            {
                eprintln!(
                    "demid: agent removed; artifact cleanup incomplete, will retry at restart"
                );
            }
            Ok(())
        })
        .await
        .map_err(|_| "agent removal did not finish".to_string())?
    }
}
