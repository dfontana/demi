use super::{App, Focus, ReviewNotes};

impl App {
    pub(super) fn offer_review_notes(&mut self, status: String, notes: ReviewNotes) {
        let key = |id: &String| (notes.workspace.clone(), notes.context.clone(), id.clone());
        let fresh: Vec<_> = notes
            .notes
            .iter()
            .filter(|(id, text)| self.staged_review_notes.get(&key(id)) != Some(text))
            .collect();
        if fresh.is_empty() {
            self.set_status(status);
            return;
        }
        self.sync_editor_agent();
        let detail = if self.selected.as_ref() != Some(&notes.lead)
            || !self.agents.iter().any(|row| {
                row.id == notes.lead
                    && row.workspace_id.as_ref() == Some(&notes.workspace)
                    && row.jj_workspace.is_some()
            }) {
            "selection or workspace changed; notes remain in tuicr"
        } else if self.mutation_pending || !self.editor.text().is_empty() {
            "chat draft retained; new notes remain in tuicr"
        } else {
            let body = fresh
                .iter()
                .map(|(_, text)| text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            self.editor
                .set_text(&format!("{}\n\n{body}", notes.heading));
            self.editor_revision += 1;
            self.focus = Focus::Input;
            self.staged_review_notes
                .extend(fresh.into_iter().map(|(id, text)| (key(id), text.clone())));
            "review notes added to draft; Send to deliver"
        };
        self.set_status(format!("{status}; {detail}"));
    }
}
