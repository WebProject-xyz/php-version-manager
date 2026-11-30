use crate::fs;
use crate::versions::LocalVersionStore;
use anyhow::Result;
use clap::Parser;
use colored::Colorize;
use std::io::IsTerminal;

/// Remove superseded patch versions
#[derive(Parser, Debug)]
pub struct Prune {
    /// Auto-approve the removal without prompting
    #[arg(short = 'y', long = "yes")]
    pub yes: bool,
}

impl Prune {
    pub async fn call(self) -> Result<()> {
        let store = LocalVersionStore::from_env()?;
        let current = fs::get_current_version();

        // Candidates: every installed patch that is not its minor's keeper,
        // except the currently active version.
        let candidates: Vec<(String, String)> = store
            .minor_lines()?
            .into_iter()
            .flat_map(|line| {
                let keeper = line.latest().to_string();
                line.superseded()
                    .iter()
                    .filter(|version| **version != current)
                    .map(|version| (version.clone(), keeper.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();

        if candidates.is_empty() {
            println!("{} Nothing to prune.", "✓".green());
            return Ok(());
        }

        println!("The following superseded version(s) will be removed:");
        for (version, keeper) in &candidates {
            println!("  {} (superseded by {})", version, keeper.bold());
        }

        // Mass deletion needs explicit consent in scripts, like the other
        // non-TTY guards in this codebase (use/install).
        if !std::io::stdin().is_terminal() && !self.yes {
            anyhow::bail!(
                "Refusing to prune {} version(s) without a terminal; pass --yes to confirm.",
                candidates.len()
            );
        }

        let question = format!("Remove {} superseded version(s)?", candidates.len());
        if !crate::prompt::confirm(&question.bold().to_string(), true, self.yes)? {
            println!("{} Operation cancelled.", "✗".red());
            return Ok(());
        }

        let versions_dir = store.versions_dir();
        for (version, _) in &candidates {
            let dest = versions_dir.join(version);
            std::fs::remove_dir_all(&dest)
                .map_err(|e| anyhow::anyhow!("Failed to remove PHP {}: {}", version, e))?;
            println!("{} Removed PHP {}", "✓".green(), version);
        }

        // If the persisted default version was pruned, re-point it to the
        // keeper of the same minor line.
        if let Some(default) = fs::get_default_version()?
            && let Some((_, keeper)) = candidates.iter().find(|(v, _)| *v == default)
        {
            fs::set_default_version(keeper)?;
            println!(
                "{} Default version {} was pruned; re-pointed to {}.",
                "💡".yellow(),
                default,
                keeper.bold()
            );
        }

        Ok(())
    }
}
