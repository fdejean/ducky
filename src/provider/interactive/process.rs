//! The process lifetime shared by interactive transports: drain diagnostics,
//! stop the child before returning, and abandon its reader on cancellation.

use std::{
    process::ExitStatus,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    task::JoinHandle,
    time::{Duration, timeout},
};

/// Interactive CLIs stay alive after answering. Reap one before returning its
/// answer so the next request can resume its session without racing its writer.
pub(super) struct Process {
    child: Child,
    stderr: Option<JoinHandle<()>>,
    diagnostics: Arc<Mutex<Vec<u8>>>,
    #[cfg(unix)]
    group: Option<nix::unistd::Pid>,
}

impl Process {
    /// Each provider gets its own group. A command the provider spawned is part
    /// of the cancelled request too, not work allowed to continue after Esc.
    pub(super) fn command(program: &str) -> Command {
        let mut command = Command::new(program);
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    pub(super) fn new(mut child: Child) -> Self {
        #[cfg(unix)]
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .map(nix::unistd::Pid::from_raw);
        let diagnostics = Arc::new(Mutex::new(Vec::new()));
        let captured = diagnostics.clone();
        let stderr = child.stderr.take().map(|mut stream| {
            tokio::spawn(async move {
                // Drain everything to avoid a full pipe blocking the provider,
                // but retain only its final 64 KiB of diagnostics.
                let mut chunk = [0; 4096];
                while let Ok(count) = stream.read(&mut chunk).await {
                    if count == 0 {
                        break;
                    }
                    let Ok(mut retained) = captured.lock() else {
                        break;
                    };
                    retained.extend_from_slice(&chunk[..count]);
                    if retained.len() > 65_536 {
                        let discarded = retained.len() - 65_536;
                        retained.drain(..discarded);
                    }
                }
            })
        });
        Self {
            child,
            stderr,
            diagnostics,
            #[cfg(unix)]
            group,
        }
    }

    /// Frame each request in one buffer. A provider may close stdin between
    /// requests; retain its stderr explanation instead of exposing only EPIPE.
    pub(super) async fn send(
        &mut self,
        stdin: &mut ChildStdin,
        message: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let mut frame = serde_json::to_vec(message)?;
        frame.push(b'\n');
        let sent = async {
            stdin.write_all(&frame).await?;
            stdin.flush().await
        }
        .await;
        if let Err(error) = sent {
            let closed = self.closed("accepting a protocol message").await;
            return Err(anyhow::Error::new(error).context(closed));
        }
        Ok(())
    }

    fn kill_group(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        }
    }

    pub(super) async fn stop(&mut self) -> (Option<ExitStatus>, String) {
        self.kill_group();
        let status = match self.child.try_wait() {
            Ok(Some(status)) => Some(status),
            _ => {
                let _ = self.child.start_kill();
                self.child.wait().await.ok()
            }
        };
        if let Some(mut reader) = self.stderr.take() {
            // A descendant can retain stderr after its parent has exited. That
            // must not hold Ducky hostage while stopping or changing mode.
            if timeout(Duration::from_millis(200), &mut reader)
                .await
                .is_err()
            {
                reader.abort();
            }
        }
        let diagnostics = self
            .diagnostics
            .lock()
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
            .unwrap_or_default();
        (status, diagnostics)
    }

    pub(super) async fn closed(&mut self, awaiting: &str) -> anyhow::Error {
        let (status, diagnostics) = self.stop().await;
        anyhow::anyhow!(
            "the provider closed before {awaiting} (exit: {status:?}){}",
            if diagnostics.is_empty() {
                String::new()
            } else {
                format!(":\n\n{diagnostics}")
            }
        )
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill_group();
        // Child has kill_on_drop enabled. A detached reader task would retain
        // the pipe indefinitely when a provider has launched other processes.
        if let Some(reader) = self.stderr.take() {
            reader.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    #[cfg(unix)]
    #[tokio::test]
    async fn sending_to_an_exited_provider_retains_its_stderr() {
        let mut child = Process::command("/bin/sh")
            .args(["-c", "printf 'authentication expired\n' >&2; exit 23"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut process = Process::new(child);
        // Waiting makes EPIPE deterministic rather than relying on scheduler
        // timing between the protocol's opening request and its next message.
        assert_eq!(process.child.wait().await.unwrap().code(), Some(23));
        let error = process
            .send(
                &mut stdin,
                &serde_json::json!({"type":"user","message":"local fixture"}),
            )
            .await
            .unwrap_err();
        let explanation = format!("{error:#}");
        assert!(
            explanation.contains("authentication expired"),
            "{explanation}"
        );
        assert!(explanation.contains("exit:"), "{explanation}");
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::BrokenPipe
        );
        assert!(
            process.stderr.is_none(),
            "failed sends must drain and release the diagnostics task"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_a_cancelled_provider_stops_its_work() {
        let temp = tempfile::tempdir().unwrap();
        let heartbeat = temp.path().join("heartbeat");
        let unrelated_heartbeat = temp.path().join("unrelated-heartbeat");
        let unrelated = Process::new(
            Process::command("/bin/sh")
                .args([
                    "-c",
                    "while :; do printf x >> \"$1\"; sleep 0.05; done",
                    "ducky-unrelated",
                    unrelated_heartbeat.to_str().unwrap(),
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
        );
        let mut command = Process::command("/bin/sh");
        command
            .args([
                "-c",
                "while :; do printf x >> \"$1\"; sleep 0.05; done & read -r ignored",
                "ducky-test",
                heartbeat.to_str().unwrap(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        let child = command.spawn().unwrap();
        let process = Process::new(child);
        tokio::time::timeout(Duration::from_secs(2), async {
            while !heartbeat.exists() || !unrelated_heartbeat.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        drop(process);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let stopped = std::fs::read(&heartbeat).unwrap();
        let unrelated_before = std::fs::read(&unrelated_heartbeat).unwrap().len();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let after = std::fs::read(&heartbeat).unwrap();
        let unrelated_after = std::fs::read(&unrelated_heartbeat).unwrap().len();
        drop(unrelated);
        assert_eq!(after, stopped, "cancelled provider kept modifying files");
        assert!(
            unrelated_after > unrelated_before,
            "cancelling a provider stopped an unrelated process group"
        );
    }
}
