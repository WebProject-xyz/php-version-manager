use crate::constants::{MULTISHELL_PATH_VAR, PVM_DIR_VAR};
use anyhow::{Context, Result};
use std::path::PathBuf;

pub fn get_pvm_dir() -> Result<PathBuf> {
    if let Ok(pvm_dir) = std::env::var(PVM_DIR_VAR) {
        return Ok(PathBuf::from(pvm_dir));
    }
    let home = dirs::data_local_dir().context("Could not find local data directory")?;
    Ok(home.join("pvm"))
}

pub fn get_versions_dir() -> Result<PathBuf> {
    Ok(get_pvm_dir()?.join("versions"))
}

pub fn get_current_version() -> String {
    if let Ok(path) = std::env::var(MULTISHELL_PATH_VAR) {
        let p = PathBuf::from(path);
        if let Some(parent) = p.parent()
            && let Some(name) = parent.file_name()
        {
            return name.to_string_lossy().into_owned();
        }
    }
    "system".to_string()
}

/// The inherited PATH with every `$PVM_DIR/versions` entry dropped — the base
/// an activation prepends to, so repeated switches cannot stack duplicates.
pub fn path_without_versions() -> Result<Vec<String>> {
    let versions_dir = get_versions_dir()?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    Ok(std::env::split_paths(&path)
        .filter(|p| !p.starts_with(&versions_dir))
        .map(|p| p.to_string_lossy().into_owned())
        .collect())
}

pub fn get_env_update_path() -> Result<PathBuf> {
    if let Ok(env_path) = std::env::var("PVM_ENV_UPDATE_PATH") {
        return Ok(PathBuf::from(env_path));
    }
    Ok(get_pvm_dir()?.join(crate::constants::ENV_UPDATE_FILE))
}

/// The version new shells start on, persisted via 'pvm default'.
pub fn get_default_version() -> Result<Option<String>> {
    let path = get_pvm_dir()?.join(crate::constants::DEFAULT_VERSION_FILE);
    match std::fs::read_to_string(path) {
        Ok(content) => {
            let trimmed = content.trim().to_string();
            Ok((!trimmed.is_empty()).then_some(trimmed))
        }
        Err(_) => Ok(None),
    }
}

pub fn set_default_version(version: &str) -> Result<()> {
    let pvm_dir = get_pvm_dir()?;
    std::fs::create_dir_all(&pvm_dir)?;
    std::fs::write(
        pvm_dir.join(crate::constants::DEFAULT_VERSION_FILE),
        version,
    )
    .context("Failed to write default version file")
}

pub fn clear_default_version() -> Result<()> {
    let path = get_pvm_dir()?.join(crate::constants::DEFAULT_VERSION_FILE);
    if path.exists() {
        std::fs::remove_file(path).context("Failed to remove default version file")?;
    }
    Ok(())
}

/// Safely writes content to the environment update file with an exclusive lock.
pub fn write_env_file_locked(path: &PathBuf, content: &str) -> Result<()> {
    use std::io::Write;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;

    file.lock()?;
    file.set_len(0)?;
    let mut writer = std::io::BufWriter::new(&file);
    writer.write_all(content.as_bytes())?;
    writer.flush()?;
    file.unlock()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_get_pvm_dir_with_env_override() {
        let _guard = ENV_LOCK.lock().unwrap();
        let temp_dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("PVM_DIR", temp_dir.path());
        }

        let pvm_dir = get_pvm_dir().unwrap();
        assert_eq!(pvm_dir, temp_dir.path());

        unsafe {
            std::env::remove_var("PVM_DIR");
        }
    }
}
