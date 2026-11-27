use super::Actor;
use crate::util::Result;

impl Actor {
    /// Check only a sole creator's verified workspace, between turns.
    pub(super) async fn check_workspace_fresh(&mut self) -> Result<()> {
        let rec = self.record()?;
        let Some((ws, _guard)) = self.d.lock_launch_workspace(&rec).await? else {
            return Ok(());
        };
        if !ws.owned
            || ws.creator_id.as_ref() != Some(&self.id)
            || !self
                .d
                .workspace_users(&ws, Some(&self.id), false)?
                .is_empty()
        {
            return Ok(());
        }
        let (jj, path) = (self.d.cfg.jj.clone(), ws.path);
        let result = tokio::task::spawn_blocking(move || jj.snapshot(&path))
            .await
            .map_err(crate::util::ctx("jj snapshot task"))?;
        self.d.workspace_result(&ws.id, result)
    }

    pub(super) async fn snapshot_diffstat(&mut self) {
        let Ok(rec) = self.record() else { return };
        if rec.workspace_id.is_some()
            && let Err(error) = self.d.workspace_diff(&rec).await
        {
            eprintln!("demid: {}: workspace diffstat: {error}", self.id);
        }
    }
}
