pub fn normalize_project_path(path: &str) -> String {
    let buf = std::path::PathBuf::from(path);
    if let (Some(file_name), Some(parent)) = (buf.file_name(), buf.parent()) {
        if let Some(parent_name) = parent.file_name() {
            if file_name == parent_name {
                return parent.to_string_lossy().to_string();
            }
        }
    }
    path.to_string()
}

/// Set `PULSAR_HUB_TEST_DIR` to try the Hub beside an installed one. Its data,
/// cache, engines, projects and saved tokens then stay apart from the real ones.
pub fn test_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("PULSAR_HUB_TEST_DIR")
        .filter(|dir| !dir.is_empty())
        .map(std::path::PathBuf::from)
}

pub fn data_dir() -> Option<std::path::PathBuf> {
    match test_dir() {
        Some(dir) => Some(dir.join("data")),
        None => directories::ProjectDirs::from("com", "Pulsar", "Pulsar_Engine")
            .map(|d| d.data_dir().to_path_buf()),
    }
}

pub fn cache_dir() -> Option<std::path::PathBuf> {
    match test_dir() {
        Some(dir) => Some(dir.join("cache")),
        None => directories::ProjectDirs::from("com", "Pulsar", "Pulsar_Engine")
            .map(|d| d.cache_dir().to_path_buf()),
    }
}

pub fn appdata_dir() -> std::path::PathBuf {
    data_dir().unwrap_or_else(|| std::path::PathBuf::from("."))
}

pub fn recent_projects_path() -> std::path::PathBuf {
    data_dir()
        .map(|d| d.join("recent_projects.json"))
        .unwrap_or_else(|| std::path::PathBuf::from("recent_projects.json"))
}

pub fn cloud_servers_path() -> std::path::PathBuf {
    data_dir()
        .map(|d| d.join("cloud_servers.json"))
        .unwrap_or_else(|| std::path::PathBuf::from("cloud_servers.json"))
}

pub fn plugins_dir() -> std::path::PathBuf {
    appdata_dir().join("plugins")
}

pub fn registries_dir() -> std::path::PathBuf {
    appdata_dir().join("registries")
}

pub fn template_cache_dir() -> std::path::PathBuf {
    appdata_dir().join("TemplateCache")
}

pub fn thumbnail_cache_dir() -> std::path::PathBuf {
    cache_dir()
        .map(|d| d.join("template_thumbnails"))
        .unwrap_or_else(|| std::path::PathBuf::from("template_thumbnails"))
}

pub fn cloud_intro_seen_path() -> std::path::PathBuf {
    appdata_dir().join("cloud_intro_seen")
}

pub fn is_cloud_intro_seen() -> bool {
    cloud_intro_seen_path().exists()
}

pub fn mark_cloud_intro_seen() {
    let path = cloud_intro_seen_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, "1");
}
