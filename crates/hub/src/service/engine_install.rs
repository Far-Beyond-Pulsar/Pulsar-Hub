//! Installing an engine release.
//!
//! The download is kept in `<install root>/.downloads/<version>/`, so an interrupted one resumes
//! and never picks up another version's bytes. It is checked before it is opened, unpacked into
//! `<install root>/.staging-<version>/` and only renamed to the version's folder once it is
//! complete. A failed or interrupted install therefore never shows up as an installed engine, and
//! leaves an earlier install of the same version as it was.

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use walkdir::WalkDir;

use super::installer_service::{parse_version, DownloadProgress, GitHubAsset, GitHubRelease};
use super::{download, engine_package, launch_flags, release_signature};

/// Downloads from the engine's own releases, which are signed from [`FIRST_SIGNED`] on.
const ENGINE_DOWNLOADS: &str =
    "https://github.com/Far-Beyond-Pulsar/Pulsar-Native/releases/download/";
const FIRST_SIGNED: (u64, u64, u64) = (0, 3, 0);
/// How long a half-finished download is kept for resuming.
const KEEP_DOWNLOADS: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Download, check and install `asset` of `release` as the engine in `dest`. Blocking; reports
/// through `progress`, which ends with `done` set and `error` on failure.
pub fn install(
    release: &GitHubRelease,
    asset: &GitHubAsset,
    dest: &Path,
    progress: Arc<Mutex<DownloadProgress>>,
) {
    let result = try_install(release, asset, dest, &progress);
    let mut p = progress.lock();
    p.speed_bps = 0;
    match result {
        Ok(()) => p.bytes_downloaded = p.total_bytes,
        Err(e) => {
            tracing::error!("Installing {} failed: {e}", release.tag_name);
            p.error = Some(e);
        }
    }
    p.done = true;
}

/// The folders being installed into, so two installs of one version cannot share files.
static ACTIVE: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

struct Claim(PathBuf);

impl Claim {
    fn new(dest: &Path) -> Result<Self, String> {
        if ACTIVE
            .lock()
            .get_or_insert_with(HashSet::new)
            .insert(dest.to_path_buf())
        {
            Ok(Self(dest.to_path_buf()))
        } else {
            Err("This version is already being installed".to_string())
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(active) = ACTIVE.lock().as_mut() {
            active.remove(&self.0);
        }
    }
}

/// `<parent>/<prefix><name of dest>`
fn sibling(dest: &Path, prefix: &str) -> Result<PathBuf, String> {
    let name = dest.file_name().ok_or("Invalid install folder")?;
    let mut sibling = std::ffi::OsString::from(prefix);
    sibling.push(name);
    Ok(dest.with_file_name(sibling))
}

fn try_install(
    release: &GitHubRelease,
    asset: &GitHubAsset,
    dest: &Path,
    progress: &Arc<Mutex<DownloadProgress>>,
) -> Result<(), String> {
    let _claim = Claim::new(dest)?;
    let root = dest.parent().ok_or("Invalid install folder")?;
    let name = dest.file_name().ok_or("Invalid install folder")?;
    let downloads = root.join(".downloads");
    prune_downloads(&downloads);
    let download_dir = downloads.join(name);
    std::fs::create_dir_all(&download_dir)
        .map_err(|e| format!("Could not create {}: {e}", download_dir.display()))?;

    let client = reqwest_client::apply_bundled_tls_blocking(reqwest::blocking::Client::builder())
        .user_agent("Pulsar-Hub/1.0")
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;

    let expected = expected_hash(&client, release, asset)?;
    let file_name = Path::new(&asset.name)
        .file_name()
        .ok_or("The release asset has no file name")?;
    let archive = download_dir.join(file_name);
    fetch(&client, asset, &archive, expected.as_deref(), progress)?;
    progress.lock().speed_bps = 0;

    let staging = sibling(dest, ".staging-")?;
    remove_leftover(&staging)?;
    let unpacked = unpack(&archive, &staging, &release.tag_name)
        .and_then(|()| {
            super::installer_service::write_metadata_for(&staging, dest, &release.tag_name)
                .map_err(|e| e.to_string())
        })
        .and_then(|()| swap_in(&staging, dest));
    if let Err(e) = unpacked {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&download_dir);
    Ok(())
}

fn remove_leftover(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("Could not clear {}: {e}", dir.display()))
        }
        _ => Ok(()),
    }
}

/// Drop download folders nothing has written to for [`KEEP_DOWNLOADS`].
fn prune_downloads(downloads: &Path) {
    let Ok(entries) = std::fs::read_dir(downloads) else {
        return;
    };
    for dir in entries.filter_map(Result::ok).map(|e| e.path()) {
        let newest = WalkDir::new(&dir)
            .into_iter()
            .filter_map(Result::ok)
            .filter_map(|e| e.metadata().ok()?.modified().ok())
            .max();
        let stale = newest.is_some_and(|at| {
            SystemTime::now()
                .duration_since(at)
                .is_ok_and(|age| age > KEEP_DOWNLOADS)
        });
        if stale {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Whether `release` must come with a signed checksum list.
fn must_be_signed(release: &GitHubRelease, asset: &GitHubAsset) -> bool {
    asset.browser_download_url.starts_with(ENGINE_DOWNLOADS)
        && parse_version(&release.tag_name).is_some_and(|version| version >= FIRST_SIGNED)
}

/// The SHA-256 the download must have. From the release's signed `SHA256SUMS` where there is one
/// to expect, else from GitHub's own digest of the asset.
fn expected_hash(
    client: &reqwest::blocking::Client,
    release: &GitHubRelease,
    asset: &GitHubAsset,
) -> Result<Option<String>, String> {
    let digest = asset
        .digest
        .as_deref()
        .map(|d| d.strip_prefix("sha256:").unwrap_or(d).trim().to_lowercase());
    if !must_be_signed(release, asset) {
        return Ok(digest);
    }
    let text = |file: &str| -> Result<String, String> {
        let asset = release
            .assets
            .iter()
            .find(|a| a.name == file)
            .ok_or_else(|| format!("This release has no {file}, so it cannot be checked"))?;
        client
            .get(&asset.browser_download_url)
            .timeout(Duration::from_secs(30))
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.text())
            .map_err(|e| format!("Could not download {file}: {e}"))
    };
    let sums = text("SHA256SUMS")?;
    let signature = text("SHA256SUMS.sig")?;
    release_signature::verify(client, sums.as_bytes(), &signature)?;
    let listed = release_signature::listed_hash(&sums, &asset.name)
        .ok_or_else(|| format!("{} is not in the release's SHA256SUMS", asset.name))?
        .to_lowercase();
    if digest.is_some_and(|digest| digest != listed) {
        return Err(format!(
            "{} was replaced after the release was signed",
            asset.name
        ));
    }
    Ok(Some(listed))
}

fn sha256(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|e| e.to_string())?;
    Ok(hex::encode(hasher.finalize()))
}

/// Why `archive` is not the published asset, or `Ok`.
fn check(archive: &Path, asset: &GitHubAsset, expected: Option<&str>) -> Result<(), String> {
    let size = std::fs::metadata(archive).map_err(|e| e.to_string())?.len();
    if asset.size > 0 && size != asset.size {
        return Err(format!(
            "The download is {size} bytes, not the {} published",
            asset.size
        ));
    }
    match expected {
        Some(expected) if sha256(archive)? != expected => {
            Err("The download does not match its published checksum".to_string())
        }
        Some(_) => Ok(()),
        None => {
            tracing::warn!(
                "No checksum published for {}; only its size was checked",
                asset.name
            );
            Ok(())
        }
    }
}

/// Download `asset` to `archive`, resuming what is there. A wrong result is thrown away and
/// fetched once more from the start: resumed bytes can belong to an asset that has since changed.
fn fetch(
    client: &reqwest::blocking::Client,
    asset: &GitHubAsset,
    archive: &Path,
    expected: Option<&str>,
    progress: &Arc<Mutex<DownloadProgress>>,
) -> Result<(), String> {
    // Left complete by an install that failed after downloading.
    if archive.is_file() {
        if check(archive, asset, expected).is_ok() {
            return Ok(());
        }
        std::fs::remove_file(archive).map_err(|e| e.to_string())?;
    }
    let sample = Mutex::new((Instant::now(), 0_u64));
    let report = |downloaded: u64, total: Option<u64>| {
        let now = Instant::now();
        let mut sample = sample.lock();
        let elapsed = now.duration_since(sample.0).as_secs_f64();
        let mut p = progress.lock();
        if elapsed >= 0.15 {
            p.speed_bps = (downloaded.saturating_sub(sample.1) as f64 / elapsed) as u64;
            *sample = (now, downloaded);
        }
        p.bytes_downloaded = downloaded;
        p.total_bytes = total.unwrap_or(asset.size);
    };
    let options = download::StreamOptions {
        progress: &report,
        cancelled: &|| false,
        resume: true,
    };
    let mut wrong = String::new();
    for _ in 0..2 {
        download::stream_to_file(client, &asset.browser_download_url, archive, &options)?;
        match check(archive, asset, expected) {
            Ok(()) => return Ok(()),
            Err(e) => {
                tracing::warn!("{e}; downloading {} again", asset.name);
                wrong = e;
                std::fs::remove_file(archive).map_err(|e| e.to_string())?;
            }
        }
    }
    Err(wrong)
}

/// Turn the checked download into an engine folder at `staging`.
fn unpack(archive: &Path, staging: &Path, version: &str) -> Result<(), String> {
    std::fs::create_dir_all(staging).map_err(|e| e.to_string())?;
    let name = archive.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".zip") {
        extract_zip(archive, staging)?;
        finish_archive(staging, true)?;
    } else if name.ends_with(".tar.gz") {
        extract_tar_gz(archive, staging)?;
        finish_archive(staging, false)?;
    } else {
        // Releases before the packages published the engine as a bare executable.
        let binary = staging.join(if cfg!(windows) {
            "pulsar.exe"
        } else {
            "pulsar"
        });
        std::fs::copy(archive, &binary).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| e.to_string())?;
        }
    }
    #[cfg(target_os = "macos")]
    super::installer_service::prepare_macos_engine_app(staging, version)
        .map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "macos"))]
    let _ = version;
    if !super::installer_service::looks_like_install_dir(staging) {
        return Err("The download contains no engine".to_string());
    }
    Ok(())
}

/// Put the finished `staging` folder in place of `dest`.
fn swap_in(staging: &Path, dest: &Path) -> Result<(), String> {
    if !dest.exists() {
        return std::fs::rename(staging, dest).map_err(|e| format!("Could not install: {e}"));
    }
    let old = sibling(dest, ".old-")?;
    remove_leftover(&old)?;
    let refused =
        |e: String| format!("Could not replace the installed engine. Close it and try again: {e}");
    super::installer_service::check_not_in_use(dest).map_err(refused)?;
    std::fs::rename(dest, &old).map_err(|e| refused(e.to_string()))?;
    if let Err(e) = std::fs::rename(staging, dest) {
        let _ = std::fs::rename(&old, dest);
        return Err(format!("Could not install: {e}"));
    }
    keep_user_files(&old, dest);
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Plugins and launch flags are kept in an engine's own folder, so a reinstall moves them over.
fn keep_user_files(old: &Path, new: &Path) {
    keep_missing(&old.join("plugins"), &new.join("plugins"));
    let flags = launch_flags::FILE_NAME;
    if old.join(flags).is_file() {
        // The release ships none, so the user's replaces whatever is there.
        if let Err(e) = std::fs::rename(old.join(flags), new.join(flags)) {
            tracing::warn!("Could not keep {flags}: {e}");
        }
    }
}

/// Move everything under `from` that `to` does not have.
fn keep_missing(from: &Path, to: &Path) {
    let Ok(entries) = std::fs::read_dir(from) else {
        return;
    };
    if std::fs::create_dir_all(to).is_err() {
        return;
    }
    for entry in entries.filter_map(Result::ok) {
        let target = to.join(entry.file_name());
        if !target.exists() {
            if let Err(e) = std::fs::rename(entry.path(), &target) {
                tracing::warn!("Could not keep {}: {e}", entry.path().display());
            }
        } else if entry.path().is_dir() {
            keep_missing(&entry.path(), &target);
        }
    }
}

/// After an archive is extracted: an engine package is checked against its manifest and keeps its
/// own file names; an older zip gets its engine binary at the root under the canonical name.
fn finish_archive(dir: &Path, is_zip: bool) -> Result<(), String> {
    let hoist = is_zip && cfg!(not(target_os = "macos"));
    if hoist {
        flatten_archive_root(dir);
    }
    if !engine_package::verify(dir)? && hoist {
        place_engine_binary_at_root(dir);
    }
    Ok(())
}

/// Many archives (e.g. Nightly zips) wrap everything in a single top-level
/// folder. If `dest` contains exactly one directory and no root files, hoist
/// that folder's contents up into `dest` so the engine binary ends up at the
/// install root.
fn flatten_archive_root(dest: &Path) {
    let mut root_files = 0;
    let mut subdirs: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dest) {
        for entry in entries.filter_map(|e| e.ok()) {
            if entry.file_type().is_ok_and(|k| k.is_dir()) {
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
            let _ = std::fs::rename(entry.path(), dest.join(entry.file_name()));
        }
    }
    // Only if it emptied: an entry that could not move stays where it is.
    let _ = std::fs::remove_dir(inner);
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
            .map_err(|e| format!("Extract failed: {e}"))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(url: &str, size: u64) -> GitHubAsset {
        GitHubAsset {
            name: url.rsplit('/').next().unwrap().to_string(),
            browser_download_url: url.to_string(),
            size,
            digest: None,
        }
    }

    fn release(tag: &str) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.to_string(),
            name: String::new(),
            body: String::new(),
            assets: Vec::new(),
            prerelease: false,
            published_at: String::new(),
        }
    }

    #[test]
    fn the_engines_own_releases_must_be_signed() {
        let official = asset(
            &format!("{ENGINE_DOWNLOADS}v0.3.0/pulsar_engine-linux-x86_64.tar.gz"),
            1,
        );
        assert!(must_be_signed(&release("v0.3.0"), &official));
        assert!(must_be_signed(&release("v0.4.0-beta.1"), &official));
        assert!(!must_be_signed(&release("v0.2.42"), &official));
        let nightly = asset(
            "https://github.com/Far-Beyond-Pulsar/Nightly/releases/download/n/a.zip",
            1,
        );
        assert!(!must_be_signed(&release("nightly-d295763"), &nightly));
    }

    #[test]
    fn a_download_must_match_its_size_and_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.zip");
        std::fs::write(&file, b"engine").unwrap();
        let hash = sha256(&file).unwrap();
        let asset = asset("https://example.invalid/a.zip", 6);
        assert!(check(&file, &asset, Some(&hash)).is_ok());
        assert!(check(&file, &asset, Some(&"0".repeat(64))).is_err());
        std::fs::write(&file, b"eng").unwrap();
        assert!(check(&file, &asset, None).is_err());
    }

    fn folder(path: &Path, files: &[(&str, &str)]) {
        for (name, contents) in files {
            let file = path.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, contents).unwrap();
        }
    }

    #[test]
    fn a_reinstall_replaces_the_engine_and_keeps_its_plugins() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("0.3.0");
        let staging = root.path().join(".staging-0.3.0");
        folder(
            &dest,
            &[
                ("pulsar", "old"),
                ("stale", "x"),
                ("plugins/editor/mine.so", "p"),
            ],
        );
        folder(
            &staging,
            &[("pulsar", "new"), ("plugins/editor/shipped.so", "s")],
        );
        swap_in(&staging, &dest).unwrap();
        let read = |name: &str| std::fs::read_to_string(dest.join(name)).ok();
        assert_eq!(read("pulsar").as_deref(), Some("new"));
        assert_eq!(read("plugins/editor/mine.so").as_deref(), Some("p"));
        assert_eq!(read("plugins/editor/shipped.so").as_deref(), Some("s"));
        assert_eq!(read("stale"), None);
        assert!(!staging.exists());
        assert!(!root.path().join(".old-0.3.0").exists());
    }

    #[test]
    fn a_reinstall_keeps_the_launch_flags() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("0.3.0");
        let staging = root.path().join(".staging-0.3.0");
        let flags = "[flags]\nWGPUI_RENDER_STATS = true\n";
        folder(
            &dest,
            &[("pulsar", "old"), (launch_flags::FILE_NAME, flags)],
        );
        folder(&staging, &[("pulsar", "new")]);
        swap_in(&staging, &dest).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join(launch_flags::FILE_NAME)).unwrap(),
            flags
        );
    }

    #[test]
    fn a_download_that_holds_no_engine_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.tar.gz");
        std::fs::write(&archive, b"not an archive").unwrap();
        assert!(unpack(&archive, &dir.path().join("out"), "v0.3.0").is_err());
    }

    #[test]
    fn one_version_is_installed_once_at_a_time() {
        let dest = Path::new("/tmp/pulsar-claim-test");
        let claim = Claim::new(dest).unwrap();
        assert!(Claim::new(dest).is_err());
        drop(claim);
        assert!(Claim::new(dest).is_ok());
    }
}
