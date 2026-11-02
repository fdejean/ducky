//! Asking the user a yes/no question, on the terminal.
//!
//! This is the *non-interactive* `ducky run` path, and it is the only place in
//! the crate that reads from stdin. The TUI never routes through here: it asks
//! its own questions in its own frame, because a blocking `read_line` inside a
//! full-screen terminal would corrupt it.
//!
//! Not to be confused with [`crate::provider::approval`], which is how much a
//! turn may do *without* asking. This module is the asking; that one is the not
//! asking. They never interact.

use crate::{config::PolicyConfig, trust::preflight::TrustRequest};
use anyhow::{Result, bail};
use std::io::{self, Write};

/// The questions `ducky run` puts to the user before it spends a request or
/// touches the primary checkout.
///
/// `assume_yes` is `--yes`, and it answers Ducky's *own* questions — launch this
/// workflow, apply these changes. It does not answer a provider's trust
/// question, and neither does turning `require_launch_approval` off. Those two
/// used to cover it, which meant a person who found the launch prompt tedious
/// had also, without being told, waived Codex's git guard and handed Cursor a
/// `--trust` it keeps on disk. Vouching for a directory is a separate decision
/// with its own flag, `--trust`, and it is never made by implication.
#[derive(Clone)]
pub struct Confirmations {
    config: PolicyConfig,
    assume_yes: bool,
}

impl Confirmations {
    pub fn new(config: PolicyConfig, assume_yes: bool) -> Self {
        Self { config, assume_yes }
    }

    pub fn approve_launch(&self, summary: &str) -> Result<()> {
        if !self.config.require_launch_approval || self.assume_yes {
            return Ok(());
        }
        if !confirm(&format!("{summary}\nLaunch this workflow?"))? {
            bail!("workflow cancelled by user");
        }
        Ok(())
    }

    pub fn approve_integration(&self, summary: &str) -> Result<bool> {
        if !self.config.require_integration_approval || self.assume_yes {
            return Ok(true);
        }
        confirm(&format!(
            "{summary}\nApply these changes to the primary checkout?"
        ))
    }

    /// Whether the user vouches for the directory a provider needs vouched for.
    ///
    /// `granted` is `--trust`. It answers yes — out loud, with the same
    /// disclosure the question would have carried, because a guard waived in a
    /// script still deserves a line in its log saying so. Without it the
    /// question is put on the terminal, whatever `--yes` or the policy say,
    /// and a run with no terminal to answer on declines.
    pub fn approve_trust(&self, request: &TrustRequest, granted: bool) -> Result<bool> {
        match self.trust_decision(granted) {
            TrustAnswer::Granted => {
                eprintln!("--trust: {}\n", request.body());
                Ok(true)
            }
            TrustAnswer::Ask => confirm(&format!(
                "{}\nTrust this directory for this run?",
                request.body()
            )),
        }
    }

    /// The decision behind [`approve_trust`](Self::approve_trust), without the
    /// terminal. Deliberately blind to `assume_yes` and to the policy: this is
    /// the half a test can hold to the rule.
    fn trust_decision(&self, granted: bool) -> TrustAnswer {
        if granted {
            TrustAnswer::Granted
        } else {
            TrustAnswer::Ask
        }
    }
}

/// How a trust question is settled before anything is spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrustAnswer {
    /// `--trust` was given; say so and proceed.
    Granted,
    /// Put the question on the terminal.
    Ask,
}

fn confirm(prompt: &str) -> Result<bool> {
    eprint!("{prompt} [y/N] ");
    io::stderr().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(matches!(
        input.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        provider::ProviderId,
        trust::preflight::{TrustNeed, TrustRequest},
    };

    fn request() -> TrustRequest {
        TrustRequest {
            provider: ProviderId::Cursor,
            need: TrustNeed::Workspace,
            directory: "/work/app".into(),
        }
    }

    /// `--yes` is for Ducky's questions. A provider's trust question is not one
    /// of them, and neither it nor a policy that skips the launch prompt may
    /// answer it — the only thing that can without a terminal is `--trust`.
    #[test]
    fn trust_is_granted_by_its_own_flag_and_by_nothing_else() {
        let everything_off = PolicyConfig {
            require_launch_approval: false,
            require_integration_approval: false,
        };
        for (policy, assume_yes) in [
            (PolicyConfig::default(), true),
            (everything_off.clone(), false),
            (everything_off, true),
        ] {
            let confirmations = Confirmations::new(policy, assume_yes);
            assert!(
                confirmations.approve_launch("launch").is_ok(),
                "--yes or the policy must still answer Ducky's own question"
            );
            assert_eq!(
                confirmations.trust_decision(false),
                TrustAnswer::Ask,
                "a provider's guard was waived by --yes or by the launch policy"
            );
            assert_eq!(confirmations.trust_decision(true), TrustAnswer::Granted);
            assert!(
                confirmations
                    .approve_trust(&request(), true)
                    .expect("--trust answers without a terminal"),
                "--trust was not honoured"
            );
        }
    }
}
