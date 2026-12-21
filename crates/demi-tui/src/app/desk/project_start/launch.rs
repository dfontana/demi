//! Unsent choices are project-draft state, not live session controls.
use std::sync::OnceLock;

use demi_protocol::control::{AgentCommand, CommandAction, CommandSource};
use demi_protocol::project::{
    ProjectLaunchOptions, ProjectLaunchOptionsParams, valid_project_model,
};

use super::*;
use crate::app::{
    Picker, PickerOption, PickerTarget,
    text::{ComposerText, classify_input},
};

const READING_HINTS: &str = "Reading launch hints · choose again once ready";

#[derive(Default)]
pub(super) struct OptionsRead {
    supported: bool,
    requested: bool,
    result: Option<Result<ProjectLaunchOptions, String>>,
}

impl OptionsRead {
    pub(super) fn clear(&mut self) {
        self.requested = false;
        self.result = None;
    }
}

/// Reserve leading command-shaped tokens, including unknown commands. A
/// slash-delimited absolute path is still a literal first prompt.
pub(in crate::app) fn project_draft_slash(text: &str) -> Option<(&str, &str)> {
    match classify_input(text) {
        ComposerText::Slash(name, arguments)
            if !demi_protocol::project::project_path_token(name) =>
        {
            Some((name, arguments))
        }
        _ => None,
    }
}

impl App {
    pub(in crate::app) fn set_project_launch_options_available(&mut self, available: bool) {
        let read = &mut self.desk.lightweight.launch_options;
        if read.supported != available {
            read.clear();
            read.supported = available;
        }
    }

    pub(super) fn project_launch_options_supported(&self) -> bool {
        self.desk.lightweight.launch_options.supported
    }

    pub(in crate::app) fn project_launch_disconnected(&mut self) {
        self.desk.lightweight.launch_options.clear();
        if self
            .popup
            .picker
            .as_ref()
            .is_some_and(|picker| matches!(picker.target, PickerTarget::NewProject { .. }))
        {
            self.dismiss_pickers();
        }
    }

    pub(in crate::app) fn project_launch_controls_available(&self) -> bool {
        self.project_launch_metadata_available()
            || (self.project_draft_editor().is_some()
                && self
                    .project_prompt_root()
                    .and_then(|root| self.desk.lightweight.drafts.get(root))
                    .is_some_and(|draft| !draft.launch.inherits()))
    }

    fn project_launch_metadata_available(&self) -> bool {
        self.project_draft_editor().is_some()
            && self.project_launch_options_supported()
            && self
                .project_prompt_root()
                .is_some_and(|root| self.project_start_online(root))
    }

    pub(in crate::app) fn project_launch_options_work(&mut self) -> Option<Work> {
        if !self.project_launch_metadata_available()
            || self.desk.lightweight.launch_options.requested
        {
            return None;
        }
        let director_id = self.project_prompt_root()?.clone();
        self.desk.lightweight.launch_options.requested = true;
        Some(Work::DeskRead(DeskRead::ProjectLaunchOptions {
            params: ProjectLaunchOptionsParams { director_id },
            visit: self.desk.lightweight.visit,
        }))
    }

    pub(in crate::app::desk) fn project_launch_options_done(
        &mut self,
        params: ProjectLaunchOptionsParams,
        visit: u64,
        reply: Result<DeskReadResult, String>,
    ) {
        if self.project_prompt_root() == Some(&params.director_id)
            && self.desk.lightweight.visit == visit
            && self.project_launch_metadata_available()
        {
            let result = reply.and_then(|reply| match reply {
                DeskReadResult::ProjectLaunchOptions(options) => Ok(options),
                _ => Err("Unexpected launch options response".into()),
            });
            let ready = result.is_ok();
            self.desk.lightweight.launch_options.result = Some(result);
            if let Some(draft) = self.desk.lightweight.drafts.get_mut(&params.director_id)
                && draft
                    .feedback
                    .as_ref()
                    .is_some_and(|(_, text)| text == READING_HINTS)
            {
                draft.feedback = Some(if ready {
                    (
                        Severity::Info,
                        "Launch hints ready · choose Model or Thinking".into(),
                    )
                } else {
                    (
                        Severity::Warning,
                        "Launch hints unavailable · choose again to check".into(),
                    )
                });
            }
            self.dirty = true;
        }
    }

    pub(in crate::app) fn project_draft_commands(&self) -> &'static [AgentCommand] {
        // Local UX descriptions only. Nothing here advertises a live Pi
        // catalogue or uses the selected director's command registry.
        static COMMANDS: OnceLock<Vec<AgentCommand>> = OnceLock::new();
        COMMANDS.get_or_init(|| {
            [
                (
                    "model",
                    "Choose a project launch model",
                    CommandAction::Model,
                ),
                (
                    "thinking",
                    "Choose project launch thinking",
                    CommandAction::Thinking,
                ),
                (
                    "repo",
                    "Choose the source repository for this new project",
                    CommandAction::AttachOnly,
                ),
                ("help", "Show draft keys", CommandAction::AttachOnly),
                ("compact", "Needs a live session", CommandAction::AttachOnly),
                (
                    "settings",
                    "Needs an interactive session",
                    CommandAction::AttachOnly,
                ),
            ]
            .into_iter()
            .map(|(name, description, action)| AgentCommand {
                name: name.into(),
                description: Some(description.into()),
                source: CommandSource::Builtin,
                action,
            })
            .collect()
        })
    }

    pub(in crate::app) fn run_project_slash(&mut self, text: &str) -> bool {
        let Some((name, arguments)) = project_draft_slash(text) else {
            return false;
        };
        match name {
            "model" | "thinking" if arguments.trim() == "inherit" => {
                // It must be possible to deliberately clear a retained
                // override even if a reconnect no longer supports choices.
                if let Some(root) = self.project_prompt_root().cloned()
                    && let Some(draft) = self.desk.lightweight.drafts.get_mut(&root)
                    && draft.attempt.is_none()
                {
                    if name == "model" {
                        draft.launch.model = None;
                    } else {
                        draft.launch.thinking = None;
                    }
                    self.project_draft_edit(|editor| {
                        editor.replace(0, editor.text().chars().count(), "", 0)
                    });
                    self.project_draft_feedback(
                        Severity::Info,
                        "Inherit saved locally · nothing sent",
                    );
                }
            }
            "model" => self.open_project_launch_picker(PickerKind::Model, true, arguments),
            "thinking" => self.open_project_launch_picker(PickerKind::Thinking, true, arguments),
            // The slash classifier removes leading separators from arguments.
            // Check the original text before any repository action, including
            // a multiline command that would otherwise become `/repo clear`.
            "repo" if text.chars().any(crate::literal::inline_control) => {
                self.project_draft_feedback(
                    Severity::Warning,
                    format!(
                        "Repository path unavailable · {REPOSITORY_PATH_LINE_ERROR} · draft kept"
                    ),
                );
            }
            "repo" if arguments.trim() == "clear" => {
                self.clear_project_repository();
                self.project_draft_edit(|editor| {
                    editor.replace(0, editor.text().chars().count(), "", 0)
                });
            }
            "repo" if arguments.is_empty() => {
                self.project_draft_edit(|editor| {
                    editor.replace(0, editor.text().chars().count(), "", 0)
                });
                self.open_project_repository_field();
            }
            "repo" => self.set_project_repository_argument(arguments),
            "help" if arguments.is_empty() => {
                self.project_draft_edit(|editor| {
                    editor.replace(0, editor.text().chars().count(), "", 0)
                });
                self.help = true;
                self.dirty = true;
            }
            "new" => self.project_draft_feedback(
                Severity::Warning,
                "/new is only available in owner General · draft kept",
            ),
            _ => self.project_draft_feedback(
                Severity::Warning,
                "Command not run: no project session · for files, use @path",
            ),
        }
        true
    }

    pub(super) fn launch_labels(&self, choice: &LaunchChoice) -> [String; 2] {
        let hint = self
            .desk
            .lightweight
            .launch_options
            .result
            .as_ref()
            .and_then(|result| result.as_ref().ok());
        let display = |explicit: Option<&str>, inherited: Option<&str>| match (explicit, inherited)
        {
            (Some(value), _) => format!("Request · {}", safe_inline(value)),
            (None, Some(value)) => format!("Inherit · {}", safe_inline(value)),
            (None, None) => "Inherit".to_owned(),
        };
        [
            display(
                choice.model.as_deref(),
                hint.and_then(|hint| hint.default_model.as_deref()),
            ),
            display(
                choice.thinking.as_deref(),
                hint.and_then(|hint| hint.default_thinking.as_deref()),
            ),
        ]
    }

    pub(in crate::app::desk) fn activate_project_launch_control(
        &mut self,
        root: AgentId,
        visit: u64,
        kind: PickerKind,
    ) {
        if self.drain_feed()
            && self.input_owner() == InputOwner::Desk
            && self.project_prompt_root() == Some(&root)
            && self.desk.lightweight.visit == visit
        {
            self.open_project_launch_picker(kind, false, "");
        }
    }

    pub(in crate::app) fn open_project_launch_picker(
        &mut self,
        kind: PickerKind,
        slash: bool,
        arguments: &str,
    ) {
        if !self.project_launch_controls_available() {
            self.project_draft_feedback(
                Severity::Warning,
                "Launch options unavailable · draft kept",
            );
            return;
        }
        let root = self.project_prompt_root().expect("active draft").clone();
        let (_, revision) = self.project_draft_editor().expect("editable draft");
        let allow_custom = self.project_launch_metadata_available();
        let reset_only = ProjectLaunchOptions {
            default_model: None,
            default_thinking: None,
            observed_models: Vec::new(),
            thinking_levels: Vec::new(),
        };
        let options = match (allow_custom, &self.desk.lightweight.launch_options.result) {
            (false, _) => &reset_only,
            (true, Some(Ok(options))) => options,
            (true, Some(Err(error))) => {
                let error = format!(
                    "Launch options unavailable · {} · choose again to retry",
                    safe_inline(error)
                );
                self.desk.lightweight.launch_options.clear();
                self.project_draft_feedback(Severity::Warning, error);
                return;
            }
            (true, None) => {
                self.project_draft_feedback(Severity::Info, READING_HINTS);
                return;
            }
        };
        let draft = &self.desk.lightweight.drafts[&root];
        let (inherited, chosen) = match kind {
            PickerKind::Model => (&options.default_model, &draft.launch.model),
            PickerKind::Thinking => (&options.default_thinking, &draft.launch.thinking),
        };
        let candidate = |value: &str, detail: &str| PickerOption {
            value: value.into(),
            detail: Some(detail.into()),
            name: value.into(),
        };
        let mut choices = vec![PickerOption {
            value: String::new(),
            detail: Some(if allow_custom {
                inherited.as_ref().map_or_else(
                    || "Harness default".into(),
                    |value| format!("Default: {value}"),
                )
            } else {
                "Keep daemon inheritance".into()
            }),
            name: "Inherit".into(),
        }];
        match kind {
            PickerKind::Model => {
                if let Some(hint) = options
                    .default_model
                    .as_deref()
                    .filter(|value| valid_project_model(value))
                {
                    choices.push(candidate(hint, "Default hint · explicit"));
                }
                for hint in &options.observed_models {
                    if valid_project_model(hint)
                        && !choices.iter().any(|choice| &choice.value == hint)
                    {
                        choices.push(candidate(hint, "Recorded hint · not verified"));
                    }
                }
                if allow_custom
                    && let Some(value) = chosen
                        .as_ref()
                        .filter(|value| !choices.iter().any(|choice| &choice.value == *value))
                {
                    choices.push(candidate(value, "Requested · not verified"));
                }
            }
            PickerKind::Thinking => {
                choices.extend(options.thinking_levels.iter().map(|level| PickerOption {
                    value: level.clone(),
                    name: level.clone(),
                    detail: None,
                }))
            }
        }
        let current = if kind == PickerKind::Thinking
            && options
                .thinking_levels
                .iter()
                .any(|level| level == arguments.trim())
        {
            Some(arguments.trim())
        } else {
            chosen.as_deref()
        };
        self.hit_rects.picker = Rect::default();
        self.hit_rects.picker_rows = None;
        self.popup.picker = Some(Picker::for_options(
            PickerTarget::NewProject {
                root,
                visit: self.desk.lightweight.visit,
                revision,
                slash,
                allow_custom,
            },
            kind,
            choices,
            current,
            if allow_custom {
                arguments.chars().filter(|ch| !ch.is_control()).collect()
            } else {
                String::new()
            },
        ));
        self.dirty = true;
    }

    pub(in crate::app) fn choose_project_launch_option(
        &mut self,
        root: &AgentId,
        visit: u64,
        revision: u64,
        slash: bool,
        kind: PickerKind,
        value: &str,
    ) {
        if !self.drain_feed()
            || self.input_owner() != InputOwner::Desk
            || (!value.is_empty() && !self.project_launch_metadata_available())
            || self.project_prompt_root() != Some(root)
            || self.desk.lightweight.visit != visit
            || self.project_draft_editor().map(|(_, rev)| rev) != Some(revision)
        {
            self.notice(Severity::Warning, "Draft context changed · nothing applied");
            return;
        }
        let selection = (!value.is_empty()).then(|| value.to_owned());
        let draft = self
            .desk
            .lightweight
            .drafts
            .get_mut(root)
            .expect("verified draft");
        match kind {
            PickerKind::Model => draft.launch.model = selection,
            PickerKind::Thinking => draft.launch.thinking = selection,
        }
        draft.revision += 1;
        if slash {
            self.project_draft_edit(|editor| {
                editor.replace(0, editor.text().chars().count(), "", 0)
            });
        }
        self.invalidate_desk_paint();
        self.project_draft_feedback(
            Severity::Info,
            "Launch preference saved locally · nothing sent",
        );
    }
}
