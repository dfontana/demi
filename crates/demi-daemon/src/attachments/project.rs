//! A New project draft reserves one otherwise ordinary import-cache slot.
//! It has neither a chat writer nor a registered lead. Only the registry
//! transaction can bind that slot to a lead; a reservation is not authority.

use super::*;
use crate::registry::TxError;
use demi_protocol::project::ProjectCreated;

#[cfg(test)]
mod tests;

const GRACE: Duration = Duration::from_secs(15 * 60);
const EXPIRED: &str = "Project files expired or changed; import the files again";

pub(super) struct ProjectLease {
    draft: AttachmentDraft,
    touched: Instant,
}

impl ProjectLease {
    pub(super) fn new(draft: &AttachmentDraft) -> Self {
        Self {
            draft: draft.clone(),
            touched: Instant::now(),
        }
    }

    fn matches(&self, draft: &AttachmentDraft) -> bool {
        self.draft == *draft && self.touched.elapsed() < GRACE
    }
}

/// Private input to the launch intent, never a second Send capability. The
/// actor checks the original opening receipt and live authority before use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProjectOpeningFiles {
    pub(crate) lead_id: AgentId,
    pub(crate) files: ProjectAttachments,
    selected: Vec<SelectedFile>,
}

fn project_root(d: &Daemon, draft: &AttachmentDraft) -> Result<()> {
    d.require_open()?;
    d.attachments.check_draft(draft)?;
    if draft.authority.is_some()
        || !canonical_id(&draft.id.0)
        || !d
            .reg
            .agent(&draft.id)?
            .is_some_and(|a| a.is_root_director() && a.depth == 0)
    {
        return Err("Project draft director changed or unavailable".into());
    }
    Ok(())
}

type Creation = std::result::Result<(ProjectCreated, bool), TxError>;

impl Hub {
    pub(crate) fn project_begin(
        d: &Daemon,
        p: ProjectAttachmentBeginParams,
    ) -> Result<AttachmentBatch> {
        project_root(d, &p.draft)?;
        let paths = &d.cfg.paths;
        d.attachments
            .with_store(paths, true, |s| {
                s.reap_projects(d);
                project_root(d, &p.draft)?;
                let id = if let Some(id) = s.project_slot(&p.draft) {
                    id.clone()
                } else {
                    let fresh = AgentId(ulid());
                    if s.index.workers.contains_key(&fresh) {
                        return Err("Project cache slot already in use".into());
                    }
                    fresh
                };
                if d.reg.agent_exists(&id)? {
                    return Err(EXPIRED.into());
                }
                s.begin(paths, p.draft, p.files, Target::Project(id))
            })?
            .ok_or_else(|| "Attachment cache unavailable".into())
    }

    /// Renew only already-live reservations; a stale window cannot re-arm an
    /// expired draft, move a slot or prolong the 60-second staging deadline.
    pub(crate) fn retain_projects(
        d: &Daemon,
        drafts: Vec<AttachmentDraft>,
    ) -> Result<Vec<AttachmentDraft>> {
        if drafts.len() > MAX_WORKERS {
            return Err("Too many project drafts".into());
        }
        let mut store = d.attachments.store.lock().unwrap();
        let mut missing = Vec::new();
        for (i, draft) in drafts.iter().enumerate() {
            if drafts[..i].contains(draft) {
                continue;
            }
            if let Some(lease) = store
                .as_mut()
                .and_then(|s| s.projects.values_mut().find(|l| l.matches(draft)))
                && d.reg
                    .agent(&draft.id)?
                    .is_some_and(|a| a.is_root_director() && a.depth == 0)
            {
                lease.touched = Instant::now();
            } else {
                missing.push(draft.clone());
            }
        }
        Ok(missing)
    }

    /// The caller holds director + admission, in that order. Hold the cache
    /// through the registry transaction: Cancel, expiry and a second Start
    /// must observe either a wholly reusable draft or a consumed reservation.
    pub(crate) fn create_project(
        d: &Daemon,
        files: &ProjectAttachments,
        insert: impl FnOnce(ProjectOpeningFiles) -> Creation,
    ) -> Creation {
        let mut store = d.attachments.store.lock().unwrap();
        let s = store.as_mut().ok_or(EXPIRED)?;
        let id = s.project_slot(&files.draft).ok_or(EXPIRED)?.clone();
        s.check_project(d, &files.draft, &id)?;
        if s.index.workers[&id].pending.is_some() {
            return Err("Finish or cancel the current project file copy before starting".into());
        }
        check_references(&files.attachments)?;
        let selected = files
            .attachments
            .iter()
            .map(|reference| {
                s.refs
                    .get(reference)
                    .filter(|c| {
                        c.draft == files.draft
                            && matches!(&c.target, Target::Project(slot) if slot == &id)
                    })
                    .ok_or("Attachment does not belong to this project draft")?
                    .selected()
            })
            .collect::<Result<Vec<_>>>()?;
        // Verify every seal and the complete path before permitting any
        // effect. The actor repeats the same check just before delivery.
        s.render(&d.cfg.paths, &id, "", &selected)?;
        let keep = selected.iter().map(|file| file.batch.clone()).collect();
        let result = insert(ProjectOpeningFiles {
            lead_id: id.clone(),
            files: files.clone(),
            selected,
        });
        let registered = match &result {
            Ok((created, _)) => (created.lead_id == id).then_some(true),
            Err(TxError::Refused(_)) => Some(false),
            Err(TxError::Sql(_)) => d.reg.agent_exists(&id).ok(),
        };
        if registered != Some(false) {
            // An indeterminate commit must not leave a live cancel token or
            // reusable reference. The durable reservation is reconciled later.
            s.projects.remove(&id);
            s.refs.retain(|_, c| c.target.slot(&c.draft) != &id);
            s.unclaimed.retain(|_, owner| owner != &id);
            if registered == Some(true) {
                // A cleanup failure cannot turn a committed Start into a
                // refusal. Retain its charge; the registry protects the slot.
                let _ = s.bind_project(&d.cfg.paths, &id, &keep);
            }
        }
        result
    }

    pub(crate) fn project_prompt(
        d: &Daemon,
        f: &ProjectOpeningFiles,
        text: &str,
    ) -> Result<String> {
        check_references(&f.files.attachments)?;
        if !canonical_id(&f.lead_id.0)
            || !canonical_id(&f.files.draft.id.0)
            || !canonical_id(&f.files.draft.draft_id)
            || !canonical_id(&f.files.draft.cache_generation)
            || f.files.draft.authority.is_some()
            || f.selected
                .iter()
                .map(|s| &s.reference)
                .ne(&f.files.attachments)
        {
            return Err(EXPIRED.into());
        }
        d.attachments
            .with_store(&d.cfg.paths, false, |s| {
                // A persisted, unattempted opening survives daemon restart. Do
                // not require or recreate an in-memory draft for this operation.
                if s.projects.contains_key(&f.lead_id) || !d.reg.agent_exists(&f.lead_id)? {
                    return Err(EXPIRED.into());
                }
                let mut rendered = s.render(&d.cfg.paths, &f.lead_id, text, &f.selected)?;
                if text.trim_start().starts_with(['/', '!']) {
                    rendered.insert_str(0, "Owner message:\n");
                }
                Ok(rendered)
            })?
            .ok_or_else(|| EXPIRED.into())
    }
}

impl Store {
    fn project_slot(&self, draft: &AttachmentDraft) -> Option<&AgentId> {
        self.projects
            .iter()
            .find_map(|(slot, l)| l.matches(draft).then_some(slot))
    }

    pub(super) fn check_project(
        &mut self,
        d: &Daemon,
        draft: &AttachmentDraft,
        id: &AgentId,
    ) -> Result<()> {
        project_root(d, draft)?;
        let lease = self
            .projects
            .get_mut(id)
            .filter(|l| l.matches(draft))
            .ok_or(EXPIRED)?;
        if d.reg.agent_exists(id)? {
            return Err(EXPIRED.into());
        }
        lease.touched = Instant::now();
        Ok(())
    }

    fn bind_project(&mut self, paths: &Paths, id: &AgentId, keep: &HashSet<String>) -> Result<()> {
        let worker = &self.index.workers[id];
        let dir = worker.leaf.open(&self.root(paths)?, &id.0)?;
        // As with chat, a partial selection pins a whole batch. Release any
        // wholly dropped batches with the same witnessed cleanup as Cancel.
        let dropped: Vec<_> = worker
            .committed
            .iter()
            .filter(|(key, batch)| !keep.contains(*key) && clear_batch(&dir, key, batch).is_ok())
            .map(|(key, _)| key.clone())
            .collect();
        self.update(paths, |index| {
            let worker = index.workers.get_mut(id).unwrap();
            worker.project_reservation = false;
            for key in dropped {
                worker.committed.remove(&key);
            }
        })
    }

    pub(super) fn remove_project_drafts(&mut self, d: &Daemon, root: &AgentId) -> Result<()> {
        let slots: Vec<_> = self
            .projects
            .iter()
            .filter(|(_, l)| &l.draft.id == root)
            .map(|(slot, _)| slot.clone())
            .collect();
        for slot in slots {
            if !d.reg.agent_exists(&slot)? {
                self.remove(&d.cfg.paths, &slot)?;
            }
        }
        Ok(())
    }

    pub(super) fn reap_projects(&mut self, d: &Daemon) {
        let expired: Vec<_> = self
            .index
            .workers
            .iter()
            .filter(|(id, worker)| {
                worker.project_reservation
                    && (worker.committed.is_empty() && worker.pending.is_none()
                        || self
                            .projects
                            .get(*id)
                            .is_none_or(|lease| lease.touched.elapsed() >= GRACE))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            // Open may follow a committed transaction whose index update was
            // lost. Only a positive absence proof permits orphan deletion.
            if matches!(d.reg.agent_exists(&id), Ok(false)) {
                let _ = self.remove(&d.cfg.paths, &id);
            }
        }
    }
}
