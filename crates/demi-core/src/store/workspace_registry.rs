//! Durable, host-neutral registration descriptors. Only the workspace adapter may interpret
//! a descriptor; this trusted Store API does not authenticate arbitrary local Rust callers.
use std::path::Path;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use tokio_rusqlite::rusqlite::{OptionalExtension, params};
use uuid::Uuid;

use super::{Store, bounded, native};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRegistration {
    pub scope: String,
    pub root: String,
    /// Versioned, non-secret host-specific root identity and policy descriptor.
    pub descriptor: String,
}

impl Store {
    /// Trusted adapter only. Always issues a fresh opaque scope: even if the path was
    /// previously registered, its old grants never transfer to a replacement/policy edit.
    pub async fn register_workspace(
        &self,
        root: &str,
        descriptor: &str,
    ) -> Result<WorkspaceRegistration> {
        bounded(root, 4096, "workspace root")?;
        ensure!(
            Path::new(root).is_absolute(),
            "workspace root must be absolute"
        );
        bounded(descriptor, 8192, "workspace descriptor")?;
        let registration = WorkspaceRegistration {
            scope: format!("ws-{}", Uuid::new_v4()),
            root: root.to_owned(),
            descriptor: descriptor.to_owned(),
        };
        let row = registration.clone();
        self.db
            .call_raw(move |db| -> Result<()> {
                db.execute(
                    "INSERT INTO workspace_registrations(scope,root,descriptor) VALUES (?1,?2,?3)",
                    params![row.scope, row.root, row.descriptor],
                )?;
                Ok(())
            })
            .await??;
        Ok(registration)
    }

    pub async fn registered_workspaces(&self) -> Result<Vec<WorkspaceRegistration>> {
        self.db
            .call_raw(|db| -> Result<Vec<_>> {
                let mut stmt = db.prepare(
                    "SELECT scope,root,descriptor FROM workspace_registrations ORDER BY scope",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok(WorkspaceRegistration {
                        scope: r.get(0)?,
                        root: r.get(1)?,
                        descriptor: r.get(2)?,
                    })
                })?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await?
    }

    pub async fn registered_workspace(&self, scope: &str) -> Result<WorkspaceRegistration> {
        bounded(scope, 128, "workspace scope")?;
        let scope = scope.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                db.query_row(
                    "SELECT scope,root,descriptor FROM workspace_registrations WHERE scope=?1",
                    [&scope],
                    |r| {
                        Ok(WorkspaceRegistration {
                            scope: r.get(0)?,
                            root: r.get(1)?,
                            descriptor: r.get(2)?,
                        })
                    },
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("unknown workspace registration"))
            })
            .await?
    }

    /// Checked owner grant: the adapter must first reconstruct a pinned capability and
    /// supply its verified descriptor. The comparison and epoch update are one transaction.
    /// Legacy set_workspace_grant remains a trusted, unchecked library API.
    pub async fn grant_registered_workspace(
        &self,
        agent: &str,
        scope: &str,
        verified_descriptor: &str,
    ) -> Result<()> {
        bounded(agent, 128, "agent id")?;
        bounded(scope, 128, "workspace scope")?;
        bounded(verified_descriptor, 8192, "workspace descriptor")?;
        let (agent, scope, descriptor) = (
            agent.to_owned(),
            scope.to_owned(),
            verified_descriptor.to_owned(),
        );
        self.db
            .call_raw(move |db| -> Result<()> {
                let tx = db.transaction()?;
                let saved: Option<String> = tx
                    .query_row(
                        "SELECT descriptor FROM workspace_registrations WHERE scope=?1",
                        [&scope],
                        |r| r.get(0),
                    )
                    .optional()?;
                ensure!(
                    saved.as_deref() == Some(descriptor.as_str()),
                    "workspace registration unavailable or incompatible"
                );
                native::set_grant(&tx, &agent, Some(&scope))?;
                tx.commit()?;
                Ok(())
            })
            .await?
    }

    /// Revocation uses the same epoch fence as the legacy trusted grant API.
    pub async fn revoke_registered_workspace(&self, agent: &str) -> Result<()> {
        self.set_workspace_grant(agent, None).await
    }
}
