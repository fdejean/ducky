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

use crate::config::PolicyConfig;
use anyhow::{Result, bail};
use std::io::{self, Write};

/// The questions `ducky run` puts to the user before it spends a request or
/// touches the primary checkout. `assume_yes` is `--yes`, which answers all of
/// them.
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

    pub fn approve_trust(&self, request: &crate::trust::preflight::TrustRequest) -> Result<bool> {
        if !self.config.require_launch_approval || self.assume_yes {
            return Ok(true);
        }
        confirm(&format!(
            "{}\nTrust this directory for this run?",
            request.body()
        ))
    }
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
