//! Session checkout creation and the modal choice made when resuming one.

use super::*;

pub(super) struct WorkspaceDialog {
    pub conversation: Conversation,
    pub selection: usize,
    pub error: Option<String>,
}

impl App<'_> {
    pub(super) async fn prepare_workspace(&mut self) {
        if self.workspace_ready {
            return;
        }
        self.workspace_ready = true;
        if !self.worktrees {
            self.check_workspace_trust();
            return;
        }
        match crate::worktree::prepare_session(
            &self.cwd,
            &self.conversation.id,
            self.orchestrator.config().interface.worktree_base,
        )
        .await
        {
            Ok(Some(tree)) => {
                self.cwd = tree.path.clone();
                self.conversation.cwd = self.cwd.clone();
                self.status_card(
                    "Session worktree",
                    format!(
                        "Branch: {}\nWorktree: {}\nWorktree based on {}. Uncommitted edits stay in your original checkout.",
                        tree.branch,
                        tree.path
                            .strip_prefix(&tree.original_directory)
                            .unwrap_or(&tree.path)
                            .display(),
                        tree.base
                    ),
                );
                self.conversation.worktree = Some(tree);
                // Even an empty session owns a checkout and must be resumable.
                if let Err(error) = self.orchestrator.save_conversation(&self.conversation) {
                    self.status_card(
                        "Session not saved",
                        format!("Could not save its worktree: {error:#}"),
                    );
                }
            }
            Ok(None) => self.status_card(
                "Working in the project directory",
                "This directory has no Git repository. A session worktree could not be created.",
            ),
            Err(error) => self.status_card(
                "Worktree unavailable",
                format!("Working in {} instead.\n{error:#}", self.cwd.display()),
            ),
        }
        self.check_workspace_trust();
    }

    pub(super) async fn workspace_key(&mut self, key: KeyEvent) {
        let Some(dialog) = self.workspace_dialog.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.workspace_dialog = None;
                self.status = "resume cancelled".into();
            }
            KeyCode::Up | KeyCode::BackTab => dialog.selection = (dialog.selection + 2) % 3,
            KeyCode::Down | KeyCode::Tab => dialog.selection = (dialog.selection + 1) % 3,
            KeyCode::Enter => {
                let Some(mut dialog) = self.workspace_dialog.take() else {
                    return;
                };
                if dialog.selection == 2 {
                    self.status = "resume cancelled".into();
                    return;
                }
                let Some(tree) = &dialog.conversation.worktree else {
                    return;
                };
                let directory = if dialog.selection == 0 {
                    &tree.path
                } else {
                    &tree.original_directory
                };
                if !directory.is_dir() {
                    dialog.error = Some(format!(
                        "Directory unavailable: {}. Choose another location or cancel.",
                        directory.display()
                    ));
                    self.workspace_dialog = Some(dialog);
                    return;
                }
                dialog.conversation.cwd = directory.clone();
                self.apply_restored_conversation(dialog.conversation).await;
                if let Err(error) = self.orchestrator.save_conversation(&self.conversation) {
                    self.status_card(
                        "Session not saved",
                        format!("Could not save the chosen directory: {error:#}"),
                    );
                }
            }
            _ => {}
        }
    }

    pub(super) fn draw_workspace_dialog(
        &self,
        frame: &mut Frame,
        dialog: &WorkspaceDialog,
        area: Rect,
    ) {
        let Some(tree) = &dialog.conversation.worktree else {
            return;
        };
        let mut lines = vec![
            Line::from("Where should this session continue?"),
            Line::from(""),
        ];
        for (index, label) in [
            format!("Use session worktree: {}", tree.path.display()),
            format!(
                "Use original checkout: {}",
                tree.original_directory.display()
            ),
            "Cancel".into(),
        ]
        .into_iter()
        .enumerate()
        {
            lines.push(Line::from(button(
                &format!(
                    "{} {label}",
                    if index == dialog.selection {
                        "›"
                    } else {
                        " "
                    }
                ),
                index == dialog.selection,
                theme().primary,
            )));
        }
        lines.push(Line::from(""));
        lines.push(Line::from("↑/↓ choose · Enter resume · Esc cancel"));
        if let Some(error) = &dialog.error {
            lines.push(Line::from(error.clone()));
        }
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                Block::default()
                    .title(" Resume session ")
                    .border_style(Style::default().fg(theme().primary))
                    .borders(Borders::ALL)
                    .style(Style::default().bg(theme().background).fg(theme().text)),
            ),
            area,
        );
    }
}
