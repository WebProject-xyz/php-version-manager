use crate::network;
use anyhow::Result;
use clap::{Parser, Subcommand};
use colored::Colorize;

/// Manage the remote version cache
#[derive(Parser, Debug)]
pub struct Cache {
    #[command(subcommand)]
    action: CacheAction,
}

#[derive(Subcommand, Debug)]
enum CacheAction {
    /// Delete the cached remote version index
    Clear,
}

impl Cache {
    pub async fn call(self) -> Result<()> {
        match self.action {
            CacheAction::Clear => clear(),
        }
    }
}

fn clear() -> Result<()> {
    let removed = network::clear_cache()?;

    println!(
        "{} Removed {} cached remote version index file{}",
        "✓".green(),
        removed,
        if removed == 1 { "" } else { "s" }
    );
    Ok(())
}
