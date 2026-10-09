//! Selection state for the chat-resume picker.
//!
//! The picker owns *what* is selectable and *what a keypress means*; it never
//! reads the filesystem and never draws. Discovery lives in [`crate::history`]
//! and rendering lives in the TUI, so the interaction can be tested without a
//! terminal or a provider store.
//!
//! Two different things are restorable, and the difference matters to the user:
//! a conversation Ducky was having — with its providers, its tools, its
//! sub-agents, and the settings it was had under — or a conversation living in a
//! provider's own store, which is prose and nothing else. Ducky's own come first,
//! because they are the ones that come back whole.

use crate::{
    history::{ChatSummary, HistoryScope},
    provider::ProviderId,
    store::ConversationSummary,
    ui::mention::score,
};
use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;

/// Something the picker can restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restorable {
    /// A Ducky conversation, read back from Ducky's own store.
    Ducky(ConversationSummary),
    /// A conversation held by a provider CLI, whether or not Ducky started it.
    Provider(ChatSummary),
}

impl Restorable {
    pub fn title(&self) -> &str {
        match self {
            Self::Ducky(conversation) => &conversation.title,
            Self::Provider(chat) => &chat.title,
        }
    }

    pub fn updated_at(&self) -> DateTime<Utc> {
        match self {
            Self::Ducky(conversation) => conversation.updated_at,
            Self::Provider(chat) => chat.updated_at,
        }
    }

    /// The providers behind it. A Ducky conversation that failed over has more
    /// than one; a provider chat always has exactly its own.
    pub fn providers(&self) -> Vec<ProviderId> {
        match self {
            Self::Ducky(conversation) => conversation.providers.clone(),
            Self::Provider(chat) => vec![chat.provider],
        }
    }

    /// Whether this is one of the things the user is looking for.
    ///
    /// The **title** is matched fuzzily — it is a sentence somebody typed days
    /// ago and half-remembers now, which is exactly what a subsequence match is
    /// for: `fxprsr` finds "fix the parser". Everything else here is an
    /// identifier or a path, where a substring is what you mean and a fuzzy
    /// match over a long absolute path would hit nearly everything.
    fn matches(&self, needle: &str) -> bool {
        if score(needle, self.title()).is_some() {
            return true;
        }
        if self
            .providers()
            .iter()
            .any(|provider| provider.to_string().contains(needle))
        {
            return true;
        }
        match self {
            Self::Ducky(conversation) => conversation.id.to_lowercase().contains(needle),
            Self::Provider(chat) => {
                chat.native_id.to_lowercase().contains(needle)
                    || chat.working_directory.as_ref().is_some_and(|directory| {
                        directory.to_string_lossy().to_lowercase().contains(needle)
                    })
            }
        }
    }
}

/// What the TUI should do after handing a key to the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerAction {
    /// The key changed nothing worth repainting.
    Ignored,
    Redraw,
    Close,
    /// Restore this into the Ducky transcript.
    Restore(Box<Restorable>),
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
    /// Ducky's own conversations. They come from Ducky's store, which is local
    /// and quick, so they are here before the provider scan has finished.
    conversations: Vec<ConversationSummary>,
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
            conversations: Vec::new(),
            chats: Vec::new(),
            filter: String::new(),
            selection: 0,
            loading: true,
            error: None,
        }
    }

    /// Start with sessions from every project. Tab still narrows to this directory.
    pub fn loading_all(provider: Option<ProviderId>, working_directory: PathBuf) -> Self {
        let mut picker = Self::loading(provider, working_directory);
        picker.scope = Scope::Anywhere;
        picker
    }

    /// Ducky's own conversations, which are listed above the provider chats.
    pub fn present_conversations(&mut self, conversations: Vec<ConversationSummary>) {
        self.conversations = conversations;
        self.selection = 0;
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

    /// Everything restorable that matches the provider lock and the typed
    /// filter. Ducky's own conversations lead, each group newest first: a
    /// conversation that comes back whole is worth more than the provider's
    /// prose-only record of part of it.
    pub fn visible(&self) -> Vec<Restorable> {
        let needle = self.filter.to_lowercase();
        let ducky = self
            .conversations
            .iter()
            .cloned()
            .map(Restorable::Ducky)
            .collect::<Vec<_>>();
        let provider = self
            .chats
            .iter()
            .cloned()
            .map(Restorable::Provider)
            .collect::<Vec<_>>();
        ducky
            .into_iter()
            .chain(provider)
            .filter(|item| {
                self.provider
                    .is_none_or(|provider| item.providers().contains(&provider))
            })
            .filter(|item| needle.is_empty() || item.matches(&needle))
            .collect()
    }

    pub fn selected(&self) -> Option<Restorable> {
        self.visible().get(self.selection).cloned()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PickerAction {
        let visible = self.visible().len();
        match key.code {
            KeyCode::Esc => PickerAction::Close,
            KeyCode::Up => self.move_selection(-1, visible),
            KeyCode::Down => self.move_selection(1, visible),
            KeyCode::Enter => self.selected().map_or(PickerAction::Ignored, |chat| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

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

    fn conversation(title: &str, providers: Vec<ProviderId>) -> ConversationSummary {
        ConversationSummary {
            id: "conversation-1".into(),
            title: title.into(),
            turns: 3,
            providers,
            cwd: PathBuf::from("/work/app"),
            updated_at: Utc.with_ymd_and_hms(2026, 7, 13, 12, 0, 0).unwrap(),
        }
    }

    fn picker(provider: Option<ProviderId>) -> ResumePicker {
        let mut picker = ResumePicker::loading(provider, PathBuf::from("/work/app"));
        picker.present(vec![
            chat(ProviderId::Claude, "Add pagination", 3),
            chat(ProviderId::Codex, "Fix the parser", 2),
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
        assert_eq!(visible[0].providers(), [ProviderId::Codex]);
    }

    /// Ducky's own conversations lead the list: they come back whole, where a
    /// provider's record of the same conversation is prose and only its own half
    /// of it.
    #[test]
    fn duckys_own_conversations_are_offered_before_the_providers_records() {
        let mut picker = picker(None);
        picker.present_conversations(vec![conversation(
            "Fix the parser",
            vec![ProviderId::Codex, ProviderId::Claude],
        )]);

        let visible = picker.visible();

        assert!(matches!(visible[0], Restorable::Ducky(_)));
        assert_eq!(visible[0].title(), "Fix the parser");
        assert!(
            visible[1..]
                .iter()
                .all(|item| matches!(item, Restorable::Provider(_)))
        );
    }

    /// A conversation that failed over belongs to both providers, so locking
    /// either one still finds it.
    #[test]
    fn a_conversation_that_moved_providers_is_found_under_both_of_them() {
        for provider in [ProviderId::Codex, ProviderId::Claude] {
            let mut picker = picker(Some(provider));
            picker.present_conversations(vec![conversation(
                "Fix the parser",
                vec![ProviderId::Codex, ProviderId::Claude],
            )]);

            assert!(
                matches!(picker.visible().first(), Some(Restorable::Ducky(_))),
                "{provider} served this conversation and should still find it"
            );
        }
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
        assert_eq!(picker.selected().unwrap().title(), "Fix the parser");
        assert_eq!(picker.filter(), "parser");

        picker.handle_key(press(KeyCode::Backspace));
        assert_eq!(picker.filter(), "parse");
    }

    /// A session title is a sentence somebody typed days ago and half-remembers
    /// now, which is what a subsequence match is for.
    #[test]
    fn a_title_is_found_from_what_you_remember_of_it() {
        let mut picker = picker(None);
        for character in "fxprsr".chars() {
            picker.handle_key(press(KeyCode::Char(character)));
        }

        assert_eq!(picker.visible().len(), 1);
        assert_eq!(picker.selected().unwrap().title(), "Fix the parser");
    }

    /// The list is filtered by the match and never reordered by it: it arrives
    /// newest-first, and that order is the useful one.
    #[test]
    fn filtering_keeps_the_order_the_sessions_arrived_in() {
        let mut picker = picker(None);
        for character in "a".chars() {
            picker.handle_key(press(KeyCode::Char(character)));
        }

        let titles = picker
            .visible()
            .iter()
            .map(|item| item.title().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(titles, ["Add pagination", "Fix the parser"]);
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
            1,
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
        let Restorable::Provider(chat) = *chat else {
            panic!("a provider chat was selected");
        };
        assert_eq!(chat.provider, ProviderId::Codex);
        assert_eq!(chat.native_id, "codex-2");
    }

    #[test]
    fn filtering_resets_the_selection_so_enter_cannot_restore_a_stale_row() {
        let mut picker = picker(None);
        picker.handle_key(press(KeyCode::Down));
        assert_eq!(picker.selected().unwrap().providers(), [ProviderId::Codex]);

        picker.handle_key(press(KeyCode::Char('f')));

        assert_eq!(picker.selection(), 0);
        assert_eq!(picker.selected().unwrap().providers(), [ProviderId::Codex]);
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
