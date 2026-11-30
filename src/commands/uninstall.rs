use crate::fs;
use crate::interaction::{Interaction, TtyInteraction};
use anyhow::Result;
use clap::Parser;
use colored::Colorize;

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
        let mut io = TtyInteraction;
        self.call_with(&mut io)
    }

    fn call_with(self, io: &mut dyn Interaction) -> Result<()> {
        let version = match self.version {
            Some(ref v) => fs::resolve_local_version(v)?,
            None => {
                if !io.is_interactive() {
                    anyhow::bail!("No version given. Usage: pvm uninstall <version>");
                }

                let items = fs::get_aliased_versions()?;
                if items.is_empty() {
                    println!("{} No PHP versions are currently installed.", "💡".yellow());
                    return Ok(());
                }

                let displays: Vec<String> = items.iter().map(|i| i.display.clone()).collect();
                let selection = io.select("Select a PHP version to uninstall", &displays, 0)?;

                match selection {
                    Some(idx) => items[idx].version.clone(),
                    None => {
                        println!("{} Operation cancelled.", "✗".red());
                        return Ok(());
                    }
                }
            }
        };

        let dest = fs::get_versions_dir()?.join(&version);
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
        if !io.confirm(&question.bold().to_string(), true, self.yes)? {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction::ScriptedInteraction;
    use std::path::Path;

    struct PvmDirEnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev_pvm_dir: Option<std::ffi::OsString>,
        prev_multishell: Option<std::ffi::OsString>,
    }

    impl PvmDirEnvGuard {
        fn new(pvm_dir: &Path) -> Self {
            let lock = crate::fs::tests::ENV_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let prev_pvm_dir = std::env::var_os("PVM_DIR");
            let prev_multishell = std::env::var_os("PVM_MULTISHELL_PATH");
            unsafe {
                std::env::set_var("PVM_DIR", pvm_dir);
                std::env::remove_var("PVM_MULTISHELL_PATH");
            }
            Self {
                _lock: lock,
                prev_pvm_dir,
                prev_multishell,
            }
        }
    }

    impl Drop for PvmDirEnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.prev_pvm_dir {
                    Some(v) => std::env::set_var("PVM_DIR", v),
                    None => std::env::remove_var("PVM_DIR"),
                }
                match &self.prev_multishell {
                    Some(v) => std::env::set_var("PVM_MULTISHELL_PATH", v),
                    None => std::env::remove_var("PVM_MULTISHELL_PATH"),
                }
            }
        }
    }

    fn seed_version(pvm_dir: &Path, version: &str) {
        let bin_dir = pvm_dir.join("versions").join(version).join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(bin_dir.join("php"), "").unwrap();
    }

    #[test]
    fn uninstall_no_version_non_tty_fails_with_usage() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _env = PvmDirEnvGuard::new(temp_dir.path());
        seed_version(temp_dir.path(), "8.3.1");

        let mut io = ScriptedInteraction::non_interactive();
        let err = Uninstall {
            version: None,
            yes: false,
        }
        .call_with(&mut io)
        .unwrap_err();

        assert!(
            err.to_string()
                .contains("No version given. Usage: pvm uninstall <version>"),
            "unexpected error: {}",
            err
        );
        assert!(temp_dir.path().join("versions/8.3.1").exists());
    }

    #[test]
    fn uninstall_interactive_selection_and_confirm_removes_selected_version() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _env = PvmDirEnvGuard::new(temp_dir.path());
        seed_version(temp_dir.path(), "8.2.10");
        seed_version(temp_dir.path(), "8.3.1");

        // get_aliased_versions returns newest-first: ["8.3.1", "8.2.10"]
        let mut io = ScriptedInteraction::interactive()
            .with_select(Some(1))
            .with_confirm(true);

        Uninstall {
            version: None,
            yes: false,
        }
        .call_with(&mut io)
        .unwrap();

        assert!(temp_dir.path().join("versions/8.3.1").exists());
        assert!(!temp_dir.path().join("versions/8.2.10").exists());
        assert_eq!(io.remaining_responses(), 0);
    }

    #[test]
    fn uninstall_interactive_selection_cancelled_keeps_versions() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _env = PvmDirEnvGuard::new(temp_dir.path());
        seed_version(temp_dir.path(), "8.3.1");

        let mut io = ScriptedInteraction::interactive().with_select(None);

        Uninstall {
            version: None,
            yes: false,
        }
        .call_with(&mut io)
        .unwrap();

        assert!(temp_dir.path().join("versions/8.3.1").exists());
        assert_eq!(io.remaining_responses(), 0);
    }

    #[test]
    fn uninstall_interactive_confirm_declined_keeps_version() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _env = PvmDirEnvGuard::new(temp_dir.path());
        seed_version(temp_dir.path(), "8.3.1");

        let mut io = ScriptedInteraction::interactive()
            .with_select(Some(0))
            .with_confirm(false);

        Uninstall {
            version: None,
            yes: false,
        }
        .call_with(&mut io)
        .unwrap();

        assert!(temp_dir.path().join("versions/8.3.1").exists());
        assert_eq!(io.remaining_responses(), 0);
    }

    #[test]
    fn uninstall_interactive_selection_with_yes_skips_confirm() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _env = PvmDirEnvGuard::new(temp_dir.path());
        seed_version(temp_dir.path(), "8.3.1");
        fs::set_default_version("8.3.1").unwrap();

        let mut io = ScriptedInteraction::interactive().with_select(Some(0));

        Uninstall {
            version: None,
            yes: true,
        }
        .call_with(&mut io)
        .unwrap();

        assert!(!temp_dir.path().join("versions/8.3.1").exists());
        assert_eq!(fs::get_default_version().unwrap(), None);
        assert_eq!(io.remaining_responses(), 0);
    }
}
