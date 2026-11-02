//! Whether the OS sandbox a provider asks for can actually be built.
//!
//! Codex does not sandbox a command by asking the kernel nicely: on Linux it
//! execs a bundled `bubblewrap`, which puts the command in a user namespace. If
//! the kernel refuses to hand out that namespace, bwrap dies before the command
//! runs — and Codex reports an ordinary command failure, because from where it
//! stands that is what happened.
//!
//! That failure mode is the reason this module exists. Ubuntu 24.04 blocks
//! unprivileged user namespaces by default (`kernel.apparmor_restrict_unprivileged_userns`),
//! and programs that need one are expected to ship an AppArmor profile asking for
//! it. Codex ships none. So on a stock Ubuntu box every sandboxed command Codex
//! runs fails with
//!
//! ```text
//! bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted
//! ```
//!
//! and the only thing that says so is the model, in prose, halfway through a turn
//! it can no longer finish. Ducky asked for the sandbox, so Ducky is the one that
//! should notice it does not exist.
//!
//! The probe runs the real binary rather than reading `kernel.apparmor_restrict_unprivileged_userns`,
//! because that flag does not answer the question: a machine with the restriction
//! on *and* a profile granting the permission works fine, and refusing to run
//! there would be a false alarm. Exec'ing bwrap asks the kernel the question the
//! turn is about to ask it.

use serde_json::Value;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, sync::OnceCell, time::timeout};

/// A sandbox that cannot start is a property of the machine, not of the turn, so
/// it is worth asking once.
static HEALTH: OnceCell<Health> = OnceCell::const_new();

/// bwrap answers instantly or something is very wrong; this only exists so a
/// hung probe cannot hang the turn it is meant to protect.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// The sandbox starts.
    Usable,
    /// The sandbox does not start, and this is what it said.
    Unusable { reason: String },
    /// No sandbox binary was found to ask. Nothing is claimed: an unknown
    /// sandbox is never reported as a broken one, because a wrong "your sandbox
    /// is broken" would send someone editing AppArmor profiles to fix a machine
    /// that was fine.
    Unknown,
}

/// Whether this sandbox policy needs a sandbox at all.
///
/// `dangerFullAccess` is the one policy that does not: Codex runs the command
/// directly, no namespace, nothing to fail. It is why "turn approvals off" looks
/// like a fix for a broken sandbox — it is not a fix, it is a bypass, and saying
/// so is this function's whole job.
pub fn needs_sandbox(sandbox: &Value) -> bool {
    sandbox.get("type").and_then(Value::as_str) != Some("dangerFullAccess")
}

/// What it takes to make the sandbox start, cheapest first.
///
/// The remedies are ordered by what they cost. The AppArmor profile grants the
/// namespace to one binary; the sysctl grants it to every program on the machine
/// and is a real reduction in kernel attack surface, so it is named second and
/// named as what it is. Turning approvals off is named last and named as a
/// bypass, because it does not repair the sandbox — it removes it.
///
/// Returned line by line rather than as a paragraph so the doctor can indent it
/// and a turn's error can print it, without either owning the words.
pub fn remedy() -> Vec<String> {
    [
        "Unprivileged user namespaces are blocked here (Ubuntu sets",
        "kernel.apparmor_restrict_unprivileged_userns=1) and Codex ships no AppArmor",
        "profile asking for one. Grant the namespace to Codex's own bwrap:",
        "",
        "  sudo tee /etc/apparmor.d/codex-bwrap <<'EOF'",
        "  abi <abi/4.0>,",
        "  include <tunables/global>",
        "",
        "  profile codex-bwrap /home/*/.codex/packages/standalone/releases/*/codex-resources/bwrap flags=(unconfined) {",
        "    userns,",
        "  }",
        "  EOF",
        "  sudo apparmor_parser -r /etc/apparmor.d/codex-bwrap",
        "",
        "`sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` also works, but",
        "lifts the restriction for every program on the machine rather than for Codex.",
        "Ducky's auto-approve mode runs too, but only because it asks for no sandbox at",
        "all — that is a bypass, not a repair.",
    ]
    .iter()
    .map(|line| (*line).to_owned())
    .collect()
}

/// What to tell someone whose turn just died because the sandbox would not start.
pub fn explain(reason: &str) -> String {
    let mut message = format!(
        "Codex's sandbox cannot start on this machine, so any command it runs \
         inside the sandbox — including file edits — will fail:\n\n  {reason}\n\n"
    );
    message.push_str(&remedy().join("\n"));
    message
}

/// Reads the probe's outcome. Anything bwrap wrote is the reason: it is a better
/// explanation than one written here, and it is the line the user will search for.
fn health_from(status_ok: bool, stderr: &str) -> Health {
    if status_ok {
        return Health::Usable;
    }
    let reason = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("the sandbox helper exited without starting the command");
    Health::Unusable {
        reason: reason.to_owned(),
    }
}

/// Where Codex keeps the bubblewrap it execs, newest release first.
///
/// The path is Codex's packaging rather than a promise, so a miss here is
/// [`Health::Unknown`] and never a failure: a Codex installed some other way has
/// a sandbox this module simply cannot ask about, and a turn is not worth blocking
/// over an unanswered question.
fn bundled_bwrap(codex_home: &Path) -> Option<PathBuf> {
    let releases = codex_home.join("packages/standalone/releases");
    let mut candidates: Vec<OsString> = std::fs::read_dir(releases.as_path())
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name())
        .collect();
    // Any release answers the same question about the same kernel, so the newest
    // name is chosen only to be deterministic.
    candidates.sort();
    candidates
        .into_iter()
        .rev()
        .map(|release| releases.join(release).join("codex-resources/bwrap"))
        .find(|bwrap| bwrap.is_file())
}

fn codex_home() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME") {
        Some(home) => Some(PathBuf::from(home)),
        None => dirs::home_dir().map(|home| home.join(".codex")),
    }
}

/// Asks the kernel for the namespace the next turn is going to need.
///
/// `--dev-bind / / --unshare-net true` is the cheapest thing that fails the same
/// way a real sandboxed command does: it needs the user namespace, and the
/// loopback interface inside the network namespace, which is exactly where a
/// restricted kernel says no.
async fn probe(bwrap: &Path) -> Health {
    let run = Command::new(bwrap)
        .args(["--dev-bind", "/", "/", "--unshare-net", "true"])
        .stdin(Stdio::null())
        .output();
    match timeout(PROBE_TIMEOUT, run).await {
        Ok(Ok(output)) => health_from(
            output.status.success(),
            &String::from_utf8_lossy(&output.stderr),
        ),
        // A bwrap that cannot be run, or will not answer, is not a bwrap that has
        // been shown to be broken.
        Ok(Err(_)) | Err(_) => Health::Unknown,
    }
}

/// The health of Codex's sandbox in `codex_home`, without consulting or
/// populating the process-wide cache.
pub async fn codex_health_in(codex_home: Option<&Path>) -> Health {
    match codex_home.and_then(bundled_bwrap) {
        Some(bwrap) => probe(&bwrap).await,
        None => Health::Unknown,
    }
}

/// The health of Codex's sandbox on this machine, asked once and remembered.
pub async fn codex_health() -> &'static Health {
    HEALTH
        .get_or_init(|| async { codex_health_in(codex_home().as_deref()).await })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_policy_but_full_access_needs_a_sandbox_that_works() {
        assert!(needs_sandbox(&json!({"type": "workspaceWrite"})));
        assert!(needs_sandbox(&json!({"type": "readOnly"})));
        assert!(
            !needs_sandbox(&json!({"type": "dangerFullAccess"})),
            "full access runs the command directly, so a broken sandbox cannot fail it"
        );
    }

    /// The line bwrap actually prints on a stock Ubuntu 24.04 box. It is quoted
    /// back verbatim because it is what the user will paste into a search engine,
    /// and because a reworded version would be Ducky guessing at a diagnosis it
    /// was handed.
    #[test]
    fn a_sandbox_that_will_not_start_reports_what_bwrap_said() {
        let health = health_from(
            false,
            "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\n",
        );
        assert_eq!(
            health,
            Health::Unusable {
                reason: "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted".to_owned(),
            }
        );
    }

    #[test]
    fn a_sandbox_that_starts_is_usable_and_silence_is_not_read_as_failure() {
        assert_eq!(health_from(true, ""), Health::Usable);
        assert_eq!(
            health_from(true, "bwrap: some harmless chatter"),
            Health::Usable,
            "the exit status decides, not the presence of stderr"
        );
    }

    /// A failure with nothing to say still has to say something, or the turn dies
    /// with a blank reason and we are back to the bug this module exists for.
    #[test]
    fn a_silent_failure_still_explains_itself() {
        let Health::Unusable { reason } = health_from(false, "   \n\n") else {
            panic!("a failed probe is not a usable sandbox");
        };
        assert!(!reason.is_empty());
    }

    #[test]
    fn an_installation_with_no_bundled_bwrap_is_unknown_rather_than_broken() {
        let empty = tempfile::tempdir().expect("temp dir");
        assert_eq!(bundled_bwrap(empty.path()), None);
    }

    #[tokio::test]
    async fn codex_health_in_an_empty_home_is_unknown() {
        let empty = tempfile::tempdir().expect("temp dir");
        assert_eq!(codex_health_in(Some(empty.path())).await, Health::Unknown);
        assert_eq!(codex_health_in(None).await, Health::Unknown);
    }

    /// Pins Codex's real packaging layout: several releases can be installed at
    /// once, and the newest is the one that would run.
    #[test]
    fn the_newest_installed_release_supplies_the_bwrap_to_ask() {
        let home = tempfile::tempdir().expect("temp dir");
        for release in [
            "0.142.0-x86_64-unknown-linux-musl",
            "0.144.4-x86_64-unknown-linux-musl",
        ] {
            let resources = home
                .path()
                .join("packages/standalone/releases")
                .join(release)
                .join("codex-resources");
            std::fs::create_dir_all(&resources).expect("release layout");
            std::fs::write(resources.join("bwrap"), b"").expect("bwrap");
        }
        let found = bundled_bwrap(home.path()).expect("a bundled bwrap");
        assert!(
            found.to_string_lossy().contains("0.144.4"),
            "the newest release is the one Codex would run, but found {found:?}"
        );
    }

    #[test]
    fn the_advice_names_the_cause_and_does_not_pass_off_auto_approve_as_a_repair() {
        let advice = explain("bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted");
        assert!(advice.contains("bwrap: loopback"));
        assert!(advice.contains("/etc/apparmor.d/codex-bwrap"));
        assert!(
            advice.contains("bypass, not a repair"),
            "auto-approve removes the sandbox rather than fixing it, and the difference is the point"
        );
    }
}
