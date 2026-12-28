//! Static MCP definitions for one project draft, never a live producer.
use super::*;
use crate::app::host::{DeskRead, DeskReadResult};
use crate::literal::safe_inline;
use demi_protocol::{
    agent::McpSel,
    mcp::McpTransport,
    project::{ProjectMcpCatalog, ProjectMcpCatalogParams, ProjectMcpSelection},
};

pub(super) struct ProjectSheet {
    params: ProjectMcpCatalogParams,
    visit: u64,
    catalog: Option<ProjectMcpCatalog>,
    read_due: bool,
}

impl ProjectSheet {
    pub(super) fn matches(&self, app: &App) -> bool {
        app.project_mcp_context()
            .is_some_and(|(params, visit)| params == self.params && visit == self.visit)
    }
}

pub(super) fn row_prefix(row: &PanelRow) -> String {
    row.state
        .as_ref()
        .map_or_else(String::new, |state| format!("{state} · "))
}

pub(super) fn focused_detail(
    row: Option<&PanelRow>,
    width: usize,
    budget: usize,
) -> (Vec<Line<'static>>, bool) {
    let Some(row) = row else {
        return (vec![], true);
    };
    let Some(source) = row.details.first() else {
        return (vec![], false);
    };
    if budget == 0 {
        return (vec![], false);
    }
    // Selectable names are printable ASCII, including internal spaces. Hard
    // wrap the exact text so repeated spaces aren't elided at a word break.
    let mut lines = Vec::new();
    let clipped = row_prefix(row).width() + row.label.width() > width;
    let selectable = row
        .actions
        .iter()
        .any(|action| action.direct && action.disabled_reason.is_none());
    if clipped && selectable && row.label.is_ascii() {
        lines.extend(row.label.as_bytes().chunks(width).map(|chunk| {
            Line::styled(
                std::str::from_utf8(chunk).expect("ASCII name").to_owned(),
                theme::OWNER,
            )
        }));
    }
    let complete = (!clipped || !lines.is_empty()) && lines.len() < budget;
    lines.truncate(budget.saturating_sub(1));
    let prefix = format!("{} · ", source.label);
    let tail =
        super::super::inbox::compact_tail(&source.value, width.saturating_sub(prefix.width()));
    lines.push(Line::styled(format!("{prefix}{tail}"), theme::MUTED));
    (lines, complete)
}

fn valid_offered(catalog: &ProjectMcpCatalog) -> usize {
    catalog
        .servers
        .iter()
        .filter(|entry| entry.transport != McpTransport::Invalid)
        .count()
}

fn catalog_failure(reason: &str) -> &'static str {
    // Keep known recovery guidance; don't pass arbitrary errors or config
    // content through the native sheet.
    if reason.contains("MCP catalog exceeds 100 servers") {
        "MCP catalog exceeds 100 servers · r retry"
    } else if reason.contains("Check repo .mcp.json:") {
        "Check repo .mcp.json · r retry"
    } else if reason.contains("Check global mcp.json:") {
        "Check global mcp.json · r retry"
    } else if reason.contains("Permission denied") {
        "MCP config access denied · r retry"
    } else {
        "Catalog unavailable · r retry"
    }
}

impl App {
    pub(in crate::app) fn project_mcp_panel_active(&self) -> bool {
        self.panels
            .sheet
            .as_ref()
            .is_some_and(|s| s.project.is_some())
    }

    pub(in crate::app) fn open_project_mcp(&mut self, slash: bool) {
        let Some((params, visit)) = self.project_mcp_context() else {
            return;
        };
        if !self.project_mcp_controls_available() {
            return;
        }
        // This is the command itself, never an existing first prompt. The
        // menu and footer don't touch the editor, its caret, or its files.
        if slash {
            self.project_draft_edit(|editor| {
                editor.replace(0, editor.text().chars().count(), "", 0)
            });
        }
        self.mount_native_sheet(
            params.director_id.clone(),
            super::super::desk::DraftScope::NewProject(params.director_id.clone()),
            "mcp",
            true,
        );
        let s = self.panels.sheet.as_mut().expect("mounted sheet");
        s.next = None;
        s.project = Some(ProjectSheet {
            params,
            visit,
            catalog: None,
            read_due: false,
        });
        self.refresh_project_mcp();
    }

    pub(super) fn refresh_project_mcp(&mut self) {
        let Some(project) = self.panels.sheet.as_ref().and_then(|s| s.project.as_ref()) else {
            return;
        };
        if !project.matches(self) {
            self.dismiss_panel();
            return;
        }
        let read_due = self.project_mcp_can_read(&project.params);
        self.panels.generation = self.panels.generation.wrapping_add(1);
        let s = self.panels.sheet.as_mut().expect("project sheet");
        let project = s.project.as_mut().expect("project sheet");
        project.catalog = None;
        project.read_due = read_due;
        s.loading = false;
        s.notice = if read_due {
            "Reading MCP definitions…".into()
        } else {
            "Catalog unavailable · draft kept".into()
        };
        self.paint_project_mcp_view();
    }

    pub(super) fn project_mcp_work(&mut self) -> Option<Work> {
        let s = self.panels.sheet.as_ref()?;
        let project = s.project.as_ref()?;
        if !project.matches(self) {
            self.dismiss_panel();
            return None;
        }
        if !project.read_due || s.loading {
            return None;
        }
        if !self.project_mcp_can_read(&project.params) {
            self.refresh_project_mcp();
            return None;
        }
        let s = self.panels.sheet.as_mut()?;
        let project = s.project.as_mut()?;
        project.read_due = false;
        s.loading = true;
        Some(Work::DeskRead(DeskRead::ProjectMcpCatalog {
            params: project.params.clone(),
            visit: project.visit,
            generation: self.panels.generation,
        }))
    }

    pub(in crate::app) fn project_mcp_reply(
        &mut self,
        params: ProjectMcpCatalogParams,
        visit: u64,
        generation: u64,
        result: Result<DeskReadResult, String>,
    ) {
        if generation != self.panels.generation
            || !self.panels.sheet.as_ref().is_some_and(|s| {
                s.loading
                    && s.project.as_ref().is_some_and(|project| {
                        project.visit == visit && project.params == params && project.matches(self)
                    })
            })
        {
            return;
        }
        let (catalog, notice) = match result {
            Ok(DeskReadResult::ProjectMcpCatalog(catalog))
                if self.project_mcp_can_read(&params) =>
            {
                self.review_project_mcp(&params, &catalog, valid_offered(&catalog));
                (Some(catalog), "")
            }
            Err(reason) => {
                self.project_mcp_read_failed(&params);
                (None, catalog_failure(&reason))
            }
            _ => (None, "Catalog unavailable · r retry"),
        };
        let s = self.panels.sheet.as_mut().expect("verified sheet");
        s.loading = false;
        s.notice = notice.into();
        s.project.as_mut().expect("verified project").catalog = catalog;
        self.paint_project_mcp_view();
    }

    pub(super) fn choose_project_mcp(&mut self, choice: Choice) {
        if !self.drain_feed() || self.input_owner() != super::super::InputOwner::Panel {
            return;
        }
        let Some(s) = self.panels.sheet.as_ref() else {
            return;
        };
        let Some(project) = s.project.as_ref() else {
            return;
        };
        if !project.matches(self) || !choice.current(s) {
            return;
        }
        let params = project.params.clone();
        let selection = if choice.action_ref == "default" {
            None
        } else {
            if !self.project_mcp_can_read(&params) {
                self.refresh_project_mcp();
                return;
            }
            let Some(catalog) = &project.catalog else {
                return;
            };
            let mut servers = vec![];
            if choice.action_ref != "none" {
                let Some(entry) = choice
                    .action_ref
                    .strip_prefix("toggle-")
                    .and_then(|i| i.parse::<usize>().ok())
                    .and_then(|i| catalog.servers.get(i))
                    .filter(|entry| entry.transport != McpTransport::Invalid)
                else {
                    return;
                };
                if let Some((previous, false)) = self.project_mcp_choice(&params) {
                    servers.clone_from(&previous.servers);
                }
                match servers.binary_search_by(|row| row.name.cmp(&entry.name)) {
                    Ok(i) => {
                        servers.remove(i);
                    }
                    Err(i) if servers.len() < MAX_ROWS => servers.insert(i, entry.clone()),
                    Err(_) => return,
                }
            }
            Some((
                ProjectMcpSelection {
                    global_sha256: catalog.global_sha256.clone(),
                    servers,
                },
                valid_offered(catalog),
            ))
        };
        self.save_project_mcp(&params, selection);
        self.paint_project_mcp_view();
    }

    fn paint_project_mcp_view(&mut self) {
        let s = self.panels.sheet.as_ref().expect("project sheet");
        let project = s.project.as_ref().expect("project sheet");
        let choice = self.project_mcp_choice(&project.params);
        let reset = PanelAction {
            action_ref: "default".into(),
            label: "Use default".into(),
            key: Some("D".into()),
            direct: false,
            disabled_reason: None,
        };
        let mut view = PanelView {
            instance: "project-mcp".into(),
            rev: s.view.as_ref().map_or(0, |view| view.rev.wrapping_add(1)),
            title: "/mcp · New project".into(),
            summary: None,
            rows: vec![],
            actions: if choice.is_some() {
                vec![reset]
            } else {
                vec![]
            },
            job: None,
        };
        if let Some(catalog) = &project.catalog {
            view.actions.push(PanelAction {
                action_ref: "none".into(),
                label: "Disable all".into(),
                key: Some("N".into()),
                direct: false,
                disabled_reason: None,
            });
            view.summary = Some(match choice {
                Some((_, true)) => "MCP changed · review exact choices".into(),
                Some((selection, false)) if selection.servers.is_empty() => {
                    "Exact: None · this draft only".into()
                }
                Some((selection, false)) => format!(
                    "Exact: {} selected · this draft only",
                    selection.servers.len()
                ),
                None => match catalog.default {
                    McpSel::None => "Default: Off · this draft only".into(),
                    McpSel::Inherit => "Default: Inherit · this draft only".into(),
                    McpSel::Names(_) => "Default: Named · this draft only".into(),
                },
            });
            for (i, entry) in catalog.servers.iter().enumerate() {
                let transport = match entry.transport {
                    McpTransport::Stdio => "stdio",
                    McpTransport::Http => "http",
                    McpTransport::Invalid => "invalid",
                };
                let selected = choice.is_some_and(|(selection, _)| {
                    selection.servers.iter().any(|row| row.name == entry.name)
                });
                let stale = choice.is_some_and(|(_, stale)| stale);
                let source = if entry.repository_id.is_some() {
                    "Repo"
                } else {
                    "Global"
                };
                let default = choice.is_none()
                    && source == "Global"
                    && matches!(&catalog.default, McpSel::Names(names) if names.contains(&entry.name));
                let state = if entry.transport == McpTransport::Invalid {
                    "Invalid"
                } else if stale && selected {
                    "Previous"
                } else if selected {
                    "On"
                } else if default {
                    "Named"
                } else if choice.is_none() || stale {
                    "Available"
                } else {
                    "Off"
                };
                let mut disabled_reason = None;
                let caption = if entry.transport == McpTransport::Invalid {
                    disabled_reason = Some("invalid definition".into());
                    "Select"
                } else if choice.is_none() || stale {
                    "Select only this"
                } else if selected {
                    "Disable"
                } else {
                    if choice.is_some_and(|(selection, _)| selection.servers.len() >= MAX_ROWS) {
                        disabled_reason = Some("selection full".into());
                    }
                    "Enable"
                };
                view.rows.push(PanelRow {
                    id: format!("server-{i}"),
                    label: safe_inline(&entry.name),
                    group: Some(source.into()),
                    state: Some(state.into()),
                    details: vec![PanelDetail {
                        label: format!("{source} · {transport}"),
                        value: safe_inline(&entry.source),
                    }],
                    actions: vec![PanelAction {
                        action_ref: format!("toggle-{i}"),
                        label: caption.into(),
                        disabled_reason,
                        direct: true,
                        key: None,
                    }],
                });
            }
        }
        let s = self.panels.sheet.as_mut().expect("project sheet");
        s.view = Some(view);
        s.select(0);
        s.visible = None;
        self.dirty = true;
    }
}
