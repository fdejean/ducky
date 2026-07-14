//! Selection state for the chat-resume picker.
//!
//! The picker owns *what* is selectable and *what a keypress means*; it never
//! reads the filesystem and never draws. Discovery lives in [`crate::history`]
//! and rendering lives in the TUI, so the interaction can be tested without a
//! terminal or a provider store.

use crate::{
    history::{ChatSummary, HistoryScope},
    provider::ProviderId,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;

/// What the TUI should do after handing a key to the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerAction {
    /// The key changed nothing worth repainting.
    Ignored,
    Redraw,
    Close,
    /// Restore this chat into the Ducky transcript.
    Restore(Box<ChatSummary>),
    /// The scope changed; list chats again with this scope.
    Rescan(HistoryScope),
}

/// Which chats the picker is currently listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Directory,
    Anywhere,
}

pub struct ResumePicker {
    /// Restricts the listing to one provider, from `/resume <provider>`.
    provider: Option<ProviderId>,
    working_directory: PathBuf,
    scope: Scope,
    chats: Vec<ChatSummary>,
    filter: String,
    selection: usize,
    loading: bool,
    error: Option<String>,
}

impl ResumePicker {
    /// A picker that is already waiting for its first listing.
    pub fn loading(provider: Option<ProviderId>, working_directory: PathBuf) -> Self {
        Self {
            provider,
            working_directory,
            scope: Scope::Directory,
            chats: Vec::new(),
            filter: String::new(),
            selection: 0,
            loading: true,
            error: None,
        }
    }

    /// The scope a pending scan should use.
    pub fn scope(&self) -> HistoryScope {
        match self.scope {
            Scope::Directory => HistoryScope::Directory(self.working_directory.clone()),
            Scope::Anywhere => HistoryScope::Anywhere,
        }
    }

    pub fn provider(&self) -> Option<ProviderId> {
        self.provider
    }

    pub fn present(&mut self, chats: Vec<ChatSummary>) {
        self.chats = chats;
        self.loading = false;
        self.error = None;
        self.selection = 0;
    }

    pub fn fail(&mut self, error: String) {
        self.chats.clear();
        self.loading = false;
        self.error = Some(error);
    }

    pub fn loading_now(&self) -> bool {
        self.loading
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn selection(&self) -> usize {
        self.selection
    }

    pub fn directory_only(&self) -> bool {
        self.scope == Scope::Directory
    }

    /// Chats matching the provider lock and the typed filter, newest first.
    pub fn visible(&self) -> Vec<&ChatSummary> {
        let needle = self.filter.to_lowercase();
        self.chats
            .iter()
            .filter(|chat| {
                self.provider
                    .is_none_or(|provider| chat.provider == provider)
            })
            .filter(|chat| needle.is_empty() || matches(chat, &needle))
            .collect()
    }

    pub fn selected(&self) -> Option<&ChatSummary> {
        self.visible().get(self.selection).copied()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PickerAction {
        let visible = self.visible().len();
        match key.code {
            KeyCode::Esc => PickerAction::Close,
            KeyCode::Up => self.move_selection(-1, visible),
            KeyCode::Down => self.move_selection(1, visible),
            KeyCode::Enter => self
                .selected()
                .cloned()
                .map_or(PickerAction::Ignored, |chat| {
                    PickerAction::Restore(Box::new(chat))
                }),
            // Ctrl-A widens the search past this directory; a bare `a` has to stay
            // available for the filter.
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.scope = match self.scope {
                    Scope::Directory => Scope::Anywhere,
                    Scope::Anywhere => Scope::Directory,
                };
                self.loading = true;
                self.selection = 0;
                PickerAction::Rescan(self.scope())
            }
            KeyCode::Backspace => {
                if self.filter.pop().is_none() {
                    return PickerAction::Ignored;
                }
                self.selection = 0;
                PickerAction::Redraw
            }
            KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.filter.push(character);
                self.selection = 0;
                PickerAction::Redraw
            }
            _ => PickerAction::Ignored,
        }
    }

    fn move_selection(&mut self, delta: isize, visible: usize) -> PickerAction {
        if visible == 0 {
            return PickerAction::Ignored;
        }
        let last = visible - 1;
        let next = match delta {
            // Wrap, so a long list is reachable from either end.
            -1 => self.selection.checked_sub(1).unwrap_or(last),
            _ if self.selection >= last => 0,
            _ => self.selection + 1,
        };
        if next == self.selection {
            return PickerAction::Ignored;
        }
        self.selection = next;
        PickerAction::Redraw
    }
}

fn matches(chat: &ChatSummary, needle: &str) -> bool {
    chat.title.to_lowercase().contains(needle)
        || chat.provider.to_string().contains(needle)
        || chat.native_id.to_lowercase().contains(needle)
        || chat
            .working_directory
            .as_ref()
            .is_some_and(|directory| directory.to_string_lossy().to_lowercase().contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn chat(provider: ProviderId, title: &str, minute: u32) -> ChatSummary {
        ChatSummary {
            provider,
            native_id: format!("{provider}-{minute}"),
            title: title.into(),
            working_directory: Some(PathBuf::from("/work/app")),
            updated_at: Utc.with_ymd_and_hms(2026, 7, 13, 12, minute, 0).unwrap(),
            source: PathBuf::from("/tmp/chat.jsonl"),
        }
    }

    fn picker(provider: Option<ProviderId>) -> ResumePicker {
        let mut picker = ResumePicker::loading(provider, PathBuf::from("/work/app"));
        picker.present(vec![
            chat(ProviderId::Claude, "Add pagination", 3),
            chat(ProviderId::Codex, "Fix the parser", 2),
            chat(ProviderId::Gemini, "Explain the router", 1),
        ]);
        picker
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn starts_scoped_to_the_working_directory_and_widens_on_request() {
        let mut picker = picker(None);
        assert!(picker.directory_only());
        assert_eq!(
            picker.scope(),
            HistoryScope::Directory(PathBuf::from("/work/app"))
        );

        let action = picker.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));

        assert_eq!(action, PickerAction::Rescan(HistoryScope::Anywhere));
        assert!(!picker.directory_only());
        assert!(
            picker.loading_now(),
            "the widened listing is awaited, not assumed"
        );
    }

    #[test]
    fn a_provider_lock_hides_other_providers() {
        let picker = picker(Some(ProviderId::Codex));

        let visible = picker.visible();

        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].provider, ProviderId::Codex);
    }

    #[test]
    fn typing_filters_by_title_provider_and_id() {
        let mut picker = picker(None);

        for character in "parser".chars() {
            assert_eq!(
                picker.handle_key(press(KeyCode::Char(character))),
                PickerAction::Redraw
            );
        }

        assert_eq!(picker.visible().len(), 1);
        assert_eq!(picker.selected().unwrap().title, "Fix the parser");
        assert_eq!(picker.filter(), "parser");

        picker.handle_key(press(KeyCode::Backspace));
        assert_eq!(picker.filter(), "parse");
    }

    #[test]
    fn a_filter_that_matches_nothing_leaves_enter_inert() {
        let mut picker = picker(None);
        for character in "zzz".chars() {
            picker.handle_key(press(KeyCode::Char(character)));
        }

        assert!(picker.visible().is_empty());
        assert_eq!(
            picker.handle_key(press(KeyCode::Enter)),
            PickerAction::Ignored
        );
        assert_eq!(
            picker.handle_key(press(KeyCode::Down)),
            PickerAction::Ignored
        );
    }

    #[test]
    fn selection_wraps_and_enter_restores_the_selected_chat() {
        let mut picker = picker(None);

        assert_eq!(picker.handle_key(press(KeyCode::Up)), PickerAction::Redraw);
        assert_eq!(
            picker.selection(),
            2,
            "up from the top wraps to the last chat"
        );

        assert_eq!(
            picker.handle_key(press(KeyCode::Down)),
            PickerAction::Redraw
        );
        assert_eq!(picker.selection(), 0);
        picker.handle_key(press(KeyCode::Down));

        let PickerAction::Restore(chat) = picker.handle_key(press(KeyCode::Enter)) else {
            panic!("enter restores the selected chat");
        };
        assert_eq!(chat.provider, ProviderId::Codex);
        assert_eq!(chat.native_id, "codex-2");
    }

    #[test]
    fn filtering_resets_the_selection_so_enter_cannot_restore_a_stale_row() {
        let mut picker = picker(None);
        picker.handle_key(press(KeyCode::Down));
        picker.handle_key(press(KeyCode::Down));
        assert_eq!(picker.selected().unwrap().provider, ProviderId::Gemini);

        picker.handle_key(press(KeyCode::Char('f')));

        assert_eq!(picker.selection(), 0);
        assert_eq!(picker.selected().unwrap().provider, ProviderId::Codex);
    }

    #[test]
    fn escape_closes_and_a_failed_scan_is_reported() {
        let mut picker = picker(None);
        assert_eq!(picker.handle_key(press(KeyCode::Esc)), PickerAction::Close);

        picker.fail("claude history is unreadable".into());

        assert!(!picker.loading_now());
        assert_eq!(picker.error(), Some("claude history is unreadable"));
        assert!(picker.visible().is_empty());
    }
}
