use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use ui::IconName;

// ── Engine Release Notes Modal ────────────────────────────────────────────

/// A full-screen modal showing a particular engine version's release notes.
#[derive(Clone, Debug)]
pub struct ReleaseNotesModal {
    pub title: String,
    pub body: String,
}

// ── Engine Prompt ─────────────────────────────────────────────────────────

/// A pending prompt asking the user whether to auto-install a missing engine
/// that a project requires.
#[derive(Clone, Debug)]
pub struct EnginePrompt {
    pub project_name: String,
    pub project_path: String,
    /// The version the project asks for; empty when it names none.
    pub required: String,
    /// Opened to pick another version, not because an engine is missing.
    pub switching: bool,
    /// Whether the list of other engine versions is open.
    pub choosing: bool,
    /// The version picked from that list, awaiting the final warning.
    pub switch_to: Option<crate::service::engine_switch::EngineChoice>,
    /// Why the last switch failed.
    pub error: Option<String>,
}

/// What a project is busy with, shown on the project itself.
#[derive(Clone, Debug, PartialEq)]
pub enum ProjectActivity {
    /// The engine is being built for it. `fraction` is unknown at first.
    Building { fraction: Option<f32>, step: String },
    /// It did not open; the reason.
    Failed(String),
    /// Its editor is running.
    Running,
}

/// The local engine checkout being built, or whose last build failed. The Downloads panel lists it.
#[derive(Clone)]
pub struct SrcBuild {
    pub src: PathBuf,
    /// What to open once built: projects, or the engine alone for `None`.
    pub open: Vec<Option<PathBuf>>,
    pub progress: Arc<parking_lot::Mutex<crate::service::installer_service::BuildProgress>>,
    /// Why it failed; `None` while it runs.
    pub error: Option<String>,
}

impl SrcBuild {
    pub fn new(src: PathBuf, open: Vec<Option<PathBuf>>) -> Self {
        Self {
            src,
            open,
            progress: Default::default(),
            error: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.error.is_none()
    }

    /// Open `target` too when the build is done.
    pub fn also_open(&mut self, target: Option<PathBuf>) {
        if !self.open.contains(&target) {
            self.open.push(target);
        }
    }

    /// How the build stands for `project`, if it is one of those to open.
    pub fn activity_of(&self, project: &std::path::Path) -> Option<ProjectActivity> {
        if !self.open.iter().flatten().any(|p| p == project) {
            return None;
        }
        Some(match &self.error {
            Some(error) => ProjectActivity::Failed(error.clone()),
            None => {
                let p = self.progress.lock();
                ProjectActivity::Building {
                    fraction: p.fraction(),
                    step: p.current.clone(),
                }
            }
        })
    }

    /// Do not open `target` after all. The build stops when nothing is left to open.
    pub fn no_longer_open(&mut self, target: &Option<PathBuf>) {
        let before = self.open.len();
        self.open.retain(|t| t != target);
        if self.open.is_empty() && before > 0 {
            crate::service::installer_service::stop_build(&self.progress);
        }
    }

    /// The folder `from`, a project or the checkout, is now at `to`.
    pub fn folder_moved(&mut self, from: &std::path::Path, to: &std::path::Path) {
        let paths = self.open.iter_mut().flatten();
        for path in paths.chain(std::iter::once(&mut self.src)) {
            if path.as_path() == from {
                *path = to.to_path_buf();
            }
        }
    }

    /// What happens when the build is done.
    pub fn outcome(&self) -> String {
        let projects: Vec<String> = self
            .open
            .iter()
            .flatten()
            .map(|p| p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned())
            .collect();
        if projects.is_empty() {
            "The engine starts when it is ready".to_string()
        } else {
            format!("Opens {} when it is ready", projects.join(", "))
        }
    }
}

// ── Navigation ────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryScreenView {
    Home,
    Templates,
    Storage,
    Versions,
    CloudProjects,
    Friends,
}

// ── Templates ─────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct Template {
    pub name: String,
    pub description: String,
    pub icon: IconName,
    pub repo_url: String,
    pub category: String,
}

impl Template {
    pub fn new(name: &str, desc: &str, icon: IconName, repo_url: &str, category: &str) -> Self {
        Self {
            name: name.to_string(),
            description: desc.to_string(),
            icon,
            repo_url: repo_url.to_string(),
            category: category.to_string(),
        }
    }
}

// TODO: Consider loading templates from a remote repo in the github org
//       instead of hardcoding them here. This would allow for easier updates
//       and additions to the template list without requiring a new release of
//       the application.
pub fn get_default_templates() -> Vec<Template> {
    // List only repositories that exist and are public: `script/check-templates.py`
    // fails CI on an address that cannot be cloned.
    vec![Template::new(
        "Blank Project",
        "Empty project with minimal structure",
        IconName::Folder,
        "https://github.com/Far-Beyond-Pulsar/Template-Blank",
        "Basic",
    )]
}

// ── Clone Progress ────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct CloneProgress {
    pub current: usize,
    pub total: usize,
    pub message: String,
    pub completed: bool,
    pub error: Option<String>,
    pub cancelled: bool,
}

pub type SharedCloneProgress = Arc<Mutex<CloneProgress>>;

// ── Git Fetch Status ──────────────────────────────────────────────────────

#[derive(Clone)]
pub enum GitFetchStatus {
    NotStarted,
    Fetching,
    UpToDate,
    UpdatesAvailable(usize),
    Error(String),
}

// ── Cloud Projects ────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Default)]
pub enum CloudServerStatus {
    #[default]
    Unknown,
    Connecting,
    Online {
        latency_ms: u32,
        version: String,
        active_users: u32,
        active_projects: u32,
    },
    Offline,
    Unauthorized,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CloudProjectStatus {
    Idle,
    Preparing,
    Running { user_count: u32 },
    Error(String),
}

#[derive(Clone, Debug)]
pub struct CloudProject {
    pub id: String,
    pub name: String,
    pub description: String,
    pub status: CloudProjectStatus,
    pub last_modified: String,
    pub size_bytes: u64,
    pub owner: String,
    /// The default/root environment ID on the Studio server, if one exists.
    /// Used to connect to a per-environment session instead of the legacy lobby.
    pub environment_id: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CloudServer {
    pub id: String,
    pub alias: String,
    pub url: String,
    pub auth_token: String,
    pub username: String,
    #[serde(skip)]
    pub status: CloudServerStatus,
    #[serde(skip)]
    pub projects: Vec<CloudProject>,
}

impl Default for CloudServer {
    fn default() -> Self {
        Self {
            id: String::new(),
            alias: String::new(),
            url: String::new(),
            auth_token: String::new(),
            username: String::new(),
            status: CloudServerStatus::Unknown,
            projects: Vec::new(),
        }
    }
}

// ── Dependency Status ─────────────────────────────────────────────────────

/// What the Hub found when it checked for Rust and the C/C++ build tools.
#[derive(Clone, Debug, Default)]
pub struct DependencyStatus {
    /// `rustc` ran.
    pub rust_installed: bool,
    /// A test program built and linked (or, with no working rustc to ask,
    /// the platform's toolchain was found).
    pub build_tools_installed: bool,
    /// What the toolchain is, for display ("Visual Studio Build Tools 2022 (MSVC 14.44)").
    pub compiler_info: Option<String>,
    pub rust_version: Option<String>,
    /// The toolchain rustup says is active ("stable-aarch64-pc-windows-msvc").
    pub toolchain: Option<String>,
    pub host_triple: Option<String>,
    pub rustup_installed: bool,
    /// rustup is there but no default toolchain works: repair, not reinstall.
    pub needs_default_toolchain: bool,
    /// One line on the Rust install, whether it is fine or not.
    pub rust_note: Option<String>,
    /// Why the test program did not link.
    pub build_tools_problem: Option<String>,
    /// What to install, for this platform, when the build tools are missing.
    pub build_tools_hint: Option<String>,
    /// The test program built and linked with the Rust that was found.
    pub link_verified: bool,
    /// What was found, label and value, for the Rust row (paths, versions, toolchains).
    pub rust_details: Vec<(String, String)>,
    /// The same for the build tools row (install path, compiler version, how long the test took).
    pub tools_details: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct InstallProgress {
    pub logs: Vec<String>,
    pub progress: f32,
    pub status: InstallStatus,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InstallStatus {
    Idle,
    Downloading,
    Installing,
    Complete,
    Error(String),
}

// ── Plugin System ─────────────────────────────────────────────────────────

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PluginRegistry {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RegistryPlugin {
    pub name: String,
    pub description: String,
    pub repo_url: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(skip)]
    pub registry_url: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum PluginInstallMethod {
    BinaryDownload,
    BuiltFromSource,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct InstalledPlugin {
    pub name: String,
    pub repo_url: String,
    pub version: String,
    pub installed_at: String,
    pub install_method: PluginInstallMethod,
    pub library_path: String,
}

#[derive(Clone, Debug)]
pub enum PluginInstallPhase {
    FetchingMetadata,
    Downloading { progress: f32 },
    Building { logs: Vec<String> },
    Complete(InstalledPlugin),
    Error(String),
}

// ── Onboarding ────────────────────────────────────────────────────────────

// ── Pending Invite ────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct PendingInvite {
    pub from_username: String,
    pub from_home_server: Option<String>,
    pub message: String,
    pub notification_id: String,
}

// ── Download Manager ────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub enum DownloadKind {
    EngineVersion { version: String },
    TemplateClone { name: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum DownloadStatus {
    Downloading {
        bytes_downloaded: u64,
        total_bytes: u64,
        speed_bps: u64,
    },
    Complete,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct DownloadItem {
    pub id: String,
    pub kind: DownloadKind,
    pub status: DownloadStatus,
    pub started_at: std::time::Instant,
}

impl DownloadItem {
    pub fn label(&self) -> String {
        match &self.kind {
            DownloadKind::EngineVersion { version } => format!(
                "Engine {}",
                crate::service::installer_service::version_label(version)
            ),
            DownloadKind::TemplateClone { name } => format!("Template: {}", name),
        }
    }

    pub fn progress_fraction(&self) -> f32 {
        match &self.status {
            DownloadStatus::Downloading {
                bytes_downloaded,
                total_bytes,
                ..
            } => {
                if *total_bytes > 0 {
                    (*bytes_downloaded as f32 / *total_bytes as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            }
            _ => 0.0,
        }
    }

    pub fn downloaded_display(&self) -> String {
        match &self.status {
            DownloadStatus::Downloading {
                bytes_downloaded,
                total_bytes,
                ..
            } => format!(
                "{} / {}",
                format_bytes(*bytes_downloaded),
                format_bytes(*total_bytes)
            ),
            DownloadStatus::Complete => "Complete".to_string(),
            DownloadStatus::Failed(e) => e.clone(),
        }
    }

    pub fn speed_display(&self) -> String {
        match &self.status {
            DownloadStatus::Downloading { speed_bps, .. } => {
                if *speed_bps > 0 {
                    format!("{}/s", format_bytes(*speed_bps))
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        }
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;
    const PB: u64 = 1024 * TB;
    if bytes >= PB {
        format!("{:.1} PB", bytes as f64 / PB as f64)
    } else if bytes >= TB {
        format!("{:.1} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

// ── Version Management ────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct VersionState {
    pub installed: Vec<crate::service::installer_service::InstalledVersion>,
    pub available_releases: Vec<crate::service::installer_service::GitHubRelease>,
    pub install_state: crate::service::installer_service::VersionInstallState,
    pub fetching: bool,
    /// True while an additional page of releases is being fetched.
    pub loading_more: bool,
    /// True if any source repo still has more pages to load.
    pub has_more: bool,
    /// Currently enabled release channels.
    pub selected_channels: Vec<crate::service::installer_service::ReleaseChannel>,
    /// Per-repo pagination/loading state backing `available_releases`.
    pub channel_sources: Vec<crate::service::installer_service::ChannelSource>,
}

impl Default for VersionState {
    fn default() -> Self {
        Self {
            installed: Vec::new(),
            available_releases: Vec::new(),
            install_state: crate::service::installer_service::VersionInstallState::Idle,
            fetching: false,
            loading_more: false,
            has_more: true,
            selected_channels: crate::service::installer_service::ReleaseChannel::ALL
                .to_vec()
                .into_iter()
                .filter(|c| *c != crate::service::installer_service::ReleaseChannel::Nightly)
                .collect(),
            channel_sources: crate::service::installer_service::default_channel_sources(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct VersionRemoveRequested {
    pub version: String,
}

#[derive(Clone, Debug)]
pub struct VersionInstallRequested {
    pub version: String,
}

/// The tabs of an engine version's detail page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionTab {
    Plugins,
    Themes,
}

/// The engine install whose plugins and themes are being managed.
#[derive(Clone, Debug)]
pub struct VersionDetail {
    pub path: std::path::PathBuf,
    pub version: String,
    pub tab: VersionTab,
}

/// The pages of the setup that follows first-run onboarding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupPage {
    /// Choose an engine version to install.
    Engine,
    /// Choose plugins for the engine just installed.
    Plugins,
}

/// Setup after onboarding: install an engine, then its plugins. It exists only
/// in the session that ran onboarding.
#[derive(Clone, Debug)]
pub struct SetupFlow {
    pub page: SetupPage,
}

/// An engine removal waiting for the user to confirm it.
#[derive(Clone, Debug)]
pub struct PendingEngineRemoval {
    pub version: String,
    pub path: std::path::PathBuf,
    pub size_bytes: Option<u64>,
    /// Recent projects that would open with this engine.
    pub projects: Vec<String>,
    pub removing: bool,
    pub error: Option<String>,
}

/// A cloud project deletion waiting for the user to confirm it.
#[derive(Clone, Debug)]
pub struct PendingCloudDelete {
    pub server_id: String,
    pub project_id: String,
    pub name: String,
}
