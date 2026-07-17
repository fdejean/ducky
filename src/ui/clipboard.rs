//! Putting text on the user's clipboard, from inside a full-screen terminal.
//!
//! Ducky asks the *terminal* to do it, with OSC 52, rather than talking to a
//! clipboard daemon. A clipboard library reaches the X11 or Wayland socket of
//! the machine Ducky is running on, which is the wrong machine the moment
//! someone runs Ducky over SSH — the clipboard they mean is the one on the
//! laptop in front of them, and the terminal is the only thing that spans both.
//!
//! The cost is that this is a request, not a call: the terminal grants it, and
//! it may not.
//!
//! * xterm needs `allowWindowOps`, and caps the payload near 74 KB.
//! * tmux needs `set-clipboard on`; screen needs its own passthrough.
//! * Some terminals refuse writes outright, as a security position — a program
//!   that can silently rewrite your clipboard is a program that can swap the
//!   command you are about to paste into a shell.
//!
//! Nothing comes back either way, so [`copy`] reports what it *sent*. Saying
//! "copied" would be a claim Ducky is not in a position to make.

use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::Write;

/// The payload size past which the common terminals start refusing. Reported
/// rather than enforced: a terminal that accepts more should be allowed to.
const LIKELY_LIMIT: usize = 74_994;

/// Ask the terminal to put `text` on the system clipboard.
///
/// Returns the number of base64 bytes sent, which is the only fact Ducky has.
pub(super) fn copy(text: &str) -> Result<usize> {
    write_osc52(&mut std::io::stdout(), text)
}

/// Split from [`copy`] so the escape can be tested: the terminal it is normally
/// written to is not something a test can read back.
fn write_osc52(out: &mut impl Write, text: &str) -> Result<usize> {
    let encoded = STANDARD.encode(text);
    // `c` is the selection: the clipboard proper, rather than the X primary.
    write!(out, "\x1b]52;c;{encoded}\x07")?;
    out.flush()?;
    Ok(encoded.len())
}

/// Whether a payload is large enough that a terminal is likely to drop it.
pub(super) fn is_oversized(sent: usize) -> bool {
    sent > LIKELY_LIMIT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(text: &str) -> String {
        let mut out = Vec::new();
        write_osc52(&mut out, text).unwrap();
        String::from_utf8(out).unwrap()
    }

    /// The escape *is* the feature — there is no reply to check it against, and
    /// a terminal given a malformed one simply does nothing. Pin the bytes so a
    /// change to them has to be a deliberate one.
    #[test]
    fn text_goes_out_base64_encoded_in_an_osc_52_escape() {
        assert_eq!(sent("hi"), "\x1b]52;c;aGk=\x07");
    }

    /// A transcript is full of newlines and box-drawing, and the encoding is
    /// what keeps them from being read as terminal instructions on the way past.
    #[test]
    fn a_multiline_transcript_survives_the_encoding() {
        let transcript = "you\nfix the parser\n\n└────────\n";
        let escape = sent(transcript);
        let payload = escape
            .strip_prefix("\x1b]52;c;")
            .and_then(|rest| rest.strip_suffix('\x07'))
            .expect("the escape brackets the payload");
        assert!(
            !payload.contains('\n') && !payload.contains('\x1b'),
            "nothing in the payload may be mistaken for an escape: {payload}"
        );
        assert_eq!(
            String::from_utf8(STANDARD.decode(payload).unwrap()).unwrap(),
            transcript,
            "and it has to arrive as it left"
        );
    }

    #[test]
    fn the_size_warning_only_fires_past_the_common_limit() {
        assert!(!is_oversized(LIKELY_LIMIT));
        assert!(is_oversized(LIKELY_LIMIT + 1));
    }
}
