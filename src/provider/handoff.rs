//! Handing the terminal over to a provider's own interactive CLI.
//!
//! Ducky stops drawing, the provider takes the screen, and on exit Ducky paints
//! its frame back over it inside a synchronized update — so the shell underneath
//! is never exposed between the two interfaces.

use crate::{orchestrator::NativeSessionSpec, provider::ProviderId};
use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(not(unix))]
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
#[cfg(all(unix, test))]
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
#[cfg(unix)]
use nix::fcntl::{FcntlArg, OFlag, fcntl};
#[cfg(unix)]
use std::os::fd::AsRawFd;

const IO_POLL: Duration = Duration::from_millis(8);
const EXIT_DRAIN: Duration = Duration::from_millis(64);
/// Keep enough raw TUI output to reconstruct a detached provider frame.
const SCREEN_REPLAY_LIMIT: usize = 1_048_576;
/// The key that returns to Ducky without ending the provider session: Ctrl-B
/// (`0x02`). Ducky's outer terminal is in raw mode during a
/// handoff, so it arrives as a plain byte that the
/// provider CLI itself never binds, which is exactly why it is safe to steal.
const DETACH: u8 = 0x02;
/// `Ctrl-B` as reported by terminals using CSI-u or modifyOtherKeys. A provider
/// can enable either protocol on the outer terminal while it owns the screen.
const ENHANCED_DETACH_SEQUENCES: [&[u8]; 2] = [b"\x1b[98;5u", b"\x1b[27;5;98~"];
/// How the detach key reads to a person, for hints and status lines.
pub const DETACH_KEY: &str = "Ctrl-B";
const NESTED_SCREEN_SEQUENCES: [&[u8]; 6] = [
    b"\x1b[?47h",
    b"\x1b[?47l",
    b"\x1b[?1047h",
    b"\x1b[?1047l",
    b"\x1b[?1049h",
    b"\x1b[?1049l",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeExitStatus {
    success: bool,
    code: Option<i32>,
}

impl NativeExitStatus {
    pub fn success(self) -> bool {
        self.success
    }

    pub fn code(self) -> Option<i32> {
        self.code
    }

    pub fn from_process(status: std::process::ExitStatus) -> Self {
        Self {
            success: status.success(),
            code: status.code(),
        }
    }
}

/// How an attached provider session ended.
///
/// The distinction is the whole point of detaching: an [`Exited`](Self::Exited)
/// session is gone, while a [`Detached`](Self::Detached) one is still running and
/// can be attached to again — so Ducky must keep it alive rather than reap it.
#[derive(Debug)]
pub enum SessionOutcome {
    /// The user pressed the detach key. The child is still running.
    Detached,
    /// The provider process ended on its own.
    Exited(NativeExitStatus),
}

pub struct PreparedNativeSession {
    provider: ProviderId,
    native_id: String,
    master: Option<Box<dyn MasterPty + Send>>,
    writer: Option<Box<dyn Write + Send>>,
    child: Option<Box<dyn Child + Send>>,
    output: Receiver<Vec<u8>>,
    reader: Option<JoinHandle<()>>,
    ready: Arc<AtomicBool>,
    finished: bool,
    /// Raw provider output already painted on the terminal, for re-attachment.
    screen_replay: Vec<u8>,
}

impl PreparedNativeSession {
    pub fn spawn(
        spec: &NativeSessionSpec,
        native_id: &str,
        cwd: &Path,
        size: (u16, u16),
    ) -> Result<Self> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(pty_size(size))
            .context("opening provider pseudo-terminal")?;
        let mut command = CommandBuilder::new(&spec.command);
        command.args(&spec.args);
        command.cwd(cwd);
        for (key, value) in &spec.environment {
            command.env(key, value);
        }
        let child = pair
            .slave
            .spawn_command(command)
            .with_context(|| format!("prewarming {} session", spec.provider))?;
        drop(pair.slave);

        let mut source = pair
            .master
            .try_clone_reader()
            .context("cloning provider PTY reader")?;
        let writer = pair
            .master
            .take_writer()
            .context("opening provider PTY writer")?;
        let (sender, output) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        let reader_ready = Arc::clone(&ready);
        let reader = thread::Builder::new()
            .name("ducky-provider-pty".into())
            .spawn(move || {
                let mut buffer = [0_u8; 8192];
                let mut filter = ProviderOutputFilter::default();
                loop {
                    match source.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(length) => {
                            let output = filter.push(&buffer[..length]);
                            if output.is_empty() {
                                continue;
                            }
                            reader_ready.store(true, Ordering::Release);
                            if sender.send(output).is_err() {
                                break;
                            }
                        }
                    }
                }
                let trailing = filter.finish();
                if !trailing.is_empty() {
                    let _ = sender.send(trailing);
                }
            })
            .context("starting provider PTY reader")?;

        Ok(Self {
            provider: spec.provider,
            native_id: native_id.to_owned(),
            master: Some(pair.master),
            writer: Some(writer),
            child: Some(child),
            output,
            reader: Some(reader),
            ready,
            finished: false,
            screen_replay: Vec::new(),
        })
    }

    fn remember_screen_output(&mut self, output: &[u8]) {
        if output.len() > SCREEN_REPLAY_LIMIT {
            self.screen_replay.clear();
            return;
        }
        if self.screen_replay.len().saturating_add(output.len()) > SCREEN_REPLAY_LIMIT {
            self.screen_replay.clear();
        }
        self.screen_replay.extend_from_slice(output);
    }

    pub fn matches(&self, provider: ProviderId, native_id: &str) -> bool {
        self.provider == provider && self.native_id == native_id
    }

    /// Follow a migration already verified by the provider-history reader. The
    /// process itself is unchanged: reattaching should return to this live CLI
    /// rather than opening another writer under its canonical session id.
    pub fn reassociate(&mut self, provider: ProviderId, from: &str, to: &str) -> bool {
        if from != to && !to.is_empty() && self.matches(provider, from) {
            self.native_id = to.to_owned();
            true
        } else {
            false
        }
    }

    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// Keep a detached prewarmed provider in step with the terminal so its first
    /// attached frame is already laid out for the current size.
    pub fn resize(&self, size: (u16, u16)) {
        if let Some(master) = self.master.as_ref() {
            let _ = master.resize(pty_size(size));
        }
    }

    pub fn interact(&mut self) -> Result<SessionOutcome> {
        let mut size = crossterm::terminal::size().unwrap_or((80, 24));
        let master = self
            .master
            .as_ref()
            .context("provider PTY is unavailable")?;
        // Two resizes, not one, so the provider always repaints from scratch.
        // When re-attaching a detached session, Ducky has drawn over the frame
        // the provider last rendered, and Linux only raises SIGWINCH on a genuine
        // size change — so a resize to the same size would leave a stale screen.
        // A one-row-smaller transient size guarantees the change, then we settle
        // on the true size and the provider redraws for it.
        let nudge = (size.0, size.1.saturating_sub(1).max(1));
        master
            .resize(pty_size(nudge))
            .context("resizing provider PTY")?;
        master
            .resize(pty_size(size))
            .context("resizing provider PTY")?;

        let _restore_terminal = NativeTerminalGuard;
        let mut stdout = std::io::stdout().lock();
        // Always clear Ducky, including a cold CLI with no buffered output yet.
        stdout.write_all(b"\x1b[?2026h\x1b[0m\x1b[r\x1b[2J\x1b[H")?;
        write_native_hint(&mut stdout, size)?;
        // Set when the user asks to return to Ducky; the child keeps running.
        let mut detached = false;
        let mut exit = None;
        let mut exit_deadline = None;
        let mut output_closed = false;
        let restoring_screen = !self.screen_replay.is_empty();
        let mut initial_screen = Vec::new();
        loop {
            match self.output.try_recv() {
                Ok(bytes) => initial_screen.extend_from_slice(&bytes),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    output_closed = true;
                    break;
                }
            }
        }
        if restoring_screen || !initial_screen.is_empty() {
            // A detached provider keeps drawing into its private PTY while Ducky
            // owns the real screen. Codex redraws incrementally on re-attach, so
            // recreate its last frame before relaying any newly buffered output.
            // Modern terminals hold synchronized updates until the matching end
            // marker. Unsupported terminals safely ignore these sequences.
            if restoring_screen {
                stdout.write_all(&self.screen_replay)?;
            }
            if !initial_screen.is_empty() {
                self.remember_screen_output(&initial_screen);
                stdout.write_all(&initial_screen)?;
            }
        }
        write_native_hint(&mut stdout, size)?;
        stdout.write_all(b"\x1b[?2026l")?;
        stdout.flush().context("flushing prepared provider UI")?;
        #[cfg(unix)]
        let stdin_handle = std::io::stdin();
        #[cfg(unix)]
        let mut stdin = stdin_handle.lock();
        #[cfg(unix)]
        let _stdin_mode = NonblockingStdin::enable(stdin.as_raw_fd())?;
        #[cfg(unix)]
        let mut input_buffer = [0_u8; 8192];
        while exit.is_none() || !output_closed {
            let mut painted = false;
            loop {
                match self.output.try_recv() {
                    Ok(bytes) => {
                        self.remember_screen_output(&bytes);
                        stdout.write_all(&bytes).context("rendering provider UI")?;
                        painted = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        output_closed = true;
                        break;
                    }
                }
            }
            if painted {
                write_native_hint(&mut stdout, size)?;
            }
            stdout.flush().context("flushing provider UI")?;

            if exit.is_none() {
                exit = self
                    .child
                    .as_mut()
                    .context("provider process is unavailable")?
                    .try_wait()
                    .context("checking provider process")?;
                if exit.is_some() {
                    exit_deadline = Some(Instant::now() + EXIT_DRAIN);
                }
            }
            if exit.is_some() {
                if output_closed || exit_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                {
                    break;
                }
                thread::sleep(IO_POLL);
                continue;
            }

            #[cfg(not(unix))]
            if event::poll(IO_POLL).context("polling provider input")? {
                let input = event::read().context("reading provider input")?;
                if let Event::Key(key) = input
                    && key.kind != KeyEventKind::Release
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                    && key.code == KeyCode::Char('b')
                {
                    // The detach key returns to Ducky; the child keeps running.
                    detached = true;
                    break;
                }
                if let Event::Resize(columns, rows) = input {
                    size = (columns, rows);
                    write_native_hint(&mut stdout, size)?;
                    self.master
                        .as_ref()
                        .context("provider PTY is unavailable")?
                        .resize(pty_size((columns, rows)))
                        .context("resizing provider PTY")?;
                } else if let Some(bytes) = encode_event(input) {
                    let writer = self
                        .writer
                        .as_mut()
                        .context("provider input is unavailable")?;
                    writer.write_all(&bytes).context("sending provider input")?;
                    writer.flush().context("flushing provider input")?;
                }
            }
            #[cfg(unix)]
            {
                match stdin.read(&mut input_buffer) {
                    Ok(0) => {}
                    Ok(length) => {
                        // Everything up to a detach key goes to the provider; the
                        // detach key itself is Ducky's, not the provider's, so it
                        // is never forwarded — anything typed after it in the same
                        // read is discarded rather than leaking into the session.
                        let (forward, hit_detach) = split_at_detach(&input_buffer[..length]);
                        detached |= hit_detach;
                        if !forward.is_empty() {
                            let writer = self
                                .writer
                                .as_mut()
                                .context("provider input is unavailable")?;
                            writer
                                .write_all(forward)
                                .context("sending provider input")?;
                            writer.flush().context("flushing provider input")?;
                        }
                        if detached {
                            break;
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) => return Err(error).context("reading terminal input"),
                }
                let current_size = crossterm::terminal::size().unwrap_or(size);
                if current_size != size {
                    size = current_size;
                    write_native_hint(&mut stdout, size)?;
                    self.master
                        .as_ref()
                        .context("provider PTY is unavailable")?
                        .resize(pty_size(size))
                        .context("resizing provider PTY")?;
                }
                thread::sleep(IO_POLL);
            }
        }

        // A detached child is left running: it is not finished, and reaping it —
        // or dropping the session — would kill the very thing the user wants to
        // return to.
        if detached {
            return Ok(SessionOutcome::Detached);
        }

        self.finished = true;
        let exit = exit.context("provider process ended without an exit status")?;
        Ok(SessionOutcome::Exited(NativeExitStatus {
            success: exit.success(),
            code: i32::try_from(exit.exit_code()).ok(),
        }))
    }
}

/// Reserve the last physical row for the way back to Ducky. Save the cursor
/// and its rendition so the hint never becomes part of provider output.
fn write_native_hint(output: &mut impl Write, (columns, rows): (u16, u16)) -> std::io::Result<()> {
    if rows < 2 {
        return Ok(());
    }
    let hint = " Ducky | Ctrl+B return to Ducky";
    write!(
        output,
        "\x1b7\x1b[1;{}r\x1b[{};1H\x1b[0;7m\x1b[2K{}\x1b8",
        rows - 1,
        rows,
        &hint[..hint.len().min(usize::from(columns))]
    )
}

struct NativeTerminalGuard;

impl Drop for NativeTerminalGuard {
    fn drop(&mut self) {
        // Native scroll margins must not constrain Ducky's next frame.
        let _ = std::io::stdout().write_all(b"\x1b[?2026l\x1b[r\x1b[0m");
    }
}

#[cfg(unix)]
struct NonblockingStdin {
    descriptor: i32,
    original: OFlag,
}

#[cfg(unix)]
impl NonblockingStdin {
    fn enable(descriptor: i32) -> Result<Self> {
        let original = OFlag::from_bits_truncate(
            fcntl(descriptor, FcntlArg::F_GETFL).context("reading terminal flags")?,
        );
        fcntl(descriptor, FcntlArg::F_SETFL(original | OFlag::O_NONBLOCK))
            .context("enabling nonblocking terminal input")?;
        Ok(Self {
            descriptor,
            original,
        })
    }
}

#[cfg(unix)]
impl Drop for NonblockingStdin {
    fn drop(&mut self) {
        let _ = fcntl(self.descriptor, FcntlArg::F_SETFL(self.original));
    }
}

impl Drop for PreparedNativeSession {
    fn drop(&mut self) {
        self.writer.take();
        if !self.finished
            && let Some(child) = self.child.as_mut()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.master.take();
        if let Some(reader) = self.reader.take()
            && reader.is_finished()
        {
            let _ = reader.join();
        }
    }
}

#[derive(Default)]
struct ProviderOutputFilter {
    pending: Vec<u8>,
}

impl ProviderOutputFilter {
    fn push(&mut self, input: &[u8]) -> Vec<u8> {
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(input);
        let mut output = Vec::with_capacity(data.len());
        let mut index = 0;
        while index < data.len() {
            if let Some(sequence) = NESTED_SCREEN_SEQUENCES
                .iter()
                .find(|sequence| data[index..].starts_with(sequence))
            {
                index += sequence.len();
                continue;
            }
            let remaining = &data[index..];
            if NESTED_SCREEN_SEQUENCES
                .iter()
                .any(|sequence| sequence.starts_with(remaining))
            {
                self.pending.extend_from_slice(remaining);
                break;
            }
            output.push(data[index]);
            index += 1;
        }
        output
    }

    fn finish(mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }
}

/// Splits a chunk of terminal input at the detach key: the bytes to forward to
/// the provider (everything before it) and whether the key was present. The
/// detach key and anything typed after it in the same read are dropped — they
/// belong to Ducky, not the session.
#[cfg(any(unix, test))]
fn split_at_detach(data: &[u8]) -> (&[u8], bool) {
    let direct = data.iter().position(|&byte| byte == DETACH);
    let enhanced = ENHANCED_DETACH_SEQUENCES
        .iter()
        .filter_map(|sequence| {
            data.windows(sequence.len())
                .position(|window| window == *sequence)
        })
        .min();
    match direct.into_iter().chain(enhanced).min() {
        Some(index) => (&data[..index], true),
        None => (data, false),
    }
}

fn pty_size((columns, rows): (u16, u16)) -> PtySize {
    PtySize {
        rows: rows.saturating_sub(1).max(1),
        cols: columns.max(1),
        pixel_width: 0,
        pixel_height: 0,
    }
}

#[cfg(not(unix))]
fn encode_event(event: Event) -> Option<Vec<u8>> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => encode_key(key),
        Event::Paste(text) => Some(text.into_bytes()),
        Event::FocusGained => Some(b"\x1b[I".to_vec()),
        Event::FocusLost => Some(b"\x1b[O".to_vec()),
        _ => None,
    }
}

#[cfg(any(not(unix), test))]
fn encode_key(key: KeyEvent) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    if key.modifiers.contains(KeyModifiers::ALT) {
        bytes.push(0x1b);
    }
    let sequence: &[u8] = match key.code {
        KeyCode::Enter => b"\r",
        KeyCode::Tab => b"\t",
        KeyCode::BackTab => b"\x1b[Z",
        KeyCode::Backspace => b"\x7f",
        KeyCode::Esc => b"\x1b",
        KeyCode::Left => b"\x1b[D",
        KeyCode::Right => b"\x1b[C",
        KeyCode::Up => b"\x1b[A",
        KeyCode::Down => b"\x1b[B",
        KeyCode::Home => b"\x1b[H",
        KeyCode::End => b"\x1b[F",
        KeyCode::Insert => b"\x1b[2~",
        KeyCode::Delete => b"\x1b[3~",
        KeyCode::PageUp => b"\x1b[5~",
        KeyCode::PageDown => b"\x1b[6~",
        KeyCode::Char(character) => {
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && let Some(control) = control_byte(character)
            {
                bytes.push(control);
                return Some(bytes);
            }
            let mut encoded = [0_u8; 4];
            bytes.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
            return Some(bytes);
        }
        _ => return None,
    };
    bytes.extend_from_slice(sequence);
    Some(bytes)
}

#[cfg(any(not(unix), test))]
fn control_byte(character: char) -> Option<u8> {
    match character {
        ' ' | '@' => Some(0),
        'a'..='z' => Some((character as u8) - b'a' + 1),
        'A'..='Z' => Some((character as u8) - b'A' + 1),
        '[' => Some(27),
        '\\' => Some(28),
        ']' => Some(29),
        '^' => Some(30),
        '_' => Some(31),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn prewarms_a_local_process_without_model_or_network_access() {
        let spec = NativeSessionSpec {
            provider: ProviderId::Claude,
            model: crate::provider::catalog::ResolvedModel {
                provider: ProviderId::Claude,
                id: "fixture".into(),
                display_name: "Fixture".into(),
                tier: None,
                confidence: None,
            },
            command: "/bin/sh".into(),
            args: vec!["-c".into(), "printf READY; read line".into()],
            environment: Vec::new(),
        };
        let mut prepared =
            PreparedNativeSession::spawn(&spec, "fixture-id", Path::new("."), (80, 24))
                .expect("spawn fixture PTY");
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !prepared.ready() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(prepared.ready());
        assert!(prepared.matches(ProviderId::Claude, "fixture-id"));
        assert!(!prepared.reassociate(ProviderId::Codex, "fixture-id", "canonical-id"));
        assert!(prepared.reassociate(ProviderId::Claude, "fixture-id", "canonical-id"));
        assert!(prepared.matches(ProviderId::Claude, "canonical-id"));
        assert!(!prepared.matches(ProviderId::Claude, "fixture-id"));
        assert!(
            prepared.ready(),
            "migration must retain the prepared live process"
        );
    }

    #[test]
    fn encodes_text_navigation_and_control_keys() {
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Char('🦆'), KeyModifiers::NONE)),
            Some("🦆".as_bytes().to_vec())
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(vec![3])
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT)),
            Some(b"\x1bx".to_vec())
        );
    }

    /// Ordinary keystrokes are forwarded whole, with no detach.
    #[test]
    fn input_without_the_detach_key_is_forwarded_untouched() {
        let (forward, detached) = split_at_detach(b"ls -la\r");
        assert_eq!(forward, b"ls -la\r");
        assert!(!detached);
    }

    /// The detach key returns to Ducky, and neither it nor anything typed after
    /// it in the same read leaks into the provider session.
    #[test]
    fn the_detach_key_stops_forwarding_and_signals_a_return() {
        let (forward, detached) = split_at_detach(&[b'h', b'i', DETACH, b'x', b'y']);
        assert_eq!(
            forward, b"hi",
            "only the bytes before the detach key are sent"
        );
        assert!(detached, "the detach key asks to return to Ducky");
    }

    /// A lone detach key forwards nothing and still detaches.
    #[test]
    fn a_bare_detach_key_forwards_nothing() {
        assert_eq!(DETACH, 0x02, "Ctrl-B is the detach byte");
        assert!(split_at_detach(b"\x1b[98;5u").1, "CSI-u Ctrl-B detaches");
        assert!(
            split_at_detach(b"\x1b[27;5;98~").1,
            "modifyOtherKeys Ctrl-B detaches"
        );
        let (forward, detached) = split_at_detach(&[DETACH]);
        assert!(forward.is_empty());
        assert!(detached);
    }

    /// Ctrl-C is not the Ctrl-B detach key: it is forwarded so the user can still
    /// interrupt the provider's own work, which is the whole distinction the
    /// user asked for.
    #[test]
    fn ctrl_c_is_forwarded_rather_than_detaching() {
        let (forward, detached) = split_at_detach(&[0x03]);
        assert_eq!(forward, &[0x03], "Ctrl-C reaches the provider");
        assert!(!detached, "Ctrl-C does not return to Ducky");
    }

    #[test]
    fn builds_terminal_size_in_row_column_order() {
        let size = pty_size((120, 40));
        assert_eq!(size.cols, 120);
        assert_eq!(size.rows, 39);
    }

    #[test]
    fn contains_nested_alternate_screen_sequences_across_chunks() {
        let mut filter = ProviderOutputFilter::default();
        assert_eq!(filter.push(b"Claude\x1b[?10"), b"Claude");
        assert_eq!(filter.push(b"49h ready\x1b[?1049"), b" ready");
        assert_eq!(filter.push(b"lDucky"), b"Ducky");
        assert!(filter.finish().is_empty());
    }

    #[test]
    fn preserves_unrelated_terminal_sequences() {
        let mut filter = ProviderOutputFilter::default();
        assert_eq!(filter.push(b"\x1b[2J\x1b[Hhello"), b"\x1b[2J\x1b[Hhello");
        assert!(filter.finish().is_empty());
    }
}
