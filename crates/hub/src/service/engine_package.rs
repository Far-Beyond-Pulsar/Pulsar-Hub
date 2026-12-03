//! The engine's release packages: one archive per platform holding the editor, the shared
//! libraries it loads and a `manifest.json` naming its entry point and every file with its hash
//! (Pulsar-Native, `.agents/CI.md`, "Release packages").
//!
//! Older releases (a single executable, a Nightly zip, a macOS `.app.zip` without a manifest)
//! have no manifest and install as they always did.

use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

use super::installer_service::{GitHubAsset, GitHubRelease};

#[derive(Debug, Deserialize)]
struct Manifest {
    entry: String,
    files: Vec<ManifestFile>,
}

#[derive(Debug, Deserialize)]
struct ManifestFile {
    path: String,
    size: u64,
    sha256: String,
}

/// The release asset name of the package for `os` (`windows`, `macos`, `linux`) and `arch` (a
/// Rust architecture name).
pub fn asset_name(os: &str, arch: &str) -> String {
    let arch = match arch {
        "aarch64" => "arm64",
        "x86" => "i686",
        "arm" => "armv7",
        other => other,
    };
    let extension = match os {
        "windows" => "zip",
        "macos" => "app.zip",
        _ => "tar.gz",
    };
    format!("pulsar_engine-{os}-{arch}.{extension}")
}

/// The package asset of `release` for this platform. Matched by the whole name: checksum and
/// signature files carry the same stem.
pub fn find_asset<'a>(release: &'a GitHubRelease, os: &str, arch: &str) -> Option<&'a GitHubAsset> {
    let name = asset_name(os, arch);
    release
        .assets
        .iter()
        .find(|asset| asset.name.eq_ignore_ascii_case(&name))
}

/// The manifest of an extracted package and the folder its paths are relative to: the install
/// folder, or on macOS the app bundle inside it.
fn locate_manifest(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let direct = dir.join("manifest.json");
    if direct.is_file() {
        return Some((dir.to_path_buf(), direct));
    }
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "app"))
        .find_map(|app| {
            let manifest = app.join("Contents/Resources/manifest.json");
            manifest.is_file().then(|| (app, manifest))
        })
}

fn relative(path: &str) -> Result<&Path, String> {
    let path = Path::new(path);
    if path.components().all(|part| matches!(part, Component::Normal(_))) {
        Ok(path)
    } else {
        Err(format!("the package manifest names a file outside it: {}", path.display()))
    }
}

fn sha256(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|e| e.to_string())?;
    Ok(hex::encode(hasher.finalize()))
}

/// Check an extracted package against its manifest. `Ok(false)` when `dir` holds no manifest (an
/// older release format), `Ok(true)` when every listed file is there and unchanged.
pub fn verify(dir: &Path) -> Result<bool, String> {
    let Some((root, manifest_path)) = locate_manifest(dir) else {
        return Ok(false);
    };
    let text = std::fs::read_to_string(&manifest_path).map_err(|e| e.to_string())?;
    let manifest: Manifest = serde_json::from_str(&text)
        .map_err(|e| format!("unreadable package manifest: {e}"))?;
    for file in &manifest.files {
        let path = root.join(relative(&file.path)?);
        let size = std::fs::metadata(&path)
            .map_err(|_| format!("the package is missing {}", file.path))?
            .len();
        if size != file.size || !sha256(&path)?.eq_ignore_ascii_case(&file.sha256) {
            return Err(format!("{} does not match the package manifest", file.path));
        }
    }
    let entry = root.join(relative(&manifest.entry)?);
    if !entry.is_file() {
        return Err(format!("the package has no {}", manifest.entry));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(names: &[&str]) -> GitHubRelease {
        GitHubRelease {
            tag_name: "v0.3.0".into(),
            name: String::new(),
            body: String::new(),
            assets: names
                .iter()
                .map(|name| GitHubAsset {
                    name: name.to_string(),
                    browser_download_url: format!("https://example.invalid/{name}"),
                    size: 1,
                    digest: None,
                })
                .collect(),
            prerelease: false,
            published_at: String::new(),
        }
    }

    #[test]
    fn the_package_is_matched_by_its_whole_name() {
        let release = release(&[
            "SHA256SUMS",
            "pulsar_engine-linux-arm64.tar.gz.sha256",
            "pulsar_engine-linux-arm64.tar.gz",
            "pulsar_engine-windows-x86_64.zip",
            "pulsar_engine-macos-arm64.app.zip",
        ]);
        let found = |os, arch| find_asset(&release, os, arch).map(|a| a.name.as_str());
        assert_eq!(found("linux", "aarch64"), Some("pulsar_engine-linux-arm64.tar.gz"));
        assert_eq!(found("windows", "x86_64"), Some("pulsar_engine-windows-x86_64.zip"));
        assert_eq!(found("macos", "aarch64"), Some("pulsar_engine-macos-arm64.app.zip"));
        assert_eq!(found("windows", "aarch64"), None);
    }

    #[test]
    fn an_old_release_has_no_package() {
        let release = release(&["pulsar_engine-windows-x86_64.exe"]);
        assert!(find_asset(&release, "windows", "x86_64").is_none());
    }

    fn write_package(root: &Path, listed: &str) {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("pulsar_engine"), b"engine").unwrap();
        let hash = sha256(&root.join("pulsar_engine")).unwrap();
        let manifest = format!(
            r#"{{"entry":"pulsar_engine","files":[{{"path":"{listed}","size":6,"sha256":"{hash}"}}]}}"#
        );
        std::fs::write(root.join("manifest.json"), manifest).unwrap();
    }

    #[test]
    fn a_package_is_checked_against_its_manifest() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(verify(dir.path()), Ok(false));
        write_package(dir.path(), "pulsar_engine");
        assert_eq!(verify(dir.path()), Ok(true));
        std::fs::write(dir.path().join("pulsar_engine"), b"broken").unwrap();
        assert!(verify(dir.path()).is_err());
        std::fs::remove_file(dir.path().join("pulsar_engine")).unwrap();
        assert!(verify(dir.path()).unwrap_err().contains("missing"));
    }

    #[test]
    fn a_manifest_cannot_name_files_outside_the_package() {
        let dir = tempfile::tempdir().unwrap();
        write_package(dir.path(), "../pulsar_engine");
        assert!(verify(dir.path()).unwrap_err().contains("outside"));
    }
}
