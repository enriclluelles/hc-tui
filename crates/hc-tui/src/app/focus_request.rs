//! External focus requests delivered through the core-only `hc-tui-focus` document.

use serde::Deserialize;
use serde_json::Value;

use super::*;
use crate::chrome::navigate::WorkspaceNavigationTarget;
use crate::chrome::snapshot::{ClientEndpointId, ClientEndpointStatus};

pub(crate) const FOCUS_DOC_NAME: &str = "hc-tui-focus";

#[derive(Debug, Clone, Deserialize)]
struct FocusRequest {
    schema: u32,
    id: String,
    #[serde(default)]
    machine: Option<String>,
    target: FocusTarget,
}

#[derive(Debug, Clone, Deserialize)]
struct FocusTarget {
    #[serde(default)]
    terminal: Option<String>,
    /// The machine beside the terminal or space, as the issue writes it;
    /// it wins over the request-level `machine`.
    #[serde(default)]
    machine: Option<String>,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    space: Option<String>,
    #[serde(default)]
    tab: Option<String>,
}

fn parse_focus_request(value: &Value) -> Option<FocusRequest> {
    if value.is_null() {
        return None;
    }
    let req: FocusRequest = serde_json::from_value(value.clone()).ok()?;
    if req.schema != 1 || req.id.trim().is_empty() {
        return None;
    }
    let has_terminal = req
        .target
        .terminal
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    let has_index = req.target.index.is_some();
    let has_space = req
        .target
        .space
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_tab = req
        .target
        .tab
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());

    // Require exactly one target kind: terminal, index, or space/tab.
    let kind_count =
        usize::from(has_terminal) + usize::from(has_index) + usize::from(has_space || has_tab);
    if kind_count != 1 {
        return None;
    }
    Some(req)
}

impl App {
    /// Apply an unseen external focus request from the connected core's
    /// `hc-tui-focus` document, ignoring any baseline document present on startup
    /// and never interrupting locked keyboards, non-Normal modes, or overlays.
    pub(super) fn apply_focus_request(&mut self) {
        let key = hc_proto::watch::DocKey {
            machine: None,
            name: FOCUS_DOC_NAME.into(),
        };
        // The baseline needs a real read: before its first fetch the
        // watcher publishes a null placeholder, and taking that as the
        // baseline would replay whatever request the core already holds.
        let Some(stored) = self
            .view
            .documents
            .get(&key)
            .filter(|d| d.read && !d.fetching && d.error.is_none())
        else {
            return;
        };

        let parsed = parse_focus_request(&stored.value);
        if !self.focus_request_initialized {
            self.focus_request_initialized = true;
            if let Some(req) = parsed {
                self.last_applied_focus_id = Some(req.id);
            }
            return;
        }

        let Some(req) = parsed else {
            return;
        };
        if self.last_applied_focus_id.as_deref() == Some(req.id.as_str()) {
            return;
        }
        self.last_applied_focus_id = Some(req.id.clone());

        if !self.can_apply_external_focus() {
            return;
        }

        let machine = req.target.machine.as_deref().or(req.machine.as_deref());
        if let Some(terminal) = req.target.terminal.as_deref() {
            self.apply_focus_terminal(terminal, machine);
        } else if let Some(index) = req.target.index {
            self.apply_focus_agent_index(index);
        } else {
            self.apply_focus_space_tab(
                req.target.space.as_deref(),
                req.target.tab.as_deref(),
                machine,
            );
        }
    }

    fn can_apply_external_focus(&self) -> bool {
        self.mode == Mode::Normal
            && !self.keyboard_locked
            && !self.quitting
            && self.popup.is_none()
            && self.peek.is_none()
            && self.dialog.is_none()
            && self.worktree.is_none()
            && self.global_menu.is_none()
            && self.machines.is_none()
            && self.machine_login.is_none()
            && self.menu.is_none()
            && !self.help
            && self.file_preview.is_none()
            && self.navigator.is_none()
            && self.update_modal.is_none()
            && self.settings.is_none()
            && self.command_overlay.is_none()
    }

    fn apply_focus_terminal(&mut self, terminal: &str, machine: Option<&str>) {
        let addr = match machine {
            Some(m) if !m.is_empty() && !terminal.contains('/') => format!("{m}/{terminal}"),
            _ => terminal.to_owned(),
        };
        let in_panes = self
            .projection
            .endpoints
            .iter()
            .filter(|ep| ep.status == ClientEndpointStatus::Online)
            .filter_map(|ep| ep.snapshot.as_ref())
            .any(|snap| snap.panes.iter().any(|p| p.pane_id == addr))
            || self
                .projection
                .snapshot
                .panes
                .iter()
                .any(|p| p.pane_id == addr);
        if !in_panes && !self.worker_popup_agent(&addr) {
            return;
        }
        let endpoint_id = Self::endpoint_of(&addr);
        self.unfold_agent_space_of(&endpoint_id, &addr);
        self.activate_agent(&addr);
    }

    fn apply_focus_agent_index(&mut self, index_1_based: usize) {
        let Some(index) = index_1_based.checked_sub(1) else {
            return;
        };
        if self.projection.endpoints.len() > 1 {
            let agents = crate::chrome::endpoints::online_agent_targets(
                &self.projection.endpoints,
                &self.projection.active_endpoint_id,
                self.shell.agent_panel_sort,
            );
            let Some(target) = agents.get(index).cloned() else {
                return;
            };
            self.unfold_agent_space_of(&target.endpoint_id, &target.pane_id);
            self.activate_agent(&target.pane_id);
            return;
        }

        let ids = crate::chrome::agents::ordered_agent_pane_ids(
            &self.projection.snapshot,
            self.shell.agent_panel_sort,
        );
        let Some(id) = ids.get(index).cloned() else {
            return;
        };
        self.unfold_agent_space_of(&ClientEndpointId::Local, &id);
        self.activate_agent(&id);
    }

    fn apply_focus_space_tab(
        &mut self,
        space: Option<&str>,
        tab: Option<&str>,
        machine: Option<&str>,
    ) {
        let matching_endpoints: Vec<usize> = if let Some(machine) =
            machine.filter(|m| !m.is_empty())
        {
            self.projection
                .endpoints
                .iter()
                .enumerate()
                .filter(|(_, ep)| {
                    ep.status == ClientEndpointStatus::Online
                        && matches!(&ep.endpoint_id, ClientEndpointId::Remote(name) if name == machine)
                })
                .map(|(idx, _)| idx)
                .collect()
        } else {
            let mut order: Vec<usize> = self
                .projection
                .endpoints
                .iter()
                .enumerate()
                .filter(|(_, ep)| {
                    ep.status == ClientEndpointStatus::Online
                        && ep.endpoint_id == self.projection.active_endpoint_id
                })
                .map(|(idx, _)| idx)
                .collect();
            for (idx, ep) in self.projection.endpoints.iter().enumerate() {
                if ep.status == ClientEndpointStatus::Online
                    && ep.endpoint_id != self.projection.active_endpoint_id
                {
                    order.push(idx);
                }
            }
            order
        };

        for idx in matching_endpoints {
            let Some(ep) = self.projection.endpoints.get(idx) else {
                continue;
            };
            let Some(snap) = ep.snapshot.as_ref() else {
                continue;
            };
            let ws = if let Some(space_name) = space {
                snap.workspaces
                    .iter()
                    .find(|w| w.label == space_name || w.workspace_id == space_name)
            } else {
                snap.workspaces
                    .iter()
                    .find(|w| Some(&w.workspace_id) == snap.focused_workspace_id.as_ref())
            };
            let Some(ws) = ws else {
                continue;
            };
            let target_tab_id = if let Some(tab_name) = tab {
                snap.tabs
                    .iter()
                    .find(|t| {
                        t.workspace_id == ws.workspace_id
                            && (t.label == tab_name || t.tab_id == tab_name)
                    })
                    .map(|t| t.tab_id.clone())
            } else {
                Some(ws.active_tab_id.clone())
            };
            let Some(tab_id) = target_tab_id else {
                continue;
            };
            let pane_id = snap
                .panes
                .iter()
                .find(|p| p.tab_id == tab_id && p.focused)
                .or_else(|| snap.panes.iter().find(|p| p.tab_id == tab_id))
                .map(|p| p.pane_id.clone());
            if let Some(pane_id) = pane_id {
                let ep_id = ep.endpoint_id.clone();
                let ws_id = ws.workspace_id.clone();
                self.close_worker_popup();
                self.focus_pane(pane_id);
                self.reveal_workspace(&WorkspaceNavigationTarget {
                    endpoint_id: ep_id,
                    workspace_id: ws_id,
                    boot_id: String::new(),
                    generation: None,
                });
                return;
            }
        }
    }
}
