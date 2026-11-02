//! Telling the user something when they have stopped watching the screen: that
//! a turn ended, and what this window is.
//!
//! Ducky's premise is spending four subscriptions on work that takes minutes, so
//! the moment a turn ends is the moment the user is most likely to be somewhere
//! else. This is the closing beat the interface otherwise doesn't have.
//!
//! Sent as OSC 9, which asks the terminal to raise the notification, for the
//! same reason [`super::clipboard`] uses OSC 52: over SSH the machine that
//! should show it is the one at the user's desk, not the one Ducky runs on. A
//! terminal that does not know the escape silently drops it — kitty and urxvt
//! use different ones — so this is best-effort, and never worth failing a turn
//! over. The title below is the same bargain.

use anyhow::Result;
use std::io::Write;
use std::time::Duration;

/// Turns shorter than this pass without a word: the user is still looking at the
/// screen they pressed Enter on, and telling them what they just watched happen
/// is how a notification becomes noise to be turned off.
pub(super) const QUIET_UNDER: Duration = Duration::from_secs(15);

pub(super) fn notify(message: &str) -> Result<()> {
    write_osc9(&mut std::io::stdout(), message)
}

/// Split from [`notify`] so the escape can be tested; the terminal it normally
/// goes to is not something a test can read back.
fn write_osc9(out: &mut impl Write, message: &str) -> Result<()> {
    // The message runs to a BEL and is not encoded, so anything control-shaped
    // inside it would be read as instructions to the terminal rather than as
    // text. Model and provider names reach this, and they are not Ducky's to
    // vouch for.
    let message: String = message.chars().filter(|c| !c.is_control()).collect();
    write!(out, "\x1b]9;{message}\x07")?;
    out.flush()?;
    Ok(())
}

/// Name the window, so a tabbed terminal with four Duckies in it is navigable.
pub(super) fn set_title(title: &str) -> Result<()> {
    write_title(&mut std::io::stdout(), title)
}

/// Borrow the title, and hand it back on the way out.
///
/// The terminal's own stack (`CSI 22;2t` / `CSI 23;2t`), because Ducky has no
/// way to ask what the title was and so no way to put it back itself. A terminal
/// without the stack ignores both and keeps whatever Ducky last set — which is
/// the same thing that happens today, so nothing is lost by asking.
///
/// A guard, so that the title comes back on a panic as well as on the way out:
/// unwinding runs the destructor, and ratatui's panic hook does not know the
/// title was ever borrowed.
pub(super) struct TitleLease;

impl TitleLease {
    pub(super) fn new() -> Self {
        let _ = write!(std::io::stdout(), "\x1b[22;2t");
        Self
    }
}

impl Drop for TitleLease {
    fn drop(&mut self) {
        let _ = write!(std::io::stdout(), "\x1b[23;2t");
        let _ = std::io::stdout().flush();
    }
}

fn write_title(out: &mut impl Write, title: &str) -> Result<()> {
    // A directory name is no more Ducky's to vouch for than a model name is:
    // see `write_osc9`. A project called `$'\e]0;'` is a strange thing to do and
    // not a reason to hand the terminal instructions.
    let title: String = title.chars().filter(|c| !c.is_control()).collect();
    write!(out, "\x1b]2;{title}\x07")?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(message: &str) -> String {
        let mut out = Vec::new();
        write_osc9(&mut out, message).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn titled(title: &str) -> String {
        let mut out = Vec::new();
        write_title(&mut out, title).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_title_goes_out_as_osc_2() {
        assert_eq!(titled("ducky · claude"), "\x1b]2;ducky · claude\x07");
    }

    /// The title carries a directory name, which is a string off the filesystem.
    #[test]
    fn control_characters_cannot_ride_along_in_a_title() {
        let escape = titled("proj\x07\x1b]0;pwned\x07");
        assert_eq!(escape.matches('\x07').count(), 1, "{escape:?}");
        assert!(!escape.contains("\x1b]0;"), "{escape:?}");
    }

    #[test]
    fn a_message_goes_out_as_osc_9() {
        assert_eq!(
            sent("Ducky: finished in 2m 04s"),
            "\x1b]9;Ducky: finished in 2m 04s\x07"
        );
    }

    /// The payload is not encoded, so a control character in a model name would
    /// end the escape early and let the rest through as terminal instructions.
    #[test]
    fn control_characters_cannot_ride_along_in_a_message() {
        let escape = sent("done\x07 rm -rf /\x1b]0;pwned\x07");
        assert_eq!(
            escape.matches('\x07').count(),
            1,
            "exactly one BEL, the one that ends the escape: {escape:?}"
        );
        assert!(!escape.contains("\x1b]0;"), "no second escape: {escape:?}");
    }
}
