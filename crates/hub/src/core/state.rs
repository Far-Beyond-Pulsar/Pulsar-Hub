use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use gpui::*;
use parking_lot::Mutex;

use crate::core::events::*;
use crate::core::types::*;
use crate::service::auth_service::AuthService;
use crate::service::cloud_service::CloudService;
use crate::service::dependency_service::DependencyService;
use crate::service::git_service::GitService;
use crate::service::plugin_service::PluginService;
use crate::service::project_service::ProjectService;
use crate::service::thumbnail_service::ThumbnailService;

/// Focused sub-state: navigation & UI flags
pub struct UiState {
    pub view: EntryScreenView,
    pub sidebar_nav_bounds: Arc<Mutex<HashMap<EntryScreenView, (f32, f32, f32, f32)>>>,
    pub launched: bool,
    pub show_onboarding: bool,
    pub show_dependency_setup: bool,
    pub show_git_upstream_prompt: Option<(PathBuf, String)>,
    pub auth_device_modal_shown: bool,
    pub show_add_server: bool,
    pub show_create_project: bool,
    pub show_install_modal: bool,
    pub engine_prompt: Option<crate::core::types::EnginePrompt>,
    pub pending_engine_removal: Option<crate::core::types::PendingEngineRemoval>,
    pub pending_cloud_delete: Option<crate::core::types::PendingCloudDelete>,
    pub pending_engine_install: Option<String>,
    pub release_notes_modal: Option<crate::core::types::ReleaseNotesModal>,
    /// True while the "src" engine is being compiled from a local source checkout.
    pub building_src: bool,
    /// The source build that failed, while its overlay is still open.
    pub failed_src_build: Option<crate::core::types::SrcBuildRequest>,
    /// Live cargo build progress for the source-build overlay.
    pub build_progress: Option<
        std::sync::Arc<parking_lot::Mutex<crate::service::installer_service::BuildProgress>>,
    >,
    pub show_cloud_intro_modal: bool,
    pub cloud_intro_page: usize,
    pub show_new_project_modal: bool,
    pub show_clone_git_modal: bool,
    /// The engine-then-plugins setup shown after onboarding.
    pub setup_flow: Option<crate::core::types::SetupFlow>,
    /// Home shows projects as cards with thumbnails instead of rows.
    pub projects_grid: bool,
    pub project_filter: ProjectFilter,
    /// Templates category filter; `None` shows every category.
    pub template_category: Option<String>,
}

/// Which recent projects Home lists.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ProjectFilter {
    #[default]
    All,
    Updates,
    NeedsEngine,
}

impl UiState {
    pub fn new() -> Self {
        Self {
            view: EntryScreenView::Home,
            sidebar_nav_bounds: Arc::new(Mutex::new(HashMap::new())),
            launched: false,
            show_onboarding: false,
            show_dependency_setup: false,
            show_git_upstream_prompt: None,
            auth_device_modal_shown: false,
            show_add_server: false,
            show_create_project: false,
            show_install_modal: false,
            engine_prompt: None,
            pending_engine_removal: None,
            pending_cloud_delete: None,
            pending_engine_install: None,
            release_notes_modal: None,
            building_src: false,
            failed_src_build: None,
            build_progress: None,
            show_cloud_intro_modal: false,
            cloud_intro_page: 0,
            show_new_project_modal: false,
            show_clone_git_modal: false,
            setup_flow: None,
            projects_grid: false,
            project_filter: ProjectFilter::default(),
            template_category: None,
        }
    }
}

/// Focused sub-state: all input entities
pub struct InputEntities {
    pub git_repo_url: Entity<ui::input::InputState>,
    pub git_upstream_url: Entity<ui::input::InputState>,
    pub new_project_name: Entity<ui::input::InputState>,
    pub add_server_alias: Entity<ui::input::InputState>,
    pub add_server_url: Entity<ui::input::InputState>,
    pub add_server_email: Entity<ui::input::InputState>,
    pub add_server_password: Entity<ui::input::InputState>,
    pub create_project_name: Entity<ui::input::InputState>,
    pub create_project_description: Entity<ui::input::InputState>,
    pub project_search: Entity<ui::input::InputState>,
}

impl InputEntities {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            git_repo_url: cx.new(|cx| {
                ui::input::InputState::new(window, cx)
                    .placeholder("https://github.com/user/repo.git")
            }),
            git_upstream_url: cx.new(|cx| {
                ui::input::InputState::new(window, cx)
                    .placeholder("https://github.com/your-username/your-repo.git")
            }),
            new_project_name: cx
                .new(|cx| ui::input::InputState::new(window, cx).placeholder("my_awesome_game")),
            add_server_alias: cx
                .new(|cx| ui::input::InputState::new(window, cx).placeholder("My Studio Server")),
            add_server_url: cx.new(|cx| {
                ui::input::InputState::new(window, cx).placeholder("https://studio.example.com")
            }),
            add_server_email: cx
                .new(|cx| ui::input::InputState::new(window, cx).placeholder("email@example.com")),
            add_server_password: cx
                .new(|cx| {
                    ui::input::InputState::new(window, cx)
                        .placeholder("password")
                        .masked(true)
                }),
            create_project_name: cx
                .new(|cx| ui::input::InputState::new(window, cx).placeholder("My Awesome Game")),
            create_project_description: cx.new(|cx| {
                ui::input::InputState::new(window, cx).placeholder("Optional project description")
            }),
            project_search: cx.new(|cx| {
                ui::input::InputState::new(window, cx).placeholder("Search projects\u{2026}")
            }),
        }
    }

    pub fn subscribe_all(&self, screen: WeakEntity<crate::screen::EntryScreen>, cx: &mut App) {
        use ui::input::InputEvent;
        let s1 = screen.clone();
        cx.subscribe(
            &self.git_repo_url,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| {
                if let InputEvent::Change = ev {
                    let _ = s1.update(cx, |this, cx| {
                        this.state.input.git_repo_url_text =
                            this.inputs().git_repo_url.read(cx).text().to_string();
                        cx.notify();
                    });
                }
            },
        )
        .detach();
        let s2 = screen.clone();
        cx.subscribe(
            &self.git_upstream_url,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| match ev {
                InputEvent::Change => {
                    let _ = s2.update(cx, |this, cx| {
                        this.state.input.git_upstream_url_text =
                            this.inputs().git_upstream_url.read(cx).text().to_string();
                        cx.notify();
                    });
                }
                InputEvent::PressEnter { .. } => {
                    let _ = s2.update(cx, |this, cx| {
                        this.state.ui.show_git_upstream_prompt.take();
                        cx.notify();
                    });
                }
                _ => {}
            },
        )
        .detach();
        let s3 = screen.clone();
        cx.subscribe(
            &self.new_project_name,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| {
                if let InputEvent::Change = ev {
                    let _ = s3.update(cx, |this, cx| {
                        this.state.input.new_project_name_text =
                            this.inputs().new_project_name.read(cx).text().to_string();
                        this.state.input.new_project_error = None;
                        cx.notify();
                    });
                }
            },
        )
        .detach();
        let s4 = screen.clone();
        cx.subscribe(
            &self.add_server_alias,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| {
                if let InputEvent::Change = ev {
                    let _ = s4.update(cx, |this, cx| {
                        this.state.input.add_server_alias_text =
                            this.inputs().add_server_alias.read(cx).text().to_string();
                        cx.notify();
                    });
                }
            },
        )
        .detach();
        let s5 = screen.clone();
        cx.subscribe(
            &self.add_server_url,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| {
                if let InputEvent::Change = ev {
                    let _ = s5.update(cx, |this, cx| {
                        this.state.input.add_server_url_text =
                            this.inputs().add_server_url.read(cx).text().to_string();
                        cx.notify();
                    });
                }
            },
        )
        .detach();
        let s6 = screen.clone();
        cx.subscribe(
            &self.add_server_email,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| {
                if let InputEvent::Change = ev {
                    let _ = s6.update(cx, |this, cx| {
                        this.state.input.add_server_email_text =
                            this.inputs().add_server_email.read(cx).text().to_string();
                        cx.notify();
                    });
                }
            },
        )
        .detach();
        let s7 = screen.clone();
        cx.subscribe(
            &self.add_server_password,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| {
                if let InputEvent::Change = ev {
                    let _ = s7.update(cx, |this, cx| {
                        this.state.input.add_server_password_text = this
                            .inputs()
                            .add_server_password
                            .read(cx)
                            .text()
                            .to_string();
                        cx.notify();
                    });
                }
            },
        )
        .detach();
        let s8 = screen.clone();
        cx.subscribe(
            &self.create_project_name,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| {
                if let InputEvent::Change = ev {
                    let _ = s8.update(cx, |this, cx| {
                        this.state.input.create_project_name_text = this
                            .inputs()
                            .create_project_name
                            .read(cx)
                            .text()
                            .to_string();
                        cx.notify();
                    });
                }
            },
        )
        .detach();
        let s9 = screen.clone();
        cx.subscribe(
            &self.create_project_description,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| {
                if let InputEvent::Change = ev {
                    let _ = s9.update(cx, |this, cx| {
                        this.state.input.create_project_description_text = this
                            .inputs()
                            .create_project_description
                            .read(cx)
                            .text()
                            .to_string();
                        cx.notify();
                    });
                }
            },
        )
        .detach();
        let s11 = screen.clone();
        cx.subscribe(
            &self.project_search,
            move |_: Entity<ui::input::InputState>, ev: &InputEvent, cx: &mut App| {
                if let InputEvent::Change = ev {
                    let _ = s11.update(cx, |this, cx| {
                        this.state.input.project_search_query =
                            this.inputs().project_search.read(cx).text().to_string();
                        cx.notify();
                    });
                }
            },
        )
        .detach();
    }
}

/// Aggregate input string values (mirrors text in InputState entities)
pub struct InputValues {
    pub git_repo_url_text: String,
    pub git_upstream_url_text: String,
    pub new_project_name_text: String,
    pub new_project_path: Option<PathBuf>,
    pub new_project_error: Option<String>,
    pub creating_project: bool,
    pub add_server_alias_text: String,
    pub add_server_url_text: String,
    pub add_server_email_text: String,
    pub add_server_password_text: String,
    pub create_project_name_text: String,
    pub create_project_description_text: String,
    pub project_search_query: String,
}

impl InputValues {
    pub fn new() -> Self {
        Self {
            git_repo_url_text: String::new(),
            git_upstream_url_text: String::new(),
            new_project_name_text: String::new(),
            new_project_path: None,
            new_project_error: None,
            creating_project: false,
            add_server_alias_text: String::new(),
            add_server_url_text: String::new(),
            add_server_email_text: String::new(),
            add_server_password_text: String::new(),
            create_project_name_text: String::new(),
            create_project_description_text: String::new(),
            project_search_query: String::new(),
        }
    }
}

/// Disk-usage scan results backing the Storage page.
pub struct StorageState {
    pub loading: bool,
    pub rows: Vec<crate::service::storage_service::ProjectDiskStats>,
}

/// Auth-specific state
pub struct AuthState {
    pub loading: bool,
    pub message: Option<String>,
    pub device_code: Option<String>,
    pub device_verification_url: Option<String>,
    pub profile_dropdown: gpui::Entity<ui_shell::ProfileDropdown>,
    pub onboarding_avatar: Option<Arc<RenderImage>>,
    pub onboarding_avatar_url: Option<String>,
}

impl AuthState {
    pub fn new(cx: &mut App) -> Self {
        Self {
            loading: false,
            message: None,
            device_code: None,
            device_verification_url: None,
            profile_dropdown: cx.new(|cx| {
                ui_shell::ProfileDropdown::with_menu_items(
                    ui_shell::editor_tools::account_menu_entries,
                    cx,
                )
            }),
            onboarding_avatar: None,
            onboarding_avatar_url: None,
        }
    }
}

/// Top-level application state (replaces the 50+ field EntryScreen)
pub struct AppState {
    pub logo: Option<Arc<RenderImage>>,
    pub recent_projects: crate::service::project_service::RecentProjectsList,
    pub home_slides: Vec<crate::service::home_feed::HomeSlide>,
    pub home_slide_index: usize,
    pub home_feed_loading: bool,
    pub recent_projects_path: PathBuf,
    pub templates: Vec<Template>,

    pub ui: UiState,
    pub input: InputValues,
    pub clone_progress: Option<SharedCloneProgress>,
    pub clone_error: Option<String>,

    pub git_fetch_statuses: Arc<Mutex<HashMap<String, GitFetchStatus>>>,
    /// Per-template local-cache status, keyed by template repo URL.
    pub template_cache_statuses: Arc<Mutex<HashMap<String, GitFetchStatus>>>,
    pub(crate) git_repository_generations: HashMap<PathBuf, u64>,
    pub is_fetching_updates: bool,
    pub(crate) git_auto_fetch_task: Option<Task<()>>,
    pub(crate) git_fetch_task: Option<Task<()>>,

    pub cloud_servers: Vec<CloudServer>,
    pub selected_cloud_server: Option<usize>,
    pub cloud_servers_path: PathBuf,
    pub add_server_logging_in: bool,
    pub add_server_error: Option<String>,
    /// The last cloud action that failed, shown on the Cloud Projects page.
    pub cloud_error: Option<String>,
    /// Ids of cloud projects with a request in flight.
    pub cloud_busy: std::collections::HashSet<String>,
    pub creating_cloud_project: bool,

    pub auth: AuthState,
    pub theme_picker: gpui::Entity<ui_shell::ThemePicker>,
    pub friends_screen: gpui::Entity<ui_friends::FriendsScreen>,
    pub pending_invite: Option<PendingInvite>,

    pub plugin_registries: Vec<PluginRegistry>,
    pub registry_plugins: Vec<RegistryPlugin>,
    pub registry_refresh_in_progress: bool,
    pub installed_plugins: Vec<InstalledPlugin>,
    /// The engine version whose detail page is open (plugins per version,
    /// themes shared by all).
    pub version_detail: Option<crate::core::types::VersionDetail>,
    pub theme_registries: Vec<PluginRegistry>,
    pub registry_themes: Vec<crate::service::theme_service::RegistryTheme>,
    pub theme_refresh_in_progress: bool,
    pub installed_themes: Vec<pulsar_install_layout::ThemeRecord>,
    /// The last theme install or removal's failure, if it failed.
    pub theme_error: Option<String>,
    pub plugin_install_phase: Option<PluginInstallPhase>,
    /// The engine install plugins are installed into and listed from (plugins
    /// belong to one install; see `pulsar_install_layout`).
    pub plugin_target: Option<PathBuf>,
    pub registries_path: PathBuf,

    pub dependency_status: Option<DependencyStatus>,
    /// A dependency check is running (it builds a test program).
    pub dependency_checking: bool,
    /// When the build tools dialog's confetti started, while it is playing.
    pub confetti_started: Option<std::time::Instant>,
    /// Confetti already played since the dialog opened.
    pub confetti_played: bool,
    pub install_progress: Option<InstallProgress>,

    pub project_thumbnails: HashMap<String, Option<Arc<RenderImage>>>,
    pub project_thumbnail_inflight: usize,
    pub project_thumbnail_queue: VecDeque<String>,
    pub template_thumbnails: HashMap<String, Option<Arc<RenderImage>>>,
    pub template_thumbnail_inflight: usize,
    pub template_thumbnail_queue: VecDeque<Template>,

    pub versions: crate::core::types::VersionState,
    /// Measures installed engines in the background; dropping it cancels.
    pub(crate) engine_size_task: Option<Task<()>>,
    /// Per-project disk usage for the Storage page.
    pub storage: StorageState,
    pub download_manager_view: Entity<crate::screen::views::download_manager::DownloadManagerView>,
    /// Local engine source checkout used for the special `src` engine version.
    pub src_engine_path: Option<PathBuf>,
    /// Config file path that persists `src_engine_path`.
    pub src_engine_config_path: PathBuf,
}

impl AppState {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        let recent_projects_path = directories::ProjectDirs::from("com", "Pulsar", "Pulsar_Engine")
            .map(|d| d.data_dir().join("recent_projects.json"))
            .unwrap_or_else(|| PathBuf::from("recent_projects.json"));
        let recent_projects =
            crate::service::project_service::RecentProjectsList::load(&recent_projects_path);
        let templates = get_default_templates();

        let cloud_servers_path = directories::ProjectDirs::from("com", "Pulsar", "Pulsar_Engine")
            .map(|d| d.data_dir().join("cloud_servers.json"))
            .unwrap_or_else(|| PathBuf::from("cloud_servers.json"));
        let cloud_servers = crate::service::credential_store::load_cloud_servers(
            &cloud_servers_path,
            &crate::service::credential_store::Keychain,
        );

        let appdata = directories::ProjectDirs::from("com", "Pulsar", "Pulsar_Engine")
            .map(|d| d.data_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let registries_path = appdata.join("registries");
        let src_engine_config_path = appdata.join("src_engine.txt");
        let src_engine_path: Option<PathBuf> = std::fs::read_to_string(&src_engine_config_path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let installed_versions = crate::service::installer_service::installed_versions_with_src(
            src_engine_path.as_deref(),
        );
        // Newest install first: the default home of new plugins.
        let plugin_target = installed_versions
            .first()
            .map(|version| version.metadata.install_path.clone());
        let installed_plugins = plugin_target
            .as_deref()
            .map(|root| {
                crate::service::plugin_service::installed_plugins_of(
                    &pulsar_install_layout::InstallLayout::new(root),
                )
            })
            .unwrap_or_default();
        let plugin_registries: Vec<PluginRegistry> =
            std::fs::read_to_string(appdata.join("plugin_registries.json"))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| {
                    vec![PluginRegistry {
                        name: "Official Pulsar Plugins".to_string(),
                        url: "https://github.com/Far-Beyond-Pulsar/Plugins".to_string(),
                    }]
                });

        let logo = {
            let bytes: &[u8] = include_bytes!("../../../../assets/images/logo_sqrkl.png");
            image::load_from_memory(bytes).ok().map(|i| {
                let rgba = i.into_rgba8();
                let frame = image::Frame::new(rgba);
                Arc::new(RenderImage::new(smallvec::smallvec![frame]))
            })
        };

        Self {
            logo,
            recent_projects,
            home_slides: Vec::new(),
            home_slide_index: 0,
            home_feed_loading: true,
            recent_projects_path,
            templates,
            ui: UiState::new(),
            input: InputValues::new(),
            clone_progress: None,
            clone_error: None,
            git_fetch_statuses: Arc::new(Mutex::new(HashMap::new())),
            template_cache_statuses: Arc::new(Mutex::new(HashMap::new())),
            git_repository_generations: HashMap::new(),
            is_fetching_updates: false,
            git_auto_fetch_task: None,
            git_fetch_task: None,
            cloud_servers,
            selected_cloud_server: None,
            cloud_servers_path,
            add_server_logging_in: false,
            add_server_error: None,
            cloud_error: None,
            cloud_busy: Default::default(),
            creating_cloud_project: false,
            auth: AuthState::new(cx),
            theme_picker: cx.new(|cx| ui_shell::ThemePicker::new(window, cx)),
            friends_screen: cx.new(|cx| ui_friends::FriendsScreen::new_without_invite(window, cx)),
            pending_invite: None,
            plugin_registries,
            registry_plugins: Vec::new(),
            registry_refresh_in_progress: false,
            installed_plugins,
            version_detail: None,
            theme_registries: crate::service::theme_service::ThemeService::default_registries(),
            registry_themes: Vec::new(),
            theme_refresh_in_progress: false,
            installed_themes: crate::service::theme_service::ThemeService::installed(
                &pulsar_install_layout::ThemeLayout::shared(),
            ),
            theme_error: None,
            plugin_install_phase: None,
            plugin_target,
            registries_path,
            dependency_status: None,
            dependency_checking: false,
            confetti_started: None,
            confetti_played: false,
            install_progress: None,
            project_thumbnails: HashMap::new(),
            project_thumbnail_inflight: 0,
            project_thumbnail_queue: VecDeque::new(),
            template_thumbnails: HashMap::new(),
            template_thumbnail_inflight: 0,
            template_thumbnail_queue: VecDeque::new(),
            engine_size_task: None,
            versions: crate::core::types::VersionState {
                installed: installed_versions,
                ..Default::default()
            },
            download_manager_view: cx
                .new(|cx| crate::screen::views::download_manager::DownloadManagerView::new(cx)),
            storage: StorageState {
                loading: false,
                rows: Vec::new(),
            },
            src_engine_path,
            src_engine_config_path,
        }
    }
}
