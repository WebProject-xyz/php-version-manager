use crate::commands::use_cmd::{ActivateOpts, activate, pick_version_from_items};
use crate::fs;
use crate::versions::LocalVersionStore;
use anyhow::Result;
use clap::Parser;
use colored::Colorize;
use std::io::IsTerminal;

/// List all locally installed PHP versions (interactively switch on a terminal)
#[derive(Parser, Debug)]
pub struct Ls;

impl Ls {
    pub async fn call(self) -> Result<()> {
        let store = LocalVersionStore::from_env()?;
        let items = store.aliased_items()?;
        if items.is_empty() {
            println!("No PHP versions installed.");
            return Ok(());
        }

        // Scripts and pipes get the plain list (all packages); a terminal gets
        // a picker over CLI-capable versions that switches the shell on Enter.
        let is_tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        let cli_items = if is_tty {
            store.aliased_cli_items()?
        } else {
            Vec::new()
        };

        if !is_tty || cli_items.is_empty() {
            let current = fs::get_current_version();
            for item in items {
                let pkgs_str = item.packages.join(", ");
                if item.version == current {
                    println!(
                        "* {} {} [{}]",
                        item.display.cyan().bold(),
                        "(current)".cyan(),
                        pkgs_str.cyan()
                    );
                } else {
                    println!("  {} [{}]", item.display, pkgs_str.cyan());
                }
            }
            return Ok(());
        }

        let current = fs::get_current_version();
        match pick_version_from_items(
            "Installed PHP versions — Enter switches, Esc exits",
            &cli_items,
        )? {
            Some(version) if version == current => {
                eprintln!("{} PHP {} is already active.", "✓".green(), version.bold());
                Ok(())
            }
            Some(version) => activate(version, ActivateOpts::picker(false)).await,
            None => Ok(()),
        }
    }
}
