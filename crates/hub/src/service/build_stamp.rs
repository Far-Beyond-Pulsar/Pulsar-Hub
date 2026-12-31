//! Tells whether the editor built from a source checkout is still what a build would produce, so
//! that opening a project does not run cargo. After each build the Hub notes when it began and
//! what it left in the release folder. A later start needs no build while those files are as the
//! Hub left them and nothing cargo lists as a source of them has changed since.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use super::installer_service::SRC_BINARY_NAMES;

const FILE_NAME: &str = ".pulsar-hub-build.json";

#[derive(Debug, Serialize, Deserialize)]
pub struct SrcStamp {
    /// What was built and by which compiler.
    pub recipe: String,
    /// When the build began: a source changed later may not be in it.
    pub started: SystemTime,
    /// How many crates the build went through.
    pub crates: usize,
    /// The editor and the libraries beside it: size and time of change. Another build in the same
    /// target folder replaces some of them, and the editor may not start with the mixture.
    outputs: BTreeMap<String, (u64, SystemTime)>,
    /// `Cargo.lock`, which a build may write itself, as it was afterwards.
    lock: Option<(u64, SystemTime)>,
}

impl SrcStamp {
    pub fn load(release: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(release.join(FILE_NAME)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Notes the build that just ended in `release`.
    pub fn save(
        src: &Path,
        release: &Path,
        recipe: String,
        started: SystemTime,
        crates: usize,
    ) -> std::io::Result<()> {
        let stamp = Self {
            recipe,
            started,
            crates,
            outputs: outputs(release)?,
            lock: lock(src),
        };
        std::fs::write(
            release.join(FILE_NAME),
            serde_json::to_string(&stamp).map_err(std::io::Error::other)?,
        )
    }

    /// Whether building `src` again with `recipe` would change nothing in `release`.
    pub fn is_current(&self, src: &Path, release: &Path, recipe: &str) -> bool {
        self.recipe == recipe
            && outputs(release).is_ok_and(|now| now == self.outputs)
            && lock(src) == self.lock
            && self.sources_unchanged(src, release).unwrap_or(false)
    }

    /// `None` when that cannot be told.
    fn sources_unchanged(&self, src: &Path, release: &Path) -> Option<bool> {
        let older = |path: &Path| {
            path.metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|changed| changed < self.started)
        };
        let mut folders = HashSet::new();
        // The list of the editor itself has to be there; not every library has one.
        let mut listed = false;
        for name in self.outputs.keys() {
            let Ok(text) = std::fs::read_to_string(release.join(name).with_extension("d")) else {
                continue;
            };
            listed |= SRC_BINARY_NAMES.contains(&name.as_str());
            for (target, sources) in text.lines().filter_map(|line| line.split_once(": ")) {
                // What builds generate is not a source. Taken from cargo's own spelling of the path.
                let target = dependencies(target).pop()?;
                let generated = target.parent().and_then(Path::parent)?;
                for source in dependencies(sources) {
                    if source.starts_with(generated) {
                        continue;
                    }
                    if source.is_dir() {
                        let changed = WalkDir::new(&source)
                            .into_iter()
                            .any(|entry| !entry.is_ok_and(|entry| older(entry.path())));
                        if changed {
                            return Some(false);
                        }
                    } else if !older(&source) {
                        return Some(false);
                    }
                    for folder in source.ancestors().skip(1) {
                        if !folders.insert(folder.to_path_buf()) {
                            break;
                        }
                    }
                }
            }
        }
        // Cargo does not list its own files.
        let manifests = folders.iter().map(|folder| folder.join("Cargo.toml"));
        let settings = [
            "Cargo.toml",
            "rust-toolchain",
            "rust-toolchain.toml",
        ]
        .map(|name| src.join(name));
        // Cargo joins the settings of every folder above with the user's own.
        let user = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(directories::BaseDirs::new()?.home_dir().join(".cargo")));
        let configs = src
            .ancestors()
            .map(|folder| folder.join(".cargo"))
            .chain(user)
            .flat_map(|folder| [folder.join("config"), folder.join("config.toml")]);
        let same = manifests
            .chain(settings)
            .chain(configs)
            .all(|file| !file.exists() || older(&file));
        listed.then_some(same)
    }
}

fn lock(src: &Path) -> Option<(u64, SystemTime)> {
    let metadata = src.join("Cargo.lock").metadata().ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

/// The programs and shared libraries directly in `release`.
fn outputs(release: &Path) -> std::io::Result<BTreeMap<String, (u64, SystemTime)>> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(release)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let wanted = name.ends_with(std::env::consts::DLL_SUFFIX)
            || SRC_BINARY_NAMES.contains(&name.as_str());
        if wanted {
            let metadata = entry.metadata()?;
            found.insert(name, (metadata.len(), metadata.modified()?));
        }
    }
    Ok(found)
}

/// The paths after the colon in cargo's `.d` files, where a space in a path is written `\ `.
fn dependencies(list: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut path = String::new();
    for part in list.split(' ') {
        if let Some(start) = part.strip_suffix('\\') {
            path.push_str(start);
            path.push(' ');
            continue;
        }
        path.push_str(part);
        if !path.is_empty() {
            paths.push(PathBuf::from(std::mem::take(&mut path)));
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn spaces_in_listed_paths_are_kept() {
        assert_eq!(
            dependencies(r"C:\My\ Games\src\main.rs C:\b.rs"),
            [PathBuf::from(r"C:\My Games\src\main.rs"), r"C:\b.rs".into()]
        );
        assert!(dependencies("").is_empty());
    }

    #[test]
    fn a_build_stays_current_until_something_it_came_from_changes() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("my engine");
        let release = src.join("target/release");
        let binary = SRC_BINARY_NAMES[0];
        let exe = release.join(binary);
        let library = release.join(format!("impl{}", std::env::consts::DLL_SUFFIX));
        let main = src.join("editor/src/main.rs");
        let shaders = src.join("editor/shaders");
        let generated = src.join("target/doc/page.md");
        let manifest = src.join("editor/Cargo.toml");
        let lock = src.join("Cargo.lock");
        for file in [&exe, &library, &main, &shaders.join("a.wgsl"), &generated, &manifest, &lock] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "x").unwrap();
        }
        let escaped = |path: &Path| path.to_string_lossy().replace(' ', r"\ ");
        std::fs::write(
            exe.with_extension("d"),
            format!(
                "{}: {} {} {}\n",
                escaped(&exe),
                escaped(&main),
                escaped(&shaders),
                escaped(&generated)
            ),
        )
        .unwrap();

        let started = SystemTime::now() + Duration::from_secs(10);
        let later = started + Duration::from_secs(10);
        let touch = |path: &Path, time| {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        };
        SrcStamp::save(&src, &release, "recipe".into(), started, 7).unwrap();
        let current = || {
            SrcStamp::load(&release)
                .unwrap()
                .is_current(&src, &release, "recipe")
        };
        assert!(current());
        assert_eq!(SrcStamp::load(&release).unwrap().crates, 7);
        assert!(!SrcStamp::load(&release)
            .unwrap()
            .is_current(&src, &release, "another compiler"));

        // Generated by builds, so not a reason for one.
        touch(&generated, later);
        assert!(current());

        for file in [&main, &shaders.join("a.wgsl"), &manifest, &lock, &library, &exe] {
            let before = file.metadata().unwrap().modified().unwrap();
            touch(file, later);
            assert!(!current(), "{} changed", file.display());
            touch(file, before);
            assert!(current());
        }
        let config = src.join(".cargo/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "").unwrap();
        touch(&config, later);
        assert!(!current());
        std::fs::remove_file(&config).unwrap();
        assert!(current());
        std::fs::remove_file(&main).unwrap();
        assert!(!current());
        std::fs::write(&main, "x").unwrap();
        assert!(current());
        std::fs::remove_file(exe.with_extension("d")).unwrap();
        assert!(!current());
    }
}
