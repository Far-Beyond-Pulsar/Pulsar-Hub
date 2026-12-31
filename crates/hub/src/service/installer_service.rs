use std::sync::atomic::{AtomicBool, Ordering};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use walkdir::WalkDir;

use crate::service::build_stamp::SrcStamp;

// ── Data Types ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PulsarInstallMetadata {
    pub version: String,
    pub install_date: String,
    pub install_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct InstalledVersion {
    pub metadata: PulsarInstallMetadata,
    /// `None` until measured: walking an install takes too long to do while
    /// scanning ([`measure_install_size`]).
    pub disk_size_bytes: Option<u64>,
    pub update_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    pub name: String,
    pub body: String,
    pub assets: Vec<GitHubAsset>,
    pub prerelease: bool,
    /// ISO-8601 publish timestamp from the GitHub API.
    #[serde(default)]
    pub published_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
    /// Per-asset digest from the GitHub REST API, formatted `sha256:<hex>`;
    /// absent on older responses.
    #[serde(default, rename = "digest", skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// A release channel a user can opt into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReleaseChannel {
    /// Anything `>= 1.0.0` from the main Pulsar-Native repo.
    Stable,
    /// Anything `< 1.0.0` from the main Pulsar-Native repo.
    Alpha,
    /// Anything from the dedicated Nightly repo.
    Nightly,
}

impl ReleaseChannel {
    pub const ALL: [ReleaseChannel; 3] = [
        ReleaseChannel::Stable,
        ReleaseChannel::Alpha,
        ReleaseChannel::Nightly,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            ReleaseChannel::Stable => "Stable",
            ReleaseChannel::Alpha => "Alpha",
            ReleaseChannel::Nightly => "Nightly",
        }
    }

    pub fn repo(&self) -> &'static str {
        match self {
            ReleaseChannel::Stable | ReleaseChannel::Alpha => "Far-Beyond-Pulsar/Pulsar-Native",
            ReleaseChannel::Nightly => "Far-Beyond-Pulsar/Nightly",
        }
    }

    /// Whether this channel would show `release` (repo + version scoped).
    pub fn includes(&self, release: &GitHubRelease) -> bool {
        match self {
            ReleaseChannel::Nightly => true,
            ReleaseChannel::Stable => version_major(&release.tag_name)
                .map(|m| m >= 1)
                .unwrap_or(false),
            ReleaseChannel::Alpha => version_major(&release.tag_name)
                .map(|m| m >= 0 && m < 1)
                .unwrap_or(false),
        }
    }
}

/// Pagination/loading state for a single source repo being paged through.
#[derive(Debug, Clone)]
pub struct ChannelSource {
    pub repo: &'static str,
    pub page: u32,
    pub has_more: bool,
    pub loading: bool,
    pub error: Option<String>,
    /// Releases fetched so far for this repo (unfiltered by channel).
    pub fetched: Vec<GitHubRelease>,
}

impl ChannelSource {
    pub fn new(repo: &'static str) -> Self {
        Self {
            repo,
            page: 0,
            has_more: true,
            loading: false,
            error: None,
            fetched: Vec::new(),
        }
    }
}

/// The canonical set of repos used as release sources.
pub fn default_channel_sources() -> Vec<ChannelSource> {
    vec![
        ChannelSource::new(ReleaseChannel::Stable.repo()),
        ChannelSource::new(ReleaseChannel::Nightly.repo()),
    ]
}

/// Parse the leading numeric major/minor from a release tag for version checks.
fn version_major(tag: &str) -> Option<i64> {
    let t = tag
        .trim()
        .trim_start_matches(|c: char| c == 'v' || c == 'V' || c == ' ');
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// Parse a leading `x.y.z` from a release tag / version string.
pub fn parse_version(tag: &str) -> Option<(u64, u64, u64)> {
    let t = tag
        .trim()
        .trim_start_matches(['v', 'V', '>', '<', '=', ' ']);
    let first: &str = t.split_whitespace().next().unwrap_or(t);
    let mut parts = first
        .split('.')
        .map(|p| p.trim_end_matches(|c: char| !c.is_ascii_digit()));
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let patch = parts.next().unwrap_or("0").parse().unwrap_or(0);
    Some((major, minor, patch))
}

/// Parse the minimum version a project requires out of an `engine_version`
/// string. `">0.1.0"` → `0.1.0`; a `nightly-…` tag yields `None`.
pub fn required_min_version(required: &str) -> Option<(u64, u64, u64)> {
    let t = required.trim();
    if t.to_lowercase().starts_with("nightly-") {
        return None;
    }
    parse_version(t)
}

/// Whether `version` names the local source build. The versions screen used to
/// show it as `vsrc`, so projects pinned by hand may say that.
pub fn is_src_version(version: &str) -> bool {
    matches!(
        version.trim().to_ascii_lowercase().as_str(),
        "src" | "vsrc"
    )
}

/// A version as shown to the user: `v0.3.0`, a nightly's tag, or `src` for the
/// source build. Installs record the release's tag, which has its own `v`.
pub fn version_label(version: &str) -> String {
    if is_src_version(version) {
        "src".to_string()
    } else if version.starts_with(|c: char| c.is_ascii_digit()) {
        format!("v{version}")
    } else {
        version.to_string()
    }
}

/// Whether `installed_version` satisfies a project's `required` engine version.
///
/// Exact `nightly-…` tags must match exactly; everything else is treated as a
/// minimum `x.y.z` requirement.
pub fn installed_satisfies(installed_version: &str, required: &str) -> bool {
    let req = required.trim();
    if req.eq_ignore_ascii_case("src") {
        return installed_version.trim().eq_ignore_ascii_case("src");
    }
    if req.to_lowercase().starts_with("nightly-") {
        return installed_version.trim() == req;
    }
    let Some(min) = required_min_version(req) else {
        return false;
    };
    parse_version(installed_version)
        .map(|v| v >= min)
        .unwrap_or(false)
}

/// Whether an installed set contains at least one version satisfying `required`.
/// Scanned installed versions plus the special local "src" engine (if a source
/// checkout is configured). The `src` entry ties projects that opt into the
/// `src` engine version to a local source checkout.
pub fn installed_versions_with_src(src: Option<&std::path::Path>) -> Vec<InstalledVersion> {
    let mut versions = scan_installed_versions();
    if let Some(src) = src {
        versions.retain(|v| v.metadata.version != "src");
        versions.push(InstalledVersion {
            metadata: PulsarInstallMetadata {
                version: "src".to_string(),
                install_date: chrono::Utc::now().to_rfc3339(),
                install_path: src.to_path_buf(),
            },
            // A source checkout is not measured.
            disk_size_bytes: Some(0),
            update_available: false,
        });
        versions.sort_by(|a, b| b.metadata.install_date.cmp(&a.metadata.install_date));
    }
    versions
}

/// The newest downloaded engine. The source build is left out: it has to be
/// built before it can start, so it cannot be launched from its folder.
pub fn newest_release_install(installed: &[InstalledVersion]) -> Option<&InstalledVersion> {
    installed
        .iter()
        .find(|v| !v.metadata.version.eq_ignore_ascii_case("src"))
}

pub fn any_installed_satisfies(installed: &[InstalledVersion], required: &str) -> bool {
    installed
        .iter()
        .any(|v| installed_satisfies(&v.metadata.version, required))
}

/// The installed engine to open a project that asks for `required` in: exactly
/// that version when it is installed, else the newest that satisfies it.
pub fn installed_for<'a>(
    installed: &'a [InstalledVersion],
    required: &str,
) -> Option<&'a InstalledVersion> {
    let bare = |version: &str| version.trim().trim_start_matches(['v', 'V']).to_string();
    installed
        .iter()
        .find(|v| {
            bare(&v.metadata.version) == bare(required)
                && installed_satisfies(&v.metadata.version, required)
        })
        .or_else(|| newest_satisfying(installed, required))
}

/// The newest installed engine that satisfies `required`, when several are installed side by side.
pub fn newest_satisfying<'a>(
    installed: &'a [InstalledVersion],
    required: &str,
) -> Option<&'a InstalledVersion> {
    installed
        .iter()
        .filter(|v| installed_satisfies(&v.metadata.version, required))
        .max_by(|a, b| {
            parse_version(&a.metadata.version).cmp(&parse_version(&b.metadata.version))
        })
}

/// The releases of the selected channels, one per tag, newest first.
pub fn releases_for_channels(
    sources: &[ChannelSource],
    channels: &[ReleaseChannel],
) -> Vec<GitHubRelease> {
    let mut out: Vec<GitHubRelease> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for source in sources {
        for release in &source.fetched {
            let included = channels
                .iter()
                .any(|ch| ch.repo() == source.repo && ch.includes(release));
            if included && seen.insert(release.tag_name.clone()) {
                out.push(release.clone());
            }
        }
    }
    sort_releases_newest_first(&mut out);
    out
}

/// The release to install for a project that requires `required`, from `releases` sorted
/// newest first: the exact tag if listed, else the first one new enough that has a download
/// for this platform. A `nightly-…` requirement only ever matches its exact tag.
pub fn pick_release_tag(releases: &[GitHubRelease], required: &str) -> Option<String> {
    if let Some(release) = releases.iter().find(|r| r.tag_name == required) {
        return Some(release.tag_name.clone());
    }
    if required.to_lowercase().starts_with("nightly-") {
        return None;
    }
    let min = required_min_version(required)?;
    releases
        .iter()
        .find(|r| {
            find_platform_asset(r).is_some()
                && parse_version(&r.tag_name).is_some_and(|v| v >= min)
        })
        .map(|r| r.tag_name.clone())
}

/// Sort `releases` newest-first by their publish date.
pub fn sort_releases_newest_first(releases: &mut Vec<GitHubRelease>) {
    releases.sort_by(|a, b| release_date_millis(b).cmp(&release_date_millis(a)));
}

fn release_date_millis(release: &GitHubRelease) -> i64 {
    chrono::DateTime::parse_from_rfc3339(&release.published_at)
        .map(|d| d.timestamp_millis())
        .unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq)]
pub enum VersionInstallState {
    Idle,
    FetchingReleases,
    Downloading { version: String, progress: f32 },
    Extracting { version: String },
    Complete { version: String },
    Error { version: String, message: String },
}

// ── Scan Installed Versions ─────────────────────────────────────────────────

pub fn scan_installed_versions() -> Vec<InstalledVersion> {
    scan_roots(&platform_search_roots())
}

/// The engines found directly in `roots` or one folder below them, newest install first.
fn scan_roots(roots: &[PathBuf]) -> Vec<InstalledVersion> {
    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for root in roots {
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(root)
            .max_depth(2)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            if entry.file_name() != ".pulsar-install.json" {
                continue;
            }
            let Some(dir) = entry.path().parent() else {
                continue;
            };
            if let Some(ver) = try_load_from_dir(dir) {
                let key = canonical_or_same(&ver.metadata.install_path);
                if seen.insert(key) {
                    results.push(ver);
                }
            }
        }
        if let Some(ver) = try_load_from_dir(root) {
            let key = canonical_or_same(&ver.metadata.install_path);
            if seen.insert(key) {
                results.push(ver);
            }
        }
    }

    results.sort_by(|a, b| b.metadata.install_date.cmp(&a.metadata.install_date));
    results
}

pub fn write_metadata(dir: &Path, version: &str) -> std::io::Result<()> {
    let metadata = PulsarInstallMetadata {
        version: version.to_string(),
        install_date: chrono::Utc::now().to_rfc3339(),
        install_path: dir.to_path_buf(),
    };
    let json = serde_json::to_string_pretty(&metadata)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    std::fs::write(dir.join(".pulsar-install.json"), json)
}

/// Move a managed directory beneath a selected parent directory, preserving its
/// name. Falls back to a recursive copy when a rename crosses volumes.
pub fn move_directory(source: &Path, destination_parent: &Path) -> Result<PathBuf, String> {
    if !source.is_dir() {
        return Err(format!("Source directory does not exist: {}", source.display()));
    }
    if !destination_parent.is_dir() {
        return Err(format!("Destination folder does not exist: {}", destination_parent.display()));
    }
    let name = source
        .file_name()
        .ok_or_else(|| "Cannot move a filesystem root".to_string())?;
    let destination = destination_parent.join(name);
    if source == destination || source.starts_with(&destination) || destination.starts_with(source) {
        return Err("Choose a folder outside the item being moved".to_string());
    }
    if destination.exists() {
        return Err(format!("Destination already exists: {}", destination.display()));
    }

    match std::fs::rename(source, &destination) {
        Ok(()) => Ok(destination),
        Err(rename_error) => {
            if let Err(copy_error) = copy_directory_tree(source, &destination) {
                let _ = std::fs::remove_dir_all(&destination);
                return Err(format!("Could not move directory: {rename_error}; copy failed: {copy_error}"));
            }
            if let Err(remove_error) = std::fs::remove_dir_all(source) {
                return Err(format!("Copied to {}, but could not remove the original: {remove_error}", destination.display()));
            }
            Ok(destination)
        }
    }
}

fn copy_directory_tree(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::create_dir(destination)?;
    for entry in WalkDir::new(source).min_depth(1).follow_links(false) {
        let entry = entry.map_err(std::io::Error::other)?;
        let relative = entry.path().strip_prefix(source).map_err(std::io::Error::other)?;
        let target = destination.join(relative);
        let file_type = entry.file_type();
        if file_type.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else if file_type.is_symlink() {
            let link = std::fs::read_link(entry.path())?;
            create_symlink(&link, &target, entry.path().is_dir())?;
        } else if file_type.is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn create_symlink(target: &Path, link: &Path, _is_dir: bool) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_symlink(target: &Path, link: &Path, is_dir: bool) -> std::io::Result<()> {
    if is_dir {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

fn try_load_from_dir(dir: &Path) -> Option<InstalledVersion> {
    if !dir.exists() {
        return None;
    }
    let meta_path = dir.join(".pulsar-install.json");
    let metadata: PulsarInstallMetadata = if meta_path.exists() {
        let content = std::fs::read_to_string(&meta_path).ok()?;
        let parsed: PulsarInstallMetadata = serde_json::from_str(&content).ok()?;
        if !looks_like_install_dir(dir) {
            return None;
        }
        let dir_norm = canonical_or_same(dir);
        let meta_norm = canonical_or_same(&parsed.install_path);
        if dir_norm != meta_norm {
            return None;
        }
        parsed
    } else {
        if !looks_like_install_dir(dir) {
            return None;
        }
        PulsarInstallMetadata {
            version: dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string(),
            install_date: String::new(),
            install_path: dir.to_path_buf(),
        }
    };
    Some(InstalledVersion {
        metadata,
        disk_size_bytes: None,
        update_available: false,
    })
}

fn looks_like_install_dir(dir: &Path) -> bool {
    dir.join("pulsar").is_file()
        || dir.join("pulsar.exe").is_file()
        || dir.join("pulsar_engine").is_file()
        || dir.join("pulsar_engine.exe").is_file()
        || dir.join("Contents").join("Info.plist").exists()
        || dir.join(".pulsar-install.json").is_file()
}

// ── GitHub Releases ─────────────────────────────────────────────────────────

const GITHUB_API: &str = "https://api.github.com/repos";

/// Number of releases returned per page by the GitHub releases API.
pub const RELEASES_PER_PAGE: u32 = 30;

/// Fetch one page of releases from a given `owner/repo` slug.
pub fn fetch_repo_releases_blocking(repo: &str, page: u32) -> Result<Vec<GitHubRelease>, String> {
    fetch_releases_from(GITHUB_API, repo, page, std::time::Duration::from_secs(2))
}

/// [`fetch_repo_releases_blocking`] against the API at `api`, waiting `retry_delay` times the
/// attempt number between tries.
fn fetch_releases_from(
    api: &str,
    repo: &str,
    page: u32,
    retry_delay: std::time::Duration,
) -> Result<Vec<GitHubRelease>, String> {
    use std::time::Duration;

    let client = reqwest_client::apply_bundled_tls_blocking(reqwest::blocking::Client::builder())
        .user_agent("Pulsar-Hub/1.0")
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;

    let url = format!(
        "{}/{}/releases?page={}&per_page={}",
        api, repo, page, RELEASES_PER_PAGE
    );
    let mut last_err = String::new();
    for attempt in 1..=3u32 {
        match client.get(&url).send() {
            Ok(resp) if resp.status().is_success() => {
                return resp.json::<Vec<GitHubRelease>>().map_err(|e| e.to_string());
            }
            Ok(resp) if resp.status().is_server_error() => {
                last_err = crate::service::download::describe_status(resp.status());
            }
            Ok(resp) => {
                return Err(crate::service::download::describe_status(resp.status()));
            }
            Err(e) => {
                last_err = crate::service::download::describe_error(&e);
            }
        }
        if attempt < 3 {
            std::thread::sleep(retry_delay * attempt);
        }
    }
    Err(last_err)
}

/// The `(repo, tag)` GitHub identifiers for a given installed engine version.
fn repo_tag_for_version(version: &str) -> (&'static str, String) {
    if version.to_lowercase().starts_with("nightly-") {
        ("Far-Beyond-Pulsar/Nightly", version.to_string())
    } else {
        let t = if version.starts_with(['v', 'V']) {
            version.to_string()
        } else {
            format!("v{}", version)
        };
        ("Far-Beyond-Pulsar/Pulsar-Native", t)
    }
}

/// Fetch the GitHub **release notes** (release `body`) for a given installed
/// engine version. Falls back to a short message when unavailable.
pub fn release_notes_for_version(version: &str) -> String {
    let (repo, tag) = repo_tag_for_version(version);
    let url = format!("{}/{}/releases/tags/{}", GITHUB_API, repo, tag);

    let client =
        match reqwest_client::apply_bundled_tls_blocking(reqwest::blocking::Client::builder())
            .user_agent("Pulsar-Hub/1.0")
            .timeout(std::time::Duration::from_secs(15))
            .build()
        {
            Ok(c) => c,
            Err(_) => return format!("Could not load release notes for **{}**.", version),
        };

    let resp = match client.get(&url).send() {
        Ok(r) if r.status().is_success() => r,
        _ => {
            return format!(
                "No release notes are available for engine version **{}**.",
                version
            )
        }
    };

    match resp.json::<GitHubRelease>() {
        Ok(release) if !release.body.trim().is_empty() => release.body,
        _ => format!(
            "No release notes are available for engine version **{}**.",
            version
        ),
    }
}

/// The release asset for this platform, if it has one.
///
/// Pure and silent: the release list asks it for every row on every frame, so
/// it must not log. A release with no asset for this platform (a relay or
/// studio release, say) is simply not installable.
pub fn find_platform_asset(release: &GitHubRelease) -> Option<&GitHubAsset> {
    let (os, arch, ext) = platform_info();
    let asset_arch = if os == "macos" && arch == "aarch64" {
        "arm64"
    } else {
        arch.as_str()
    };
    if let Some(package) = super::engine_package::find_asset(release, &os, &arch) {
        return Some(package);
    }
    #[cfg(target_os = "macos")]
    if let Some(app_bundle) = find_macos_app_bundle_asset(release, asset_arch) {
        return Some(app_bundle);
    }

    let candidates = [
        format!("pulsar_engine-{}-{}.{}", os, asset_arch, ext),
        format!("pulsar_engine_{}_{}.{}", os, asset_arch, ext),
        format!("pulsar-{}-{}.{}", os, asset_arch, ext),
        format!("pulsar_{}_{}.{}", os, asset_arch, ext),
        format!("{}-{}.{}", os, asset_arch, ext),
        format!("{}_{}.{}", os, asset_arch, ext),
    ];
    for pat in &candidates {
        if let Some(a) = release
            .assets
            .iter()
            .find(|a| a.name.to_lowercase().contains(&pat.to_lowercase()))
        {
            return Some(a);
        }
    }
    // Nightly builds use `Pulsar-Native_<platform>_<hash>.zip` naming.
    if let Some(token) = nightly_platform_token(&os, &arch) {
        let needle = format!("pulsar-native_{}_", token);
        if let Some(a) = release.assets.iter().find(|a| {
            let n = a.name.to_lowercase();
            n.starts_with("pulsar-native_") && n.contains(&needle) && n.ends_with(".zip")
        }) {
            return Some(a);
        }
    }
    release.assets.iter().find(|a| {
        let n = a.name.to_lowercase();
        n.contains(&os)
            && n.contains(asset_arch)
            && !n.ends_with(".sig")
            && !n.ends_with(".sha256")
            // A relay is a server, not an engine.
            && !n.contains("relay")
    })
}

/// Map the current OS/arch to the Nightly asset platform token.
fn nightly_platform_token(os: &str, arch: &str) -> Option<String> {
    match (os, arch) {
        ("windows", "x86_64") => Some("x64".to_string()),
        ("windows", "aarch64") => Some("arm64".to_string()),
        ("macos", "x86_64") => Some("macos-x64".to_string()),
        ("macos", "aarch64") => Some("macos-arm64".to_string()),
        ("linux", "x86_64") => Some("linux-x64".to_string()),
        ("linux", "aarch64") => Some("linux-arm64".to_string()),
        _ => None,
    }
}

pub fn download_and_extract_blocking(
    url: &str,
    dest_dir: &Path,
    version: &str,
    progress_cb: impl Fn(f32),
    expected_digest: Option<&str>,
) -> Result<(), String> {
    progress_cb(0.0);

    let client = reqwest_client::apply_bundled_tls_blocking(reqwest::blocking::Client::builder())
        .user_agent("Pulsar-Hub/1.0")
        .build()
        .map_err(|e| e.to_string())?;

    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;

    let url_path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    let is_zip = url_path.ends_with(".zip");
    let is_tar_gz = url_path.ends_with(".tar.gz");
    let archive_path = if is_zip || is_tar_gz {
        let name = url
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .map(|n| n.to_string())
            .unwrap_or_else(|| {
                if is_zip {
                    format!("pulsar-{}.zip", version)
                } else {
                    format!("pulsar-{}.tar.gz", version)
                }
            });
        Some(dest_dir.parent().unwrap_or(dest_dir).join(name))
    } else {
        None
    };

    let report = |downloaded: u64, total: Option<u64>| {
        if let Some(total) = total.filter(|t| *t > 0) {
            progress_cb((downloaded as f32 / total as f32) * 80.0);
        }
    };
    let options = crate::service::download::StreamOptions {
        progress: &report,
        cancelled: &|| false,
        resume: true,
    };

    if let Some(archive_path) = &archive_path {
        crate::service::download::stream_to_file(&client, url, archive_path, &options)?;
        progress_cb(80.0);
        if let Some(digest) = expected_digest {
            if let Err(e) = verify_archive_digest(archive_path, digest) {
                let _ = std::fs::remove_file(archive_path);
                return Err(e);
            }
        } else {
            tracing::warn!(
                "No digest published for {}; skipping archive integrity check",
                url
            );
        }
        if is_zip {
            extract_zip(archive_path, dest_dir).map_err(|e| e.to_string())?;
        } else if is_tar_gz {
            extract_tar_gz(archive_path, dest_dir).map_err(|e| e.to_string())?;
        }
        finish_archive(dest_dir, is_zip)?;
        #[cfg(target_os = "macos")]
        prepare_macos_engine_app(dest_dir, version).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(archive_path);
        write_metadata(dest_dir, version).map_err(|e| e.to_string())?;
    } else {
        #[cfg(target_os = "macos")]
        {
            let binary_path = dest_dir.join("pulsar");
            crate::service::download::stream_to_file(&client, url, &binary_path, &options)?;
            if let Some(digest) = expected_digest {
                verify_archive_digest(&binary_path, digest)?;
            }
            prepare_macos_engine_app(dest_dir, version).map_err(|e| e.to_string())?;
            write_metadata(dest_dir, version).map_err(|e| e.to_string())?;
        }
        #[cfg(not(target_os = "macos"))]
        {
            let binary_name = if cfg!(windows) {
                "pulsar.exe"
            } else {
                "pulsar"
            };
            let exe_path = dest_dir.join(binary_name);
            crate::service::download::stream_to_file(&client, url, &exe_path, &options)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut permissions = std::fs::metadata(&exe_path)
                    .map_err(|e| e.to_string())?
                    .permissions();
                permissions.set_mode(permissions.mode() | 0o755);
                std::fs::set_permissions(&exe_path, permissions).map_err(|e| e.to_string())?;
            }
            write_metadata(dest_dir, version).map_err(|e| e.to_string())?;
        }
    }

    progress_cb(100.0);
    Ok(())
}

// ── Download Progress ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct DownloadProgress {
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
    pub done: bool,
    pub error: Option<String>,
}

impl Default for DownloadProgress {
    fn default() -> Self {
        Self {
            bytes_downloaded: 0,
            total_bytes: 0,
            speed_bps: 0,
            done: false,
            error: None,
        }
    }
}

pub fn download_and_extract_with_progress(
    url: &str,
    dest_dir: &Path,
    version: &str,
    progress: Arc<Mutex<DownloadProgress>>,
    expected_digest: Option<&str>,
) {
    let client =
        match reqwest_client::apply_bundled_tls_blocking(reqwest::blocking::Client::builder())
            .user_agent("Pulsar-Hub/1.0")
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                let mut p = progress.lock();
                p.error = Some(e.to_string());
                p.done = true;
                return;
            }
        };

    if let Err(e) = std::fs::create_dir_all(dest_dir) {
        let mut p = progress.lock();
        p.error = Some(e.to_string());
        p.done = true;
        return;
    }

    // Nightly assets are `.zip` archives — even on Windows, where `ext` is
    // "exe" — so decide on the URL's extension before falling back to the
    // raw-exe / tar.gz paths.
    let url_path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    let is_zip = url_path.ends_with(".zip");
    let is_tar_gz = url_path.ends_with(".tar.gz");
    let write_result = if is_zip {
        let archive_name = url
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or(&format!("pulsar-{}.zip", version))
            .to_string();
        let archive_path = dest_dir.parent().unwrap_or(dest_dir).join(&archive_name);
        let r = download_verified(&client, url, &archive_path, &progress, expected_digest);
        if r.is_ok() {
            {
                let mut p = progress.lock();
                p.speed_bps = 0;
            }
            if let Err(e) = extract_zip(&archive_path, dest_dir)
                .and_then(|()| finish_archive(dest_dir, true))
            {
                let mut p = progress.lock();
                p.error = Some(e);
                p.done = true;
                return;
            }
            let _ = std::fs::remove_file(&archive_path);
        }
        r
    } else if is_tar_gz {
        let archive_name = url
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or(&format!("pulsar-{}.tar.gz", version))
            .to_string();
        let archive_path = dest_dir.parent().unwrap_or(dest_dir).join(&archive_name);
        let r = download_verified(&client, url, &archive_path, &progress, expected_digest);
        if r.is_ok() {
            {
                let mut p = progress.lock();
                p.speed_bps = 0;
            }
            if let Err(e) = extract_tar_gz(&archive_path, dest_dir)
                .and_then(|()| finish_archive(dest_dir, false))
            {
                let mut p = progress.lock();
                p.error = Some(e);
                p.done = true;
                return;
            }
            let _ = std::fs::remove_file(&archive_path);
        }
        r
    } else {
        // Stable Linux releases publish a bare executable with no extension.
        // Treat unknown extensions as raw engine binaries, not tarballs.
        let binary_name = if cfg!(windows) {
            "pulsar.exe"
        } else {
            "pulsar"
        };
        download_verified(&client, url, &dest_dir.join(binary_name), &progress, expected_digest)
    };

    match write_result {
        Ok(()) => {
            #[cfg(target_os = "macos")]
            if let Err(e) = prepare_macos_engine_app(dest_dir, version) {
                let mut p = progress.lock();
                p.error = Some(e.to_string());
                p.done = true;
                return;
            }
            let _ = write_metadata(dest_dir, version);
            let mut p = progress.lock();
            p.bytes_downloaded = p.total_bytes;
            p.done = true;
        }
        Err(e) => {
            let mut p = progress.lock();
            p.error = Some(e);
            p.done = true;
        }
    }
}

/// [`download_asset_with_progress`], then the release's published digest.
fn download_verified(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    progress: &Arc<Mutex<DownloadProgress>>,
    expected_digest: Option<&str>,
) -> Result<(), String> {
    download_asset_with_progress(client, url, dest, progress)?;
    let Some(digest) = expected_digest else {
        tracing::warn!("No digest published for {url}; skipping integrity check");
        return Ok(());
    };
    verify_archive_digest(dest, digest).inspect_err(|_| {
        let _ = std::fs::remove_file(dest);
    })
}

/// After an archive is extracted: an engine package is checked against its manifest and keeps its
/// own file names; an older zip gets its engine binary at the root under the canonical name. A
/// package that fails its check is removed, so it is never listed as installed.
fn finish_archive(dest: &Path, is_zip: bool) -> Result<(), String> {
    let hoist = is_zip && cfg!(not(target_os = "macos"));
    if hoist {
        flatten_archive_root(dest);
    }
    match super::engine_package::verify(dest) {
        Ok(true) => {
            // Left by an older install of this version, and preferred at launch.
            let _ = std::fs::remove_file(dest.join(if cfg!(windows) {
                "pulsar.exe"
            } else {
                "pulsar"
            }));
            Ok(())
        }
        Ok(false) => {
            if hoist {
                place_engine_binary_at_root(dest);
            }
            Ok(())
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(dest);
            Err(error)
        }
    }
}

/// Many archives (e.g. Nightly zips) wrap everything in a single top-level
/// folder. If `dest` contains exactly one directory and no root files, hoist
/// that folder's contents up into `dest` so the engine binary ends up at the
/// install root.
fn flatten_archive_root(dest: &Path) {
    let mut root_files = 0;
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let dirs = std::fs::read_dir(dest);
    if let Ok(entries) = dirs {
        for entry in entries.filter_map(|e| e.ok()) {
            let kind = entry.file_type().ok();
            if kind.map(|k| k.is_dir()).unwrap_or(false) {
                subdirs.push(entry.path());
            } else {
                root_files += 1;
            }
        }
    }
    // If there are already files at the root (e.g. pulsar.exe) or more than
    // one subdirectory, don't try to flatten.
    if root_files > 0 || subdirs.len() != 1 {
        return;
    }
    let inner = &subdirs[0];
    if let Ok(entries) = std::fs::read_dir(inner) {
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name();
            let target = dest.join(&name);
            let _ = if name.to_str().map(|n| n.ends_with('/')).unwrap_or(false) {
                Ok(())
            } else {
                std::fs::rename(entry.path(), target)
            };
        }
    }
    let _ = std::fs::remove_dir_all(inner);
}

/// Ensure the engine executable sits at the install root under the canonical
/// name (`pulsar.exe` on Windows, `pulsar` elsewhere). Nightly archives ship
/// the binary as `pulsar_engine.exe`, possibly inside subdirectories, so we
/// locate it and rename it into place.
fn place_engine_binary_at_root(dest: &Path) {
    let canonical = if cfg!(windows) {
        "pulsar.exe"
    } else {
        "pulsar"
    };
    let root_target = dest.join(canonical);
    if root_target.exists() {
        return;
    }
    #[cfg(windows)]
    let matches_binary = |name: &str| {
        let lower = name.to_ascii_lowercase();
        lower.starts_with("pulsar") && lower.ends_with(".exe")
    };
    #[cfg(not(windows))]
    let matches_binary = |name: &str| {
        let lower = name.to_ascii_lowercase();
        lower == "pulsar" || (lower.starts_with("pulsar_") && !lower.contains('.'))
    };
    for entry in WalkDir::new(dest)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
    {
        let name = entry.file_name().to_string_lossy();
        if matches_binary(name.as_ref()) {
            let _ = std::fs::rename(entry.path(), &root_target);
            return;
        }
    }
}

/// Verify a downloaded archive against an expected digest (`sha256:<hex>` or
/// bare hex) before it is trusted for extraction.
fn verify_archive_digest(archive_path: &Path, digest: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let expected = digest
        .strip_prefix("sha256:")
        .unwrap_or(digest)
        .trim()
        .to_lowercase();
    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(archive_path).map_err(|e| e.to_string())?;
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = hex::encode(hasher.finalize());
    if actual != expected {
        return Err(format!(
            "Checksum mismatch for {}: expected sha256 {}, got {} — download was likely truncated, please retry",
            archive_path.display(),
            expected,
            actual
        ));
    }
    tracing::info!("Verified sha256 of {}", archive_path.display());
    Ok(())
}

fn extract_tar_gz(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive_path).map_err(|e| e.to_string())?;
    let dec = flate2::read::GzDecoder::new(file);
    let mut ar = tar::Archive::new(dec);
    ar.unpack(dest_dir)
        .map_err(|e| format!("Extract failed: {}", e))
}

/// Extract a `.zip` archive (e.g. a Nightly build containing the binary and
/// PDB/symbol files) into `dest_dir`.
fn extract_zip(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    use std::io::Read;

    let file = std::fs::File::open(archive_path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("Invalid zip: {}", e))?;

    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| format!("Read zip entry: {}", e))?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let out = dest_dir.join(rel);

        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::io::copy(
                &mut entry,
                &mut std::fs::File::create(&out).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = entry.unix_mode() {
                if mode & 0o100 != 0 {
                    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode))
                        .map_err(|e| e.to_string())?;
                }
            }
        }
    }
    Ok(())
}

fn download_asset_with_progress(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    progress: &Arc<Mutex<DownloadProgress>>,
) -> Result<(), String> {
    let sample = Mutex::new((Instant::now(), 0_u64));
    let report = |downloaded: u64, total: Option<u64>| {
        let now = Instant::now();
        let mut sample = sample.lock();
        let elapsed = now.duration_since(sample.0).as_secs_f64();
        let mut p = progress.lock();
        let speed = if elapsed >= 0.15 {
            let value = ((downloaded.saturating_sub(sample.1)) as f64 / elapsed) as u64;
            *sample = (now, downloaded);
            value
        } else {
            p.speed_bps
        };
        p.bytes_downloaded = downloaded;
        p.total_bytes = total.unwrap_or(0);
        p.speed_bps = speed;
    };
    let options = crate::service::download::StreamOptions {
        progress: &report,
        cancelled: &|| false,
        resume: true,
    };
    crate::service::download::stream_to_file(client, url, dest, &options)?;
    let mut p = progress.lock();
    p.speed_bps = 0;
    Ok(())
}

/// Delete the engine installed at `dir`. Refuses while one of `projects` is stored inside it,
/// because deleting the engine would delete the project with it.
pub fn remove_version(dir: &Path, projects: &[PathBuf]) -> Result<(), String> {
    if dir.exists() {
        let engine = canonical_or_same(dir);
        if let Some(project) = projects
            .iter()
            .find(|project| canonical_or_same(project).starts_with(&engine))
        {
            return Err(format!(
                "The project at {} is inside this engine's folder. Move it out before removing the engine.",
                project.display()
            ));
        }
        std::fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn open_install_dir(dir: &Path) {
    #[cfg(target_os = "macos")]
    let dir = {
        let payload = dir.join("Contents/Resources/engine");
        if payload.is_dir() {
            payload
        } else {
            dir.to_path_buf()
        }
    };
    let _ = open::that(dir);
}

// ── Platform Helpers ────────────────────────────────────────────────────────

pub fn platform_search_roots() -> Vec<PathBuf> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default();

    #[cfg(windows)]
    {
        let local_app = std::env::var("LOCALAPPDATA")
            .unwrap_or_else(|_| "C:\\Users\\Default\\AppData\\Local".to_string());
        vec![
            PathBuf::from(local_app).join("Programs").join("Pulsar"),
            PathBuf::from("C:\\Program Files\\Pulsar"),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        let mut roots = vec![
            macos_applications_directory(),
            PathBuf::from("/Applications"),
            home.join("Applications"),
            PathBuf::from("/Applications/Pulsar"),
            home.join("Applications").join("Pulsar"),
        ];
        let mut seen = std::collections::HashSet::new();
        roots.retain(|root| seen.insert(root.clone()));
        roots
    }
    #[cfg(target_os = "linux")]
    {
        vec![
            home.join(".local").join("share").join("pulsar"),
            home.join(".local").join("bin").join("pulsar"),
        ]
    }
}

pub fn default_install_path() -> PathBuf {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default();
    #[cfg(windows)]
    {
        let local_app = std::env::var("LOCALAPPDATA")
            .unwrap_or_else(|_| "C:\\Users\\Default\\AppData\\Local".to_string());
        PathBuf::from(local_app).join("Programs").join("Pulsar")
    }
    #[cfg(target_os = "macos")]
    {
        macos_applications_directory()
    }
    #[cfg(target_os = "linux")]
    {
        home.join(".local").join("share").join("pulsar")
    }
}

#[cfg(any(target_os = "macos", test))]
fn find_macos_app_bundle_asset<'a>(
    release: &'a GitHubRelease,
    arch: &str,
) -> Option<&'a GitHubAsset> {
    let arch = if arch == "aarch64" { "arm64" } else { arch };
    release.assets.iter().find(|asset| {
        let name = asset.name.to_ascii_lowercase();
        name.contains(&format!("macos-{arch}")) && name.ends_with(".app.zip")
    })
}

/// Wrap the untouched engine payload in a small, uniquely named app bundle.
/// Keeping the upstream app inside Resources preserves its signature and its
/// original executable-relative resources while making each version visible
/// to Spotlight as a separate application.
#[cfg(any(target_os = "macos", test))]
fn prepare_macos_engine_app(dest: &Path, version: &str) -> std::io::Result<()> {
    let wrapper_info = dest.join("Contents/Info.plist");
    let engine_payload = dest.join("Contents/Resources/engine");
    if wrapper_info.is_file() && engine_payload.is_dir() {
        return Ok(());
    }

    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let stage = parent.join(format!(
        ".pulsar-engine-stage-{}-{}-{}",
        std::process::id(),
        version_identifier(version),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::create_dir(&stage)?;
    let payload = stage.join("payload");
    std::fs::create_dir(&payload)?;

    for entry in std::fs::read_dir(dest)? {
        let entry = entry?;
        std::fs::rename(entry.path(), payload.join(entry.file_name()))?;
    }

    // Some releases zip the app's Contents directory directly at archive
    // root. Re-nest it as an app without editing the signed bundle contents.
    if payload.join("Contents/Info.plist").is_file() {
        let original_app = stage.join("Engine.app");
        std::fs::rename(&payload, &original_app)?;
        std::fs::create_dir(&payload)?;
        std::fs::rename(original_app, payload.join("Engine.app"))?;
    }

    let has_app_bundle = WalkDir::new(&payload)
        .max_depth(8)
        .into_iter()
        .filter_map(Result::ok)
        .any(|entry| {
            entry.file_name() == "Info.plist"
                && entry
                    .path()
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == "Contents")
        });
    let has_root_binary = ["pulsar", "pulsar_engine"]
        .iter()
        .any(|name| payload.join(name).is_file());
    if !has_app_bundle && !has_root_binary {
        for entry in std::fs::read_dir(&payload)? {
            let entry = entry?;
            std::fs::rename(entry.path(), dest.join(entry.file_name()))?;
        }
        std::fs::remove_dir_all(stage)?;
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "The downloaded macOS release contains neither an app bundle nor a Pulsar executable",
        ));
    }

    #[cfg(unix)]
    if payload.join("pulsar").is_file() {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            payload.join("pulsar"),
            std::fs::Permissions::from_mode(0o755),
        )?;
    }

    let contents = dest.join("Contents");
    std::fs::create_dir_all(contents.join("MacOS"))?;
    std::fs::create_dir_all(contents.join("Resources"))?;
    std::fs::rename(&payload, &engine_payload)?;

    let identifier = version_identifier(version);
    let launcher = contents.join("MacOS/PulsarLauncher");
    std::fs::write(
        &launcher,
        "#!/bin/sh\n\
         APP_ROOT=\"$(CDPATH= cd -- \"$(dirname -- \"$0\")/../..\" && pwd)\"\n\
         ENGINE_DIR=\"$APP_ROOT/Contents/Resources/engine\"\n\
         for ENGINE_APP in \"$ENGINE_DIR\"/*.app; do\n\
           [ -d \"$ENGINE_APP\" ] || continue\n\
           exec /usr/bin/open -a \"$ENGINE_APP\" --args \"$@\"\n\
         done\n\
         if [ -x \"$ENGINE_DIR/pulsar\" ]; then cd \"$ENGINE_DIR\"; exec \"$ENGINE_DIR/pulsar\" \"$@\"; fi\n\
         if [ -x \"$ENGINE_DIR/pulsar_engine\" ]; then cd \"$ENGINE_DIR\"; exec \"$ENGINE_DIR/pulsar_engine\" \"$@\"; fi\n\
         echo 'No Pulsar engine executable found in this app.' >&2\n\
         exit 1\n",
    )?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755))?;
    }

    let bundle_id = identifier
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect::<String>();
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>CFBundleExecutable</key><string>PulsarLauncher</string>\n<key>CFBundleIdentifier</key><string>com.far-beyond-pulsar.engine.v{bundle_id}</string>\n<key>CFBundleName</key><string>Pulsar {identifier}</string>\n<key>CFBundleDisplayName</key><string>Pulsar {identifier}</string>\n<key>CFBundlePackageType</key><string>APPL</string>\n</dict></plist>\n"
    );
    std::fs::write(&wrapper_info, plist)?;
    std::fs::remove_dir_all(stage)?;
    Ok(())
}

/// The directory containing the running Hub app, so installed engine apps
/// live beside it and are indexed by Spotlight. Development builds fall back
/// to the user's Applications directory rather than writing into a DMG mount.
#[cfg(any(target_os = "macos", test))]
fn macos_applications_directory() -> PathBuf {
    let hub_app_parent = std::env::current_exe().ok().and_then(|exe| {
        exe.ancestors()
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.to_ascii_lowercase().ends_with(".app"))
            })
            .and_then(Path::parent)
            .filter(|parent| {
                parent
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case("Applications"))
            })
            .map(Path::to_path_buf)
    });
    if let Some(parent) = hub_app_parent {
        return parent;
    }

    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("Applications")
}

/// Install location for a release. On macOS the engine itself is a versioned
/// app bundle next to Pulsar Hub; other platforms retain their version folders.
pub fn version_install_path(version: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        default_install_path().join(format!("Pulsar {}.app", version_identifier(version)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        default_install_path().join(version.trim_start_matches('v'))
    }
}

#[cfg(any(target_os = "macos", test))]
fn version_identifier(version: &str) -> String {
    let identifier = version
        .trim()
        .trim_start_matches(|ch| ch == 'v' || ch == 'V');
    let sanitized: String = identifier
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('-');
    if sanitized.is_empty() {
        "unknown".to_string()
    } else {
        sanitized.to_string()
    }
}

// TODO: Ensure the launched instance doesnt also open a shell window on Windows. This is a known issue and may require a different approach to launching the executable on Windows.
pub fn launch_engine(install_dir: &Path) -> Result<(), String> {
    launch_engine_inner(install_dir, None).map(|_| ())
}

/// Launch the installed engine, using a `pulsar://open_project/<encoded>`
/// URI argument so it instantly opens `project`.
pub fn launch_engine_for_project(
    install_dir: &Path,
    project: &Path,
) -> Result<std::process::Child, String> {
    launch_engine_inner(install_dir, Some(project))?
        .ok_or_else(|| "The engine was started without the project".to_string())
}

/// Launch the editor built from the checkout `src`, with `project` if given.
/// It runs from the checkout's root, where it finds `plugins/` and `assets/`
/// (Pulsar-Native's `just run-linked`).
pub fn launch_src_engine(
    binary: &Path,
    src: &Path,
    project: Option<&Path>,
) -> Result<std::process::Child, String> {
    launch_binary(binary, src, project, &src_flags_dir(src))
}

/// Live progress of a `cargo build` running in the background, shown in the
/// Downloads panel.
#[derive(Clone, Debug)]
pub struct BuildProgress {
    /// Number of crates that have finished compiling.
    pub done: usize,
    /// Total number of crates expected to build.
    pub total: usize,
    /// The crate currently (or most recently) being compiled.
    pub current: String,
    /// Recent compiler output lines (newest last), capped.
    pub logs: Vec<String>,
    /// Distinct crates that have compiled (from `compiler-artifact` messages).
    pub crates: std::collections::HashSet<String>,
    /// True once the cargo process has exited.
    pub finished: bool,
    /// Set by [`stop_build`].
    pub stopped: bool,
    /// The cargo process, while it runs.
    pid: Option<u32>,
    pub error: Option<String>,
    /// The first error in the output and where it is, kept when the log drops it.
    pub first_error: Option<String>,
}

impl Default for BuildProgress {
    fn default() -> Self {
        Self {
            done: 0,
            total: 0,
            current: String::new(),
            logs: Vec::new(),
            crates: std::collections::HashSet::new(),
            finished: false,
            stopped: false,
            pid: None,
            error: None,
            first_error: None,
        }
    }
}

impl BuildProgress {
    /// How much is built, from 0 to 1; `None` until the crates are counted.
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done as f32 / self.total as f32).clamp(0.0, 1.0))
    }
}

/// Number of compiler log lines we retain in [`BuildProgress::logs`].
const MAX_BUILD_LOGS: usize = 200;

/// Compile the engine from a local source checkout, as Pulsar-Native's
/// `just build-linked` does but without needing `just`, streaming progress into
/// `progress`, and return the produced binary path.
pub fn compile_engine_src_with_progress(
    src: &Path,
    progress: Arc<Mutex<BuildProgress>>,
) -> Result<PathBuf, String> {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio as S;

    tracing::info!("Building engine from source at {:?}", src);

    progress.lock().current = "Checking for changes".to_string();
    let started = std::time::SystemTime::now();
    let release = src_release_dir(src);
    let recipe = src_recipe(src);
    let stamp = SrcStamp::load(&release);
    if stamp.as_ref().is_some_and(|s| s.is_current(src, &release, &recipe)) {
        if let Some(binary) = src_binary_candidates(src).into_iter().find(|b| b.is_file()) {
            tracing::info!("Nothing changed since the last build: starting {:?}", binary);
            progress.lock().finished = true;
            return Ok(binary);
        }
    }

    // Counted before taking the lock: it takes seconds, and the window needs the lock to draw.
    let total = stamp
        .map(|s| s.crates)
        .or_else(|| src_crate_count(src))
        .unwrap_or(0);
    progress.lock().total = total;

    let mut cargo = toolchain_command("cargo", src);
    #[cfg(unix)]
    {
        // A group of its own, so that stopping reaches the compilers too.
        use std::os::unix::process::CommandExt;
        cargo.process_group(0);
    }
    let mut child = match cargo
        .arg("build")
        .arg("--release")
        .args(incremental_args(src))
        .args(src_build_args(src))
        .arg("--message-format=json-render-diagnostics")
        // Color codes would end up in the log and hide the errors in it.
        .env("CARGO_TERM_COLOR", "never")
        .stdin(S::null())
        .stdout(S::piped())
        .stderr(S::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let mut p = progress.lock();
            p.finished = true;
            p.error = Some(format!("Failed to run cargo: {}", e));
            return Err(format!("Failed to run cargo: {}", e));
        }
    };

    let stopped_already = {
        let mut p = progress.lock();
        p.pid = Some(child.id());
        p.stopped
    };
    if stopped_already {
        stop_build(&progress);
    }

    let mut readers = Vec::new();
    // stdout carries the machine-readable JSON messages (crate artifacts,
    // rendered diagnostics, build-finished).
    if let Some(stdout) = child.stdout.take() {
        let p = progress.clone();
        readers.push(std::thread::spawn(move || stream_cargo_json(stdout, &p)));
    }
    // stderr may still carry human-friendly noise (index updates, downloads).
    if let Some(stderr) = child.stderr.take() {
        let p = progress.clone();
        readers.push(std::thread::spawn(move || stream_cargo_text(stderr, &p)));
    }

    let status = child.wait();
    progress.lock().pid = None;
    let status = match status {
        Ok(s) => s,
        Err(e) => {
            let mut p = progress.lock();
            p.finished = true;
            p.error = Some(e.to_string());
            return Err(e.to_string());
        }
    };

    // Let the readers take in the last lines, which name the error. Bounded: a
    // process cargo left behind can hold the pipes open.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while readers.iter().any(|r| !r.is_finished()) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let mut p = progress.lock();
    p.finished = true;
    if p.stopped {
        // Cargo may have reported the stop as a failure before it ended.
        p.error = None;
        return Err("The build was stopped".to_string());
    }
    if !status.success() {
        let msg = build_failure_message(&p);
        p.error = Some(msg.clone());
        return Err(msg);
    }
    let crates = p.done;
    drop(p);

    if loads_shared_libraries(src) {
        copy_std_library(src)?;
    }
    if let Err(e) = SrcStamp::save(src, &release, recipe, started, crates) {
        tracing::warn!("The next start builds again, as this build could not be noted: {e}");
    }

    for candidate in src_binary_candidates(src) {
        if candidate.exists() {
            tracing::info!("Built engine binary: {:?}", candidate);
            return Ok(candidate);
        }
    }
    Err("cargo build succeeded but produced binary could not be found".to_string())
}

/// Stops a build with everything it started. What it compiled so far is kept for the next one.
pub fn stop_build(progress: &Mutex<BuildProgress>) {
    let mut p = progress.lock();
    p.stopped = true;
    let Some(pid) = p.pid.take() else {
        return;
    };
    // `Child::kill` would end only the first process and leave the compilers running.
    #[cfg(windows)]
    let mut kill = {
        use std::os::windows::process::CommandExt;
        let mut kill = std::process::Command::new("taskkill");
        kill.args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        kill
    };
    #[cfg(not(windows))]
    let mut kill = {
        let mut kill = std::process::Command::new("kill");
        kill.args(["-TERM", "--", &format!("-{pid}")]);
        kill
    };
    let killed = kill
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match killed {
        // Waited for, as Unix keeps an ended process until then.
        Ok(mut kill) => drop(std::thread::spawn(move || kill.wait())),
        Err(e) => tracing::error!("Could not stop the build: {e}"),
    }
}

/// `cargo` or `rustc` as the checkout asks for it. A Hub started by `cargo run` inherits the
/// toolchain of that cargo, which would override the checkout's `rust-toolchain.toml` and so
/// build everything again for another compiler.
fn toolchain_command(program: &str, src: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.current_dir(src).env_remove("RUSTUP_TOOLCHAIN");
    command
}

/// What a build of `src` is made of besides its sources.
fn src_recipe(src: &Path) -> String {
    let compiler = toolchain_command("rustc", src)
        .arg("-vV")
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default();
    // What cargo and the engine's build scripts read from the environment.
    let mut settings: Vec<String> = std::env::vars_os()
        .map(|(name, value)| format!("{}={}", name.to_string_lossy(), value.to_string_lossy()))
        .filter(|setting| {
            ["RUSTFLAGS", "RUSTC", "CARGO_ENCODED_", "CARGO_BUILD_", "CARGO_PROFILE_", "PULSAR_"]
                .iter()
                .any(|prefix| setting.starts_with(prefix))
        })
        .collect();
    settings.sort();
    format!(
        "{}\n{compiler}{}",
        src_build_args(src).join(" "),
        settings.join("\n")
    )
}

/// The first error in a failed build's output: cargo's last line only says that
/// something did not compile.
fn build_failure_message(progress: &BuildProgress) -> String {
    progress
        .first_error
        .as_ref()
        .or_else(|| progress.logs.last())
        .cloned()
        .unwrap_or_else(|| "cargo build failed".to_string())
}

/// Whether the checkout's editor loads implementation libraries beside it (older ones are a single
/// executable that a plain `cargo build --release` produces).
fn loads_shared_libraries(src: &Path) -> bool {
    src.join("crates/external/pulsar-profiling/crates/profiling_impl/Cargo.toml")
        .is_file()
}

/// Turns on incremental compilation, which release builds leave off, once the
/// checkout has a built editor. A `CARGO_INCREMENTAL` or `build.incremental` set
/// by the user still decides, and unlike that variable this is accepted by
/// sccache. The first build after the switch compiles the workspace's crates
/// again, as cargo keeps the two kinds of build apart.
fn incremental_args(src: &Path) -> &'static [&'static str] {
    let built_before = src_binary_candidates(src).iter().any(|exe| {
        // Cargo removes the editor before it links a new one, so a build that was stopped can
        // leave none. The incremental data shows that there was one; the empty folder does not.
        let data = std::fs::read_dir(exe.with_file_name("incremental"));
        exe.is_file() || data.is_ok_and(|mut data| data.next().is_some())
    });
    if built_before {
        &["--config", "profile.release.incremental=true"]
    } else {
        &[]
    }
}

/// What to build besides `--release`. The implementation libraries are loaded at run time and
/// nothing depends on them, so they are named, in the same invocation as the editor; every plugin
/// is linked into the executable (Pulsar-Native's `scripts/package-release.sh`).
fn src_build_args(src: &Path) -> &'static [&'static str] {
    if loads_shared_libraries(src) {
        &[
            "-p",
            "pulsar_engine",
            "-p",
            "profiling_impl",
            "-p",
            "scenedb_impl",
            "-p",
            "pulsar_workspace_hack",
            "--features",
            "pulsar_engine/link-plugins,scenedb_impl/gpu",
        ]
    } else {
        &[]
    }
}

/// The editor links Rust's `std` dynamically: put the checkout's toolchain copy beside it.
fn copy_std_library(src: &Path) -> Result<(), String> {
    let output = toolchain_command("rustc", src)
        .args(["--print", "target-libdir"])
        .output()
        .map_err(|e| format!("Failed to run rustc: {e}"))?;
    let libdir = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let prefix = format!("{}std-", std::env::consts::DLL_PREFIX);
    let release = src_release_dir(src);
    let mut copied = false;
    for entry in std::fs::read_dir(&libdir)
        .map_err(|e| format!("Cannot read {}: {e}", libdir.display()))?
        .filter_map(Result::ok)
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name.ends_with(std::env::consts::DLL_SUFFIX) {
            std::fs::copy(entry.path(), release.join(&name))
                .map_err(|e| format!("Cannot copy {name}: {e}"))?;
            copied = true;
        }
    }
    copied
        .then_some(())
        .ok_or_else(|| format!("No std library in {}", libdir.display()))
}

/// Read cargo's `--message-format=json` stream from stdout and fold the exact
/// per-crate events into `progress`.
fn stream_cargo_json(
    reader: impl std::io::Read + Send + 'static,
    progress: &Arc<Mutex<BuildProgress>>,
) {
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<serde_json::Value>(trimmed) else {
                    // Not JSON (rare) — surface as-is.
                    push_log(progress, trimmed.to_string());
                    continue;
                };
                let reason = msg.get("reason").and_then(|r| r.as_str()).unwrap_or("");
                match reason {
                    "compiler-artifact" => {
                        // A crate finished compiling.
                        let name = msg
                            .get("target")
                            .and_then(|t| t.get("name"))
                            .and_then(|n| n.as_str())
                            .unwrap_or("crate");
                        let mut p = progress.lock();
                        if p.crates.insert(name.to_string()) {
                            p.done += 1;
                        }
                        p.current = format!("Compiling {}", name);
                        push_log_locked(&mut p, format!("Compiled {}", name));
                    }
                    "build-finished" => {
                        let success = msg
                            .get("success")
                            .and_then(|s| s.as_bool())
                            .unwrap_or(false);
                        let mut p = progress.lock();
                        p.finished = true;
                        if !success && !p.stopped {
                            p.error = Some(
                                p.logs
                                    .last()
                                    .cloned()
                                    .unwrap_or_else(|| "cargo build failed".to_string()),
                            );
                        }
                        p.current = if success {
                            "Done".to_string()
                        } else {
                            "Build failed".to_string()
                        };
                    }
                    "compiler-message" => {
                        // Rendered diagnostics (errors/warnings) as plain text.
                        if let Some(rendered) = msg
                            .get("message")
                            .and_then(|m| m.get("rendered"))
                            .and_then(|r| r.as_str())
                        {
                            push_log(progress, rendered.trim_end().to_string());
                        }
                    }
                    "build-script-executed" | "build-plan" => {}
                    _ => {
                        if let Some(m) = msg.get("message") {
                            push_log(progress, m.to_string());
                        }
                    }
                }
            }
        }
    }
}

/// Read human-facing cargo output (stderr) and surface it as activity/noise.
fn stream_cargo_text(
    reader: impl std::io::Read + Send + 'static,
    progress: &Arc<Mutex<BuildProgress>>,
) {
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    let mut after_first_error = false;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim().to_string();
                if trimmed.is_empty() {
                    continue;
                }
                let mut p = progress.lock();
                let is_first_error = p.first_error.is_none() && trimmed.starts_with("error");
                if is_first_error {
                    p.first_error = Some(trimmed.clone());
                } else if let Some(error) = p.first_error.as_mut() {
                    // The line after an error says where it is.
                    if after_first_error && trimmed.starts_with("-->") {
                        error.push_str(&format!("\n{trimmed}"));
                    }
                }
                after_first_error = is_first_error;
                if p.current.is_empty() || !p.current.starts_with("Compiling") {
                    p.current = trimmed.clone();
                }
                push_log_locked(&mut p, trimmed);
            }
        }
    }
}

fn push_log(progress: &Arc<Mutex<BuildProgress>>, line: String) {
    let mut p = progress.lock();
    push_log_locked(&mut p, line);
}

fn push_log_locked(p: &mut BuildProgress, line: String) {
    p.logs.push(line);
    if p.logs.len() > MAX_BUILD_LOGS {
        let excess = p.logs.len() - MAX_BUILD_LOGS;
        p.logs.drain(0..excess);
    }
}

/// Precompute the number of crates cargo will compile (workspace members +
/// resolved dependencies), via `cargo metadata`.
fn src_crate_count(src: &Path) -> Option<usize> {
    let out = toolchain_command("cargo", src)
        .args(["metadata", "--format-version", "1"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|v| v.get("packages").cloned())
        .and_then(|packages| packages.as_array().map(|arr| arr.len()))
}

/// Where cargo puts the checkout's release build, honouring `CARGO_TARGET_DIR`.
fn src_release_dir(src: &Path) -> PathBuf {
    release_dir_in(src, std::env::var_os("CARGO_TARGET_DIR"))
}

fn release_dir_in(src: &Path, target_dir: Option<std::ffi::OsString>) -> PathBuf {
    let target = target_dir
        .filter(|dir| !dir.is_empty())
        .unwrap_or_else(|| "target".into());
    // `join` keeps an absolute target directory as it is.
    src.join(target).join("release")
}

fn src_binary_candidates(src: &Path) -> Vec<PathBuf> {
    let release = src_release_dir(src);
    SRC_BINARY_NAMES.iter().map(|n| release.join(n)).collect()
}

/// What the editor built from a checkout is called, the newest name first.
pub(crate) const SRC_BINARY_NAMES: [&str; 2] = if cfg!(windows) {
    ["pulsar_engine.exe", "pulsar.exe"]
} else {
    ["pulsar_engine", "pulsar"]
};

/// Directory whose `launch-flags.toml` governs engines launched from a source
/// checkout: the cargo output directory the compiled engine lands in, since
/// flags are read from beside the binary at launch.
pub fn src_flags_dir(src: &Path) -> PathBuf {
    src_binary_candidates(src)
        .first()
        .and_then(|candidate| candidate.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| src.to_path_buf())
}

/// Gives the engine's process, or `None` when macOS opened the app bundle instead.
fn launch_engine_inner(
    install_dir: &Path,
    project: Option<&Path>,
) -> Result<Option<std::process::Child>, String> {
    // On macOS prefer launching the `.app` bundle when there is no project to
    // pass (bundle launches via `open` can't take CLI args).
    #[cfg(target_os = "macos")]
    if project.is_none() {
        let bundle = if install_dir.join("Contents/Info.plist").is_file() {
            install_dir.to_path_buf()
        } else {
            install_dir.join("pulsar.app")
        };
        if bundle.join("Contents/Info.plist").is_file() {
            return open::that(&bundle)
                .map(|()| None)
                .map_err(|e| e.to_string());
        }
    }

    #[cfg(target_os = "macos")]
    let engine_dir = {
        let bundled_payload = install_dir.join("Contents/Resources/engine");
        if bundled_payload.is_dir() {
            bundled_payload
        } else {
            install_dir.to_path_buf()
        }
    };
    #[cfg(not(target_os = "macos"))]
    let engine_dir = install_dir.to_path_buf();

    // Resolve the engine binary, tolerating the alternate `pulsar_engine.*`
    // name that Nightly archives ship and older installs may still use.
    #[cfg(target_os = "macos")]
    let exe = find_macos_engine_binary(&engine_dir);
    #[cfg(not(target_os = "macos"))]
    let exe = {
        let candidate_names: &[&str] = if cfg!(windows) {
            &["pulsar.exe", "pulsar_engine.exe"]
        } else {
            &["pulsar", "pulsar_engine"]
        };
        candidate_names
            .iter()
            .map(|name| engine_dir.join(name))
            .find(|path| path.is_file())
    };
    let Some(exe) = exe else {
        return Err(format!("Binary not found in {}", install_dir.display()));
    };

    launch_binary(&exe, &engine_dir, project, install_dir).map(Some)
}

#[cfg(any(target_os = "macos", test))]
fn find_macos_engine_binary(engine_dir: &Path) -> Option<PathBuf> {
    let direct_candidates = [
        engine_dir.join("pulsar.app/Contents/MacOS/pulsar"),
        engine_dir.join("Contents/MacOS/pulsar"),
        engine_dir.join("pulsar"),
        engine_dir.join("pulsar_engine"),
    ];
    if let Some(binary) = direct_candidates.iter().find(|path| path.is_file()) {
        return Some(binary.clone());
    }

    WalkDir::new(engine_dir)
        .max_depth(6)
        .into_iter()
        .filter_map(Result::ok)
        .find(|entry| {
            entry.file_type().is_file()
                && matches!(entry.file_name().to_str(), Some("pulsar" | "pulsar_engine"))
                && entry
                    .path()
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == "MacOS")
        })
        .map(|entry| entry.into_path())
}

fn launch_binary(
    exe: &Path,
    current_dir: &Path,
    project: Option<&Path>,
    flags_dir: &Path,
) -> Result<std::process::Child, String> {
    // The engine does not accept a positional project path. It opens projects
    // via the `pulsar://open_project/<url-encoded-path>` URI scheme.
    let project_arg: Option<String> = project.map(|p| {
        format!(
            "pulsar://open_project/{}",
            percent_encode(&p.to_string_lossy())
        )
    });

    let mut cmd = std::process::Command::new(exe);
    cmd.current_dir(current_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(arg) = project_arg {
        cmd.arg(&arg);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        cmd.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    crate::service::launch_flags::LaunchFlags::apply_env(flags_dir, &mut cmd);
    cmd.spawn().map_err(|e| e.to_string())
}

// ── Internals ───────────────────────────────────────────────────────────────

fn platform_info() -> (String, String, String) {
    let os = if cfg!(windows) {
        "windows".to_string()
    } else if cfg!(target_os = "macos") {
        "macos".to_string()
    } else {
        "linux".to_string()
    };
    let arch = native_arch();
    let ext = if cfg!(windows) {
        "exe".to_string()
    } else {
        "tar.gz".to_string()
    };
    (os, arch, ext)
}

/// Percent-encode a path for use inside a `pulsar://open_project/…` URI.
fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let c = byte as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

/// The real OS/CPU architecture for asset selection.
///
/// On Windows this queries the *native* system architecture rather than the
/// Hub's compiled architecture, so that an x64 Hub running under emulation on
/// ARM64 Windows still selects ARM64 engine builds (which otherwise fail to
/// launch with `ERROR_EXE_MACHINE_TYPE_MISMATCH`). On macOS an x86_64 Hub
/// running under Rosetta on Apple Silicon likewise selects the arm64 builds.
pub(crate) fn native_arch() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{
            GetNativeSystemInfo, PROCESSOR_ARCHITECTURE_AMD64, PROCESSOR_ARCHITECTURE_ARM64,
            PROCESSOR_ARCHITECTURE_INTEL, SYSTEM_INFO,
        };
        let mut info = SYSTEM_INFO::default();
        unsafe {
            GetNativeSystemInfo(&mut info);
        }
        let a = unsafe { info.Anonymous.Anonymous.wProcessorArchitecture };
        if a == PROCESSOR_ARCHITECTURE_ARM64 {
            "aarch64".to_string()
        } else if a == PROCESSOR_ARCHITECTURE_AMD64 {
            "x86_64".to_string()
        } else if a == PROCESSOR_ARCHITECTURE_INTEL {
            "x86".to_string()
        } else {
            std::env::consts::ARCH.to_string()
        }
    }
    #[cfg(not(windows))]
    {
        hardware_arch(std::env::consts::ARCH, proc_translated()).to_string()
    }
}

/// The hardware's architecture, given the one this process was built for and
/// macOS's `sysctl.proc_translated`: 1 under Rosetta, 0 when native, `None`
/// where the system has no such key.
#[cfg(any(not(windows), test))]
pub(crate) fn hardware_arch(compiled: &str, proc_translated: Option<i32>) -> &str {
    if compiled == "x86_64" && proc_translated == Some(1) {
        "aarch64"
    } else {
        compiled
    }
}

#[cfg(target_os = "macos")]
fn proc_translated() -> Option<i32> {
    let mut value: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: the name is nul terminated, `value` and `size` describe one
    // writable `c_int`, and nothing is written back to the system.
    let result = unsafe {
        libc::sysctlbyname(
            c"sysctl.proc_translated".as_ptr(),
            (&mut value as *mut libc::c_int).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (result == 0).then_some(value)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn proc_translated() -> Option<i32> {
    None
}

/// The platform release assets are looked for, as shown to the user.
pub fn platform_label() -> String {
    let (os, arch, _) = platform_info();
    label_of(&os, &arch)
}

fn label_of(os: &str, arch: &str) -> String {
    let os = match os {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    let arch = match arch {
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os} {arch}")
}

/// The total size of the files under `path`, or `None` once `cancel` is set.
/// Slow for a full install: call it off the UI thread.
pub fn measure_install_size(path: &Path, cancel: &AtomicBool) -> Option<u64> {
    let size = WalkDir::new(path)
        .into_iter()
        .take_while(|_| !cancel.load(Ordering::Relaxed))
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum();
    (!cancel.load(Ordering::Relaxed)).then_some(size)
}

fn canonical_or_same(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod src_version_tests {
    use super::*;

    #[test]
    fn both_spellings_name_the_source_build() {
        assert!(is_src_version("src"));
        assert!(is_src_version(" vSRC "));
        assert!(!is_src_version("0.3.0"));
        assert_eq!(version_label("src"), "src");
        assert_eq!(version_label("0.3.0"), "v0.3.0");
        assert_eq!(version_label("v0.3.0"), "v0.3.0");
        assert_eq!(version_label("nightly-2026-12-30"), "nightly-2026-12-30");
    }

    #[test]
    fn a_project_opens_in_the_version_it_names_if_installed() {
        let installed = ["v0.3.0", "v0.2.0", "v0.4.0"].map(|version| InstalledVersion {
            metadata: PulsarInstallMetadata {
                version: version.to_string(),
                install_date: String::new(),
                install_path: PathBuf::from(version),
            },
            disk_size_bytes: None,
            update_available: false,
        });
        let opened = |required| {
            installed_for(&installed, required).map(|v| v.metadata.version.as_str())
        };
        assert_eq!(opened("0.2.0"), Some("v0.2.0"));
        assert_eq!(opened("0.2.5"), Some("v0.4.0"));
        assert_eq!(opened("0.5.0"), None);
    }
}

#[cfg(test)]
mod install_layout_tests {
    use super::*;

    #[test]
    fn the_release_folder_follows_the_cargo_target_dir() {
        let src = std::env::temp_dir().join("checkout");
        let elsewhere = std::env::temp_dir().join("elsewhere");
        assert_eq!(release_dir_in(&src, None), src.join("target/release"));
        assert_eq!(
            release_dir_in(&src, Some("out".into())),
            src.join("out/release")
        );
        assert_eq!(
            release_dir_in(&src, Some(elsewhere.clone().into())),
            elsewhere.join("release")
        );
    }

    #[test]
    fn a_failed_build_reports_its_first_error() {
        let progress = Arc::new(Mutex::new(BuildProgress::default()));
        assert_eq!(build_failure_message(&progress.lock()), "cargo build failed");
        push_log(&progress, "Compiled serde".into());
        assert_eq!(build_failure_message(&progress.lock()), "Compiled serde");
        // More than the log keeps.
        let warnings = "warning: unused variable\n --> src/lib.rs:2:2\n".repeat(MAX_BUILD_LOGS);
        let output = format!(
            "error[E0308]: mismatched types\n --> src/lib.rs:1:1\n{warnings}\
             error: could not compile `engine`\n"
        );
        stream_cargo_text(std::io::Cursor::new(output), &progress);
        assert_eq!(
            build_failure_message(&progress.lock()),
            "error[E0308]: mismatched types\n--> src/lib.rs:1:1"
        );
    }

    #[test]
    fn a_checkout_is_built_again_only_after_a_change() {
        // Another target folder would be shared with this test's crate.
        if std::env::var_os("CARGO_TARGET_DIR").is_some() {
            return;
        }
        let checkout = tempfile::tempdir().unwrap();
        let main = checkout.path().join("src/main.rs");
        std::fs::create_dir(checkout.path().join("src")).unwrap();
        std::fs::write(
            checkout.path().join("Cargo.toml"),
            "[package]\nname = \"pulsar_engine\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(&main, "fn main() {}\n").unwrap();
        // How many crates cargo went through, or 0 when it was not run.
        let build = || {
            let progress = Arc::new(Mutex::new(BuildProgress::default()));
            compile_engine_src_with_progress(checkout.path(), progress.clone()).unwrap();
            let done = progress.lock().done;
            done
        };
        assert_eq!(build(), 1);
        assert_eq!(build(), 0);
        std::fs::write(&main, "fn main() { println!(); }\n").unwrap();
        assert_eq!(build(), 1);
        assert_eq!(build(), 0);
    }

    #[test]
    fn a_stopped_build_ends_with_what_it_started() {
        let checkout = tempfile::tempdir().unwrap();
        std::fs::create_dir(checkout.path().join("src")).unwrap();
        for (file, text) in [
            (
                "Cargo.toml",
                "[package]\nname = \"slow\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
            ),
            ("src/main.rs", "fn main() {}\n"),
            (
                "build.rs",
                "fn main() {\n    std::fs::write(\"started\", \"\").unwrap();\n    \
                 std::thread::sleep(std::time::Duration::from_secs(15));\n    \
                 std::fs::write(\"survived\", \"\").unwrap();\n}\n",
            ),
        ] {
            std::fs::write(checkout.path().join(file), text).unwrap();
        }
        let progress = Arc::new(Mutex::new(BuildProgress::default()));
        let build = {
            let (src, progress) = (checkout.path().to_path_buf(), progress.clone());
            std::thread::spawn(move || compile_engine_src_with_progress(&src, progress))
        };
        let begun = Instant::now();
        while !checkout.path().join("started").exists() {
            assert!(begun.elapsed().as_secs() < 60, "the build did not start");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let stopped = Instant::now();
        stop_build(&progress);
        assert!(build.join().unwrap().is_err());
        assert!(stopped.elapsed().as_secs() < 12, "cargo went on");
        assert!(progress.lock().error.is_none());
        // The build script is a process of its own, two below the one the Hub started.
        while stopped.elapsed().as_secs() < 17 {
            assert!(!checkout.path().join("survived").exists());
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    #[test]
    fn the_checkout_picks_the_toolchain() {
        let command = toolchain_command("cargo", Path::new("engine"));
        assert!(command
            .get_envs()
            .any(|(name, value)| name == "RUSTUP_TOOLCHAIN" && value.is_none()));
    }

    #[test]
    fn a_checkout_that_does_not_compile_says_why() {
        let checkout = tempfile::tempdir().unwrap();
        std::fs::create_dir(checkout.path().join("src")).unwrap();
        std::fs::write(
            checkout.path().join("Cargo.toml"),
            "[package]\nname = \"broken\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(
            checkout.path().join("src/main.rs"),
            "fn main() { missing_function(); }\n",
        )
        .unwrap();
        let progress = Arc::new(Mutex::new(BuildProgress::default()));
        let error = compile_engine_src_with_progress(checkout.path(), progress.clone())
            .expect_err("the crate does not compile");
        assert!(error.contains("missing_function"), "{error}");
        assert!(error.contains("main.rs:1:"), "{error}");
        assert_eq!(progress.lock().error.as_deref(), Some(error.as_str()));
    }

    #[test]
    fn native_arm64_and_x86_64_keep_their_compiled_architecture() {
        assert_eq!(hardware_arch("aarch64", Some(0)), "aarch64");
        assert_eq!(hardware_arch("x86_64", Some(0)), "x86_64");
        // Systems without the key (Linux, older macOS).
        assert_eq!(hardware_arch("aarch64", None), "aarch64");
        assert_eq!(hardware_arch("x86_64", None), "x86_64");
    }

    #[test]
    fn a_translated_x86_64_process_is_on_arm64_hardware() {
        assert_eq!(hardware_arch("x86_64", Some(1)), "aarch64");
    }

    #[test]
    fn the_platform_is_named_as_release_assets_name_it() {
        assert_eq!(label_of("macos", "aarch64"), "macOS arm64");
        assert_eq!(label_of("windows", "x86_64"), "Windows x86_64");
        assert_eq!(label_of("linux", "aarch64"), "Linux arm64");
    }

    #[test]
    fn version_identifier_is_safe_for_application_names() {
        assert_eq!(version_identifier("v0.3.2"), "0.3.2");
        assert_eq!(version_identifier("nightly-a1b2c3"), "nightly-a1b2c3");
        assert_eq!(version_identifier("v0.3/2"), "0.3-2");
        assert_eq!(version_identifier("v"), "unknown");
    }

    #[test]
    fn macos_bundle_asset_is_selected_by_architecture() {
        let release = GitHubRelease {
            tag_name: "v0.2.42".to_string(),
            name: String::new(),
            body: String::new(),
            assets: vec![
                GitHubAsset {
                    name: "pulsar_engine-macos-arm64".to_string(),
                    browser_download_url: "https://example.invalid/raw".to_string(),
                    size: 1,
                    digest: None,
                },
                GitHubAsset {
                    name: "pulsar_engine-macos-arm64.app.zip".to_string(),
                    browser_download_url: "https://example.invalid/app".to_string(),
                    size: 2,
                    digest: None,
                },
                GitHubAsset {
                    name: "pulsar_engine-macos-x86_64.app.zip".to_string(),
                    browser_download_url: "https://example.invalid/intel".to_string(),
                    size: 3,
                    digest: None,
                },
            ],
            prerelease: false,
            published_at: String::new(),
        };

        assert_eq!(
            find_macos_app_bundle_asset(&release, "aarch64").map(|asset| asset.name.as_str()),
            Some("pulsar_engine-macos-arm64.app.zip")
        );
        assert_eq!(
            find_macos_app_bundle_asset(&release, "x86_64").map(|asset| asset.name.as_str()),
            Some("pulsar_engine-macos-x86_64.app.zip")
        );
    }

    #[test]
    fn macos_spotlight_wrapper_keeps_upstream_bundle_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path().join("Pulsar 0.3.2.app");
        let engine_app = install.join("pulsar.app");
        let engine_contents = engine_app.join("Contents");
        let engine_binary = engine_contents.join("MacOS/pulsar");
        std::fs::create_dir_all(engine_binary.parent().unwrap()).unwrap();
        std::fs::write(engine_contents.join("Info.plist"), "original plist").unwrap();
        std::fs::write(&engine_binary, "engine binary").unwrap();

        prepare_macos_engine_app(&install, "v0.3.2").unwrap();

        let app_info = install.join("Contents/Info.plist");
        let preserved_info =
            install.join("Contents/Resources/engine/pulsar.app/Contents/Info.plist");
        assert!(app_info.is_file());
        assert_eq!(
            std::fs::read_to_string(preserved_info).unwrap(),
            "original plist"
        );
        assert!(install.join("Contents/MacOS/PulsarLauncher").is_file());
        assert_eq!(
            find_macos_engine_binary(&install.join("Contents/Resources/engine")),
            Some(install.join("Contents/Resources/engine/pulsar.app/Contents/MacOS/pulsar"))
        );
        let plist = std::fs::read_to_string(app_info).unwrap();
        assert!(plist.contains("Pulsar 0.3.2"));
        assert!(plist.contains("com.far-beyond-pulsar.engine.v0_3_2"));
    }
}

#[cfg(test)]
mod newest_install_tests {
    use super::*;

    #[test]
    fn the_source_build_is_not_launched_as_an_install() {
        let engine = |version: &str| InstalledVersion {
            metadata: PulsarInstallMetadata {
                version: version.to_string(),
                install_date: String::new(),
                install_path: PathBuf::from(version),
            },
            disk_size_bytes: None,
            update_available: false,
        };
        let installed = [engine("src"), engine("0.3.0"), engine("0.2.0")];
        let newest = newest_release_install(&installed).unwrap();
        assert_eq!(newest.metadata.version, "0.3.0");
        assert!(newest_release_install(&installed[..1]).is_none());
    }
}

#[cfg(test)]
mod install_size_tests {
    use super::*;

    #[test]
    fn adds_up_nested_files_and_stops_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a"), [0u8; 3]).unwrap();
        std::fs::write(dir.path().join("sub").join("b"), [0u8; 4]).unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(measure_install_size(dir.path(), &cancel), Some(7));
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(measure_install_size(dir.path(), &cancel), None);
    }
}

#[cfg(test)]
mod incremental_build_tests {
    use super::*;

    #[test]
    fn the_second_build_writes_incremental_data() {
        // Set by the environment (as CI does), these decide instead of the Hub.
        if ["CARGO_INCREMENTAL", "CARGO_TARGET_DIR"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            return;
        }
        let checkout = tempfile::tempdir().unwrap();
        std::fs::create_dir(checkout.path().join("src")).unwrap();
        std::fs::write(
            checkout.path().join("Cargo.toml"),
            "[package]\nname = \"pulsar_engine\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(checkout.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        let has_data = || {
            std::fs::read_dir(checkout.path().join("target/release/incremental"))
                .is_ok_and(|mut entries| entries.next().is_some())
        };
        let build = || compile_engine_src_with_progress(checkout.path(), Default::default());
        build().unwrap();
        assert!(!has_data());
        std::fs::write(
            checkout.path().join("src/main.rs"),
            "fn main() { println!(); }\n",
        )
        .unwrap();
        build().unwrap();
        assert!(has_data());
        // As after a build that was stopped while linking.
        for exe in src_binary_candidates(checkout.path()) {
            let _ = std::fs::remove_file(exe);
        }
        assert!(!incremental_args(checkout.path()).is_empty());
    }
}

#[cfg(test)]
mod engine_selection_tests {
    use super::*;

    fn engine(version: &str) -> InstalledVersion {
        InstalledVersion {
            metadata: PulsarInstallMetadata {
                version: version.to_string(),
                install_date: String::new(),
                install_path: PathBuf::from(version),
            },
            disk_size_bytes: None,
            update_available: false,
        }
    }

    /// A release with a download every supported platform can use, published on day `day`.
    fn release(tag: &str, day: u32) -> GitHubRelease {
        let (os, arch, ext) = platform_info();
        let arch = if os == "macos" && arch == "aarch64" {
            "arm64".to_string()
        } else {
            arch
        };
        GitHubRelease {
            tag_name: tag.to_string(),
            name: tag.to_string(),
            body: String::new(),
            assets: vec![GitHubAsset {
                name: format!("pulsar-{os}-{arch}.{ext}"),
                browser_download_url: format!("https://example.invalid/{tag}"),
                size: 1,
                digest: None,
            }],
            prerelease: false,
            published_at: format!("2026-01-{day:02}T00:00:00Z"),
        }
    }

    #[test]
    fn versions_compare_by_number_and_a_requirement_is_a_minimum() {
        assert_eq!(parse_version("v0.10.1"), Some((0, 10, 1)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("nightly-abc"), None);
        assert!(installed_satisfies("0.10.0", ">0.9.0"));
        assert!(installed_satisfies("v0.9.0", "0.9.0"));
        assert!(!installed_satisfies("0.8.9", "0.9"));
        assert!(installed_satisfies("src", "SRC"));
        assert!(!installed_satisfies("1.0.0", "src"));
        assert!(installed_satisfies("nightly-abc", "nightly-abc"));
        assert!(!installed_satisfies("nightly-abd", "nightly-abc"));
        assert!(!installed_satisfies("9.0.0", "nightly-abc"));
        assert!(!installed_satisfies("0.9.0", "latest"));
    }

    #[test]
    fn the_newest_of_several_installed_engines_is_chosen() {
        let installed = [
            engine("0.9.0"),
            engine("0.10.0"),
            engine("nightly-abc"),
            engine("0.2.0"),
        ];
        let pick =
            |required| newest_satisfying(&installed, required).map(|v| v.metadata.version.as_str());
        assert_eq!(pick("0.1.0"), Some("0.10.0"));
        assert_eq!(pick("nightly-abc"), Some("nightly-abc"));
        assert_eq!(pick("0.11.0"), None);
        assert_eq!(pick("src"), None);
    }

    #[test]
    fn every_engine_below_the_search_roots_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        for (folder, version) in [("0.9.0", "0.9.0"), ("0.10.0", "0.10.0")] {
            let engine = dir.path().join(folder);
            std::fs::create_dir(&engine).unwrap();
            std::fs::write(engine.join("pulsar"), b"engine").unwrap();
            write_metadata(&engine, version).unwrap();
        }
        // A copied folder still names the folder it came from, so it is not listed.
        let copy = dir.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        for file in ["pulsar", ".pulsar-install.json"] {
            std::fs::copy(dir.path().join("0.9.0").join(file), copy.join(file)).unwrap();
        }
        let roots = [dir.path().to_path_buf(), dir.path().to_path_buf()];
        let mut found: Vec<String> = scan_roots(&roots)
            .into_iter()
            .map(|v| v.metadata.version)
            .collect();
        found.sort();
        assert_eq!(found, ["0.10.0", "0.9.0"]);
    }

    #[test]
    fn the_selected_channels_decide_what_is_listed() {
        let mut sources = default_channel_sources();
        sources[0].fetched = vec![release("v0.9.0", 1), release("v1.0.0", 3)];
        sources[1].fetched = vec![release("nightly-abc", 2)];
        let tags = |channels: &[ReleaseChannel]| -> Vec<String> {
            releases_for_channels(&sources, channels)
                .into_iter()
                .map(|r| r.tag_name)
                .collect()
        };
        assert_eq!(tags(&[ReleaseChannel::Stable]), ["v1.0.0"]);
        assert_eq!(tags(&[ReleaseChannel::Alpha]), ["v0.9.0"]);
        assert_eq!(tags(&[ReleaseChannel::Nightly]), ["nightly-abc"]);
        assert_eq!(
            tags(&ReleaseChannel::ALL),
            ["v1.0.0", "nightly-abc", "v0.9.0"]
        );
        assert!(tags(&[]).is_empty());
    }

    #[test]
    fn a_project_gets_the_exact_release_or_the_newest_that_is_new_enough() {
        let mut without_download = release("v0.12.0", 4);
        without_download.assets.clear();
        let releases = [
            without_download,
            release("v0.11.0", 3),
            release("nightly-abc", 2),
            release("v0.9.0", 1),
        ];
        let pick = |required| pick_release_tag(&releases, required);
        assert_eq!(pick("v0.9.0").as_deref(), Some("v0.9.0"));
        assert_eq!(pick("0.10.0").as_deref(), Some("v0.11.0"));
        assert_eq!(pick("nightly-abc").as_deref(), Some("nightly-abc"));
        assert_eq!(pick("nightly-def"), None);
        assert_eq!(pick("0.13.0"), None);
    }

    #[test]
    fn side_by_side_engines_install_into_their_own_folders() {
        assert_ne!(
            version_install_path("v0.9.0"),
            version_install_path("v0.10.0")
        );
        assert_ne!(
            version_install_path("nightly-abc"),
            version_install_path("nightly-abd")
        );
    }
}

#[cfg(test)]
mod user_data_tests {
    use super::*;
    use std::io::{Read, Write};

    /// Answer every request on a local port with `body`.
    fn serve(body: &'static [u8]) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.read(&mut [0u8; 4096]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(body);
            }
        });
        url
    }

    /// The files under `dir` that are not the engines', with their contents.
    fn user_files(dir: &Path) -> Vec<(PathBuf, String)> {
        let mut files: Vec<_> = [
            "projects/game/Pulsar.toml",
            "backups/game.zip",
            "settings.json",
        ]
        .iter()
        .map(|name| dir.join(name))
        .map(|path| {
            let content = std::fs::read_to_string(&path).unwrap();
            (path, content)
        })
        .collect();
        files.sort();
        files
    }

    fn user_data() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("projects/game")).unwrap();
        std::fs::create_dir(dir.path().join("backups")).unwrap();
        std::fs::write(dir.path().join("projects/game/Pulsar.toml"), "project").unwrap();
        std::fs::write(dir.path().join("backups/game.zip"), "backup").unwrap();
        std::fs::write(dir.path().join("settings.json"), "preferences").unwrap();
        dir
    }

    #[test]
    fn installing_updating_and_removing_engines_leaves_user_data_alone() {
        let dir = user_data();
        let before = user_files(dir.path());
        let url = serve(b"engine");
        let old = dir.path().join("0.9.0");
        let new = dir.path().join("0.10.0");
        // Install, install a newer one beside it, then reinstall the newer one.
        for (engine, version) in [(&old, "0.9.0"), (&new, "0.10.0"), (&new, "0.10.0")] {
            download_and_extract_blocking(&format!("{url}/pulsar"), engine, version, |_| {}, None)
                .unwrap();
        }
        assert_eq!(user_files(dir.path()), before);

        let projects = [dir.path().join("projects/game")];
        remove_version(&old, &projects).unwrap();
        assert!(!old.exists());
        assert!(new.exists());
        assert_eq!(user_files(dir.path()), before);
    }

    #[test]
    fn an_engine_holding_a_project_is_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let engine = dir.path().join("0.9.0");
        let project = engine.join("MyGame");
        std::fs::create_dir_all(&project).unwrap();
        let error = remove_version(&engine, std::slice::from_ref(&project)).unwrap_err();
        assert!(error.contains("MyGame"), "{error}");
        assert!(project.exists());
    }
}

#[cfg(test)]
mod offline_tests {
    use super::*;
    use std::time::Duration;

    /// An address nothing listens on.
    fn closed_port() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    }

    #[test]
    fn an_unreachable_server_says_what_to_check() {
        let error = fetch_releases_from(&closed_port(), "a/b", 1, Duration::ZERO).unwrap_err();
        assert!(error.contains("Check your internet connection"), "{error}");
    }

    #[test]
    fn a_download_without_a_network_fails_with_advice_and_leaves_no_engine() {
        let dir = tempfile::tempdir().unwrap();
        let engine = dir.path().join("0.9.0");
        let progress = Arc::new(Mutex::new(DownloadProgress::default()));
        download_and_extract_with_progress(
            &format!("{}/pulsar", closed_port()),
            &engine,
            "0.9.0",
            progress.clone(),
            None,
        );
        let progress = progress.lock();
        assert!(progress.done);
        let error = progress.error.clone().unwrap();
        assert!(error.contains("Check your internet connection"), "{error}");
        assert!(scan_roots(&[dir.path().to_path_buf()]).is_empty());
    }

    #[test]
    fn an_error_status_says_what_happened() {
        use crate::service::download::describe_status;
        let advice = |code| describe_status(reqwest::StatusCode::from_u16(code).unwrap());
        assert!(advice(403).contains("limiting requests"));
        assert!(advice(404).contains("no longer available"));
        assert!(advice(503).contains("Try again later"));
    }
}
