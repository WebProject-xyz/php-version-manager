use crate::fs;
use crate::versions::LocalVersionStore;
use anyhow::Result;
use clap::Parser;
use colored::Colorize;
use dialoguer::{Select, theme::ColorfulTheme};

/// Uninstall a specific PHP version
#[derive(Parser, Debug)]
pub struct Uninstall {
    /// The version to uninstall
    pub version: Option<String>,

    /// Auto-approve the uninstallation without prompting
    #[arg(short = 'y', long = "yes")]
    pub yes: bool,
}

impl Uninstall {
    pub async fn call(self) -> Result<()> {
        let store = LocalVersionStore::from_env()?;
        let version = match self.version {
            Some(ref v) => store.resolve_any(v)?,
            None => {
                let items = store.aliased_items()?;
                if items.is_empty() {
                    println!("{} No PHP versions are currently installed.", "💡".yellow());
                    return Ok(());
                }

                let displays: Vec<String> = items.iter().map(|i| i.display.clone()).collect();
                let selection = Select::with_theme(&ColorfulTheme::default())
                    .with_prompt("Select a PHP version to uninstall")
                    .default(0)
                    .items(&displays)
                    .interact_opt()?;

                match selection {
                    Some(idx) => items[idx].version.clone(),
                    None => {
                        println!("{} Operation cancelled.", "✗".red());
                        return Ok(());
                    }
                }
            }
        };

        let dest = store.versions_dir().join(&version);
        if !dest.exists() {
            anyhow::bail!("PHP {} is not installed locally.", version);
        }

        let current = fs::get_current_version();
        if version == current {
            println!(
                "{} Warning: You are uninstalling the currently active PHP version ({})",
                "⚠".yellow(),
                version
            );
        }

        let question = format!("Are you sure you want to uninstall PHP {}?", version);
        if !crate::prompt::confirm(&question.bold().to_string(), true, self.yes)? {
            println!("{} Operation cancelled.", "✗".red());
            return Ok(());
        }

        println!("{} Removing PHP {}...", "↻".blue(), version);
        match std::fs::remove_dir_all(&dest) {
            Ok(_) => {
                println!("{} Successfully uninstalled PHP {}", "✓".green(), version);
            }
            Err(e) => {
                anyhow::bail!("Failed to uninstall PHP {}: {}", version, e);
            }
        }

        // Do not leave a default pointing at a removed version: 'pvm env'
        // would silently skip it and new shells would fall back to system PHP.
        if fs::get_default_version()?.as_deref() == Some(version.as_str()) {
            fs::clear_default_version()?;
            println!(
                "{} PHP {} was the default version; default cleared. Set a new one with 'pvm default <version>'.",
                "💡".yellow(),
                version
            );
        }

        Ok(())
    }
}
