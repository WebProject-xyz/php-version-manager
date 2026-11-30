use crate::constants::{BASE_URL, LEGACY_BASE_URL};
use anyhow::{Context, Result};
use flate2::read::GzDecoder;

use reqwest::Client;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tar::Archive;

use colored::Colorize;
use indicatif::{ProgressBar, ProgressStyle};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::Duration;

const CACHE_FILE_PREFIX: &str = "remote_cache";
const CACHE_FILE_SUFFIX: &str = ".json";
const CACHE_DURATION: Duration = Duration::from_secs(24 * 60 * 60); // 24 hours
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const USER_AGENT: &str = concat!("pvm/", env!("CARGO_PKG_VERSION"));

pub(crate) fn http_client() -> Result<Client> {
    Client::builder()
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_REQUEST_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
        .context("Failed to initialize HTTP client")
}

/// Result of attempting to download a package archive to a temporary file.
pub(crate) enum DownloadResponse {
    /// Archive downloaded and rewound to byte 0.
    Found(File),
    /// Remote endpoint returned HTTP 404 Not Found.
    NotFound,
}

/// HTTP transport seam for remote PHP index queries and package archive downloads.
pub(crate) trait HttpTransport {
    async fn get_bytes(&self, url: &str) -> Result<Vec<u8>>;
    async fn download_to_tempfile(&self, url: &str, package: &str) -> Result<DownloadResponse>;
}

/// Production HTTP transport backed by `reqwest::Client`.
pub(crate) struct ReqwestTransport {
    client: Mutex<Option<Client>>,
}

impl ReqwestTransport {
    pub(crate) fn new() -> Self {
        Self {
            client: Mutex::new(None),
        }
    }

    fn client(&self) -> Result<Client> {
        let mut guard = self
            .client
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(client) = guard.as_ref() {
            return Ok(client.clone());
        }
        let client = http_client()?;
        *guard = Some(client.clone());
        Ok(client)
    }
}

impl HttpTransport for ReqwestTransport {
    async fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let client = self.client()?;
        client
            .get(url)
            .send()
            .await
            .context("Failed to fetch version list from remote")?
            .error_for_status()
            .context("Remote server returned an error when fetching version list")?
            .bytes()
            .await
            .context("Failed to read remote version response body")
            .map(|b| b.to_vec())
    }

    async fn download_to_tempfile(&self, url: &str, package: &str) -> Result<DownloadResponse> {
        let client = self.client()?;
        let response = client
            .get(url)
            .send()
            .await
            .context("Failed to connect to download server")?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(DownloadResponse::NotFound);
        }

        let response = response
            .error_for_status()
            .context("Server returned an error while downloading package")?;

        let pb = build_download_progress_bar(response.content_length())?;
        let tmp = stream_to_tempfile(response, &pb).await?;
        pb.finish_with_message(format!("Downloaded package {}", package));
        Ok(DownloadResponse::Found(tmp))
    }
}

/// Snapshot of remotely available PHP versions and their packages for one target triple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteVersionIndex {
    versions: Vec<(String, Vec<String>)>,
}

impl RemoteVersionIndex {
    pub fn entries(&self) -> &[(String, Vec<String>)] {
        &self.versions
    }

    pub fn into_entries(self) -> Vec<(String, Vec<String>)> {
        self.versions
    }

    pub fn is_empty(&self) -> bool {
        self.versions.is_empty()
    }

    pub fn resolve(&self, requested: &str) -> Result<String> {
        resolve_version_from_list(&self.versions, requested)
    }

    pub fn packages_for(&self, resolved_version: &str) -> Option<&[String]> {
        self.versions
            .iter()
            .find(|(v, _)| v == resolved_version)
            .map(|(_, pkgs)| pkgs.as_slice())
    }
}

/// Deep remote-artifact store encapsulating remote PHP index fetching,
/// 24-hour target-scoped caching, and package archive downloading/unpacking.
pub(crate) struct RemoteArtifactStore<T: HttpTransport> {
    pvm_dir: PathBuf,
    target: String,
    primary_base_url: String,
    legacy_base_url: String,
    cache_ttl: Duration,
    transport: T,
    #[cfg(test)]
    index_acquisitions: std::sync::atomic::AtomicUsize,
}

impl RemoteArtifactStore<ReqwestTransport> {
    pub(crate) fn production() -> Result<Self> {
        Ok(Self::new(
            crate::fs::get_pvm_dir()?,
            get_target_triple()?.to_string(),
            BASE_URL.to_string(),
            LEGACY_BASE_URL.to_string(),
            CACHE_DURATION,
            ReqwestTransport::new(),
        ))
    }
}

impl<T: HttpTransport> RemoteArtifactStore<T> {
    pub(crate) fn new(
        pvm_dir: PathBuf,
        target: String,
        primary_base_url: String,
        legacy_base_url: String,
        cache_ttl: Duration,
        transport: T,
    ) -> Self {
        Self {
            pvm_dir,
            target,
            primary_base_url,
            legacy_base_url,
            cache_ttl,
            transport,
            #[cfg(test)]
            index_acquisitions: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn cache_path(&self) -> PathBuf {
        self.pvm_dir.join(cache_filename(&self.target))
    }

    fn read_cached_index(&self) -> Option<RemoteVersionIndex> {
        let cache_path = self.cache_path();
        if !cache_path.exists() {
            return None;
        }
        let file = File::open(&cache_path).ok()?;
        file.lock_shared().ok()?;

        let mut contents = String::new();
        let mut f = &file;
        let read_res = f.read_to_string(&mut contents);
        let metadata_res = file.metadata();
        file.unlock().ok();

        if read_res.is_ok()
            && let Ok(metadata) = metadata_res
            && let Ok(modified) = metadata.modified()
            && let Ok(elapsed) = modified.elapsed()
            && elapsed < self.cache_ttl
            && let Ok(versions) = serde_json::from_str::<Vec<(String, Vec<String>)>>(&contents)
        {
            return Some(RemoteVersionIndex { versions });
        }

        None
    }

    fn write_cached_index(&self, index: &RemoteVersionIndex) {
        let cache_path = self.cache_path();
        if let Ok(json) = serde_json::to_string(&index.versions) {
            std::fs::create_dir_all(&self.pvm_dir).ok();
            if let Ok(file) = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&cache_path)
                && file.lock().is_ok()
            {
                file.set_len(0).ok();
                let mut writer = std::io::BufWriter::new(&file);
                writer.write_all(json.as_bytes()).ok();
                writer.flush().ok();
                file.unlock().ok();
            }
        }
    }

    async fn fetch_remote_index(&self, base_url: &str) -> Result<Vec<RemoteFile>> {
        let json_url = format!("{}?format=json", base_url);
        let body = self.transport.get_bytes(&json_url).await?;
        serde_json::from_slice::<Vec<RemoteFile>>(&body)
            .context("Failed to parse remote version JSON")
    }

    pub(crate) async fn get_index(&self) -> Result<RemoteVersionIndex> {
        #[cfg(test)]
        self.index_acquisitions
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        if let Some(cached) = self.read_cached_index() {
            return Ok(cached);
        }

        println!(
            "{} Fetching available versions from dl.static-php.dev...",
            "↻".blue()
        );
        let spinner = ProgressBar::new_spinner();
        spinner.set_style(
            ProgressStyle::default_spinner()
                .tick_chars("⠁⠂⠄⡀⢀⠠⠐⠈ ")
                .template("{spinner:.blue} {msg}")?,
        );
        spinner.set_message("Fetching...");
        spinner.enable_steady_tick(Duration::from_millis(100));

        let (primary_res, legacy_res) = tokio::join!(
            self.fetch_remote_index(&self.primary_base_url),
            self.fetch_remote_index(&self.legacy_base_url),
        );
        spinner.finish_and_clear();

        let primary_versions = parse_remote_versions(&primary_res?, &self.target);
        let versions = match legacy_res {
            Ok(legacy_files) => {
                let legacy_versions = parse_remote_versions(&legacy_files, &self.target);
                merge_remote_versions(primary_versions, legacy_versions)
            }
            Err(_) => primary_versions,
        };

        let index = RemoteVersionIndex { versions };
        self.write_cached_index(&index);
        Ok(index)
    }

    pub(crate) async fn resolve_version(&self, requested: &str) -> Result<String> {
        let index = self.get_index().await?;
        index.resolve(requested)
    }

    pub(crate) async fn download_and_extract(
        &self,
        resolved_version: &str,
        package: &str,
        dest: &Path,
    ) -> Result<()> {
        let mut downloaded = None;
        for base_url in [&self.primary_base_url, &self.legacy_base_url] {
            let url = package_download_url(base_url, resolved_version, package, &self.target);
            match self
                .transport
                .download_to_tempfile(&url, package)
                .await
                .with_context(|| {
                    format!("Failed to download PHP {} ({})", resolved_version, package)
                })? {
                DownloadResponse::Found(file) => {
                    downloaded = Some(file);
                    break;
                }
                DownloadResponse::NotFound => continue,
            }
        }

        let tmp = downloaded.ok_or_else(|| {
            anyhow::anyhow!(
                "Server returned 404 Not Found for PHP {} ({})",
                resolved_version,
                package
            )
        })?;

        extract_package_archive(tmp, dest)
    }

    #[cfg(test)]
    pub(crate) fn clear_cache(&self) -> Result<usize> {
        clear_cache_in(&self.pvm_dir)
    }

    #[cfg(test)]
    pub(crate) fn transport(&self) -> &T {
        &self.transport
    }

    #[cfg(test)]
    pub(crate) fn index_acquisitions(&self) -> usize {
        self.index_acquisitions
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

fn cache_filename(target: &str) -> String {
    format!("{}-{}{}", CACHE_FILE_PREFIX, target, CACHE_FILE_SUFFIX)
}

fn is_cache_filename(name: &str) -> bool {
    name.starts_with(CACHE_FILE_PREFIX) && name.ends_with(CACHE_FILE_SUFFIX)
}

fn clear_cache_in(pvm_dir: &Path) -> Result<usize> {
    let mut removed: usize = 0;

    match std::fs::read_dir(pvm_dir) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                if is_cache_filename(name)
                    && entry.file_type().map(|ft| ft.is_file()).unwrap_or(false)
                {
                    std::fs::remove_file(entry.path())
                        .with_context(|| format!("Failed to remove cache file '{}'", name))?;
                    removed += 1;
                }
            }
        }
        // No PVM dir yet means there is nothing cached — that is fine.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).context(format!(
                "Failed to read PVM directory '{}'",
                pvm_dir.display()
            ));
        }
    }

    Ok(removed)
}

fn extract_package_archive(archive_file: File, dest: &Path) -> Result<()> {
    let tar = GzDecoder::new(archive_file);
    let mut archive = Archive::new(tar);

    let bin_dir = dest.join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    archive.unpack(&bin_dir).context(
        "Failed to unpack downloaded archive - the file might be corrupted or incomplete",
    )?;

    // Make extracted binaries executable
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(entries) = std::fs::read_dir(&bin_dir) {
            for entry in entries.flatten() {
                if let (Ok(metadata), true) = (
                    entry.metadata(),
                    entry.file_type().map(|ft| ft.is_file()).unwrap_or(false),
                ) {
                    let mut perms = metadata.permissions();
                    perms.set_mode(0o755);
                    std::fs::set_permissions(entry.path(), perms).ok();
                }
            }
        }
    }

    Ok(())
}

#[derive(Deserialize)]
struct RemoteFile {
    name: String,
    is_dir: bool,
}

fn is_stable_release_version(version: &str) -> bool {
    semver::Version::parse(version).is_ok_and(|v| v.pre.is_empty() && v.build.is_empty())
}

fn parse_remote_versions(files: &[RemoteFile], target: &str) -> Vec<(String, Vec<String>)> {
    let suffix = format!("-{}.tar.gz", target);

    let mut versions_map: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for file in files {
        if !file.is_dir
            && file.name.starts_with("php-")
            && file.name.ends_with(&suffix)
            && let Some(rest) = file
                .name
                .strip_prefix("php-")
                .and_then(|s| s.strip_suffix(&suffix))
            && let Some(idx) = rest.rfind('-')
        {
            let version = &rest[..idx];
            let package = &rest[idx + 1..];
            // v3/php-bin/bulk publishes revision rebuilds (e.g. php-8.5.12-1-cli-...) alongside
            // canonical php-8.5.12-cli-... archives; semver treats "-1" as a pre-release, which
            // would duplicate the version and sort it before 8.5.12.
            if !package.is_empty() && is_stable_release_version(version) {
                versions_map
                    .entry(version.to_string())
                    .or_default()
                    .push(package.to_string());
            }
        }
    }

    let mut versions: Vec<(String, Vec<String>)> = versions_map.into_iter().collect();
    sort_and_dedup_versions(&mut versions);
    versions
}

fn sort_and_dedup_versions(versions: &mut [(String, Vec<String>)]) {
    versions.sort_by(|a, b| {
        let v1 = semver::Version::parse(&a.0).unwrap_or(semver::Version::new(0, 0, 0));
        let v2 = semver::Version::parse(&b.0).unwrap_or(semver::Version::new(0, 0, 0));
        v1.cmp(&v2)
    });

    for (_, pkgs) in versions {
        pkgs.sort();
        pkgs.dedup();
    }
}

fn merge_remote_versions(
    primary: Vec<(String, Vec<String>)>,
    legacy: Vec<(String, Vec<String>)>,
) -> Vec<(String, Vec<String>)> {
    let mut merged: std::collections::HashMap<String, Vec<String>> = legacy.into_iter().collect();
    for (version, pkgs) in primary {
        merged.insert(version, pkgs);
    }
    let mut versions: Vec<(String, Vec<String>)> = merged.into_iter().collect();
    sort_and_dedup_versions(&mut versions);
    versions
}

pub(crate) fn get_target_triple() -> Result<&'static str> {
    use std::env::consts::{ARCH, OS};
    match (OS, ARCH) {
        ("linux", "x86_64") => Ok("linux-x86_64"),
        ("linux", "aarch64") => Ok("linux-aarch64"),
        ("macos", "x86_64") => Ok("macos-x86_64"),
        ("macos", "aarch64") => Ok("macos-aarch64"),
        _ => anyhow::bail!("Unsupported OS/Architecture: {}-{}", OS, ARCH),
    }
}

pub(crate) fn build_download_progress_bar(total_size: Option<u64>) -> Result<ProgressBar> {
    let pb = if let Some(size) = total_size {
        let pb = ProgressBar::new(size);
        pb.set_style(ProgressStyle::default_bar()
            .template("{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {bytes}/{total_bytes} ({eta})")?
            .progress_chars("#>-"));
        pb
    } else {
        let pb = ProgressBar::new_spinner();
        pb.set_style(ProgressStyle::default_spinner().template(
            "{spinner:.green} [{elapsed_precise}] {bytes} downloaded ({bytes_per_sec})",
        )?);
        pb
    };
    Ok(pb)
}

// Stream the response into a temp file to avoid materializing the whole archive in memory,
// returning a handle rewound to position 0 so the caller can feed it to a decoder.
pub(crate) async fn stream_to_tempfile(
    mut response: reqwest::Response,
    pb: &ProgressBar,
) -> Result<File> {
    let mut tmp = tempfile::tempfile().context("Failed to create temporary archive file")?;
    let mut downloaded: u64 = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .context("Error while downloading chunk")?
    {
        tmp.write_all(&chunk)
            .context("Failed to write archive chunk to temp file")?;
        downloaded += chunk.len() as u64;
        pb.set_position(downloaded);
    }
    tmp.flush().context("Failed to flush temp archive file")?;
    tmp.seek(SeekFrom::Start(0))
        .context("Failed to rewind temp archive file")?;
    Ok(tmp)
}

pub async fn get_available_versions() -> Result<Vec<(String, Vec<String>)>> {
    let store = RemoteArtifactStore::production()?;
    Ok(store.get_index().await?.into_entries())
}

pub async fn resolve_version(requested: &str) -> Result<String> {
    let store = RemoteArtifactStore::production()?;
    store.resolve_version(requested).await
}

pub fn clear_cache() -> Result<usize> {
    let pvm_dir = crate::fs::get_pvm_dir()?;
    clear_cache_in(&pvm_dir)
}

fn resolve_version_from_list(
    versions: &[(String, Vec<String>)],
    requested: &str,
) -> Result<String> {
    if requested == "latest" {
        if let Some((latest, _)) = versions.last() {
            return Ok(latest.clone());
        } else {
            anyhow::bail!("No versions available from remote");
        }
    }

    // Exact match
    if versions.iter().any(|(v, _)| v == requested) {
        return Ok(requested.to_string());
    }

    // Look for latest patch (e.g., requested "8.3", look for "8.3.*")
    let prefix = format!("{}.", requested);
    let matching: Vec<&String> = versions
        .iter()
        .filter_map(|(v, _)| {
            if v.starts_with(&prefix) {
                Some(v)
            } else {
                None
            }
        })
        .collect();

    // The list is already sorted ascending, so the last match is the newest
    if let Some(latest) = matching.last() {
        return Ok((*latest).clone());
    }

    anyhow::bail!(
        "Could not resolve a remotely available version matching '{}'",
        requested
    )
}

fn package_download_url(
    base_url: &str,
    resolved_version: &str,
    package: &str,
    target: &str,
) -> String {
    format!(
        "{}php-{}-{}-{}.tar.gz",
        base_url, resolved_version, package, target
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> RemoteFile {
        RemoteFile {
            name: name.to_string(),
            is_dir: false,
        }
    }

    fn dir(name: &str) -> RemoteFile {
        RemoteFile {
            name: name.to_string(),
            is_dir: true,
        }
    }

    #[test]
    fn parse_remote_versions_filters_v3_artifacts_and_sorts_semver() {
        let entries = vec![
            dir("license/"),
            file("README.txt"),
            file("build-manifest.json"),
            file("php-8.5.12-micro-linux-x86_64.tar.gz"),
            file("php-8.5.12-cli-linux-x86_64.tar.gz"),
            file("php-8.5.12-cli-linux-x86_64.tar.gz"),
            file("php-8.5.12-fpm-linux-x86_64.tar.gz"),
            file("php-8.5.12-cli-linux-x86_64.tar.gz.sha256"),
            file("php-8.5.12-1-cli-linux-x86_64.tar.gz"),
            file("php-8.5.12-1-fpm-linux-x86_64.tar.gz"),
            file("php-8.5.12-1-micro-linux-x86_64.tar.gz"),
            file("php-8.5.12-cli-macos-aarch64.tar.gz"),
            file("php-8.4.27-cli-linux-x86_64.tar.gz"),
            file("php-8.4.9-cli-linux-x86_64.tar.gz"),
            file("php-8.6.0-rc1-cli-linux-x86_64.tar.gz"),
        ];

        let parsed = parse_remote_versions(&entries, "linux-x86_64");
        assert_eq!(
            parsed,
            vec![
                ("8.4.9".to_string(), vec!["cli".to_string()]),
                ("8.4.27".to_string(), vec!["cli".to_string()]),
                (
                    "8.5.12".to_string(),
                    vec!["cli".to_string(), "fpm".to_string(), "micro".to_string()]
                ),
            ]
        );
    }

    #[test]
    fn resolve_version_from_list_handles_latest_exact_minor_and_missing() {
        let versions = vec![
            ("8.4.9".to_string(), vec!["cli".to_string()]),
            ("8.4.27".to_string(), vec!["cli".to_string()]),
            ("8.5.12".to_string(), vec!["cli".to_string()]),
        ];

        assert_eq!(
            resolve_version_from_list(&versions, "latest").unwrap(),
            "8.5.12"
        );
        assert_eq!(
            resolve_version_from_list(&versions, "8.4.9").unwrap(),
            "8.4.9"
        );
        assert_eq!(
            resolve_version_from_list(&versions, "8.4").unwrap(),
            "8.4.27"
        );
        assert!(resolve_version_from_list(&versions, "7.4").is_err());
        assert!(resolve_version_from_list(&[], "latest").is_err());
    }

    #[test]
    fn merge_remote_versions_retains_legacy_and_prefers_primary() {
        let primary = vec![
            (
                "8.4.27".to_string(),
                vec!["cli".to_string(), "fpm".to_string()],
            ),
            ("8.5.12".to_string(), vec!["cli".to_string()]),
        ];
        let legacy = vec![
            ("8.0.30".to_string(), vec!["cli".to_string()]),
            ("8.1.34".to_string(), vec!["cli".to_string()]),
            ("8.4.27".to_string(), vec!["cli".to_string()]),
        ];

        assert_eq!(
            merge_remote_versions(primary, legacy),
            vec![
                ("8.0.30".to_string(), vec!["cli".to_string()]),
                ("8.1.34".to_string(), vec!["cli".to_string()]),
                (
                    "8.4.27".to_string(),
                    vec!["cli".to_string(), "fpm".to_string()]
                ),
                ("8.5.12".to_string(), vec!["cli".to_string()]),
            ]
        );
    }

    #[test]
    fn package_download_url_formats_primary_and_legacy_urls() {
        assert_eq!(
            package_download_url(BASE_URL, "8.5.12", "cli", "linux-x86_64"),
            "https://dl.static-php.dev/v3/php-bin/bulk/php-8.5.12-cli-linux-x86_64.tar.gz"
        );
        assert_eq!(
            package_download_url(LEGACY_BASE_URL, "8.0.30", "cli", "linux-x86_64"),
            "https://dl.static-php.dev/static-php-cli/bulk/php-8.0.30-cli-linux-x86_64.tar.gz"
        );
    }

    #[tokio::test]
    async fn get_index_merges_primary_and_legacy_and_prefers_primary() {
        let pvm_dir = tempfile::tempdir().unwrap();
        let transport = test_support::MockTransport::new()
            .with_text(
                "https://primary.test/bulk/?format=json",
                test_support::index_json(&[
                    ("license/", true),
                    ("php-8.5.12-cli-linux-x86_64.tar.gz", false),
                    ("php-8.5.12-fpm-linux-x86_64.tar.gz", false),
                    ("php-8.5.12-1-cli-linux-x86_64.tar.gz", false),
                    ("php-8.5.12-cli-macos-aarch64.tar.gz", false),
                    ("php-8.4.27-cli-linux-x86_64.tar.gz", false),
                    ("php-8.4.27-fpm-linux-x86_64.tar.gz", false),
                ]),
            )
            .with_text(
                "https://legacy.test/bulk/?format=json",
                test_support::index_json(&[
                    ("php-8.0.30-cli-linux-x86_64.tar.gz", false),
                    ("php-8.1.34-cli-linux-x86_64.tar.gz", false),
                    ("php-8.4.27-cli-linux-x86_64.tar.gz", false),
                ]),
            );

        let store = test_support::test_store(pvm_dir.path(), transport);

        let index = store.get_index().await.unwrap();
        assert_eq!(
            index.entries(),
            &[
                ("8.0.30".to_string(), vec!["cli".to_string()]),
                ("8.1.34".to_string(), vec!["cli".to_string()]),
                (
                    "8.4.27".to_string(),
                    vec!["cli".to_string(), "fpm".to_string()]
                ),
                (
                    "8.5.12".to_string(),
                    vec!["cli".to_string(), "fpm".to_string()]
                ),
            ]
        );

        let mut requested = store.transport.text_urls();
        requested.sort();
        assert_eq!(
            requested,
            vec![
                "https://legacy.test/bulk/?format=json".to_string(),
                "https://primary.test/bulk/?format=json".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn get_index_degrades_gracefully_when_legacy_index_fails() {
        let pvm_dir = tempfile::tempdir().unwrap();
        let transport = test_support::MockTransport::new()
            .with_text(
                "https://primary.test/bulk/?format=json",
                test_support::index_json(&[("php-8.5.12-cli-linux-x86_64.tar.gz", false)]),
            )
            .with_text_error(
                "https://legacy.test/bulk/?format=json",
                "legacy endpoint unavailable",
            );

        let store = test_support::test_store(pvm_dir.path(), transport);

        let index = store.get_index().await.unwrap();
        assert_eq!(
            index.entries(),
            &[("8.5.12".to_string(), vec!["cli".to_string()])]
        );
    }

    #[tokio::test]
    async fn get_index_uses_24h_cache_and_refreshes_after_expiry() {
        let pvm_dir = tempfile::tempdir().unwrap();
        let transport = test_support::MockTransport::new()
            .with_text_sequence(
                "https://primary.test/bulk/?format=json",
                vec![
                    Ok(test_support::index_json(&[(
                        "php-8.4.1-cli-linux-x86_64.tar.gz",
                        false,
                    )])),
                    Ok(test_support::index_json(&[(
                        "php-8.4.2-cli-linux-x86_64.tar.gz",
                        false,
                    )])),
                ],
            )
            .with_text("https://legacy.test/bulk/?format=json", "[]".to_string());

        let store = test_support::test_store(pvm_dir.path(), transport);

        // Cold cache: fetches from transport and writes cache file.
        let first = store.get_index().await.unwrap();
        assert_eq!(
            first.entries(),
            &[("8.4.1".to_string(), vec!["cli".to_string()])]
        );
        assert_eq!(store.transport.text_urls().len(), 2);

        // Warm cache (just written): 0 additional HTTP requests.
        let second = store.get_index().await.unwrap();
        assert_eq!(second, first);
        assert_eq!(store.transport.text_urls().len(), 2);

        // 23 hours old (still inside 24h TTL): still a cache hit.
        let cache_file = File::options()
            .write(true)
            .open(store.cache_path())
            .unwrap();
        cache_file
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(23 * 60 * 60))
            .unwrap();
        drop(cache_file);

        let third = store.get_index().await.unwrap();
        assert_eq!(third, first);
        assert_eq!(store.transport.text_urls().len(), 2);

        // 25 hours old (past 24h TTL): refreshes from transport and updates cache.
        let cache_file = File::options()
            .write(true)
            .open(store.cache_path())
            .unwrap();
        cache_file
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(25 * 60 * 60))
            .unwrap();
        drop(cache_file);

        let refreshed = store.get_index().await.unwrap();
        assert_eq!(
            refreshed.entries(),
            &[("8.4.2".to_string(), vec!["cli".to_string()])]
        );
        assert_eq!(store.transport.text_urls().len(), 4);

        // Subsequent call hits the refreshed cache without hitting transport again.
        let cached_again = store.get_index().await.unwrap();
        assert_eq!(cached_again, refreshed);
        assert_eq!(store.transport.text_urls().len(), 4);
    }

    #[tokio::test]
    async fn download_and_extract_falls_back_to_legacy_on_404() {
        let pvm_dir = tempfile::tempdir().unwrap();
        let dest = pvm_dir.path().join("versions").join("8.0.30");
        let archive = test_support::build_tar_gz(&[("php", b"#!/bin/sh\necho 8.0.30\n", 0o644)]);

        let primary_url =
            "https://primary.test/bulk/php-8.0.30-cli-linux-x86_64.tar.gz".to_string();
        let legacy_url = "https://legacy.test/bulk/php-8.0.30-cli-linux-x86_64.tar.gz".to_string();

        let transport = test_support::MockTransport::new()
            .with_download_not_found(&primary_url)
            .with_download(&legacy_url, archive);

        let store = test_support::test_store(pvm_dir.path(), transport);

        store
            .download_and_extract("8.0.30", "cli", &dest)
            .await
            .unwrap();

        assert_eq!(
            store.transport.download_urls(),
            vec![primary_url, legacy_url]
        );

        let php_bin = dest.join("bin").join("php");
        assert_eq!(
            std::fs::read(&php_bin).unwrap(),
            b"#!/bin/sh\necho 8.0.30\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&php_bin).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
    }

    #[tokio::test]
    async fn download_and_extract_unpacks_archive_and_sets_executable_permissions() {
        let pvm_dir = tempfile::tempdir().unwrap();
        let dest = pvm_dir.path().join("versions").join("8.5.12");
        let archive = test_support::build_tar_gz(&[
            ("php", b"#!/bin/sh\necho php\n", 0o644),
            ("php-fpm", b"#!/bin/sh\necho fpm\n", 0o600),
        ]);

        let primary_url =
            "https://primary.test/bulk/php-8.5.12-cli-linux-x86_64.tar.gz".to_string();

        let transport = test_support::MockTransport::new().with_download(&primary_url, archive);

        let store = test_support::test_store(pvm_dir.path(), transport);

        store
            .download_and_extract("8.5.12", "cli", &dest)
            .await
            .unwrap();

        assert_eq!(store.transport.download_urls(), vec![primary_url]);

        for (name, expected_body) in [
            ("php", b"#!/bin/sh\necho php\n".as_slice()),
            ("php-fpm", b"#!/bin/sh\necho fpm\n".as_slice()),
        ] {
            let path = dest.join("bin").join(name);
            assert_eq!(std::fs::read(&path).unwrap(), expected_body);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o755, "{} must be chmod 0755", name);
            }
        }
    }

    #[tokio::test]
    async fn download_and_extract_does_not_fallback_on_non_404_error() {
        let pvm_dir = tempfile::tempdir().unwrap();
        let dest = pvm_dir.path().join("versions").join("8.5.12");

        let primary_url =
            "https://primary.test/bulk/php-8.5.12-cli-linux-x86_64.tar.gz".to_string();
        let transport = test_support::MockTransport::new()
            .with_download_error(&primary_url, "HTTP 500 Internal Server Error");

        let store = test_support::test_store(pvm_dir.path(), transport);

        let err = store
            .download_and_extract("8.5.12", "cli", &dest)
            .await
            .unwrap_err();
        let rendered = format!("{:#}", err);
        assert!(rendered.contains("Failed to download PHP 8.5.12 (cli)"));
        assert!(rendered.contains("HTTP 500 Internal Server Error"));
        assert_eq!(store.transport.download_urls(), vec![primary_url]);
    }

    #[tokio::test]
    async fn get_index_rejects_invalid_utf8_response_bytes() {
        let pvm_dir = tempfile::tempdir().unwrap();
        let invalid_utf8 = b"[{\"name\":\"php-8.5.12-\xff-linux-x86_64.tar.gz\",\"is_dir\":false}]";
        let transport = test_support::MockTransport::new()
            .with_bytes(
                "https://primary.test/bulk/?format=json",
                invalid_utf8.to_vec(),
            )
            .with_text("https://legacy.test/bulk/?format=json", "[]".to_string());

        let store = test_support::test_store(pvm_dir.path(), transport);

        let err = store.get_index().await.unwrap_err();
        assert!(
            err.to_string()
                .contains("Failed to parse remote version JSON")
        );
    }

    #[tokio::test]
    async fn clear_cache_removes_cache_files_and_forces_refresh() {
        let pvm_dir = tempfile::tempdir().unwrap();
        let transport = test_support::MockTransport::new()
            .with_text(
                "https://primary.test/bulk/?format=json",
                test_support::index_json(&[("php-8.5.12-cli-linux-x86_64.tar.gz", false)]),
            )
            .with_text("https://legacy.test/bulk/?format=json", "[]".to_string());

        let store = test_support::test_store(pvm_dir.path(), transport);

        store.get_index().await.unwrap();
        std::fs::write(pvm_dir.path().join("remote_cache-macos-aarch64.json"), "[]").unwrap();
        std::fs::write(pvm_dir.path().join("remote_cache.json"), "[]").unwrap();
        std::fs::write(pvm_dir.path().join("default"), "8.5.12").unwrap();

        let removed = store.clear_cache().unwrap();
        assert_eq!(removed, 3);
        assert!(pvm_dir.path().join("default").exists());
        assert!(!store.cache_path().exists());

        // Next index read must hit transport again because cache was cleared.
        store.get_index().await.unwrap();
        assert_eq!(store.transport.text_urls().len(), 4);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::collections::{HashMap, VecDeque};

    pub(crate) fn test_store(
        pvm_dir: &Path,
        transport: MockTransport,
    ) -> RemoteArtifactStore<MockTransport> {
        RemoteArtifactStore::new(
            pvm_dir.to_path_buf(),
            "linux-x86_64".to_string(),
            "https://primary.test/bulk/".to_string(),
            "https://legacy.test/bulk/".to_string(),
            CACHE_DURATION,
            transport,
        )
    }

    pub(crate) enum MockDownload {
        Found(Vec<u8>),
        NotFound,
        Error(String),
    }

    type BytesResponseQueue = VecDeque<Result<Vec<u8>, String>>;

    pub(crate) struct MockTransport {
        text_responses: Mutex<HashMap<String, BytesResponseQueue>>,
        download_responses: Mutex<HashMap<String, MockDownload>>,
        recorded_text_urls: Mutex<Vec<String>>,
        recorded_download_urls: Mutex<Vec<String>>,
    }

    impl MockTransport {
        pub(crate) fn new() -> Self {
            Self {
                text_responses: Mutex::new(HashMap::new()),
                download_responses: Mutex::new(HashMap::new()),
                recorded_text_urls: Mutex::new(Vec::new()),
                recorded_download_urls: Mutex::new(Vec::new()),
            }
        }

        pub(crate) fn with_text(self, url: impl Into<String>, body: String) -> Self {
            self.with_text_sequence(url, vec![Ok(body)])
        }

        pub(crate) fn with_bytes(self, url: impl Into<String>, body: Vec<u8>) -> Self {
            self.text_responses
                .lock()
                .unwrap()
                .insert(url.into(), VecDeque::from(vec![Ok(body)]));
            self
        }

        pub(crate) fn with_text_error(
            self,
            url: impl Into<String>,
            err: impl Into<String>,
        ) -> Self {
            self.with_text_sequence(url, vec![Err(err.into())])
        }

        pub(crate) fn with_text_sequence(
            self,
            url: impl Into<String>,
            responses: Vec<Result<String, String>>,
        ) -> Self {
            let byte_responses = responses
                .into_iter()
                .map(|r| r.map(String::into_bytes))
                .collect();
            self.text_responses
                .lock()
                .unwrap()
                .insert(url.into(), byte_responses);
            self
        }

        pub(crate) fn with_download(self, url: impl Into<String>, bytes: Vec<u8>) -> Self {
            self.download_responses
                .lock()
                .unwrap()
                .insert(url.into(), MockDownload::Found(bytes));
            self
        }

        pub(crate) fn with_download_not_found(self, url: impl Into<String>) -> Self {
            self.download_responses
                .lock()
                .unwrap()
                .insert(url.into(), MockDownload::NotFound);
            self
        }

        pub(crate) fn with_download_error(
            self,
            url: impl Into<String>,
            err: impl Into<String>,
        ) -> Self {
            self.download_responses
                .lock()
                .unwrap()
                .insert(url.into(), MockDownload::Error(err.into()));
            self
        }

        pub(crate) fn text_urls(&self) -> Vec<String> {
            self.recorded_text_urls.lock().unwrap().clone()
        }

        pub(crate) fn download_urls(&self) -> Vec<String> {
            self.recorded_download_urls.lock().unwrap().clone()
        }
    }

    impl HttpTransport for MockTransport {
        async fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
            self.recorded_text_urls
                .lock()
                .unwrap()
                .push(url.to_string());
            let mut map = self.text_responses.lock().unwrap();
            let queue = map
                .get_mut(url)
                .ok_or_else(|| anyhow::anyhow!("Unexpected GET {}", url))?;
            let response = if queue.len() > 1 {
                queue.pop_front().unwrap()
            } else {
                queue
                    .front()
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("No responses configured for {}", url))?
            };
            response.map_err(|msg| anyhow::anyhow!(msg))
        }

        async fn download_to_tempfile(
            &self,
            url: &str,
            _package: &str,
        ) -> Result<DownloadResponse> {
            self.recorded_download_urls
                .lock()
                .unwrap()
                .push(url.to_string());
            let map = self.download_responses.lock().unwrap();
            match map.get(url) {
                Some(MockDownload::Found(bytes)) => {
                    let mut tmp = tempfile::tempfile()?;
                    tmp.write_all(bytes)?;
                    tmp.flush()?;
                    tmp.seek(SeekFrom::Start(0))?;
                    Ok(DownloadResponse::Found(tmp))
                }
                Some(MockDownload::NotFound) => Ok(DownloadResponse::NotFound),
                Some(MockDownload::Error(msg)) => anyhow::bail!("{}", msg),
                None => anyhow::bail!("Unexpected download GET {}", url),
            }
        }
    }

    pub(crate) fn index_json(entries: &[(&str, bool)]) -> String {
        let items: Vec<serde_json::Value> = entries
            .iter()
            .map(|(name, is_dir)| {
                serde_json::json!({
                    "name": name,
                    "is_dir": is_dir,
                })
            })
            .collect();
        serde_json::to_string(&items).unwrap()
    }

    pub(crate) fn build_tar_gz(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (name, content, mode) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(*mode);
            header.set_cksum();
            builder.append_data(&mut header, *name, *content).unwrap();
        }
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap()
    }
}
