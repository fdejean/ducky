use crate::config::PolicyConfig;
use anyhow::{Result, bail};
use std::io::{self, Write};

#[derive(Clone)]
pub struct PolicyEngine {
    config: PolicyConfig,
    assume_yes: bool,
}

impl PolicyEngine {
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

    pub fn network_tools_allowed(&self) -> bool {
        self.config.allow_network_tools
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
