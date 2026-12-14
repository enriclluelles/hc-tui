//! Workspace context-menu construction and worktree-group toggling.
use super::*;
use crate::chrome::menu::{ContextMenu, ContextMenuTarget};

impl App {
    pub(super) fn workspace_group_key(
        &self,
        workspace_id: &str,
    ) -> Option<(usize, Option<String>)> {
        let snapshot = &self.projection.snapshot;
        let index = snapshot
            .workspaces
            .iter()
            .position(|w| w.workspace_id == workspace_id)?;
        Some((
            index,
            crate::chrome::sidebar_render::parent_group_key(snapshot, index),
        ))
    }

    pub(super) fn open_workspace_context_menu(&mut self, workspace_id: &str, point: (u16, u16)) {
        let Some((index, group_key)) = self.workspace_group_key(workspace_id) else {
            return;
        };
        let snapshot = &self.projection.snapshot;
        let workspace = &snapshot.workspaces[index];
        // hc-tui's worktree actions (New/Open/Delete worktree) are deferred
        // stubs: only the core's own branch marks a checkout for those items;
        // the branch probe never enables them.
        let core_branch = workspace.branch.is_some()
            && super::branch_probe::core_branch(&self.view, &snapshot.panes, workspace_id);
        let collapsed =
            group_key
                .as_deref()
                .is_some_and(|key| match &self.projection.active_endpoint_id {
                    ClientEndpointId::Local => self.shell_state.collapsed_groups.contains(key),
                    endpoint @ ClientEndpointId::Remote(_) => self
                        .shell_state
                        .remote_collapsed_groups
                        .get(endpoint)
                        .is_some_and(|groups| groups.contains(key)),
                });
        self.menu = Some(ContextMenu {
            target: ContextMenuTarget::Workspace {
                workspace_id: workspace_id.to_owned(),
                is_git: core_branch,
                is_linked_worktree: workspace
                    .worktree
                    .as_ref()
                    .is_some_and(|w| w.is_linked_worktree),
                has_worktree_children: group_key.is_some(),
                close_group: false,
                collapsed,
            },
            x: point.0,
            y: point.1,
            highlighted: 0,
        });
    }

    pub(super) fn toggle_workspace_context_group(&mut self, workspace_id: &str) {
        if let Some((_, Some(key))) = self.workspace_group_key(workspace_id) {
            let endpoint_id = self.projection.active_endpoint_id.clone();
            self.toggle_collapsed_group(&endpoint_id, key);
        }
    }
}
