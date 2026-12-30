//! Moving a project to a different engine version: the versions on offer and
//! the edit to its `Pulsar.toml`.

use std::path::Path;

use crate::service::installer_service::{self as svc, GitHubRelease, InstalledVersion};

/// One engine a project can be switched to.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineChoice {
    /// The installed version or release tag.
    pub version: String,
    pub installed: bool,
}

fn bare(version: &str) -> &str {
    let trimmed = version.trim();
    trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed)
}

/// Installed engines first, then releases this platform can download, leaving
/// out the version the project already asks for.
pub fn engine_choices(
    installed: &[InstalledVersion],
    releases: &[GitHubRelease],
    required: &str,
) -> Vec<EngineChoice> {
    let installed = installed.iter().map(|v| v.metadata.version.as_str());
    let downloadable = releases
        .iter()
        .filter(|r| svc::find_platform_asset(r).is_some())
        .map(|r| r.tag_name.as_str());
    merge_choices(installed, downloadable, required)
}

fn merge_choices<'a>(
    installed: impl Iterator<Item = &'a str>,
    downloadable: impl Iterator<Item = &'a str>,
    required: &str,
) -> Vec<EngineChoice> {
    let mut seen = std::collections::HashSet::from([bare(required).to_string()]);
    installed
        .map(|version| (version, true))
        .chain(downloadable.map(|version| (version, false)))
        .filter(|(version, _)| seen.insert(bare(version).to_string()))
        .map(|(version, installed)| EngineChoice {
            version: version.to_string(),
            installed,
        })
        .collect()
}

/// The `engine_version` a project records for `version`. Numbered releases are
/// written without the tag's `v`; the Hub reads them as a minimum.
pub fn requirement_for(version: &str) -> String {
    let bare = bare(version);
    if bare.starts_with(|c: char| c.is_ascii_digit()) {
        bare.to_string()
    } else {
        version.trim().to_string()
    }
}

/// The `engine_version` a new project records: the newest numbered engine
/// installed, or with none installed, the newest release on offer. `src` and
/// nightly builds are never recorded, as a project asking for one opens with
/// nothing else.
pub fn new_project_requirement(
    installed: &[InstalledVersion],
    releases: &[GitHubRelease],
) -> Option<String> {
    let installed = installed.iter().map(|v| v.metadata.version.as_str());
    let released = releases
        .iter()
        .filter(|r| !r.prerelease && svc::find_platform_asset(r).is_some())
        .map(|r| r.tag_name.as_str());
    newest_numbered(installed).or_else(|| newest_numbered(released))
}

fn newest_numbered<'a>(versions: impl Iterator<Item = &'a str>) -> Option<String> {
    versions
        .filter(|v| bare(v).starts_with(|c: char| c.is_ascii_digit()))
        .max_by_key(|v| svc::parse_version(v))
        .map(requirement_for)
}

/// Rewrites `[project].engine_version`, keeping the rest of the file as it is.
fn with_engine_version(config: &str, requirement: &str) -> Result<String, String> {
    let mut document: toml_edit::DocumentMut = config
        .parse()
        .map_err(|e| format!("Pulsar.toml could not be read: {e}"))?;
    let project = document
        .get_mut("project")
        .and_then(|item| item.as_table_like_mut())
        .ok_or("Pulsar.toml has no [project] section")?;
    let mut value = toml_edit::Value::from(requirement);
    if let Some(old) = project.get("engine_version").and_then(|i| i.as_value()) {
        *value.decor_mut() = old.decor().clone();
    }
    project.insert("engine_version", toml_edit::Item::Value(value));
    Ok(document.to_string())
}

pub fn set_project_engine_version(project: &Path, requirement: &str) -> Result<(), String> {
    let path = project.join("Pulsar.toml");
    let config = std::fs::read_to_string(&path)
        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let updated = with_engine_version(&config, requirement)?;
    std::fs::write(&path, updated).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(version: &str, installed: bool) -> EngineChoice {
        EngineChoice {
            version: version.to_string(),
            installed,
        }
    }

    #[test]
    fn installed_engines_lead_and_nothing_is_offered_twice() {
        let choices = merge_choices(
            ["0.2.0", "src"].into_iter(),
            ["nightly-abc", "v0.3.0", "v0.2.0"].into_iter(),
            "nightly-abc",
        );
        assert_eq!(
            choices,
            vec![
                choice("0.2.0", true),
                choice("src", true),
                choice("v0.3.0", false),
            ]
        );
    }

    #[test]
    fn numbered_releases_lose_their_v() {
        assert_eq!(requirement_for("v0.3.0"), "0.3.0");
        assert_eq!(requirement_for("nightly-d295763"), "nightly-d295763");
        assert_eq!(requirement_for("src"), "src");
    }

    #[test]
    fn a_new_project_asks_for_the_newest_numbered_engine() {
        let newest = |versions: &[&str]| newest_numbered(versions.iter().copied());
        assert_eq!(
            newest(&["0.3.1", "src", "v0.10.0", "nightly-d295763", "0.9.9"]).as_deref(),
            Some("0.10.0")
        );
        assert_eq!(newest(&["src", "nightly-d295763"]), None);
    }

    #[test]
    fn only_the_engine_version_changes() {
        let config = "# mine\n[project]\nname = \"a\"\nengine_version = \"nightly-1\" # pin\n\n\
                      [settings]\ndefault_scene = \"s\"\n";
        assert_eq!(
            with_engine_version(config, "0.3.0").unwrap(),
            config.replace("nightly-1", "0.3.0")
        );
        assert!(with_engine_version("name = 1\n", "0.3.0").is_err());
    }
}
