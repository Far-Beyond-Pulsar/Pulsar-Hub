use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::service::installer_service::is_src_version;

/// A single recent project entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentProject {
    pub name: String,
    pub path: String,
    pub last_opened: Option<String>,
    pub is_git: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecentProjectsList {
    pub projects: Vec<RecentProject>,
}

impl RecentProjectsList {
    pub fn load(path: &Path) -> Self {
        crate::util::json_file::read_json(path).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        let _ = crate::util::json_file::write_json(path, self);
    }

    pub fn add_or_update(&mut self, project: RecentProject) {
        if let Some(existing) = self.projects.iter_mut().find(|p| p.path == project.path) {
            *existing = project;
        } else {
            self.projects.insert(0, project);
        }
        if self.projects.len() > 20 {
            self.projects.truncate(20);
        }
    }

    pub fn remove(&mut self, path: &str) {
        self.projects.retain(|p| p.path != path);
    }
}

/// Pure functions for project lifecycle
pub struct ProjectService;

impl ProjectService {
    pub fn is_git_repo(path: &Path) -> bool {
        !path.as_os_str().is_empty() && git2::Repository::discover(path).is_ok()
    }

    pub fn init_repository(path: &Path) -> Result<git2::Repository, git2::Error> {
        git2::Repository::init(path)
    }

    /// Validate a Pulsar project (contains Pulsar.toml)
    pub fn validate_project(path: &Path) -> bool {
        path.join("Pulsar.toml").exists()
    }

    /// Create a clean Pulsar.toml for a project. `engine_version` is the oldest
    /// engine that may open it; without one, the newest installed engine does.
    pub fn write_pulsar_toml(
        path: &Path,
        name: &str,
        engine_version: Option<&str>,
    ) -> Result<(), std::io::Error> {
        // `toml::Value` quotes and escapes the strings.
        let mut content = format!(
            r#"[project]
name = {}
version = "0.1.0"
"#,
            toml::Value::String(name.to_string())
        );
        if let Some(version) = engine_version {
            let version = toml::Value::String(version.to_string());
            content.push_str(&format!("engine_version = {version}\n"));
        }
        std::fs::write(path.join("Pulsar.toml"), content)
    }

    /// Where new projects go when no location is chosen.
    pub fn default_projects_dir() -> PathBuf {
        if let Some(dir) = crate::util::path_helpers::test_dir() {
            return dir.join("projects");
        }
        directories::UserDirs::new()
            .map(|dirs| {
                dirs.document_dir()
                    .unwrap_or_else(|| dirs.home_dir())
                    .join("Pulsar Projects")
            })
            .unwrap_or_else(|| PathBuf::from("Pulsar Projects"))
    }

    /// The folder a new project called `name` would be created in, or why it
    /// cannot be. Never accepts a folder that already holds something.
    pub fn check_new_project(parent: &Path, name: &str) -> Result<PathBuf, String> {
        if name.trim().is_empty() {
            return Err("Enter a project name.".into());
        }
        if name != name.trim() || name.ends_with('.') {
            return Err("The name cannot start or end with a space, or end with a dot.".into());
        }
        if name == "." || name.contains(|c: char| c.is_control() || r#"<>:"/\\|?*"#.contains(c)) {
            return Err(r#"The name cannot contain < > : " / \ | ? * characters."#.into());
        }
        // Windows device names, with or without an extension.
        let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
        let numbered = stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit());
        if numbered || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
            return Err(format!("\u{201c}{name}\u{201d} is a reserved name."));
        }
        let path = parent.join(name);
        if path.is_file() {
            return Err(format!("A file already exists at {}.", path.display()));
        }
        if path.is_dir() {
            let mut entries = std::fs::read_dir(&path)
                .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
            if entries.next().is_some() {
                return Err(format!(
                    "{} already exists and is not empty.",
                    path.display()
                ));
            }
        }
        Ok(path)
    }

    /// Create a new project folder with its manifest, directories and repository.
    pub fn create_project(
        parent: &Path,
        name: &str,
        engine_version: Option<&str>,
    ) -> Result<PathBuf, String> {
        let path = Self::check_new_project(parent, name)?;
        let failed = |what: &str, e: &dyn std::fmt::Display| format!("Could not {what}: {e}");
        std::fs::create_dir_all(&path).map_err(|e| failed("create the project folder", &e))?;
        Self::create_project_dirs(&path).map_err(|e| failed("create the project folders", &e))?;
        Self::write_pulsar_toml(&path, name, engine_version)
            .map_err(|e| failed("write Pulsar.toml", &e))?;
        Self::init_repository(&path).map_err(|e| failed("initialize Git", &e))?;
        Ok(path)
    }

    /// Create the standard directory structure for a new project
    pub fn create_project_dirs(path: &Path) -> std::io::Result<()> {
        for dir in &["assets", "scene", "scripts", "prefabs"] {
            std::fs::create_dir_all(path.join(dir))?;
        }
        Ok(())
    }

    /// Normalize a path that might have a doubled folder name
    pub fn normalize_path(path: &str) -> PathBuf {
        let buf = PathBuf::from(path);
        if let (Some(file_name), Some(parent)) = (buf.file_name(), buf.parent()) {
            if let Some(parent_name) = parent.file_name() {
                if file_name == parent_name {
                    return parent.to_path_buf();
                }
            }
        }
        buf
    }

    /// The engine version a project requires, from its `Pulsar.toml`
    /// `[project].engine_version` key (e.g. `">0.1.0"` or a `nightly-…` tag).
    /// A source build is always returned as `src`, however the file spells it.
    pub fn project_engine_version(project_path: &Path) -> Option<String> {
        let config_path = project_path.join("Pulsar.toml");
        if !config_path.exists() {
            return None;
        }
        let content = std::fs::read_to_string(&config_path).ok()?;
        let parsed: toml::Value = toml::from_str(&content).ok()?;
        parsed
            .get("project")
            .and_then(|p| p.as_table())
            .and_then(|t| t.get("engine_version"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| if is_src_version(&s) { "src".to_string() } else { s })
    }

    /// Read tool preferences from Pulsar.toml
    pub fn load_tool_preferences(project_path: &PathBuf) -> (Option<String>, Option<String>) {
        let config_path = project_path.join("Pulsar.toml");
        if !config_path.exists() {
            return (None, None);
        }
        if let Ok(content) = std::fs::read_to_string(&config_path) {
            if let Ok(parsed) = toml::from_str::<toml::Value>(&content) {
                if let Some(tools) = parsed.get("tools").and_then(|v| v.as_table()) {
                    return (
                        tools
                            .get("editor")
                            .and_then(|v| v.as_str())
                            .map(String::from),
                        tools
                            .get("git_tool")
                            .and_then(|v| v.as_str())
                            .map(String::from),
                    );
                }
            }
        }
        (None, None)
    }
}

#[cfg(test)]
mod tests {
    use super::ProjectService;

    #[test]
    fn creates_a_project_whose_manifest_keeps_the_name() {
        let parent = tempfile::tempdir().unwrap();
        let path = ProjectService::create_project(parent.path(), "My Game 'two'", None).unwrap();
        let manifest = std::fs::read_to_string(path.join("Pulsar.toml")).unwrap();
        let parsed: toml::Value = toml::from_str(&manifest).unwrap();
        assert_eq!(parsed["project"]["name"].as_str(), Some("My Game 'two'"));
        assert!(path.join("assets").is_dir() && path.join(".git").is_dir());
        assert!(path.join("scene").is_dir());
        assert_eq!(ProjectService::project_engine_version(&path), None);
    }

    #[test]
    fn a_new_project_records_its_engine_version() {
        let parent = tempfile::tempdir().unwrap();
        let path = ProjectService::create_project(parent.path(), "game", Some("0.3.3")).unwrap();
        assert_eq!(
            ProjectService::project_engine_version(&path).as_deref(),
            Some("0.3.3")
        );
    }

    #[test]
    fn a_source_build_is_read_under_either_name() {
        let project = tempfile::tempdir().unwrap();
        for (written, read) in [("vsrc", "src"), ("src", "src"), ("0.3.0", "0.3.0")] {
            let manifest = format!("[project]\nengine_version = \"{written}\"\n");
            std::fs::write(project.path().join("Pulsar.toml"), manifest).unwrap();
            assert_eq!(
                ProjectService::project_engine_version(project.path()).as_deref(),
                Some(read)
            );
        }
    }

    #[test]
    fn refuses_to_write_into_a_folder_with_content() {
        let parent = tempfile::tempdir().unwrap();
        let existing = parent.path().join("game");
        std::fs::create_dir(&existing).unwrap();
        std::fs::write(existing.join("Pulsar.toml"), "mine").unwrap();
        assert!(ProjectService::create_project(parent.path(), "game", None).is_err());
        let kept = std::fs::read_to_string(existing.join("Pulsar.toml")).unwrap();
        assert_eq!(kept, "mine");
    }

    #[test]
    fn rejects_names_that_escape_or_break_the_folder() {
        let parent = tempfile::tempdir().unwrap();
        for name in [
            "",
            "  ",
            ".",
            "..",
            "../x",
            r"..\x",
            "a/b",
            "c:",
            "say \"hi\"",
            "end.",
            " pad",
            "CON",
            "com1.txt",
        ] {
            assert!(
                ProjectService::check_new_project(parent.path(), name).is_err(),
                "{name:?} was accepted"
            );
        }
        assert!(ProjectService::check_new_project(parent.path(), "console").is_ok());
    }
}
