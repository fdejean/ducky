//! Pasting into the composer, and the chip that stands in for a paste too big to
//! read there.
//!
//! Two things, and the first is a repair. Ducky never asked its terminal for
//! bracketed paste, so a paste arrived as the keystrokes it would have been if
//! the user had typed it — newlines included, and a newline is Enter. Pasting a
//! function into the composer therefore *sent* its first line as a prompt and
//! queued the rest behind it, one message per line, faster than anyone could
//! reach Esc. Enabling the mode is the whole fix: the terminal then hands the
//! body over as one event, and Ducky gets to decide what it means.
//!
//! What it means is one edit. The draft grew by this much text, in a single
//! step, and one Ctrl+Z takes all of it back.
//!
//! The second thing is the chip. Five hundred pasted lines are a wall the user
//! then has to scroll past to find their own cursor, so a paste longer than the
//! box can show is held here and `[#1 pasted 500 lines]` is put in the draft
//! instead. The chip is **real text in the draft**, not a decoration drawn over
//! it: every key the composer already has — the arrows, the kills, the
//! selection, undo — works on it precisely because there is nothing special to
//! work on. It is expanded on the way out, in [`App::dispatch`], so what reaches
//! the provider and the transcript is what the user actually pasted.

use super::*;
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;

/// A paste held aside while a chip stands in for it in the draft.
pub(super) struct Pasted {
    /// What the chip says, and so what makes it findable again. Counts from one:
    /// it is shown to a person.
    id: usize,
    body: String,
    lines: usize,
}

/// Durable image identity; chips in drafts and queues refer to this registry.
pub(super) struct ImagePaste {
    chip: String,
    image: crate::provider::ImageAttachment,
}

fn png_image(width: usize, height: usize, rgba: &[u8]) -> anyhow::Result<Vec<u8>> {
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4));
    anyhow::ensure!(
        width > 0 && height > 0 && expected == Some(rgba.len()) && rgba.len() <= 32 * 1024 * 1024,
        "Clipboard image is invalid or exceeds the 32 MiB pixel limit"
    );
    let mut bytes = Vec::new();
    {
        let mut encoder =
            png::Encoder::new(&mut bytes, u32::try_from(width)?, u32::try_from(height)?);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(rgba)?;
    }
    Ok(bytes)
}

/// A paste of more lines than the composer can show at once collapses to a chip.
/// Anything shorter stays text: a chip standing in for lines that would have
/// fitted on the screen is a chip in the way.
///
/// Counted in lines rather than in the rows they wrap to. A row is a fact about
/// how wide the terminal happens to be, and a paste that collapsed or not
/// depending on the window's width would be unpredictable.
const SUMMARY_LINES: usize = COMPOSER_MAXIMUM_ROWS;

/// What the chip reads as, and the only handle on the paste behind it.
fn placeholder(id: usize, lines: usize) -> String {
    format!("[#{id} pasted {lines} lines]")
}

fn pastes_label(count: usize) -> String {
    if count == 1 {
        "1 paste".into()
    } else {
        format!("{count} pastes")
    }
}

/// The terminal's newlines in the composer's own.
///
/// A terminal reports the Enter key inside a paste as `\r`, and a `\r` left in
/// the draft is a character no row would draw and no provider asked for.
fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Ask the terminal to hand pastes over whole.
///
/// Without this it has no way to say "this came from the clipboard" and simply
/// replays the text as keystrokes — see this module's note for what that costs.
/// Best-effort, like every other escape Ducky writes: a terminal that ignores
/// this is one where paste behaves as it always did, not one where Ducky fails.
pub(super) fn enable_bracketed_paste() {
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
}

/// Give the mode back. A terminal left in it after Ducky exits hands the
/// `\e[200~` wrapper to whatever the user runs next, which is Ducky's mess in
/// somebody else's program.
fn disable_bracketed_paste() {
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
}

/// Bracketed paste, held for exactly as long as this lives.
///
/// A guard rather than a pair of calls so that a panic gives the mode back
/// too. Ratatui's own panic hook leaves the alternate screen and raw mode, and
/// knows nothing about this one — so a crash used to leave the shell wrapping
/// every paste in `\e[200~`, which is the one terminal mess Ducky's exit path
/// otherwise takes care never to make. Unwinding runs this destructor; the
/// hook does not have to know.
pub(super) struct Capture;

impl Capture {
    pub(super) fn new() -> Self {
        enable_bracketed_paste();
        Self
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        disable_bracketed_paste();
    }
}

impl<'a> App<'a> {
    /// Text the terminal handed over whole.
    pub(super) fn paste(&mut self, text: String) {
        let text = normalize(&text);
        if text.is_empty() {
            return;
        }
        let lines = text.lines().count();
        if lines <= SUMMARY_LINES {
            self.insert_chunk(&text);
            return;
        }
        let id = self.pastes.len() + 1;
        self.insert_chunk(&placeholder(id, lines));
        self.pastes.push(Pasted {
            id,
            body: text,
            lines,
        });
        // The chip says how much; this says how to see it. Nothing else on the
        // screen would have mentioned the key, and a chip nobody can open is a
        // chip nobody trusts.
        self.toast(
            ToastLevel::Info,
            format!("{lines} lines pasted · Ctrl+T shows them in full"),
        );
    }

    /// A paste arriving somewhere that is not the composer.
    ///
    /// A dialog, the picker, a panel and the diff viewer are all on screen
    /// *instead of* the composer, and the queued strip is a list rather than a
    /// text box. Dropping the text is the honest answer: a question is not
    /// somewhere to paste, and text quietly joining a draft nobody could see
    /// arrive is worse than nothing happening.
    pub(super) fn paste_event(&mut self, text: String) {
        if self.diff.is_some()
            || self.interaction_dialog.is_some()
            || self.trust_dialog.is_some()
            || self.workspace_dialog.is_some()
            || self.resume_picker.is_some()
            || self.panel.is_some()
            || self.composer_focus == ComposerFocus::Queued
        {
            return;
        }
        // The session strip is a shortcut rather than a mode, and it already
        // gives way to anything typed. A paste is typing.
        self.composer_focus = ComposerFocus::Input;
        self.paste(text);
    }

    /// Ctrl+V is shared by idle and streaming composer readers.
    pub(super) fn paste_clipboard(&mut self) {
        if self.diff.is_some()
            || self.interaction_dialog.is_some()
            || self.trust_dialog.is_some()
            || self.workspace_dialog.is_some()
            || self.resume_picker.is_some()
            || self.panel.is_some()
            || self.composer_focus == ComposerFocus::Queued
        {
            return;
        }
        let contents = if self.clipboard_reads {
            clipboard::read()
        } else {
            self.clipboard_paste
                .take()
                .ok_or_else(|| anyhow::anyhow!("No fixture clipboard contents"))
        };
        let result = contents.and_then(|contents| match contents {
            clipboard::Paste::Text(text) => {
                self.paste_event(text);
                Ok(())
            }
            clipboard::Paste::Image {
                width,
                height,
                rgba,
            } => self.paste_image(width, height, &rgba),
        });
        if let Err(error) = result {
            self.toast(
                ToastLevel::Warning,
                format!("Cannot paste clipboard: {error}"),
            );
        }
    }

    fn paste_image(&mut self, width: usize, height: usize, rgba: &[u8]) -> Result<()> {
        use sha2::{Digest, Sha256};
        let bytes = png_image(width, height, rgba)?;
        anyhow::ensure!(
            bytes.len() <= 5 * 1024 * 1024,
            "Clipboard image exceeds the 5 MiB encoded image limit"
        );
        let directory = self.orchestrator.attachment_directory();
        std::fs::create_dir_all(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        }
        let digest = Sha256::digest(&bytes);
        let name: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = directory.join(format!("{name}.png"));
        // Publish a complete private file atomically; a failed write leaves the draft intact.
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.persist(&path).map_err(|error| error.error)?;
        let chip = format!(
            "[#{} image {}×{}]",
            self.image_pastes.len() + 1,
            width,
            height
        );
        self.composer_focus = ComposerFocus::Input;
        self.insert_chunk(&chip);
        self.image_pastes.push(ImagePaste {
            chip,
            image: crate::provider::ImageAttachment {
                path,
                media_type: "image/png".into(),
            },
        });
        self.toast(
            ToastLevel::Info,
            "Image attached · Backspace removes it · Ctrl+Z undoes",
        );
        Ok(())
    }

    /// Only intact chips attach images. Editing or deleting a chip removes its input.
    pub(super) fn expand_images(
        &self,
        text: &str,
    ) -> (String, Vec<crate::provider::ImageAttachment>) {
        let mut expanded = String::with_capacity(text.len());
        let mut remaining = text;
        let mut images = Vec::new();
        while let Some((offset, pasted)) = self
            .image_pastes
            .iter()
            .filter_map(|pasted| remaining.find(&pasted.chip).map(|offset| (offset, pasted)))
            .min_by_key(|(offset, _)| *offset)
        {
            expanded.push_str(&remaining[..offset]);
            images.push(pasted.image.clone());
            expanded.push_str(&format!("[image {}]", images.len()));
            remaining = &remaining[offset + pasted.chip.len()..];
        }
        expanded.push_str(remaining);
        (expanded, images)
    }

    pub(super) fn retry_image_chips(&mut self, text: String) -> String {
        let images = self
            .entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::User { images, .. } => Some(images.clone()),
                _ => None,
            })
            .unwrap_or_default();
        self.image_chips(text, &images)
    }

    pub(super) fn image_chips(
        &mut self,
        text: String,
        images: &[crate::provider::ImageAttachment],
    ) -> String {
        let mut text = text;
        for (index, image) in images.iter().cloned().enumerate() {
            // Each occurrence is distinct even if its pixels match another image.
            let chip = format!("[#{} image]", self.image_pastes.len() + 1);
            self.image_pastes.push(ImagePaste {
                chip: chip.clone(),
                image,
            });
            let marker = format!("[image {}]", index + 1);
            if text.contains(&marker) {
                text = text.replace(&marker, &chip);
            } else {
                text.push(' ');
                text.push_str(&chip);
            }
        }
        text
    }

    /// Delete an image chip as one undoable edit when the caret touches it.
    pub(super) fn remove_image_chip(&mut self, backwards: bool) -> bool {
        let range = self.image_pastes.iter().find_map(|image| {
            self.input
                .match_indices(&image.chip)
                .find_map(|(byte, chip)| {
                    let start = self.input[..byte].chars().count();
                    let end = start + chip.chars().count();
                    ((backwards && self.cursor > start && self.cursor <= end)
                        || (!backwards && self.cursor >= start && self.cursor < end))
                        .then_some((start, end))
                })
        });
        if let Some((start, end)) = range {
            let mut input = self.input.clone();
            input.replace_range(char_byte(&input, start)..char_byte(&input, end), "");
            self.set_draft(input);
            self.cursor = start;
            return true;
        }
        false
    }

    /// The draft as it will be sent: every chip replaced by the paste behind it.
    ///
    /// Only ids the registry knows expand, so text that merely looks like a chip
    /// is left alone — someone writing `[#4 pasted 9 lines]` in a message *about*
    /// this feature meant those words.
    pub(super) fn expand_pastes(&self, text: &str) -> String {
        let mut expanded = text.to_owned();
        for paste in &self.pastes {
            expanded = expanded.replace(&placeholder(paste.id, paste.lines), &paste.body);
        }
        expanded
    }

    /// Ctrl+T: show the draft's chips in full, or fold them back up.
    ///
    /// This edits the draft rather than changing how it is drawn. The caret has
    /// to land where its text is (see [`cursor_position`]), and a box drawing
    /// something other than what it holds cannot promise that. So it is an edit,
    /// it is one undo step, and Ctrl+Z is a second way back from it.
    pub(super) fn toggle_paste_summary(&mut self) {
        let expanded = self.expand_pastes(&self.input);
        if expanded != self.input {
            let shown = self
                .pastes
                .iter()
                .filter(|paste| self.input.contains(&placeholder(paste.id, paste.lines)))
                .count();
            self.set_draft(expanded);
            self.toast(
                ToastLevel::Info,
                format!("{} shown in full", pastes_label(shown)),
            );
            return;
        }
        // Nothing to expand, so this is the way back. A body still recognisable
        // as the paste it came from folds up again; one the user has edited is
        // their own text now, not a chip, and it stays where it is.
        let mut collapsed = self.input.clone();
        let mut folded = 0;
        for paste in &self.pastes {
            if collapsed.contains(&paste.body) {
                collapsed = collapsed.replace(&paste.body, &placeholder(paste.id, paste.lines));
                folded += 1;
            }
        }
        if folded == 0 {
            self.toast(
                ToastLevel::Info,
                "Nothing has been pasted into this message",
            );
            return;
        }
        self.set_draft(collapsed);
        self.toast(
            ToastLevel::Info,
            format!("{} collapsed", pastes_label(folded)),
        );
    }

    /// Where the chips are, in characters over the whole draft, so that a row can
    /// light the part of one that falls in it. The same measure a selection is
    /// kept in, for the same reason: a row knows nothing about either.
    pub(super) fn chip_ranges(&self, text: &str) -> Vec<(usize, usize)> {
        let mut ranges = Vec::new();
        let chips = self
            .pastes
            .iter()
            .map(|paste| placeholder(paste.id, paste.lines))
            .chain(self.image_pastes.iter().map(|image| image.chip.clone()));
        for chip in chips {
            let mut searched = 0;
            while let Some(found) = text[searched..].find(&chip) {
                let start = text[..searched + found].chars().count();
                ranges.push((start, start + chip.chars().count()));
                searched += found + chip.len();
            }
        }
        ranges
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn fixture() -> (tempfile::TempDir, Orchestrator) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store)
            .with_usage_database(temp.path().join("usage.db"))
            .without_native_usage();
        (temp, orchestrator)
    }

    fn wall(lines: usize) -> String {
        (0..lines)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The size that motivates the whole module: what the user pasted has to be
    /// what the provider is asked about, however little of it is on screen.
    #[test]
    fn a_big_paste_stands_behind_a_chip_and_is_sent_whole() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let body = wall(500);

        app.input = "explain ".into();
        app.cursor = 8;
        app.paste(body.clone());

        assert_eq!(app.input, "explain [#1 pasted 500 lines]");
        assert_eq!(app.expand_pastes(&app.input), format!("explain {body}"));
    }

    /// A paste small enough to read in the box is not worth hiding.
    #[test]
    fn a_small_paste_is_simply_text() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.paste("one\ntwo\nthree".into());

        assert_eq!(app.input, "one\ntwo\nthree");
        assert!(app.pastes.is_empty(), "nothing to hold aside");
    }

    /// The terminal's `\r` is Ducky's `\n`: the composer wraps on one and draws
    /// nothing for the other.
    #[test]
    fn carriage_returns_arrive_as_newlines() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.paste("one\r\ntwo\rthree".into());

        assert_eq!(app.input, "one\ntwo\nthree");
    }

    /// One paste, one step. A paste is a thing the user did once.
    #[test]
    fn one_undo_takes_the_whole_paste_back() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.input = "review this".into();
        app.cursor = 11;
        app.paste(wall(500));
        app.undo();

        assert_eq!(app.input, "review this");
        assert_eq!(app.cursor, 11);
    }

    #[test]
    fn the_toggle_shows_a_paste_and_folds_it_back() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let body = wall(20);

        app.paste(body.clone());
        assert_eq!(app.input, "[#1 pasted 20 lines]");

        app.toggle_paste_summary();
        assert_eq!(app.input, body, "shown in full");

        app.toggle_paste_summary();
        assert_eq!(app.input, "[#1 pasted 20 lines]", "and folded back up");
    }

    /// A body the user has edited is their text, not a chip. Folding it back up
    /// would send the *original* paste, which is not what is in the box.
    #[test]
    fn an_edited_body_is_not_folded_back_up() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.paste(wall(20));
        app.toggle_paste_summary();
        app.input.push_str("\nand one more");
        app.toggle_paste_summary();

        assert!(
            app.input.ends_with("and one more"),
            "the draft is left as the user has it: {}",
            app.input
        );
    }

    /// The registry is the only thing that makes a chip a chip. Text that looks
    /// like one and stands for nothing is a message about pasting.
    #[test]
    fn text_that_merely_looks_like_a_chip_is_left_alone() {
        let (_temp, orchestrator) = fixture();
        let app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        let typed = "why does [#1 pasted 500 lines] appear in my prompt?";
        assert_eq!(app.expand_pastes(typed), typed);
    }

    /// Undo can put a chip back long after its message was sent, and a queued
    /// message can hold one for the length of a turn. A body dropped while a
    /// chip naming it is still reachable would send the user the placeholder
    /// instead of their text.
    #[test]
    fn a_paste_outlives_the_draft_that_held_it() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let body = wall(30);

        app.paste(body.clone());
        let sent = app.input.clone();
        app.reset_draft();

        assert_eq!(app.expand_pastes(&sent), body, "still expandable when sent");
    }

    /// Two pastes in one message keep their own identities, and the second does
    /// not take the first's place.
    #[test]
    fn chips_are_told_apart() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let (first, second) = (wall(10), wall(20));

        app.paste(first.clone());
        app.insert(' ');
        app.paste(second.clone());

        assert_eq!(app.input, "[#1 pasted 10 lines] [#2 pasted 20 lines]");
        assert_eq!(
            app.expand_pastes(&app.input),
            format!("{first} {second}"),
            "each chip expands to its own body"
        );
    }

    /// The chip is text, so the composer's keys reach it like any other. Nothing
    /// here is special-cased; that is the point of putting it in the draft.
    #[test]
    fn a_chip_is_ordinary_text_to_the_composer() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.paste(wall(500));
        app.backspace();

        assert_eq!(app.input, "[#1 pasted 500 lines");
        assert_eq!(
            app.expand_pastes(&app.input),
            "[#1 pasted 500 lines",
            "and a broken chip stands for nothing: it is the text it now is"
        );
    }

    #[test]
    fn a_chip_is_found_for_drawing() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.input = "look at ".into();
        app.cursor = 8;
        app.paste(wall(500));
        app.insert_chunk(" please");

        assert_eq!(app.chip_ranges(&app.input), vec![(8, 29)]);
    }

    /// A paste is composer input, and a question is not the composer.
    #[test]
    fn a_paste_into_a_dialog_goes_nowhere() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.panel = Some(Panel::new(Tab::Status));
        app.paste_event("pasted".into());

        assert!(app.input.is_empty(), "the draft is untouched");
    }
}
