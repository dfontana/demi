use super::Actor;
use crate::util::Result;
use demi_protocol::agent::RunStatus;

/// How Demi's stale-workspace note, prepended to a prompt, begins.
pub(super) const STALE_NOTE_PREFIX: &str = "[Demi] Your workspace was stale";

impl Actor {
    /// Prepends Demi's stale-update note to a prompt that starts a turn.
    /// Slash commands keep their text; the note waits for a plain prompt.
    /// Only a prompt that starts a turn carries it: a steer or follow-up
    /// into a running turn leaves it held.
    pub(super) fn with_stale_note(&mut self, text: String) -> String {
        let fresh_launch =
            self.status == RunStatus::Starting && self.codec.as_ref().is_none_or(|c| !c.is_busy());
        if text.trim_start().starts_with('/') || !(self.ready_for_new_turn() || fresh_launch) {
            return text;
        }
        match self.stale_note.take() {
            Some(note) => format!("{note}\n\n{text}"),
            None => text,
        }
    }

    /// Before a new turn (M3-02): if the agent's own Demi workspace is stale
    /// because its commit was rewritten elsewhere, run `jj workspace
    /// update-stale` there. Only for the creator of a Demi-owned workspace
    /// no other agent uses; never mid-turn. A failed
    /// update refuses the turn.
    pub(super) async fn refresh_stale_workspace(&mut self) -> Result<()> {
        let rec = self.record()?;
        let Some(workspace_guard) = self.d.lock_launch_workspace(&rec).await? else {
            return Ok(());
        };
        let workspace_id = rec
            .workspace_id
            .ok_or("missing managed workspace membership")?;
        let ws = self
            .d
            .reg
            .workspace(&workspace_id)?
            .ok_or("workspace metadata missing")?;
        if !ws.owned
            || ws.creator_id.as_ref() != Some(&self.id)
            || !self
                .d
                .workspace_users(&ws, Some(&self.id), false)?
                .is_empty()
        {
            return Ok(());
        }
        let notice_cleared = self.d.reg.set_workspace_notice(&workspace_id, None);
        let path = ws.path.clone();
        let stale = self
            .jj(move |jj| jj.stale_since(&path))
            .await?
            .map_err(|e| format!("workspace {}: {e}", ws.jj_name))?;
        let Some(stale_op) = stale else {
            if self.d.reg.set_workspace_stale(&workspace_id, false) | notice_cleared {
                self.d.publish_row(&self.id);
            }
            return Ok(());
        };
        self.d.mark_workspace_stale(&workspace_id);
        let (path, name) = (ws.path.clone(), ws.jj_name.clone());
        let kept = self
            .jj(move |jj| jj.update_stale(&path, &name, &stale_op))
            .await?
            .map_err(|e| {
                format!(
                    "workspace {} is stale (its commit was rewritten outside it) and `jj workspace update-stale` failed, so the turn was not started: {e}",
                    ws.jj_name
                )
            })?;
        drop(workspace_guard);
        self.d.reg.set_workspace_stale(&workspace_id, false);
        if let Some(kept) = kept {
            let files = kept.files.join(", ");
            let restore = crate::workspace::restore_command(&kept);
            eprintln!(
                "demid: {}: updated stale workspace {}; unsaved edits kept in {} ({files})",
                self.id, ws.jj_name, kept.commit
            );
            self.d.reg.set_workspace_notice(
                &workspace_id,
                Some(format!(
                    "unsaved edits kept in commit {} ({files}): the workspace was stale and has been updated; the agent was asked to run `{restore}` (whole files: check any you already landed) and then `jj abandon {}`",
                    kept.commit, kept.commit
                )),
            );
            self.stale_note = Some(format!(
                "{STALE_NOTE_PREFIX} (its commit was rewritten outside this workspace) and has been updated. Edits you made that weren't recorded yet ({files}) were saved in commit {}. Before continuing, bring back exactly those files with `{restore}`. It restores whole files: if one of them was already taken from your workspace (it may be in your parent commits now) or you changed it again since, check the result with `jj diff` and merge by hand. Then run `jj abandon {}` so the saved commit doesn't linger.",
                kept.commit, kept.commit
            ));
        }
        self.snapshot_diffstat().await;
        self.d.publish_row(&self.id);
        Ok(())
    }

    /// Snapshot the settled working copy and persist the tree's diffstat.
    pub(super) async fn snapshot_diffstat(&mut self) {
        let Ok(rec) = self.record() else {
            return;
        };
        let Some(workspace_id) = rec.workspace_id.as_ref() else {
            return;
        };
        let _workspace_guard = match self.d.lock_launch_workspace(&rec).await {
            Ok(Some(guard)) => guard,
            Ok(None) => return,
            Err(e) => {
                eprintln!("demid: {}: workspace diffstat refused: {e}", self.id);
                return;
            }
        };
        let Ok(Some(workspace)) = self.d.reg.workspace(workspace_id) else {
            return;
        };
        let Some(base_commit) = workspace.base_commit else {
            return;
        };
        let (jj, path) = (self.d.cfg.jj.clone(), workspace.path);
        let stat = tokio::task::spawn_blocking(move || jj.diffstat(&path, &base_commit)).await;
        match stat {
            Ok(Ok(stat)) => {
                self.d.reg.set_workspace_stale(workspace_id, false);
                if let Err(e) = self.d.reg.set_workspace_diffstat(workspace_id, &stat) {
                    eprintln!("demid: {}: workspace diffstat: {e}", self.id);
                } else {
                    self.d.publish_row(&self.id);
                }
            }
            Ok(Err(e)) if e.is_stale() => self.d.mark_workspace_stale(workspace_id),
            Ok(Err(e)) => eprintln!("demid: {}: workspace diffstat: {e}", self.id),
            Err(e) => eprintln!("demid: {}: workspace diffstat task: {e}", self.id),
        }
    }
}
