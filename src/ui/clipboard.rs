//! Copy locally through the desktop clipboard, remotely through the terminal.
//!
//! Native ownership stays alive for the UI thread's lifetime so Linux paste
//! requests can still retrieve the text after `copy` returns. SSH and terminal
//! multiplexers use OSC 52 to reach the user's terminal instead of this host's
//! desktop. OSC 52 is also the fallback when no desktop clipboard is available;
//! its success means the request was written, never that a terminal accepted it.

use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{cell::RefCell, io::Write};

thread_local! {
    static DESKTOP: RefCell<Option<arboard::Clipboard>> = const { RefCell::new(None) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CopyOutcome {
    Native,
    Terminal { sent: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Destination {
    Desktop,
    Terminal,
}

/// Clipboard contents, owned before the desktop connection is released.
#[derive(Clone)]
pub(super) enum Paste {
    Text(String),
    Image {
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
}

/// Read images before text: some desktops offer both for the same image.
/// Remote clipboard reads cannot reach the user's desktop through OSC 52.
pub(super) fn read() -> Result<Paste> {
    anyhow::ensure!(
        destination(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
            == Destination::Desktop,
        "Clipboard image paste is available in a local desktop terminal. Paste text through your terminal remotely."
    );
    DESKTOP.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(arboard::Clipboard::new()?);
        }
        let clipboard = slot.as_mut().expect("initialized clipboard");
        if let Ok(image) = clipboard.get_image() {
            return Ok(Paste::Image {
                width: image.width,
                height: image.height,
                rgba: image.bytes.into_owned(),
            });
        }
        Ok(Paste::Text(clipboard.get_text()?))
    })
}

/// Remote sessions and multiplexers must target the terminal's clipboard.
/// The lookup is injected so routing tests never inspect or mutate host state.
fn destination(mut present: impl FnMut(&str) -> bool) -> Destination {
    if ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "TMUX", "STY"]
        .into_iter()
        .any(&mut present)
    {
        Destination::Terminal
    } else {
        Destination::Desktop
    }
}

fn copy_desktop(text: &str) -> Result<()> {
    DESKTOP.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(arboard::Clipboard::new()?);
        }
        if let Some(clipboard) = slot.as_mut()
            && let Err(error) = clipboard.set_text(text)
        {
            // A desktop connection can disappear. Retry initialization on
            // the next user copy instead of retaining a failed connection.
            *slot = None;
            return Err(error.into());
        }
        Ok(())
    })
}

/// Copy text, distinguishing a confirmed native write from an OSC 52 request.
pub(super) fn copy(text: &str) -> Result<CopyOutcome> {
    let destination =
        destination(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    copy_with(text, destination, copy_desktop, &mut std::io::stdout())
}

/// Inject both I/O boundaries: normal tests never open a display or a terminal.
fn copy_with(
    text: &str,
    destination: Destination,
    mut native: impl FnMut(&str) -> Result<()>,
    terminal: &mut impl Write,
) -> Result<CopyOutcome> {
    if destination == Destination::Desktop && native(text).is_ok() {
        return Ok(CopyOutcome::Native);
    }
    write_osc52(terminal, text).map(|sent| CopyOutcome::Terminal { sent })
}

/// The payload size past which the common terminals start refusing. Reported
/// rather than enforced: a terminal that accepts more should be allowed to.
const LIKELY_LIMIT: usize = 74_994;

/// Terminal fallback, separated so its exact escape can be tested.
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

    #[test]
    fn local_copy_is_confirmed_without_writing_terminal_sequences() {
        let mut offered = Vec::new();
        let mut terminal = Vec::new();
        let result = copy_with(
            "hello 資料",
            Destination::Desktop,
            |text| {
                offered.push(text.to_owned());
                Ok(())
            },
            &mut terminal,
        )
        .unwrap();
        assert_eq!(result, CopyOutcome::Native);
        assert_eq!(offered, ["hello 資料"]);
        assert!(terminal.is_empty());
    }

    #[test]
    fn every_remote_or_multiplexer_marker_targets_the_terminal_only() {
        for marker in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "TMUX", "STY"] {
            let target = destination(|name| name == marker);
            assert_eq!(target, Destination::Terminal);
            let mut terminal = Vec::new();
            let result = copy_with(
                "hi",
                target,
                |_| panic!("must not open a remote display"),
                &mut terminal,
            )
            .unwrap();
            assert_eq!(result, CopyOutcome::Terminal { sent: 4 });
            assert_eq!(terminal, sent("hi").as_bytes());
        }
        assert_eq!(destination(|_| false), Destination::Desktop);
    }

    #[test]
    fn unavailable_desktop_falls_back_to_an_honest_terminal_request() {
        let mut terminal = Vec::new();
        let result = copy_with(
            "hi",
            Destination::Desktop,
            |_| anyhow::bail!("display unavailable"),
            &mut terminal,
        )
        .unwrap();
        assert_eq!(result, CopyOutcome::Terminal { sent: 4 });
        assert_eq!(terminal, sent("hi").as_bytes());
    }

    #[test]
    fn terminal_write_failures_are_reported() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(copy_with("hi", Destination::Terminal, |_| Ok(()), &mut Broken).is_err());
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
