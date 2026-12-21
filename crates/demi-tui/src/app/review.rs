use demi_protocol::agent::AgentRow;
use demi_protocol::ids::{AgentId, WorkspaceId};

use super::message::Severity;
use super::{App, Focus, HostAction, ReviewNotes, board::safe_inline};

pub(super) fn original_implementation(row: &AgentRow, parent: Option<&AgentRow>) -> bool {
    row.workspace_creator.as_ref() == Some(&row.id)
        && demi_protocol::workspace::is_original_implementation(
            &row.id,
            row.workspace_project_lead.as_ref(),
            parent.filter(|p| p.workspace_id.is_none()).map(|p| &p.id),
            row.project_authority.as_ref(),
        )
}

impl App {
    pub(super) fn review_workspace(&self, id: &AgentId) -> Option<WorkspaceId> {
        let forest = super::tree::row_forest(&self.agents);
        let row = &self.agents[forest.lookup(id).unique()?];
        let parent = row
            .parent_id
            .as_ref()
            .and_then(|id| forest.lookup(id).unique())
            .map(|i| &self.agents[i]);
        let unrooted = row.role == demi_protocol::agent::Role::Worker
            && row.parent_id.is_none()
            && row.depth == 0
            && row.workspace_project_lead.is_none()
            && row.workspace_creator.as_ref() == Some(id);
        (original_implementation(row, parent) || unrooted)
            .then(|| row.workspace_id.clone())
            .flatten()
    }

    /// Build the external-review host action only for the exact original lead
    /// and its own managed workspace. The host revalidates the current JJ range
    /// immediately before it starts the configured tuicr command.
    pub(super) fn open_project_external_review(&mut self, lead: &AgentId) -> Option<HostAction> {
        let Some(workspace) = self.review_workspace(lead) else {
            self.notice(
                Severity::Warning,
                "External review requires the exact original lead and its own managed workspace",
            );
            return None;
        };
        let name = self.agent_label(lead, 12);
        let id = safe_inline(&lead.0);
        let workspace_id = safe_inline(&workspace.0);
        self.notice(
            Severity::Info,
            format!(
                "Review target: {name} ({id}) · workspace {workspace_id}. Demi verifies the current linear JJ range before opening tuicr; review does not land changes or send notes."
            ),
        );
        Some(HostAction::Review(lead.clone(), workspace))
    }

    pub(super) fn offer_review_notes(&mut self, status: String, notes: ReviewNotes) {
        let key = |id: &String| (notes.workspace.clone(), notes.context.clone(), id.clone());
        let fresh: Vec<_> = notes
            .notes
            .iter()
            .filter(|(id, text)| self.staged_review_notes.get(&key(id)) != Some(text))
            .collect();
        let range = notes
            .heading
            .lines()
            .next()
            .filter(|line| !line.is_empty())
            .unwrap_or("Review range verified by Demi");
        let scope = format!(
            "{} ({}) · workspace {} · {}",
            self.agent_label(&notes.lead, 12),
            safe_inline(&notes.lead.0),
            safe_inline(&notes.workspace.0),
            safe_inline(range)
        );
        let returned = match status.as_str() {
            "Review detached; Space p e resumes" => {
                "Viewer remains open; Space p e resumes this review".to_owned()
            }
            "Review viewer ended" => {
                "Viewer ended; Space p e reopens after checking the current range".to_owned()
            }
            _ => safe_inline(&status),
        };
        if fresh.is_empty() {
            self.notice(
                Severity::Info,
                format!("Returned from review · {scope}; {returned}; no new notes to stage"),
            );
            return;
        }
        self.sync_editor_agent();
        let (severity, detail) = if self.selected.as_ref() != Some(&notes.lead)
            || self.bound_topic().is_some()
            || self.review_workspace(&notes.lead).as_ref() != Some(&notes.workspace)
            || !self
                .agents
                .iter()
                .any(|row| row.id == notes.lead && row.jj_workspace.is_some())
        {
            (
                Severity::Warning,
                "Draft unchanged; exact lead/workspace changed; notes remain in tuicr. Select the original target before importing.".to_owned(),
            )
        } else if self.mutation_pending()
            || !self.editor.text().is_empty()
            || self.has_attachment_refs(&notes.lead)
            || self.attachment_check_exists(&notes.lead)
        {
            (
                Severity::Warning,
                "Draft unchanged; saved notes remain in tuicr. Return from this review when the destination draft is empty; Send stays explicit.".to_owned(),
            )
        } else {
            let body = fresh
                .iter()
                .map(|(_, text)| text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            self.dismiss_project_desk();
            self.editor
                .set_text(&format!("{}\n\n{body}", notes.heading));
            self.editor_revision += 1;
            self.focus = Focus::Input;
            self.staged_review_notes
                .extend(fresh.into_iter().map(|(id, text)| (key(id), text.clone())));
            (
                Severity::Info,
                "Saved notes staged in the exact lead’s empty draft; Send to deliver".to_owned(),
            )
        };
        self.notice(
            severity,
            format!("Returned from review · {scope}; {returned}; {detail}"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::row;
    use demi_protocol::agent::Role;
    use demi_protocol::ids::WorkspaceId;
    use std::path::PathBuf;

    fn lead_row() -> demi_protocol::agent::AgentRow {
        let mut row = row("lead");
        row.role = Role::Director;
        row.workspace_id = Some(WorkspaceId::from("workspace-7"));
        row.workspace_project_lead = Some(row.id.clone());
        row.workspace_creator = Some(row.id.clone());
        row.jj_workspace = Some("demi-lead".into());
        row
    }

    fn notes() -> ReviewNotes {
        ReviewNotes {
            lead: AgentId::from("lead"),
            workspace: WorkspaceId::from("workspace-7"),
            context: PathBuf::from("/tmp/tuicr-session.json"),
            heading: "Review feedback from tuicr session opened for JJ trunk..tip\nVerify anchors"
                .into(),
            notes: vec![("comment-1".into(), "Check this change".into())],
        }
    }

    #[test]
    fn review_action_requires_original_creator_lead_and_names_the_verified_scope() {
        let mut app = App {
            agents: vec![lead_row()],
            ..Default::default()
        };
        assert_eq!(
            app.open_project_external_review(&AgentId::from("lead")),
            Some(HostAction::Review(
                AgentId::from("lead"),
                WorkspaceId::from("workspace-7")
            ))
        );
        assert!(app.notice_text().contains("workspace workspace-7"));
        assert!(app.notice_text().contains("current linear JJ range"));

        app.agents[0].workspace_creator = Some("another-agent".into());
        assert!(
            app.open_project_external_review(&AgentId::from("lead"))
                .is_none()
        );
        assert!(
            app.notice_text()
                .contains("exact original lead and its own managed workspace")
        );
    }

    #[test]
    fn occupied_draft_stays_unchanged_and_return_names_exact_review_scope() {
        let mut app = App {
            agents: vec![lead_row()],
            selected: Some("lead".into()),
            editor_agent: Some("lead".into()),
            ..Default::default()
        };
        app.editor.set_text("keep this prompt");
        app.offer_review_notes("Review viewer ended".into(), notes());
        assert_eq!(app.editor.text(), "keep this prompt");
        let notice = app.notice_text();
        for expected in [
            "lead (lead)",
            "workspace workspace-7",
            "JJ trunk..tip",
            "tuicr",
            "Space p e",
            "Send stays explicit",
        ] {
            assert!(notice.contains(expected), "{expected}: {notice}");
        }
    }

    #[test]
    fn file_only_draft_is_not_an_empty_target_for_external_notes() {
        let (mut app, _feed) = crate::app::test_support::connected_app();
        let mut lead = lead_row();
        lead.role = Role::Worker;
        lead.attachment_writer = Some(1);
        app.agents = vec![lead];
        app.selected = Some("lead".into());
        app.sync_editor_agent();
        app.focus = Focus::Input;
        app.apply_attachment_generation(Some("cache".into()));
        let target = app.attachment_import_target().unwrap();
        assert!(app.append_attachment_refs(
            &target,
            vec![demi_protocol::attachment::AttachmentRef {
                id: "file-id".into(),
                name: "file.png".into(),
                bytes: 10,
            }]
        ));
        app.offer_review_notes("Review viewer ended".into(), notes());
        assert!(app.editor.text().is_empty());
        assert_eq!(app.current_attachment_refs().len(), 1);
        assert!(app.notice_text().contains("notes remain in tuicr"));
    }

    #[test]
    fn empty_draft_imports_notes_once_only_for_the_same_context() {
        let mut app = App {
            agents: vec![lead_row()],
            selected: Some("lead".into()),
            editor_agent: Some("lead".into()),
            ..Default::default()
        };
        let review = notes();
        app.offer_review_notes("Review viewer ended".into(), review);
        let staged = app.editor.text().to_owned();
        assert!(staged.contains("JJ trunk..tip"));
        assert!(staged.contains("Check this change"));
        assert_eq!(app.focus, Focus::Input);

        app.offer_review_notes("Review viewer ended".into(), notes());
        assert_eq!(app.editor.text(), staged);
        assert!(app.notice_text().contains("no new notes to stage"));
    }

    #[test]
    fn changed_recipient_or_workspace_never_receives_saved_notes() {
        let mut app = App {
            agents: vec![lead_row()],
            selected: Some("another-agent".into()),
            editor_agent: Some("another-agent".into()),
            ..Default::default()
        };
        app.offer_review_notes("Review viewer ended".into(), notes());
        assert!(app.editor.text().is_empty());
        assert!(app.notice_text().contains("exact lead/workspace changed"));
        assert!(app.notice_text().contains("notes remain in tuicr"));
    }
}
