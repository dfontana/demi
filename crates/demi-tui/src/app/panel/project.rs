//! Static MCP definitions for one project draft, never a live producer.
use super::*;
use crate::app::host::{DeskRead, DeskReadResult};
use crate::literal::safe_inline;
use demi_protocol::{
    agent::McpSel,
    mcp::McpTransport,
    project::{ProjectMcpCatalog, ProjectMcpCatalogParams, ProjectMcpEntry, ProjectMcpSelection},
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

// A named default runs in the private lead directory. Never silently
// substitute a same-name repository server, or drop a missing default.
fn defaults(catalog: &ProjectMcpCatalog) -> (Vec<ProjectMcpEntry>, bool) {
    let McpSel::Names(names) = &catalog.default else {
        return (vec![], false);
    };
    let rows: Vec<_> = catalog
        .servers
        .iter()
        .filter(|entry| {
            entry.repository_id.is_none()
                && entry.transport != McpTransport::Invalid
                && names.contains(&entry.name)
        })
        .cloned()
        .collect();
    let missing = names
        .iter()
        .any(|name| !rows.iter().any(|entry| &entry.name == name));
    (rows, missing)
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

    pub(in crate::app) fn project_mcp_default_counts(&self) -> Option<(usize, usize)> {
        let catalog = self
            .panels
            .sheet
            .as_ref()?
            .project
            .as_ref()?
            .catalog
            .as_ref()?;
        let (enabled, missing) = defaults(catalog);
        (!missing).then(|| (enabled.len(), valid_offered(catalog)))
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
            super::super::drafts::DraftScope::NewProject(params.director_id.clone()),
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
                servers = match self.project_mcp_choice(&params) {
                    Some((previous, false)) => previous.servers.clone(),
                    Some((_, true)) => return,
                    None => defaults(catalog).0,
                };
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
        let mut view = PanelView {
            instance: "project-mcp".into(),
            rev: s.view.as_ref().map_or(0, |view| view.rev.wrapping_add(1)),
            title: "/mcp".into(),
            summary: None,
            rows: vec![],
            actions: vec![],
            job: None,
        };
        let mut notice = s.notice.clone();
        let mut action = choice.map(|_| ("default", "Defaults", "D"));
        if let Some(catalog) = &project.catalog {
            let (enabled, blocked) = match choice {
                Some((selection, stale)) => (selection.servers.clone(), stale),
                None => defaults(catalog),
            };
            notice = match (blocked, choice.is_some()) {
                (true, true) if enabled.is_empty() => {
                    action = Some(("none", "Keep off", "N"));
                    "MCP changed · N to keep off"
                }
                (true, true) => "MCP changed · D to reset",
                (true, false) => "A default is missing or shadowed",
                _ => "",
            }
            .into();
            if choice.is_none() && (blocked || valid_offered(catalog) == 0) {
                action = Some(("none", "Disable all", "N"));
            }
            for (i, entry) in catalog.servers.iter().enumerate() {
                let selected = enabled.contains(entry);
                let invalid = entry.transport == McpTransport::Invalid;
                let state = if invalid {
                    "Invalid"
                } else if selected {
                    "Enabled"
                } else {
                    "Off"
                };
                view.rows.push(PanelRow {
                    // Invalid overlong definitions can share a truncated label.
                    id: if invalid {
                        format!("i:{i}")
                    } else {
                        format!("s:{}", entry.name)
                    },
                    label: safe_inline(&entry.name),
                    group: None,
                    state: Some(state.into()),
                    details: vec![],
                    actions: if blocked || invalid {
                        vec![]
                    } else {
                        vec![PanelAction {
                            action_ref: format!("toggle-{i}"),
                            label: if selected {
                                "Disable"
                            } else if entry.repository_id.is_some() {
                                "Enable (repo)"
                            } else {
                                "Enable"
                            }
                            .into(),
                            disabled_reason: None,
                            direct: true,
                            key: None,
                        }]
                    },
                });
            }
            if view.rows.is_empty() && !blocked {
                notice = "No configured servers".into();
            }
        }
        if let Some((action_ref, label, key)) = action {
            view.actions.push(PanelAction {
                action_ref: action_ref.into(),
                label: label.into(),
                key: Some(key.into()),
                direct: false,
                disabled_reason: None,
            });
        }
        let s = self.panels.sheet.as_mut().expect("project sheet");
        s.notice = notice;
        s.view = Some(view);
        if s.project.as_ref().is_some_and(|p| p.catalog.is_some()) {
            s.select(0);
        }
        s.visible = None;
        self.dirty = true;
    }
}
