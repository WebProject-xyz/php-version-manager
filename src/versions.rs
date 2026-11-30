use anyhow::Result;
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MinorVersion {
    pub major: u64,
    pub minor: u64,
}

impl MinorVersion {
    /// Parses the leading `major.minor` components of a version string (e.g. `"8.10.1"` -> `8.10`).
    pub fn parse(version: &str) -> Option<Self> {
        let mut parts = version.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        Some(Self { major, minor })
    }
}

impl fmt::Display for MinorVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinorLine {
    pub minor: MinorVersion,
    pub versions: Vec<String>,
}

impl MinorLine {
    pub fn latest(&self) -> &str {
        self.versions
            .last()
            .expect("MinorLine always contains at least one version")
    }

    pub fn superseded(&self) -> &[String] {
        &self.versions[..self.versions.len().saturating_sub(1)]
    }
}

/// Groups version strings by semver minor line. Both the minor lines and the
/// patch versions within each line are sorted ascending by semver.
pub fn group_by_minor<'a>(versions: impl IntoIterator<Item = &'a str>) -> Vec<MinorLine> {
    let mut grouped: BTreeMap<MinorVersion, Vec<String>> = BTreeMap::new();
    for version in versions {
        if let Some(minor) = MinorVersion::parse(version) {
            grouped.entry(minor).or_default().push(version.to_string());
        }
    }

    grouped
        .into_iter()
        .map(|(minor, mut line_versions)| {
            line_versions.sort_by_cached_key(|v| semver::Version::parse(v).ok());
            MinorLine {
                minor,
                versions: line_versions,
            }
        })
        .collect()
}

/// Returns true if `version` equals `prefix` or starts with `"{prefix}."`.
pub fn matches_prefix(version: &str, prefix: &str) -> bool {
    version == prefix
        || (!prefix.is_empty()
            && version
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.')))
}

/// Resolves `requested` (`"latest"`, exact version, or major/minor prefix)
/// against an iterator of versions sorted ascending by semver.
pub fn resolve_version<'a, I>(mut sorted_asc: I, requested: &str) -> Option<&'a str>
where
    I: DoubleEndedIterator<Item = &'a str> + Clone,
{
    if requested == "latest" {
        return sorted_asc.last();
    }
    if let Some(exact) = sorted_asc.clone().find(|&v| v == requested) {
        return Some(exact);
    }
    sorted_asc.rfind(|&v| matches_prefix(v, requested))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionItem {
    pub display: String,
    pub version: String,
    pub packages: Vec<String>,
}

/// Deep local store for installed PHP versions rooted at `$PVM_DIR/versions`.
#[derive(Debug, Clone)]
pub struct LocalVersionStore {
    versions_dir: PathBuf,
}

impl LocalVersionStore {
    pub fn new(versions_dir: PathBuf) -> Self {
        Self { versions_dir }
    }

    pub fn from_env() -> Result<Self> {
        Ok(Self::new(crate::fs::get_versions_dir()?))
    }

    pub fn versions_dir(&self) -> &std::path::Path {
        &self.versions_dir
    }

    pub fn bin_dir(&self, version: &str) -> PathBuf {
        self.versions_dir.join(version).join("bin")
    }

    pub fn php_bin(&self, version: &str) -> PathBuf {
        self.bin_dir(version).join("php")
    }

    pub fn has_cli(&self, version: &str) -> bool {
        self.php_bin(version).exists()
    }

    pub fn installed_packages(&self, version: &str) -> Vec<String> {
        let bin_dir = self.bin_dir(version);
        let mut pkgs = Vec::new();
        // No .exe variants: Windows is unsupported (get_target_triple bails).
        if bin_dir.join("php").exists() {
            pkgs.push("cli".to_string());
        }
        if bin_dir.join("php-fpm").exists() {
            pkgs.push("fpm".to_string());
        }
        if bin_dir.join("micro.sfx").exists() {
            pkgs.push("micro".to_string());
        }
        pkgs
    }

    pub fn list_all(&self) -> Result<Vec<String>> {
        if !self.versions_dir.exists() {
            return Ok(Vec::new());
        }

        let mut versions = Vec::new();
        for entry in std::fs::read_dir(&self.versions_dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Ok(name) = entry.file_name().into_string()
            {
                versions.push(name);
            }
        }

        // Directory names are full semver ("8.3.1"); unparsable ones sort first.
        versions.sort_by_cached_key(|v| semver::Version::parse(v).ok());
        Ok(versions)
    }

    fn list_cli(&self) -> Result<Vec<String>> {
        let mut versions = self.list_all()?;
        versions.retain(|v| self.has_cli(v));
        Ok(versions)
    }

    pub fn minor_lines(&self) -> Result<Vec<MinorLine>> {
        let installed = self.list_all()?;
        Ok(group_by_minor(installed.iter().map(String::as_str)))
    }

    pub fn try_resolve_cli(&self, requested: &str) -> Result<Option<String>> {
        let installed = self.list_cli()?;
        Ok(resolve_version(installed.iter().map(String::as_str), requested).map(str::to_string))
    }

    pub fn resolve_cli(&self, requested: &str) -> Result<String> {
        let all = self.list_all()?;
        if let Some(v) = resolve_version(
            all.iter().filter(|v| self.has_cli(v)).map(String::as_str),
            requested,
        ) {
            return Ok(v.to_string());
        }
        if let Some(non_cli) = resolve_version(all.iter().map(String::as_str), requested) {
            anyhow::bail!("PHP {} has no cli package installed", non_cli);
        }
        Err(missing_version_err(requested))
    }

    fn try_resolve_any(&self, requested: &str) -> Result<Option<String>> {
        let installed = self.list_all()?;
        Ok(resolve_version(installed.iter().map(String::as_str), requested).map(str::to_string))
    }

    pub fn resolve_any(&self, requested: &str) -> Result<String> {
        self.try_resolve_any(requested)?
            .ok_or_else(|| missing_version_err(requested))
    }

    pub fn aliased_items(&self) -> Result<Vec<VersionItem>> {
        let installed = self.list_all()?;
        Ok(self.build_aliased_items(&installed))
    }

    pub fn aliased_cli_items(&self) -> Result<Vec<VersionItem>> {
        let installed = self.list_cli()?;
        Ok(self.build_aliased_items(&installed))
    }

    fn build_aliased_items(&self, installed: &[String]) -> Vec<VersionItem> {
        if installed.is_empty() {
            return Vec::new();
        }

        let mut items = Vec::new();

        if let Some(highest) = installed.last() {
            items.push(VersionItem {
                display: format!("latest ({})", highest),
                version: highest.clone(),
                packages: self.installed_packages(highest),
            });
        }

        for line in group_by_minor(installed.iter().map(String::as_str)) {
            let highest_patch = line.latest();
            items.push(VersionItem {
                display: format!("{} ({})", line.minor, highest_patch),
                version: highest_patch.to_string(),
                packages: self.installed_packages(highest_patch),
            });

            for v in &line.versions {
                items.push(VersionItem {
                    display: v.clone(),
                    version: v.clone(),
                    packages: self.installed_packages(v),
                });
            }
        }

        items
    }
}

fn missing_version_err(requested: &str) -> anyhow::Error {
    if requested == "latest" {
        anyhow::anyhow!("No PHP versions are currently installed.")
    } else {
        anyhow::anyhow!("PHP {} is not installed locally.", requested)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(root: &std::path::Path, version: &str, packages: &[&str]) {
        let bin = root.join(version).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for pkg in packages {
            let file = match *pkg {
                "cli" => "php",
                "fpm" => "php-fpm",
                "micro" => "micro.sfx",
                other => panic!("unknown package {other}"),
            };
            std::fs::write(bin.join(file), "").unwrap();
        }
    }

    #[test]
    fn group_by_minor_sorts_minors_and_patches_by_semver() {
        let input = ["8.10.1", "8.2.14", "8.9.10", "8.9.2", "8.10.0", "invalid"];
        let lines = group_by_minor(input);

        let minors: Vec<String> = lines.iter().map(|l| l.minor.to_string()).collect();
        assert_eq!(minors, vec!["8.2", "8.9", "8.10"]);

        assert_eq!(lines[0].versions, vec!["8.2.14"]);
        assert_eq!(lines[0].latest(), "8.2.14");
        assert!(lines[0].superseded().is_empty());

        assert_eq!(lines[1].versions, vec!["8.9.2", "8.9.10"]);
        assert_eq!(lines[1].latest(), "8.9.10");
        assert_eq!(lines[1].superseded(), &["8.9.2"]);

        assert_eq!(lines[2].versions, vec!["8.10.0", "8.10.1"]);
        assert_eq!(lines[2].latest(), "8.10.1");
        assert_eq!(lines[2].superseded(), &["8.10.0"]);
    }

    #[test]
    fn matches_prefix_respects_dot_boundaries() {
        assert!(matches_prefix("8.4.18", "8.4.18"));
        assert!(matches_prefix("8.4.18", "8.4"));
        assert!(matches_prefix("8.4.18", "8"));
        assert!(!matches_prefix("8.40.1", "8.4"));
        assert!(!matches_prefix("8.4.18", "8.3"));
        assert!(!matches_prefix("8.4.18", ""));
    }

    #[test]
    fn resolve_version_handles_latest_exact_and_prefixes() {
        let sorted = ["8.2.14", "8.9.2", "8.9.10", "8.10.0", "8.10.1"];
        let iter = sorted.iter().copied();

        assert_eq!(resolve_version(iter.clone(), "latest"), Some("8.10.1"));
        assert_eq!(resolve_version(iter.clone(), "8.9.2"), Some("8.9.2"));
        assert_eq!(resolve_version(iter.clone(), "8.9"), Some("8.9.10"));
        assert_eq!(resolve_version(iter.clone(), "8.10"), Some("8.10.1"));
        assert_eq!(resolve_version(iter.clone(), "8"), Some("8.10.1"));
        assert_eq!(resolve_version(iter.clone(), "8.1"), None);
        assert_eq!(resolve_version(iter, "7.4"), None);
        assert_eq!(resolve_version(std::iter::empty(), "latest"), None);
    }

    #[test]
    fn store_lists_and_resolves_cli_ignoring_fpm_and_micro_only() {
        let tmp = tempfile::tempdir().unwrap();
        let versions_dir = tmp.path().join("versions");
        seed(&versions_dir, "8.9.5", &["cli"]);
        seed(&versions_dir, "8.9.6", &["fpm"]);
        seed(&versions_dir, "8.10.0", &["micro"]);
        std::fs::write(versions_dir.join("ignore.txt"), "not a dir").unwrap();

        let store = LocalVersionStore::new(versions_dir);

        assert_eq!(store.list_all().unwrap(), vec!["8.9.5", "8.9.6", "8.10.0"]);
        assert_eq!(store.list_cli().unwrap(), vec!["8.9.5"]);
        assert!(store.has_cli("8.9.5"));
        assert!(!store.has_cli("8.9.6"));
        assert_eq!(store.installed_packages("8.9.5"), vec!["cli"]);
        assert_eq!(store.installed_packages("8.9.6"), vec!["fpm"]);
        assert_eq!(store.installed_packages("8.10.0"), vec!["micro"]);

        // CLI resolution ignores fpm-only 8.9.6 and micro-only 8.10.0
        assert_eq!(
            store.try_resolve_cli("latest").unwrap(),
            Some("8.9.5".into())
        );
        assert_eq!(store.try_resolve_cli("8.9").unwrap(), Some("8.9.5".into()));
        assert_eq!(
            store.try_resolve_cli("8.9.5").unwrap(),
            Some("8.9.5".into())
        );
        assert_eq!(store.try_resolve_cli("8.9.6").unwrap(), None);
        assert_eq!(store.try_resolve_cli("8.10").unwrap(), None);

        assert_eq!(store.resolve_cli("latest").unwrap(), "8.9.5");
        assert_eq!(store.resolve_cli("8.9").unwrap(), "8.9.5");
        assert!(
            store
                .resolve_cli("8.9.6")
                .unwrap_err()
                .to_string()
                .contains("has no cli package")
        );
        assert!(
            store
                .resolve_cli("8.10")
                .unwrap_err()
                .to_string()
                .contains("has no cli package")
        );
        assert!(
            store
                .resolve_cli("9.0")
                .unwrap_err()
                .to_string()
                .contains("is not installed locally")
        );

        // Any-package resolution still sees fpm-only and micro-only (for uninstall)
        assert_eq!(
            store.try_resolve_any("latest").unwrap(),
            Some("8.10.0".into())
        );
        assert_eq!(store.try_resolve_any("8.9").unwrap(), Some("8.9.6".into()));
        assert_eq!(store.resolve_any("8.9.6").unwrap(), "8.9.6");
    }

    #[test]
    fn store_empty_directory_errors_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let store = LocalVersionStore::new(tmp.path().join("missing"));

        assert!(store.list_all().unwrap().is_empty());
        assert!(store.list_cli().unwrap().is_empty());
        assert!(store.aliased_items().unwrap().is_empty());
        assert!(
            store
                .resolve_cli("latest")
                .unwrap_err()
                .to_string()
                .contains("No PHP versions are currently installed")
        );
        assert!(
            store
                .resolve_any("latest")
                .unwrap_err()
                .to_string()
                .contains("No PHP versions are currently installed")
        );
    }

    #[test]
    fn store_aliased_items_sort_minor_lines_by_semver() {
        let tmp = tempfile::tempdir().unwrap();
        let versions_dir = tmp.path().join("versions");
        seed(&versions_dir, "8.10.1", &["cli", "fpm"]);
        seed(&versions_dir, "8.2.14", &["cli"]);
        seed(&versions_dir, "8.9.5", &["cli"]);
        seed(&versions_dir, "8.9.6", &["fpm"]);

        let store = LocalVersionStore::new(versions_dir);

        let displays: Vec<String> = store
            .aliased_items()
            .unwrap()
            .into_iter()
            .map(|i| i.display)
            .collect();
        assert_eq!(
            displays,
            vec![
                "latest (8.10.1)",
                "8.2 (8.2.14)",
                "8.2.14",
                "8.9 (8.9.6)",
                "8.9.5",
                "8.9.6",
                "8.10 (8.10.1)",
                "8.10.1",
            ]
        );

        let cli_displays: Vec<String> = store
            .aliased_cli_items()
            .unwrap()
            .into_iter()
            .map(|i| i.display)
            .collect();
        assert_eq!(
            cli_displays,
            vec![
                "latest (8.10.1)",
                "8.2 (8.2.14)",
                "8.2.14",
                "8.9 (8.9.5)",
                "8.9.5",
                "8.10 (8.10.1)",
                "8.10.1",
            ]
        );
    }
}
