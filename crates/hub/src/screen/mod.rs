pub mod views;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use gpui::*;
use parking_lot::Mutex;
use ui::ContextModal;

use crate::core::events::*;
use crate::core::state::*;
use crate::core::types::*;
use crate::service::auth_service::AuthService;
use crate::service::cloud_service::{normalize_url, CloudService};
use crate::service::credential_store::{self, Keychain, SecretStore as _};
use crate::service::dependency_service::DependencyService;
use crate::service::git_service::GitService;
use crate::service::plugin_service::PluginService;
use crate::service::project_service::ProjectService;
use crate::service::template_cache_service::TemplateCacheService;
use crate::service::thumbnail_service::ThumbnailService;
use ui_shell::ProfileDropdownEvent;

fn git_fetch_status(
    result: Result<ui_git_manager::AutoFetchOutcome, git2::Error>,
) -> Option<GitFetchStatus> {
    match result {
        Ok(ui_git_manager::AutoFetchOutcome::Busy) => None,
        Ok(ui_git_manager::AutoFetchOutcome::Fetched(snapshot))
            if snapshot.upstream_oid.is_none() =>
        {
            Some(GitFetchStatus::NotStarted)
        }
        Ok(ui_git_manager::AutoFetchOutcome::Fetched(snapshot)) if snapshot.behind == 0 => {
            Some(GitFetchStatus::UpToDate)
        }
        Ok(ui_git_manager::AutoFetchOutcome::Fetched(snapshot)) => {
            Some(GitFetchStatus::UpdatesAvailable(snapshot.behind))
        }
        Err(error) => Some(GitFetchStatus::Error(error.to_string())),
    }
}

fn current_git_status_generation(
    generations: &HashMap<PathBuf, u64>,
    repository_key: &Path,
) -> u64 {
    generations.get(repository_key).copied().unwrap_or_default()
}

fn next_git_status_generation(
    generations: &mut HashMap<PathBuf, u64>,
    repository_key: &Path,
) -> u64 {
    let generation = current_git_status_generation(generations, repository_key).wrapping_add(1);
    generations.insert(repository_key.to_path_buf(), generation);
    generation
}

fn apply_git_status_if_current(
    statuses: &mut HashMap<String, GitFetchStatus>,
    generations: &HashMap<PathBuf, u64>,
    status_key: String,
    repository_key: &Path,
    expected_generation: u64,
    status: Option<GitFetchStatus>,
) -> bool {
    let Some(status) = status else {
        return false;
    };
    if current_git_status_generation(generations, repository_key) != expected_generation {
        return false;
    }

    statuses.insert(status_key, status);
    true
}

fn git_fetch_paths(
    projects: &[crate::service::project_service::RecentProject],
) -> Vec<(String, PathBuf)> {
    projects
        .iter()
        .map(|project| (project.path.clone(), PathBuf::from(&project.path)))
        .collect()
}

/// Flags a template's cache as busy; returns false if it already is.
fn mark_template_cache_busy(
    statuses: &Arc<Mutex<HashMap<String, GitFetchStatus>>>,
    repo_url: &str,
) -> bool {
    let mut statuses = statuses.lock();
    if matches!(statuses.get(repo_url), Some(GitFetchStatus::Fetching)) {
        return false;
    }
    statuses.insert(repo_url.to_string(), GitFetchStatus::Fetching);
    true
}

pub struct EntryScreen {
    pub state: AppState,
    pub inputs: InputEntities,
    /// The engine releases offered for install.
    pub(crate) release_list: gpui::Entity<crate::screen::views::release_list::ReleaseListView>,
    /// The plugin registry's list and the theme registry's: one component,
    /// virtualized, searchable (`component::registry_list`).
    pub(crate) plugin_list: gpui::Entity<
        ui::list::List<crate::component::registry_list::RegistryListDelegate>,
    >,
    pub(crate) theme_list: gpui::Entity<
        ui::list::List<crate::component::registry_list::RegistryListDelegate>,
    >,
    /// Channel-selection dropdown content (multi-select checkboxes).
    pub(crate) channel_menu:
        Option<gpui::Entity<crate::screen::views::channel_menu::ChannelMenuView>>,
}

impl EntryScreen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut state = AppState::new(window, cx);
        let inputs = InputEntities::new(window, cx);
        let self_entity = cx.entity().clone();
        let downloads = state.download_manager_view.clone();
        cx.subscribe(
            &downloads,
            |this, _, event: &crate::screen::views::download_manager::RetrySrcBuild, cx| {
                this.start_src_build(event.src.clone(), event.open.clone(), cx);
            },
        )
        .detach();
        let release_list = cx.new(|cx| {
            crate::screen::views::release_list::ReleaseListView::new(&self_entity, downloads, cx)
        });
        let registry_list = |kind, window: &mut Window, cx: &mut Context<Self>| {
            let screen = self_entity.downgrade();
            cx.new(|cx| {
                let delegate =
                    crate::component::registry_list::RegistryListDelegate::new(screen, kind);
                ui::list::List::new(delegate, window, cx)
            })
        };
        let plugin_list = registry_list(
            crate::component::registry_list::RegistryKind::Plugins,
            window,
            cx,
        );
        let theme_list = registry_list(
            crate::component::registry_list::RegistryKind::Themes,
            window,
            cx,
        );
        let channel_menu = Some(cx.new(|cx| {
            crate::screen::views::channel_menu::ChannelMenuView::new(self_entity.downgrade(), cx)
        }));

        // Git settings is an account-menu entry the git tool registers itself
        // (`ui_git_manager`); the dropdown lists it through `ui_shell`.



        for proj in &state.recent_projects.projects {
            state.project_thumbnail_queue.push_back(proj.path.clone());
        }
        for tmpl in &state.templates {
            state.template_thumbnail_queue.push_back(tmpl.clone());
        }

        let oobe_marker = directories::ProjectDirs::from("com", "Pulsar", "Pulsar_Engine")
            .map(|d| d.data_dir().join("oobe_complete"));
        let is_fresh = oobe_marker.as_ref().map(|p| !p.exists()).unwrap_or(true);
        let force_oobe = crate::FORCE_OOBE.swap(false, Ordering::Relaxed);
        if is_fresh || force_oobe {
            state.ui.show_onboarding = true;
            if let Some(ref path) = oobe_marker {
                let _ = std::fs::create_dir_all(path.parent().unwrap());
                let _ = std::fs::write(path, "1");
            }
        }

        inputs.subscribe_all(self_entity.downgrade(), cx);

        let profile_dropdown = state.auth.profile_dropdown.clone();
        cx.subscribe(
            &profile_dropdown,
            |this, _, event: &ProfileDropdownEvent, cx| {
                if matches!(event, ProfileDropdownEvent::SignInRequested) {
                    this.begin_github_sign_in(cx);
                }
                cx.notify();
            },
        )
        .detach();

        let mut this = Self {
            state,
            inputs,
            release_list,
            plugin_list,
            theme_list,
            channel_menu,
        };
        this.state.git_auto_fetch_task = Some(Self::start_git_auto_fetch_task(cx));
        this.load_thumbnails(cx);
        this.load_home_feed(cx);
        this.measure_engine_sizes(cx);
        this
    }

    pub fn inputs(&self) -> &InputEntities {
        &self.inputs
    }

    fn load_home_feed(&mut self, cx: &mut Context<EntryScreen>) {
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            use crate::service::home_feed;
            let feed = smol::unblock(home_feed::load_home_feed_blocking).await;
            let _ = weak.update(cx, |screen, cx| {
                screen.state.home_slides = feed.slides;
                screen.state.home_slide_index = 0;
                screen.state.home_feed_loading = false;
                cx.notify();
            });
            // The slides are up; fetch their covers side by side and show each
            // one as it arrives.
            for (index, url) in feed.image_urls.into_iter().enumerate() {
                if url.is_empty() {
                    continue;
                }
                let weak = weak.clone();
                cx.spawn(async move |cx| {
                    let image = smol::unblock(move || home_feed::load_cover_blocking(&url)).await;
                    let _ = weak.update(cx, |screen, cx| {
                        if let Some(slide) = screen.state.home_slides.get_mut(index) {
                            slide.image = image;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        })
        .detach();
    }

    /// Check Rust and the build tools in the background: the check runs
    /// `rustc` and links a test program, which the UI thread must not wait for.
    pub(crate) fn check_dependencies_async(&mut self, cx: &mut Context<Self>) {
        if self.state.dependency_checking {
            return;
        }
        self.state.dependency_checking = true;
        cx.notify();
        cx.spawn(async move |entity, cx| {
            let status = cx
                .background_executor()
                .spawn(async { DependencyService::check() })
                .await;
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    let all_ready = status.rust_installed && status.build_tools_installed;
                    this.state.dependency_status = Some(status);
                    this.state.dependency_checking = false;
                    // Everything is there, found or just installed: celebrate once
                    // per time the dialog is open.
                    if all_ready
                        && this.state.ui.show_dependency_setup
                        && !this.state.confetti_played
                    {
                        this.play_confetti(cx);
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// Open the build tools dialog and check.
    pub(crate) fn open_dependency_dialog(&mut self, cx: &mut Context<Self>) {
        self.state.ui.show_dependency_setup = true;
        self.state.install_progress = None;
        self.state.confetti_played = false;
        self.state.confetti_started = None;
        self.check_dependencies_async(cx);
        cx.notify();
    }

    /// Play the confetti: redraw every frame for its duration.
    pub(crate) fn play_confetti(&mut self, cx: &mut Context<Self>) {
        self.state.confetti_played = true;
        self.state.confetti_started = Some(std::time::Instant::now());
        cx.notify();
        cx.spawn(async move |entity, cx| {
            let duration = std::time::Duration::from_secs_f32(
                crate::screen::views::confetti::DURATION_SECS,
            );
            let started = std::time::Instant::now();
            while started.elapsed() < duration {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
                let alive = cx.update(|cx| entity.update(cx, |_, cx| cx.notify()).is_ok());
                if !alive {
                    return;
                }
            }
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    this.state.confetti_started = None;
                    cx.notify();
                })
            });
        })
        .detach();
    }

    fn start_git_auto_fetch_task(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let settings_watcher = ui_git_manager::AutoFetchSettingsWatcher::new();

            loop {
                let scheduled_settings = ui_git_manager::read_auto_fetch_settings();
                if settings_watcher
                    .wait(
                        cx.background_executor()
                            .timer(std::time::Duration::from_secs(
                                scheduled_settings.interval_minutes * 60,
                            )),
                    )
                    .await
                    == ui_git_manager::AutoFetchWaitOutcome::SettingsChanged
                {
                    continue;
                }

                if this.upgrade().is_none() {
                    break;
                }

                let current_settings = ui_git_manager::read_auto_fetch_settings();
                if current_settings != scheduled_settings || !current_settings.enabled {
                    continue;
                }

                if this
                    .update(cx, |screen, cx| screen.start_git_fetch_all(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    pub(crate) fn start_git_fetch_all(&mut self, cx: &mut Context<Self>) {
        if self.state.is_fetching_updates {
            return;
        }

        let paths = git_fetch_paths(&self.state.recent_projects.projects);

        if paths.is_empty() {
            return;
        }

        self.state.is_fetching_updates = true;
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            for (status_key, path) in paths {
                if this.upgrade().is_none() {
                    return;
                }

                let discovery_path = path.clone();
                let repository_key = match cx
                    .background_executor()
                    .spawn(
                        async move { ui_git_manager::canonical_repository_path(&discovery_path) },
                    )
                    .await
                {
                    Ok(repository_key) => repository_key,
                    Err(error) if error.code() == git2::ErrorCode::NotFound => {
                        if this
                            .update(cx, |screen, cx| {
                                if screen
                                    .state
                                    .git_fetch_statuses
                                    .lock()
                                    .remove(&status_key)
                                    .is_some()
                                {
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    Err(error) => {
                        if this
                            .update(cx, |screen, cx| {
                                screen
                                    .state
                                    .git_fetch_statuses
                                    .lock()
                                    .insert(status_key, GitFetchStatus::Error(error.to_string()));
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                };
                let expected_generation = match this.update(cx, |screen, _| {
                    current_git_status_generation(
                        &screen.state.git_repository_generations,
                        &repository_key,
                    )
                }) {
                    Ok(generation) => generation,
                    Err(_) => return,
                };
                let result = cx
                    .background_executor()
                    .spawn(async move { ui_git_manager::fetch_tracking_snapshot(&path) })
                    .await;
                let status = git_fetch_status(result);

                if this
                    .update(cx, |screen, cx| {
                        let updated = apply_git_status_if_current(
                            &mut screen.state.git_fetch_statuses.lock(),
                            &screen.state.git_repository_generations,
                            status_key,
                            &repository_key,
                            expected_generation,
                            status,
                        );
                        if updated {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }

            let _ = this.update(cx, |screen, cx| {
                screen.state.is_fetching_updates = false;
                cx.notify();
            });
        });
        self.state.git_fetch_task = Some(task);
    }

    pub(crate) fn pull_project_updates(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let status_key = path.to_string_lossy().to_string();
        let repository_key = match ui_git_manager::canonical_repository_path(&path) {
            Ok(repository_key) => repository_key,
            Err(error) if error.code() == git2::ErrorCode::NotFound => {
                self.state.git_fetch_statuses.lock().remove(&status_key);
                cx.notify();
                return;
            }
            Err(error) => {
                self.state
                    .git_fetch_statuses
                    .lock()
                    .insert(status_key, GitFetchStatus::Error(error.to_string()));
                cx.notify();
                return;
            }
        };
        let generation =
            next_git_status_generation(&mut self.state.git_repository_generations, &repository_key);
        self.state
            .git_fetch_statuses
            .lock()
            .insert(status_key.clone(), GitFetchStatus::Fetching);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async move {
                    match ui_git_manager::pull_from_remote(&path, None) {
                        Ok(()) => GitFetchStatus::UpToDate,
                        Err(error) => GitFetchStatus::Error(error.to_string()),
                    }
                })
                .await;

            let _ = this.update(cx, |screen, cx| {
                let updated = apply_git_status_if_current(
                    &mut screen.state.git_fetch_statuses.lock(),
                    &screen.state.git_repository_generations,
                    status_key,
                    &repository_key,
                    generation,
                    Some(status),
                );
                if updated {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_folder_dialog(&self, cx: &mut Context<Self>) {
        let recent_projects_path = self.state.recent_projects_path.clone();
        cx.spawn(async move |entity, cx| {
            if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
                let path = folder.path().to_path_buf();
                if !ProjectService::validate_project(&path) {
                    return;
                }
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let path_str = path.to_string_lossy().to_string();
                let is_git = ProjectService::is_git_repo(&path);
                let project = crate::service::project_service::RecentProject {
                    name,
                    path: path_str,
                    last_opened: Some(chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()),
                    is_git,
                };
                let _ = cx.update(|cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.state.recent_projects.add_or_update(project);
                        this.state.recent_projects.save(&recent_projects_path);
                        cx.emit(ProjectSelected { path });
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn clone_git_repo(&mut self, url: Option<String>, cx: &mut Context<Self>) {
        let repo_url = url.unwrap_or_else(|| self.state.input.git_repo_url_text.clone());
        if repo_url.is_empty() {
            return;
        }
        let recent_projects_path = self.state.recent_projects_path.clone();
        self.state.clone_error = None;
        cx.spawn(async move |entity, cx| {
            if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
                let parent = folder.path().to_path_buf();
                let target = parent.join(
                    repo_url
                        .trim_end_matches(".git")
                        .split('/')
                        .last()
                        .unwrap_or("repo"),
                );
                if target.exists() {
                    let err = format!("Directory already exists: {}", target.display());
                    let _ = cx.update(|cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.state.clone_error = Some(err);
                            cx.notify();
                        });
                    });
                    return;
                }
                let progress = Arc::new(Mutex::new(CloneProgress {
                    current: 0,
                    total: 0,
                    message: "Starting clone...".to_string(),
                    completed: false,
                    error: None,
                    cancelled: false,
                }));
                let p = progress.clone();
                let url = repo_url.clone();
                let t = target.clone();
                let _ = cx
                    .background_executor()
                    .spawn(async move { GitService::clone_repository(url, t, p) })
                    .await;
                let has_error = progress.lock().error.is_some();
                if has_error {
                    let err = progress.lock().error.clone().unwrap_or_default();
                    let _ = cx.update(|cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.state.clone_progress = None;
                            this.state.clone_error = Some(err.clone());
                            this.state.download_manager_view.update(cx, |view, cx| {
                                for item in &mut view.items {
                                    if matches!(item.kind, DownloadKind::TemplateClone { .. })
                                        && matches!(item.status, DownloadStatus::Downloading { .. })
                                    {
                                        item.status = DownloadStatus::Failed(err.clone());
                                    }
                                }
                                cx.notify();
                            });
                            cx.notify();
                        });
                    });
                    return;
                }
                let show_upstream =
                    ProjectService::is_git_repo(&target) && !GitService::has_origin_remote(&target);
                let _ = cx.update(|cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.state.clone_progress = None;
                        this.state.clone_error = None;
                        this.state.input.new_project_path = Some(target.clone());
                        this.state.download_manager_view.update(cx, |view, cx| {
                            for item in &mut view.items {
                                if matches!(item.kind, DownloadKind::TemplateClone { .. })
                                    && matches!(item.status, DownloadStatus::Downloading { .. })
                                {
                                    item.status = DownloadStatus::Complete;
                                }
                            }
                            cx.notify();
                        });
                        if show_upstream {
                            let n = target
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            this.state.ui.show_git_upstream_prompt = Some((target.clone(), n));
                        } else {
                            let ps = target.to_string_lossy().to_string();
                            let n = target
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            this.state.recent_projects.add_or_update(
                                crate::service::project_service::RecentProject {
                                    name: n,
                                    path: ps,
                                    last_opened: Some(
                                        chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
                                    ),
                                    is_git: true,
                                },
                            );
                            this.state.recent_projects.save(&recent_projects_path);
                            cx.emit(ProjectSelected { path: target });
                        }
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn clone_template(&mut self, template: Template, cx: &mut Context<Self>) {
        // Cached templates are instantiated locally without touching the
        // network (issue #375).
        if TemplateCacheService::is_cached(&template.repo_url) {
            self.create_project_from_template_cache(template, cx);
            return;
        }
        let dl_id = format!("template-{}", template.name);
        self.state.download_manager_view.update(cx, |view, cx| {
            view.add_item(DownloadItem {
                id: dl_id,
                kind: DownloadKind::TemplateClone {
                    name: template.name.clone(),
                },
                status: DownloadStatus::Downloading {
                    bytes_downloaded: 0,
                    total_bytes: 0,
                    speed_bps: 0,
                },
                started_at: std::time::Instant::now(),
            });
            cx.notify();
        });
        cx.notify();
        self.clone_git_repo(Some(template.repo_url), cx);
    }

    /// Create a project by copying an already-cached template — no download.
    fn create_project_from_template_cache(&mut self, template: Template, cx: &mut Context<Self>) {
        let recent_projects_path = self.state.recent_projects_path.clone();
        let url = template.repo_url.clone();
        let progress = Arc::new(Mutex::new(CloneProgress {
            current: 0,
            total: 0,
            message: "Copying template from local cache...".to_string(),
            completed: false,
            error: None,
            cancelled: false,
        }));
        self.state.clone_progress = Some(progress.clone());
        cx.notify();

        cx.spawn(async move |entity, cx| {
            let mut error: Option<String> = None;
            let mut target: Option<PathBuf> = None;
            if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
                let parent = folder.path().to_path_buf();
                let name = url
                    .trim_end_matches(".git")
                    .split('/')
                    .last()
                    .unwrap_or("repo")
                    .to_string();
                let t = parent.join(name);
                if t.exists() {
                    error = Some(format!("Directory already exists: {}", t.display()));
                } else {
                    let entry = TemplateCacheService::entry_dir(&url);
                    let u = url.clone();
                    let tt = t.clone();
                    let p = progress.clone();
                    p.lock().message = format!(
                        "Copying template from local cache to {}...",
                        tt.display()
                    );                    match cx
                        .background_executor()
                        .spawn(async move { TemplateCacheService::instantiate_project(&entry, &tt, &u) })
                        .await
                    {
                        Ok(()) => target = Some(t),
                        Err(e) => error = Some(format!("Failed to copy template: {}", e)),
                    }
                }
            }
            let _ = cx.update(|cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.state.clone_progress = None;
                    match (target, error) {
                        (Some(t), _) => {
                            let n = t
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            // The template remote was renamed away from
                            // `origin`, so offer the upstream prompt for the
                            // user's own fork.
                            this.state.ui.show_git_upstream_prompt = Some((t.clone(), n));
                            cx.notify();
                        }
                        (None, Some(err)) => {
                            this.state.template_cache_statuses
                                .lock()
                                .insert(url.clone(), GitFetchStatus::Error(err.clone()));
                            this.state.clone_error = Some(err);
                            cx.notify();
                        }
                        (None, None) => {}
                    }
                });
            });
        })
        .detach();
    }

    /// Save a template into the local cache for offline/fast reuse (#375).
    pub(crate) fn download_template_to_cache(
        &mut self,
        template: Template,
        cx: &mut Context<Self>,
    ) {
        let url = template.repo_url.clone();
        if TemplateCacheService::is_cached(&url) {
            return;
        }
        if !mark_template_cache_busy(&self.state.template_cache_statuses, &url) {
            return;
        }
        let dl_id = format!("template-cache-{}", template.name);
        self.state.download_manager_view.update(cx, |view, cx| {
            view.add_item(DownloadItem {
                id: dl_id.clone(),
                kind: DownloadKind::TemplateClone {
                    name: template.name.clone(),
                },
                status: DownloadStatus::Downloading {
                    bytes_downloaded: 0,
                    total_bytes: 0,
                    speed_bps: 0,
                },
                started_at: std::time::Instant::now(),
            });
            cx.notify();
        });

        let progress = Arc::new(Mutex::new(CloneProgress {
            current: 0,
            total: 0,
            message: "Downloading template to local cache...".to_string(),
            completed: false,
            error: None,
            cancelled: false,
        }));
        self.state.clone_progress = Some(progress.clone());
        let statuses_map = Arc::clone(&self.state.template_cache_statuses);
        cx.notify();

        cx.spawn(async move |entity, cx| {
            let p = Arc::clone(&progress);
            let u = url.clone();
            let result = cx
                .background_executor()
                .spawn(async move { TemplateCacheService::clone_to_cache(&u, p) })
                .await;

            let _ = cx.update(|cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.state.clone_progress = None;
                    this.state.download_manager_view.update(cx, |view, cx| {
                        if let Some(item) = view.items.iter_mut().find(|i| i.id == dl_id) {
                            item.status = match &result {
                                Ok(_) => DownloadStatus::Complete,
                                Err(e) => DownloadStatus::Failed(e.to_string()),
                            };
                        }
                        cx.notify();
                    });
                    statuses_map.lock().insert(
                        url.clone(),
                        match &result {
                            Ok(_) => GitFetchStatus::UpToDate,
                            Err(e) => {
                                GitFetchStatus::Error(format!("Cache download failed: {}", e))
                            }
                        },
                    );
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Fetch the remote of a cached template and report behind-count.
    pub(crate) fn check_template_cache_updates(
        &mut self,
        template: Template,
        cx: &mut Context<Self>,
    ) {
        let url = template.repo_url.clone();
        if !TemplateCacheService::is_cached(&url) {
            return;
        }
        if !mark_template_cache_busy(&self.state.template_cache_statuses, &url) {
            return;
        }
        cx.notify();
        let statuses_map = Arc::clone(&self.state.template_cache_statuses);
        cx.spawn(async move |entity, cx| {
            let u = url.clone();
            let result = cx
                .background_executor()
                .spawn(async move { TemplateCacheService::fetch_tracking_snapshot(&u) })
                .await;

            let status = match result {
                Ok(outcome) => git_fetch_status(Ok(outcome)).unwrap_or(GitFetchStatus::NotStarted),
                Err(error) => GitFetchStatus::Error(error.to_string()),
            };
            let _ = cx.update(|cx| {
                let _ = entity.update(cx, |this, cx| {
                    statuses_map.lock().insert(url.clone(), status);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Pull new commits into a cached template.
    pub(crate) fn pull_template_cache_updates(
        &mut self,
        template: Template,
        cx: &mut Context<Self>,
    ) {
        let url = template.repo_url.clone();
        if !TemplateCacheService::is_cached(&url) {
            return;
        }
        if !mark_template_cache_busy(&self.state.template_cache_statuses, &url) {
            return;
        }
        cx.notify();
        let statuses_map = Arc::clone(&self.state.template_cache_statuses);
        cx.spawn(async move |entity, cx| {
            let u = url.clone();
            let result = cx
                .background_executor()
                .spawn(async move { TemplateCacheService::pull_cached(&u) })
                .await;

            let status = match result {
                Ok(()) => GitFetchStatus::UpToDate,
                Err(error) => GitFetchStatus::Error(error.to_string()),
            };
            let _ = cx.update(|cx| {
                let _ = entity.update(cx, |this, cx| {
                    statuses_map.lock().insert(url.clone(), status);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Delete a template's local cache entry.
    pub(crate) fn remove_template_from_cache(
        &mut self,
        template: Template,
        cx: &mut Context<Self>,
    ) {
        let url = template.repo_url.clone();
        let result = TemplateCacheService::remove_cached(&url);
        let mut statuses = self.state.template_cache_statuses.lock();
        statuses.remove(&url);
        if let Err(error) = result {
            statuses.insert(url, GitFetchStatus::Error(error.to_string()));
        }
        drop(statuses);
        cx.notify();
    }

    pub(crate) fn setup_git_upstream(&mut self, cx: &mut Context<Self>) {
        let (path, _) = match &self.state.ui.show_git_upstream_prompt.take() {
            Some(pair) => pair.clone(),
            None => return,
        };
        let url = self.state.input.git_upstream_url_text.clone();
        let recent_projects_path = self.state.recent_projects_path.clone();
        cx.spawn(async move |entity, cx| {
            if !url.is_empty() {
                let p = path.clone();
                let u = url.clone();
                let _ = cx
                    .background_executor()
                    .spawn(async move { GitService::add_user_upstream(&p, &u) })
                    .await;
            }
            let _ = cx.update(|cx| {
                let _ = entity.update(cx, |this, cx| {
                    let ps = path.to_string_lossy().to_string();
                    let n = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    this.state.recent_projects.add_or_update(
                        crate::service::project_service::RecentProject {
                            name: n,
                            path: ps,
                            last_opened: Some(
                                chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
                            ),
                            is_git: true,
                        },
                    );
                    this.state.recent_projects.save(&recent_projects_path);
                    cx.emit(ProjectSelected { path });
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Launch a project with the engine declared in its `Pulsar.toml`.
    ///
    /// If the declared engine is installed, it is launched with the project
    /// path as a CLI argument (instant open). If it's required but missing, an
    /// auto-install prompt is shown instead. With no declared requirement it
    /// falls back to the newest installed engine, then to the source build, or
    /// emits `ProjectSelected` for the embedder to handle when there is neither.
    pub(crate) fn launch_project(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.state.ui.launch_errors.remove(&path);
        self.state
            .download_manager_view
            .update(cx, |view, _| view.forget_failure(&path));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let is_git = ProjectService::is_git_repo(&path);
        let project = crate::service::project_service::RecentProject {
            name,
            path: path.to_string_lossy().to_string(),
            last_opened: Some(chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()),
            is_git,
        };
        self.state.recent_projects.add_or_update(project);
        self.state
            .recent_projects
            .save(&self.state.recent_projects_path);

        let required = self.required_engine_for_project(&path);
        match required {
            Some(req) if req.eq_ignore_ascii_case("src") => {
                // Projects pinned to `src` use a local engine source checkout.
                if let Some(src) = self.state.src_engine_path.clone() {
                    self.launch_src_project(src, &path, cx);
                } else {
                    // Explains that a source build has to be added first.
                    self.request_engine_install(path, req, cx);
                }
                return;
            }
            Some(req) if self.engine_requirement_satisfied(&req) => {
                if let Some(dir) = self.installed_engine_dir_satisfying(&req) {
                    self.launch_project_with_engine(dir, &path, cx);
                    cx.emit(ProjectSelected { path });
                    return;
                }
            }
            Some(req) => {
                // Declared but not installed → ask to auto-install.
                self.request_engine_install(path, req, cx);
                return;
            }
            None => {}
        }

        // No usable engine requirement → open with the newest installed engine if any.
        if let Some(dir) = self.newest_installed_engine_dir() {
            self.launch_project_with_engine(dir, &path, cx);
        } else if let Some(src) = self.state.src_engine_path.clone() {
            self.launch_src_project(src, &path, cx);
            return;
        }
        cx.emit(ProjectSelected { path });
    }

    /// Build the local `src` checkout in the background, then open `project` in it. The Hub stays
    /// usable meanwhile.
    fn launch_src_project(&mut self, src: PathBuf, project: &Path, cx: &mut Context<Self>) {
        self.start_src_build(src, vec![Some(project.to_path_buf())], cx);
    }

    /// Build the `src` engine in the background and start it without a project.
    pub(crate) fn launch_src_standalone(&mut self, src: PathBuf, cx: &mut Context<Self>) {
        self.start_src_build(src, vec![None], cx);
    }

    /// Whether the checkout `src` is being built, so that it has to stay where it is.
    pub(crate) fn is_building_src(&self, src: &Path, cx: &App) -> bool {
        self.state.download_manager_view.read(cx).is_building(src)
    }

    /// Build the checkout `src` in the background, with its progress in the Downloads panel, then
    /// start the engine for each of `open`. A build of it that is already running opens them too.
    fn start_src_build(
        &mut self,
        src: PathBuf,
        open: Vec<Option<PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        let downloads = self.state.download_manager_view.clone();
        let progress = downloads.update(cx, |view, cx| {
            cx.notify();
            view.begin_src_build(&src, open)
        });
        cx.notify();
        let Some(progress) = progress else {
            return;
        };

        cx.spawn(async move |entity, cx| {
            let checkout = src.clone();
            let build_progress = progress.clone();
            let build = cx.background_executor().spawn(async move {
                crate::service::installer_service::compile_engine_src_with_progress(
                    &src,
                    build_progress,
                )
            });

            // Poll so the progress shown follows the compiler's output.
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                let finished = progress.lock().finished;
                let _ = cx.update(|cx| {
                    downloads.update(cx, |_, cx| cx.notify());
                    let _ = entity.update(cx, |_, cx| cx.notify());
                });
                if finished {
                    break;
                }
            }

            let result = build.await;
            let open = cx.update(|cx| downloads.read(cx).src_build_targets(&checkout));
            // Off the UI thread: Windows scans a newly built program before it starts it.
            let started = match result {
                Ok(binary) => {
                    let (src, open) = (checkout.clone(), open.clone());
                    Ok(cx
                        .background_executor()
                        .spawn(async move {
                            open.into_iter()
                                .map(|target| {
                                    let editor = crate::service::installer_service::launch_src_engine(
                                        &binary,
                                        &src,
                                        target.as_deref(),
                                    );
                                    (target, editor)
                                })
                                .collect::<Vec<_>>()
                        })
                        .await)
                }
                Err(e) => Err(e),
            };
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    let listed = downloads.read(cx).src_build_targets(&checkout);
                    // What did not start stays listed, to try again.
                    let mut failed = Vec::new();
                    let mut error = None;
                    // Asked for while the build was stopping or the editors were starting.
                    let mut late = Vec::new();
                    match started {
                        Ok(started) => {
                            late.extend(listed.iter().filter(|t| !open.contains(t)).cloned());
                            for (target, editor) in started {
                                // Stopped while it was starting, or moved: then the late one
                                // opens it in its new place.
                                if !listed.contains(&target) {
                                    if let Ok(mut editor) = editor {
                                        let _ = editor.kill();
                                    }
                                    continue;
                                }
                                match (editor, target) {
                                    (Ok(editor), Some(path)) => {
                                        this.track_editor(path.clone(), editor, cx);
                                        cx.emit(ProjectSelected { path });
                                    }
                                    (Ok(_), None) => {}
                                    (Err(e), target) => {
                                        error = Some(format!(
                                            "The engine was built but did not start: {e}"
                                        ));
                                        failed.push(target);
                                    }
                                }
                            }
                        }
                        Err(_) if progress.lock().stopped => late = listed,
                        Err(e) => {
                            error = Some(e);
                            failed = listed;
                        }
                    }
                    if let Some(e) = &error {
                        tracing::error!("The src engine did not start: {}", e);
                        failed.append(&mut late);
                    }
                    downloads.update(cx, |view, cx| {
                        view.finish_src_build(&checkout, failed, error);
                        cx.notify();
                    });
                    if !late.is_empty() {
                        this.start_src_build(checkout, late, cx);
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// What `project` is busy with, for its row.
    pub(crate) fn project_activity(&self, project: &Path, cx: &App) -> Option<ProjectActivity> {
        let building = self.state.download_manager_view.read(cx).activity_of(project);
        building
            .or_else(|| {
                let error = self.state.ui.launch_errors.get(project)?;
                Some(ProjectActivity::Failed(error.clone()))
            })
            .or_else(|| {
                let running = self.state.ui.open_editors.iter().any(|(p, _)| p == project);
                running.then_some(ProjectActivity::Running)
            })
    }

    /// The Play button: opens the project, or stops the build that was going to open it.
    pub(crate) fn open_or_stop_project(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if matches!(
            self.project_activity(&path, cx),
            Some(ProjectActivity::Building { .. })
        ) {
            self.state.download_manager_view.update(cx, |view, cx| {
                view.stop_opening(&path);
                cx.notify();
            });
            cx.notify();
        } else {
            self.launch_project(path, cx);
        }
    }

    /// Shows `project` as running until `editor` ends.
    fn track_editor(
        &mut self,
        project: PathBuf,
        editor: std::process::Child,
        cx: &mut Context<Self>,
    ) {
        let watching = !self.state.ui.open_editors.is_empty();
        self.state.ui.open_editors.push((project, editor));
        cx.notify();
        if watching {
            return;
        }
        cx.spawn(async move |entity, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(1))
                .await;
            let more = entity.update(cx, |this, cx| {
                let editors = &mut this.state.ui.open_editors;
                let before = editors.len();
                editors.retain_mut(|(_, editor)| matches!(editor.try_wait(), Ok(None)));
                if editors.len() != before {
                    cx.notify();
                }
                !this.state.ui.open_editors.is_empty()
            });
            if !more.unwrap_or(false) {
                break;
            }
        })
        .detach();
    }

    /// The installed-version list, including the special local "src" engine.
    pub(crate) fn installed_versions(
        &self,
    ) -> Vec<crate::service::installer_service::InstalledVersion> {
        crate::service::installer_service::installed_versions_with_src(
            self.state.src_engine_path.as_deref(),
        )
    }

    /// Scan the installed engines again, then measure them in the background.
    pub(crate) fn reload_installed_versions(&mut self, cx: &mut Context<Self>) {
        let mut installed = self.installed_versions();
        // Keep the last known size on screen while it is measured again.
        for engine in installed.iter_mut().filter(|v| v.disk_size_bytes.is_none()) {
            engine.disk_size_bytes = self
                .state
                .versions
                .installed
                .iter()
                .find(|old| old.metadata.install_path == engine.metadata.install_path)
                .and_then(|old| old.disk_size_bytes);
        }
        self.state.versions.installed = installed;
        self.measure_engine_sizes(cx);
    }

    /// Fill in each installed engine's size, one folder at a time, off the UI
    /// thread. Replaces a measurement already running.
    fn measure_engine_sizes(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .state
            .versions
            .installed
            .iter()
            .filter(|v| v.metadata.version != "src")
            .map(|v| v.metadata.install_path.clone())
            .collect();
        let cancel = CancelOnDrop::default();
        self.state.engine_size_task = Some(cx.spawn(async move |this, cx| {
            for path in paths {
                let flag = cancel.0.clone();
                let measured_path = path.clone();
                let size = cx
                    .background_executor()
                    .spawn(async move {
                        crate::service::installer_service::measure_install_size(
                            &measured_path,
                            &flag,
                        )
                    })
                    .await;
                let updated = this.update(cx, |screen, cx| {
                    for engine in &mut screen.state.versions.installed {
                        if engine.metadata.install_path == path {
                            engine.disk_size_bytes = size;
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        }));
    }

    /// Prompt the user for a local engine source checkout and register it as
    /// the special "src" engine version.
    pub(crate) fn prompt_add_src(&mut self, cx: &mut Context<Self>) {
        let config_path = self.state.src_engine_config_path.clone();
        cx.spawn(async move |entity, cx| {
            if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
                let path = folder.path().to_path_buf();
                let path_string = path.to_string_lossy().to_string();
                let _ = cx.update(|cx| {
                    entity.update(cx, |this, cx| {
                        this.state.src_engine_path = Some(PathBuf::from(&path_string));
                        let _ = std::fs::write(&config_path, path_string.as_bytes());
                        this.reload_installed_versions(cx);
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    fn launch_project_with_engine(
        &mut self,
        install_dir: PathBuf,
        project: &Path,
        cx: &mut Context<Self>,
    ) {
        // Spawn synchronously: the caller closes the hub window right after
        // (`ProjectSelected`), so a spawned task would be cancelled before
        // the engine process starts.
        match crate::service::installer_service::launch_engine_for_project(&install_dir, project) {
            Ok(editor) => self.track_editor(project.to_path_buf(), editor, cx),
            Err(e) => {
                tracing::error!("Failed to launch engine for project: {}", e);
                self.state
                    .ui
                    .launch_errors
                    .insert(project.to_path_buf(), format!("The engine did not start: {e}"));
                cx.notify();
            }
        }
    }

    /// The dir of the installed engine a project asking for `required` opens in.
    fn installed_engine_dir_satisfying(&self, required: &str) -> Option<PathBuf> {
        use crate::service::installer_service as svc;
        svc::installed_for(&self.state.versions.installed, required)
            .map(|v| v.metadata.install_path.clone())
    }

    /// The newest downloaded engine's dir, if any.
    fn newest_installed_engine_dir(&self) -> Option<PathBuf> {
        crate::service::installer_service::newest_release_install(&self.state.versions.installed)
            .map(|v| v.metadata.install_path.clone())
    }

    pub(crate) fn remove_recent_project(&mut self, path: &str, cx: &mut Context<Self>) {
        self.state.recent_projects.remove(path);
        self.state
            .recent_projects
            .save(&self.state.recent_projects_path);
        cx.notify();
    }

    pub(crate) fn move_project(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |entity, cx| {
            if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
                let parent = folder.path().to_path_buf();
                let move_path = path.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        crate::service::installer_service::move_directory(&move_path, &parent)
                    })
                    .await;
                let _ = cx.update(|cx| {
                    let _ = entity.update(cx, |this, cx| {
                        match result {
                            Ok(destination) => {
                                this.state.download_manager_view.update(cx, |view, _| {
                                    view.folder_moved(&path, &destination)
                                });
                                let ui = &mut this.state.ui;
                                for (project, _) in &mut ui.open_editors {
                                    if *project == path {
                                        project.clone_from(&destination);
                                    }
                                }
                                if let Some(error) = ui.launch_errors.remove(&path) {
                                    ui.launch_errors.insert(destination.clone(), error);
                                }
                                let old_path = path.to_string_lossy().to_string();
                                if let Some(project) = this
                                    .state
                                    .recent_projects
                                    .projects
                                    .iter_mut()
                                    .find(|project| project.path == old_path)
                                {
                                    project.path = destination.to_string_lossy().to_string();
                                    if let Some(name) = destination
                                        .file_name()
                                        .and_then(|name| name.to_str())
                                    {
                                        project.name = name.to_string();
                                    }
                                }
                                this.state.recent_projects.save(&this.state.recent_projects_path);
                                this.state.project_thumbnails.remove(&old_path);
                                this.state.git_fetch_statuses.lock().remove(&old_path);
                            }
                            Err(error) => tracing::error!("Failed to move project: {error}"),
                        }
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn move_engine_install(&mut self, path: PathBuf, version: String, cx: &mut Context<Self>) {
        cx.spawn(async move |entity, cx| {
            if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
                let parent = folder.path().to_path_buf();
                let is_src = version.eq_ignore_ascii_case("src");
                let source = path.clone();
                let building = entity
                    .update(cx, |this, cx| {
                        let building = this.is_building_src(&path, cx);
                        if !building {
                            this.state.engine_size_task = None;
                        }
                        building
                    })
                    .unwrap_or(true);
                if building {
                    // It started while the folder was being picked.
                    tracing::warn!("Not moving {}: it is being built", path.display());
                    return;
                }
                let result: Result<PathBuf, String> = cx
                    .background_executor()
                    .spawn(async move {
                        let destination = crate::service::installer_service::move_directory(&path, &parent)?;
                        if is_src {
                            Ok(destination)
                        } else {
                            let metadata_path = destination.join(".pulsar-install.json");
                            let content = std::fs::read_to_string(&metadata_path)
                                .map_err(|error| error.to_string())?;
                            let mut metadata: serde_json::Value = serde_json::from_str(&content)
                                .map_err(|error| error.to_string())?;
                            metadata["install_path"] = serde_json::to_value(&destination)
                                .map_err(|error| error.to_string())?;
                            std::fs::write(
                                metadata_path,
                                serde_json::to_vec_pretty(&metadata).map_err(|error| error.to_string())?,
                            )
                            .map_err(|error| error.to_string())?;
                            Ok(destination)
                        }
                    })
                    .await;
                let _ = cx.update(|cx| {
                    let _ = entity.update(cx, |this, cx| {
                        match result {
                            Ok(destination) => {
                                this.state.download_manager_view.update(cx, |view, _| {
                                    view.folder_moved(&source, &destination)
                                });
                                if is_src {
                                    this.state.src_engine_path = Some(destination.clone());
                                    if let Err(error) = std::fs::write(
                                        &this.state.src_engine_config_path,
                                        destination.to_string_lossy().as_bytes(),
                                    ) {
                                        tracing::error!("Failed to update src engine path: {error}");
                                    }
                                }
                            }
                            Err(error) => tracing::error!("Failed to move engine install: {error}"),
                        }
                        // On failure too: moving stopped the size measurement.
                        this.reload_installed_versions(cx);
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn open_git_manager(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.emit(GitManagerRequested { path });
    }

    /// Open the engine's settings window scoped to this project (edits the
    /// project's `.pulsar` TOML settings database).
    pub(crate) fn open_project_settings(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        crate::windows::open_settings_window(Some(path), cx);
    }

    pub(crate) fn open_new_project_modal(&mut self, cx: &mut Context<Self>) {
        self.state.ui.view = EntryScreenView::Home;
        self.state.ui.show_new_project_modal = true;
        cx.notify();
    }

    pub(crate) fn close_new_project_modal(&mut self, cx: &mut Context<Self>) {
        self.state.ui.show_new_project_modal = false;
        self.state.input.new_project_error = None;
        cx.notify();
    }

    pub(crate) fn open_clone_git_modal(&mut self, cx: &mut Context<Self>) {
        self.state.ui.view = EntryScreenView::Home;
        self.state.ui.show_clone_git_modal = true;
        cx.notify();
    }

    pub(crate) fn close_clone_git_modal(&mut self, cx: &mut Context<Self>) {
        self.state.ui.show_clone_git_modal = false;
        cx.notify();
    }

    pub fn calculate_columns(&self, available_width: gpui::Pixels) -> usize {
        let card_width = 320.0;
        let gap = 24.0;
        let f_width: f32 = f32::from(available_width);
        let cols = ((f_width + gap) / (card_width + gap)).floor() as usize;
        cols.max(1)
    }

    pub(crate) fn browse_project_location(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |entity, cx| {
            if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
                let _ = cx.update(|cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.state.input.new_project_path = Some(folder.path().to_path_buf());
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    /// The folder the New Project dialog will create into.
    pub(crate) fn new_project_location(&self) -> PathBuf {
        self.state
            .input
            .new_project_path
            .clone()
            .unwrap_or_else(ProjectService::default_projects_dir)
    }

    pub(crate) fn create_new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.state.input.new_project_name_text.clone();
        if name.is_empty() || self.state.input.creating_project {
            return;
        }
        self.state.input.creating_project = true;
        self.state.input.new_project_error = None;
        cx.notify();
        let parent = self.new_project_location();
        let recent_projects_path = self.state.recent_projects_path.clone();
        let engine = crate::service::engine_switch::new_project_requirement(
            &self.state.versions.installed,
            &self.state.versions.available_releases,
        );
        cx.spawn_in(window, async move |entity, cx| {
            let n = name.clone();
            let result = cx
                .background_executor()
                .spawn(
                    async move { ProjectService::create_project(&parent, &n, engine.as_deref()) },
                )
                .await;
            let _ = entity.update_in(cx, |this, window, cx| {
                this.state.input.creating_project = false;
                match result {
                    Ok(project_path) => {
                        let project = crate::service::project_service::RecentProject {
                            name,
                            path: project_path.to_string_lossy().to_string(),
                            last_opened: Some(
                                chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
                            ),
                            is_git: true,
                        };
                        this.state.recent_projects.add_or_update(project);
                        this.state.recent_projects.save(&recent_projects_path);
                        this.state.input.new_project_name_text.clear();
                        this.inputs()
                            .new_project_name
                            .clone()
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        this.close_new_project_modal(cx);
                        cx.emit(ProjectSelected { path: project_path });
                    }
                    Err(error) => this.state.input.new_project_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn begin_github_sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(client_id) = pulsar_auth::github_client_id_from_env() else {
            self.state.auth.message =
                Some("Set PULSAR_GITHUB_CLIENT_ID to enable GitHub sign-in.".to_string());
            cx.notify();
            return;
        };
        self.state.auth.loading = true;
        self.state.auth.message = Some("Starting GitHub sign-in\u{2026}".to_string());
        self.state.auth.device_code = None;
        self.state.auth.device_verification_url = None;
        cx.notify();
        cx.spawn(async move |entity, cx| {
            let c_id = client_id.clone();
            let flow = cx
                .background_executor()
                .spawn(async move { pulsar_auth::start_device_flow(&c_id) })
                .await;
            let Ok(flow) = flow else {
                let _ = cx.update(|cx| {
                    entity.update(cx, |this, cx| {
                        this.state.auth.loading = false;
                        this.state.auth.message =
                            Some("Failed to start GitHub device flow.".to_string());
                        cx.notify();
                    })
                });
                return;
            };
            let uri = flow.verification_uri.clone();
            let _ = open::that(&uri);
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    this.state.auth.device_code = Some(flow.user_code.clone());
                    this.state.auth.device_verification_url = Some(flow.verification_uri.clone());
                    this.state.auth.loading = false;
                    cx.notify();
                })
            });
            let c_id2 = client_id.to_string();
            let flow_clone = flow.clone();
            let token = cx
                .background_executor()
                .spawn(async move { pulsar_auth::wait_for_device_flow_token(&c_id2, &flow_clone) })
                .await;
            let Ok(token) = token else {
                let _ = cx.update(|cx| {
                    entity.update(cx, |this, cx| {
                        this.state.auth.loading = false;
                        this.state.auth.device_code = None;
                        this.state.auth.device_verification_url = None;
                        this.state.auth.message =
                            Some("GitHub sign-in timed out or failed.".to_string());
                        cx.notify();
                    })
                });
                return;
            };
            let token_fetch = token.clone();
            let profile = cx
                .background_executor()
                .spawn(async move { pulsar_auth::fetch_profile(&token_fetch) })
                .await;
            let profile = match profile {
                Ok(p) => p,
                Err(e) => {
                    let _ = cx.update(|cx| {
                        entity.update(cx, |this, cx| {
                            this.state.auth.loading = false;
                            this.state.auth.message = Some(format!("Failed to fetch profile: {e}"));
                            cx.notify();
                        })
                    });
                    return;
                }
            };
            let _ = pulsar_auth::store_access_token(&token);
            let _ = pulsar_auth::save_cached_profile(&profile);
            if let Some(ec) = engine_state::EngineContext::global() {
                ec.set_auth_profile(profile.clone());
            }
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    this.state.auth.loading = false;
                    this.state.auth.device_code = None;
                    this.state.auth.device_verification_url = None;
                    this.state.auth.message = None;
                    this.state.auth.profile_dropdown.update(cx, |d, cx| {
                        d.ensure_avatar_loaded(cx);
                        cx.notify();
                    });
                    cx.notify();
                })
            });
        })
        .detach();
    }

    pub(crate) fn handle_auth_device_code(&self, _cx: &mut Context<Self>) {
        if let Some(ref url) = self.state.auth.device_verification_url {
            let _ = open::that(url);
        }
    }

    pub(crate) fn cancel_auth(&mut self, cx: &mut Context<Self>) {
        self.state.auth.loading = false;
        self.state.auth.message = None;
        self.state.auth.device_code = None;
        self.state.auth.device_verification_url = None;
        cx.notify();
    }

    pub(crate) fn sign_out(&mut self, cx: &mut Context<Self>) {
        let _ = pulsar_auth::clear_cached_profile();
        let _ = pulsar_auth::clear_access_token();
        if let Some(ec) = engine_state::EngineContext::global() {
            ec.clear_auth_profile();
        }
        self.state.auth.profile_dropdown.update(cx, |d, cx| {
            d.avatar_image = None;
            d.avatar_url_loaded = None;
            d.is_open = false;
            cx.notify();
        });
        self.state.auth.onboarding_avatar = None;
        self.state.auth.onboarding_avatar_url = None;
        cx.notify();
    }

    pub(crate) fn handle_invite_response(&mut self, _accept: bool, cx: &mut Context<Self>) {
        self.state.pending_invite = None;
        cx.notify();
    }

    pub(crate) fn add_cloud_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let alias = self.state.input.add_server_alias_text.clone();
        let url_text = self.state.input.add_server_url_text.clone();
        let email = self.state.input.add_server_email_text.clone();
        let password = self.state.input.add_server_password_text.clone();
        self.state.add_server_logging_in = true;
        self.state.add_server_error = None;
        cx.notify();
        let normalized_url = normalize_url(&url_text);
        cx.spawn_in(window, async move |entity, cx| {
            let nu = normalized_url.clone();
            let em = email.clone();
            let pw = password.clone();
            let result = cx
                .background_executor()
                .spawn(async move { CloudService::login(&nu, &em, &pw) })
                .await;
            let _ = entity.update_in(cx, |this, window, cx| {
                    this.state.add_server_logging_in = false;
                    if let Some((token, username)) = result {
                        this.state.cloud_servers.push(CloudServer {
                            id: uuid::Uuid::new_v4().to_string(),
                            alias,
                            url: normalized_url,
                            auth_token: token,
                            username,
                            status: CloudServerStatus::Unknown,
                            projects: Vec::new(),
                        });
                        this.save_cloud_servers();
                        this.state.add_server_error = None;
                        this.state.input.add_server_alias_text.clear();
                        this.state.input.add_server_url_text.clear();
                        this.state.input.add_server_email_text.clear();
                        this.state.input.add_server_password_text.clear();
                        let inputs = this.inputs();
                        let fields = [
                            inputs.add_server_alias.clone(),
                            inputs.add_server_url.clone(),
                            inputs.add_server_email.clone(),
                            inputs.add_server_password.clone(),
                        ];
                        for field in fields {
                            field.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        this.state.ui.show_add_server = false;
                    } else {
                        this.state.add_server_error = Some(
                            "Login failed. Check your details. A server without HTTPS needs http:// in its URL."
                                .to_string(),
                        );
                    }
                    cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn test_cloud_server_connection(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.state.cloud_servers.len() {
            return;
        }
        self.state.cloud_servers[index].status = CloudServerStatus::Connecting;
        cx.notify();
        let server = self.state.cloud_servers[index].clone();
        let server_id = server.id.clone();
        cx.spawn(async move |entity, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { CloudService::fetch_server_info(&server.url, &server.auth_token) },
                )
                .await;
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    if let Some(index) = this.cloud_server_index(&server_id) {
                        this.state.cloud_servers[index].status = result
                            .as_ref()
                            .map(|r| r.0.clone())
                            .unwrap_or(CloudServerStatus::Offline);
                        if let Some((_, projects)) = result {
                            this.state.cloud_servers[index].projects = projects;
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// Switch to the Storage page, scanning on first visit.
    pub(crate) fn open_storage_view(&mut self, cx: &mut Context<Self>) {
        let needs_scan = self.state.storage.rows.is_empty()
            && !self.state.storage.loading
            && !self.state.recent_projects.projects.is_empty();
        self.state.ui.view = EntryScreenView::Storage;
        if needs_scan {
            self.refresh_storage(cx);
        }
        cx.notify();
    }

    /// Re-measure every recent project's disk usage in the background.
    pub(crate) fn refresh_storage(&mut self, cx: &mut Context<Self>) {
        if self.state.storage.loading {
            return;
        }
        self.state.storage.loading = true;
        cx.notify();
        let projects = self.state.recent_projects.projects.clone();
        cx.spawn(async move |entity, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move {
                    projects
                        .iter()
                        .map(|p| {
                            crate::service::storage_service::measure_project(std::path::Path::new(
                                &p.path,
                            ))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = cx.update(|cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.state.storage.rows = rows;
                    this.state.storage.loading = false;
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(crate) fn open_cloud_projects_view(&mut self, cx: &mut Context<Self>) {
        self.state.ui.view = EntryScreenView::CloudProjects;
        if !crate::util::path_helpers::is_cloud_intro_seen() {
            self.state.ui.show_cloud_intro_modal = true;
            self.state.ui.cloud_intro_page = 0;
        }
        // The detail pane is always on screen, so start with a server in it.
        if self.state.selected_cloud_server.is_none() && !self.state.cloud_servers.is_empty() {
            self.select_cloud_server(0, cx);
        }
        cx.notify();
    }

    pub(crate) fn open_cloud_intro_modal(&mut self, cx: &mut Context<Self>) {
        self.state.ui.show_cloud_intro_modal = true;
        self.state.ui.cloud_intro_page = 0;
        cx.notify();
    }

    pub(crate) fn close_cloud_intro_modal(&mut self, cx: &mut Context<Self>) {
        self.state.ui.show_cloud_intro_modal = false;
        crate::util::path_helpers::mark_cloud_intro_seen();
        cx.notify();
    }

    pub(crate) fn next_cloud_intro_page(&mut self, cx: &mut Context<Self>) {
        if self.state.ui.cloud_intro_page < 2 {
            self.state.ui.cloud_intro_page += 1;
        } else {
            self.close_cloud_intro_modal(cx);
        }
        cx.notify();
    }

    pub(crate) fn prev_cloud_intro_page(&mut self, cx: &mut Context<Self>) {
        if self.state.ui.cloud_intro_page > 0 {
            self.state.ui.cloud_intro_page -= 1;
        }
        cx.notify();
    }

    pub(crate) fn set_cloud_intro_page(&mut self, page: usize, cx: &mut Context<Self>) {
        self.state.ui.cloud_intro_page = page.min(2);
        cx.notify();
    }

    pub(crate) fn select_cloud_server(&mut self, index: usize, cx: &mut Context<Self>) {
        self.state.selected_cloud_server = Some(index);
        self.state.ui.show_create_project = false;
        self.state.cloud_error = None;
        self.test_cloud_server_connection(index, cx);
        cx.notify();
    }

    pub(crate) fn refresh_cloud_server(&mut self, index: usize, cx: &mut Context<Self>) {
        self.test_cloud_server_connection(index, cx);
    }

    fn cloud_server_index(&self, server_id: &str) -> Option<usize> {
        self.state.cloud_servers.iter().position(|s| s.id == server_id)
    }

    /// The server and project at these positions, if both still exist.
    fn cloud_target(
        &self,
        server_idx: usize,
        project_idx: usize,
    ) -> Option<(CloudServer, CloudProject)> {
        let server = self.state.cloud_servers.get(server_idx)?;
        let project = server.projects.get(project_idx)?;
        Some((server.clone(), project.clone()))
    }

    /// Send one change for a project, then report a failure and reload the list.
    fn run_cloud_action(
        &mut self,
        server_id: String,
        project_id: String,
        what: String,
        action: impl FnOnce() -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if !self.state.cloud_busy.insert(project_id.clone()) {
            return;
        }
        self.state.cloud_error = None;
        cx.notify();
        cx.spawn(async move |entity, cx| {
            let result = cx.background_executor().spawn(async move { action() }).await;
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    this.state.cloud_busy.remove(&project_id);
                    if let Err(error) = result {
                        this.state.cloud_error = Some(format!("Could not {what}. {error}"));
                    }
                    if let Some(index) = this.cloud_server_index(&server_id) {
                        this.refresh_cloud_server(index, cx);
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    pub(crate) fn prepare_cloud_project(
        &mut self,
        server_idx: usize,
        project_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let Some((server, project)) = self.cloud_target(server_idx, project_idx) else {
            return;
        };
        let id = project.id.clone();
        self.run_cloud_action(
            server.id,
            project.id,
            format!("prepare {}", project.name),
            move || CloudService::prepare_workspace(&server.url, &id, &server.auth_token),
            cx,
        );
    }

    pub(crate) fn open_cloud_project(
        &mut self,
        server_idx: usize,
        project_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if server_idx >= self.state.cloud_servers.len() {
            return;
        }
        let server = self.state.cloud_servers[server_idx].clone();
        if project_idx >= server.projects.len() {
            return;
        }
        let project = server.projects[project_idx].clone();
        let eid = project.environment_id.as_deref().unwrap_or("");
        let path = CloudService::open_workspace(
            &server.url,
            &project.id,
            &server.auth_token,
            &server.username,
            eid,
        );
        cx.emit(ProjectSelected { path });
    }

    pub(crate) fn stop_cloud_project(
        &mut self,
        server_idx: usize,
        project_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let Some((server, project)) = self.cloud_target(server_idx, project_idx) else {
            return;
        };
        let id = project.id.clone();
        self.run_cloud_action(
            server.id,
            project.id,
            format!("stop {}", project.name),
            move || CloudService::stop_workspace(&server.url, &id, &server.auth_token),
            cx,
        );
    }

    /// Ask before deleting; `confirm_delete_cloud_project` does the work.
    pub(crate) fn delete_cloud_project(
        &mut self,
        server_idx: usize,
        project_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let Some((server, project)) = self.cloud_target(server_idx, project_idx) else {
            return;
        };
        self.state.ui.pending_cloud_delete = Some(PendingCloudDelete {
            server_id: server.id,
            project_id: project.id,
            name: project.name,
        });
        cx.notify();
    }

    pub(crate) fn cancel_delete_cloud_project(&mut self, cx: &mut Context<Self>) {
        self.state.ui.pending_cloud_delete = None;
        cx.notify();
    }

    pub(crate) fn confirm_delete_cloud_project(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.state.ui.pending_cloud_delete.take() else {
            return;
        };
        cx.notify();
        let Some(index) = self.cloud_server_index(&pending.server_id) else {
            return;
        };
        let server = self.state.cloud_servers[index].clone();
        let id = pending.project_id.clone();
        self.run_cloud_action(
            pending.server_id,
            pending.project_id,
            format!("delete {}", pending.name),
            move || CloudService::delete_workspace(&server.url, &id, &server.auth_token),
            cx,
        );
    }

    pub(crate) fn create_cloud_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.state.input.create_project_name_text.clone();
        if name.trim().is_empty() || self.state.creating_cloud_project {
            return;
        }
        let server_idx = self.state.selected_cloud_server.unwrap_or(0);
        let Some(server) = self.state.cloud_servers.get(server_idx).cloned() else {
            return;
        };
        let desc = self.state.input.create_project_description_text.clone();
        self.state.creating_cloud_project = true;
        self.state.cloud_error = None;
        cx.notify();
        cx.spawn_in(window, async move |entity, cx| {
            let (url, token) = (server.url.clone(), server.auth_token.clone());
            let result = cx
                .background_executor()
                .spawn(async move { CloudService::create_workspace(&url, &name, &desc, &token) })
                .await;
            let _ = entity.update_in(cx, |this, window, cx| {
                this.state.creating_cloud_project = false;
                match result {
                    Ok(()) => {
                        this.state.ui.show_create_project = false;
                        this.state.input.create_project_name_text.clear();
                        this.state.input.create_project_description_text.clear();
                        let inputs = this.inputs();
                        let fields = [
                            inputs.create_project_name.clone(),
                            inputs.create_project_description.clone(),
                        ];
                        for field in fields {
                            field.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        if let Some(index) = this.cloud_server_index(&server.id) {
                            this.refresh_cloud_server(index, cx);
                        }
                    }
                    // The form stays open so nothing typed is lost.
                    Err(error) => {
                        this.state.cloud_error =
                            Some(format!("Could not create the project. {error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn remove_cloud_server(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.state.cloud_servers.len() {
            let removed = self.state.cloud_servers.remove(index);
            Keychain.delete(&removed.id);
            self.save_cloud_servers();
            if let Some(selected) = self.state.selected_cloud_server {
                if selected == index {
                    self.state.selected_cloud_server = None;
                } else if selected > index {
                    self.state.selected_cloud_server = Some(selected - 1);
                }
            }
            cx.notify();
        }
    }

    pub(crate) fn refresh_plugin_registry(&mut self, cx: &mut Context<Self>) {
        if self.state.registry_refresh_in_progress {
            return;
        }
        self.state.registry_refresh_in_progress = true;
        cx.notify();
        let registries = self.state.plugin_registries.clone();
        let registries_path = self.state.registries_path.clone();
        cx.spawn(async move |entity, cx| {
            let regs = registries.clone();
            let rp = registries_path.clone();
            let _ = cx
                .background_executor()
                .spawn(async move {
                    match PluginService::clone_or_pull_registries(&regs, &rp) {
                        Ok(()) => tracing::debug!("Plugin registries cloned/pulled successfully"),
                        Err(e) => tracing::error!("Failed to clone/pull plugin registries: {e}"),
                    }
                })
                .await;
            let regs2 = registries.clone();
            let rp2 = registries_path.clone();
            let plugins = cx
                .background_executor()
                .spawn(async move {
                    let list = PluginService::load_plugins_from_registries(&regs2, &rp2);
                    tracing::debug!("Loaded {} plugins from registries", list.len());
                    list
                })
                .await;
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    this.state.registry_plugins = plugins;
                    this.state.registry_refresh_in_progress = false;
                    cx.notify();
                })
            });
        })
        .detach();
    }

    pub(crate) fn install_registry_plugin(
        &mut self,
        plugin: RegistryPlugin,
        cx: &mut Context<Self>,
    ) {
        if self.state.plugin_install_phase.is_some() {
            return;
        }
        let Some(layout) = self.plugin_layout() else {
            self.state.plugin_install_phase = Some(PluginInstallPhase::Error(
                "Install an engine version first: plugins are installed per engine version."
                    .to_string(),
            ));
            cx.notify();
            return;
        };
        self.state.plugin_install_phase = Some(PluginInstallPhase::FetchingMetadata);
        cx.notify();
        let plugins_path = layout.plugins_dir();
        let registry_plugin = plugin.clone();
        let pname = plugin.name.clone();
        let purl = plugin.repo_url.clone();
        cx.spawn(async move |entity, cx| {
            let (owner, repo) = match PluginService::parse_github_owner_repo(&purl) {
                Some(pair) => pair,
                None => {
                    let _ = cx.update(|cx| {
                        entity.update(cx, |this, cx| {
                            this.state.plugin_install_phase =
                                Some(PluginInstallPhase::Error("Invalid repo URL".to_string()));
                            cx.notify();
                        })
                    });
                    return;
                }
            };
            let repo_tag = repo.clone();
            let release: Option<(String, Option<String>)> = cx
                .background_executor()
                .spawn(async move { PluginService::fetch_latest_release(&owner, &repo) })
                .await
                .ok()
                .flatten();
            let Some((tag, binary_url_opt)) = release else {
                let _ = cx.update(|cx| {
                    entity.update(cx, |this, cx| {
                        this.state.plugin_install_phase =
                            Some(PluginInstallPhase::Error("No releases found".to_string()));
                        cx.notify();
                    })
                });
                return;
            };
            let ext = native_plugin_ext();
            if let Some(binary_url) = binary_url_opt {
                let lib_name = format!("{}_{}.{}", repo_tag, tag, ext);
                let pp = plugins_path.clone();
                let bu = binary_url.clone();
                let layout_bg = layout.clone();
                let plugin_bg = registry_plugin.clone();
                let tag_bg = tag.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let path = PluginService::download_binary(&bu, &pp, &lib_name)?;
                        PluginService::register_installed(
                            &layout_bg,
                            &plugin_bg,
                            &tag_bg,
                            &path,
                            &PluginInstallMethod::BinaryDownload,
                        )
                    })
                    .await;
                match result {
                    Ok(installed) => {
                        let _ = cx.update(|cx| {
                            entity.update(cx, |this, cx| {
                                this.state.plugin_install_phase =
                                    Some(PluginInstallPhase::Complete(installed));
                                this.reload_installed_plugins();
                                cx.notify();
                            })
                        });
                    }
                    Err(_) => {
                        let _ = cx.update(|cx| {
                            entity.update(cx, |this, cx| {
                                this.state.plugin_install_phase = Some(PluginInstallPhase::Error(
                                    "Download or recording of the plugin failed".to_string(),
                                ));
                                cx.notify();
                            })
                        });
                    }
                }
            } else {
                let tag_for_installed = tag.clone();
                let pp = plugins_path.clone();
                let purl2 = purl.clone();
                let layout_bg = layout.clone();
                let plugin_bg = registry_plugin.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let (path, _logs) =
                            PluginService::build_from_source(&purl2, Some(&tag), &pp, &tag)?;
                        PluginService::register_installed(
                            &layout_bg,
                            &plugin_bg,
                            &tag_for_installed,
                            &path,
                            &PluginInstallMethod::BuiltFromSource,
                        )
                    })
                    .await;
                match result {
                    Ok(installed) => {
                        let _ = cx.update(|cx| {
                            entity.update(cx, |this, cx| {
                                this.state.plugin_install_phase =
                                    Some(PluginInstallPhase::Complete(installed));
                                this.reload_installed_plugins();
                                cx.notify();
                            })
                        });
                    }
                    Err(_) => {
                        let _ = cx.update(|cx| {
                            entity.update(cx, |this, cx| {
                                this.state.plugin_install_phase =
                                    Some(PluginInstallPhase::Error("Build failed".to_string()));
                                cx.notify();
                            })
                        });
                    }
                }
            }
        })
        .detach();
    }

    pub(crate) fn uninstall_plugin(&mut self, _index: usize, cx: &mut Context<Self>) {
        cx.notify();
    }

    pub(crate) fn remove_plugin(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(layout), Some(plugin)) =
            (self.plugin_layout(), self.state.installed_plugins.get(index))
        else {
            return;
        };
        if let Err(error) = layout.unregister_plugin(&plugin.repo_url) {
            tracing::error!("Could not remove plugin {}: {error}", plugin.name);
        }
        self.reload_installed_plugins();
        cx.notify();
    }

    // ── Version detail: plugins per version, themes shared ──────────────

    /// Open the plugin and theme page of an installed engine version.
    pub(crate) fn open_version_detail(
        &mut self,
        path: PathBuf,
        version: String,
        cx: &mut Context<Self>,
    ) {
        // A source checkout is built by the developer and loads the plugins its
        // workspace links; the Hub installs plugins into release installs only.
        if !version.eq_ignore_ascii_case("src") {
            self.state.plugin_target = Some(path.clone());
            self.reload_installed_plugins();
        }
        self.state.plugin_install_phase = None;
        self.state.theme_error = None;
        self.state.version_detail = Some(crate::core::types::VersionDetail {
            path,
            version,
            tab: crate::core::types::VersionTab::Plugins,
        });
        if self.state.registry_plugins.is_empty() {
            self.refresh_plugin_registry(cx);
        }
        if self.state.registry_themes.is_empty() {
            self.refresh_theme_registry(cx);
        }
        cx.notify();
    }

    pub(crate) fn close_version_detail(&mut self, cx: &mut Context<Self>) {
        self.state.version_detail = None;
        self.state.plugin_install_phase = None;
        cx.notify();
    }

    pub(crate) fn set_version_tab(
        &mut self,
        tab: crate::core::types::VersionTab,
        cx: &mut Context<Self>,
    ) {
        if let Some(detail) = self.state.version_detail.as_mut() {
            detail.tab = tab;
            cx.notify();
        }
    }

    pub(crate) fn refresh_theme_registry(&mut self, cx: &mut Context<Self>) {
        if self.state.theme_refresh_in_progress {
            return;
        }
        self.state.theme_refresh_in_progress = true;
        cx.notify();
        let registries = self.state.theme_registries.clone();
        let root = self.state.registries_path.clone();
        cx.spawn(async move |entity, cx| {
            let themes = cx
                .background_executor()
                .spawn(async move {
                    crate::service::theme_service::ThemeService::refresh(&registries, &root)
                })
                .await;
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    this.state.registry_themes = themes;
                    this.state.theme_refresh_in_progress = false;
                    cx.notify();
                })
            });
        })
        .detach();
    }

    pub(crate) fn install_registry_theme(&mut self, file: &str, cx: &mut Context<Self>) {
        use crate::service::theme_service::ThemeService;
        let Some(theme) = self
            .state
            .registry_themes
            .iter()
            .find(|theme| theme.file == file)
            .cloned()
        else {
            return;
        };
        let layout = pulsar_install_layout::ThemeLayout::shared();
        self.state.theme_error = ThemeService::install(&layout, &theme).err();
        self.state.installed_themes = ThemeService::installed(&layout);
        cx.notify();
    }

    pub(crate) fn remove_installed_theme(&mut self, file: &str, cx: &mut Context<Self>) {
        use crate::service::theme_service::ThemeService;
        let layout = pulsar_install_layout::ThemeLayout::shared();
        self.state.theme_error = ThemeService::remove(&layout, file).err();
        self.state.installed_themes = ThemeService::installed(&layout);
        cx.notify();
    }

    /// The engine install plugins go into and are listed from.
    pub(crate) fn plugin_layout(&self) -> Option<pulsar_install_layout::InstallLayout> {
        self.state
            .plugin_target
            .as_deref()
            .map(pulsar_install_layout::InstallLayout::new)
    }

    /// Point plugin management at another engine install.
    pub(crate) fn set_plugin_target(&mut self, install_root: PathBuf, cx: &mut Context<Self>) {
        self.state.plugin_target = Some(install_root);
        self.reload_installed_plugins();
        cx.notify();
    }

    /// Re-read the target install's plugin lock.
    pub(crate) fn reload_installed_plugins(&mut self) {
        self.state.installed_plugins = self
            .plugin_layout()
            .map(|layout| crate::service::plugin_service::installed_plugins_of(&layout))
            .unwrap_or_default();
    }

    /// Install or repair Rust (never removes an existing install), then check again.
    pub(crate) fn start_dependency_setup(&mut self, cx: &mut Context<Self>) {
        if self.state.install_progress.as_ref().is_some_and(|p| {
            matches!(p.status, InstallStatus::Downloading | InstallStatus::Installing)
        }) {
            return;
        }
        let progress = Arc::new(std::sync::Mutex::new(InstallProgress {
            logs: Vec::new(),
            progress: 0.0,
            status: InstallStatus::Downloading,
        }));
        self.state.install_progress = Some(progress.lock().unwrap().clone());
        cx.notify();
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (worker_progress, worker_finished) = (progress.clone(), finished.clone());
        let work = cx.background_executor().spawn(async move {
            let result = DependencyService::install_rust(worker_progress.clone());
            if let Err(message) = &result {
                let mut p = worker_progress.lock().unwrap();
                p.logs.push(message.clone());
                p.status = InstallStatus::Error(message.clone());
            }
            worker_finished.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        cx.spawn(async move |entity, cx| {
            // Mirror the worker's progress into the dialog while it runs.
            while !finished.load(std::sync::atomic::Ordering::SeqCst) {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;
                let snapshot = progress.lock().unwrap().clone();
                let _ = cx.update(|cx| {
                    entity.update(cx, |this, cx| {
                        this.state.install_progress = Some(snapshot);
                        cx.notify();
                    })
                });
            }
            work.await;
            let snapshot = progress.lock().unwrap().clone();
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    this.state.install_progress = Some(snapshot);
                    this.state.dependency_checking = false;
                    this.check_dependencies_async(cx);
                })
            });
        })
        .detach();
    }

    pub(crate) fn dismiss_onboarding(&mut self, cx: &mut Context<Self>) {
        self.state.ui.show_onboarding = false;
        // Onboarding is over: offer an engine, then its plugins. Only the
        // session that ran onboarding gets this.
        self.begin_setup_flow(cx);
        cx.notify();
    }

    // ── Setup after onboarding ───────────────────────────────────────────

    pub(crate) fn begin_setup_flow(&mut self, cx: &mut Context<Self>) {
        self.state.ui.setup_flow = Some(crate::core::types::SetupFlow {
            page: crate::core::types::SetupPage::Engine,
        });
        if self.state.versions.available_releases.is_empty() && !self.state.versions.fetching {
            self.refresh_versions(cx);
        }
    }

    pub(crate) fn close_setup_flow(&mut self, cx: &mut Context<Self>) {
        self.state.ui.setup_flow = None;
        self.state.plugin_install_phase = None;
        cx.notify();
    }

    /// The newest installed engine: where the setup puts plugins.
    pub(crate) fn newest_install_path(&self) -> Option<PathBuf> {
        self.state
            .versions
            .installed
            .first()
            .map(|version| version.metadata.install_path.clone())
    }

    /// Go to the plugin page for the newest install.
    pub(crate) fn setup_continue_to_plugins(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.newest_install_path() else {
            return;
        };
        self.set_plugin_target(path, cx);
        self.state.plugin_install_phase = None;
        if let Some(flow) = self.state.ui.setup_flow.as_mut() {
            flow.page = crate::core::types::SetupPage::Plugins;
        }
        if self.state.registry_plugins.is_empty() && !self.state.registry_refresh_in_progress {
            self.refresh_plugin_registry(cx);
        }
        cx.notify();
    }

    pub(crate) fn setup_back_to_engine(&mut self, cx: &mut Context<Self>) {
        if let Some(flow) = self.state.ui.setup_flow.as_mut() {
            flow.page = crate::core::types::SetupPage::Engine;
            cx.notify();
        }
    }

    pub(crate) fn finish_onboarding(&mut self, cx: &mut Context<Self>) {
        self.dismiss_onboarding(cx);
    }

    pub(crate) fn inject_notification(&mut self, invite: PendingInvite, cx: &mut Context<Self>) {
        self.state.pending_invite = Some(invite);
        cx.notify();
    }

    pub(crate) fn load_thumbnails(&mut self, cx: &mut Context<Self>) {
        if self.state.project_thumbnail_inflight == 0
            && !self.state.project_thumbnail_queue.is_empty()
        {
            let path = self.state.project_thumbnail_queue.pop_front().unwrap();
            let path_store = path.clone();
            self.state.project_thumbnail_inflight += 1;
            cx.notify();
            cx.spawn(async move |entity_proj, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { ThumbnailService::load_project_thumbnail(&path) })
                    .await;
                let _ = cx.update(|cx| {
                    entity_proj.update(cx, |this, cx| {
                        this.state.project_thumbnails.insert(path_store, result);
                        this.state.project_thumbnail_inflight -= 1;
                        this.load_thumbnails(cx);
                        cx.notify();
                    })
                });
            })
            .detach();
        }
        if self.state.template_thumbnail_inflight == 0
            && !self.state.template_thumbnail_queue.is_empty()
        {
            let template = self.state.template_thumbnail_queue.pop_front().unwrap();
            let name = template.name.clone();
            self.state.template_thumbnail_inflight += 1;
            cx.notify();
            cx.spawn(async move |entity_tmpl, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { ThumbnailService::load_template_thumbnail(&template) })
                    .await;
                let _ = cx.update(|cx| {
                    entity_tmpl.update(cx, |this, cx| {
                        this.state.template_thumbnails.insert(name, result);
                        this.state.template_thumbnail_inflight -= 1;
                        this.load_thumbnails(cx);
                        cx.notify();
                    })
                });
            })
            .detach();
        }
    }

    fn save_cloud_servers(&mut self) {
        if let Err(error) = credential_store::save_cloud_servers(
            &self.state.cloud_servers_path,
            &self.state.cloud_servers,
            &Keychain,
        ) {
            self.state.cloud_error = Some(error);
        }
    }

    // ── Version Management ──────────────────────────────────────────────

    /// The repos backing the currently selected channels (deduped).
    fn needed_repos(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for channel in &self.state.versions.selected_channels {
            if !out.contains(&channel.repo()) {
                out.push(channel.repo());
            }
        }
        out
    }

    /// Recompose `available_releases` from all sources, filtered by the
    /// selected channels and ordered newest-first by publish date.
    fn rebuild_available_releases(&mut self) {
        self.state.versions.available_releases =
            crate::service::installer_service::releases_for_channels(
                &self.state.versions.channel_sources,
                &self.state.versions.selected_channels,
            );
    }

    /// Recompute `has_more` from the sources that back the selected channels.
    fn recompute_has_more(&mut self) {
        let needed = self.needed_repos();
        self.state.versions.has_more = self
            .state
            .versions
            .channel_sources
            .iter()
            .any(|s| needed.contains(&s.repo) && s.has_more);
    }

    pub(crate) fn refresh_versions(&mut self, cx: &mut Context<Self>) {
        self.reload_installed_versions(cx);
        self.state.versions.fetching = true;
        self.state.versions.loading_more = false;
        for src in &mut self.state.versions.channel_sources {
            src.page = 0;
            src.has_more = true;
            src.loading = false;
            src.error = None;
            src.fetched.clear();
        }
        self.rebuild_available_releases();
        cx.notify();

        let repos = self.needed_repos();
        use crate::service::installer_service as svc;
        cx.spawn(async move |entity, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    repos
                        .iter()
                        .map(|repo| (*repo, svc::fetch_repo_releases_blocking(repo, 1)))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    this.state.versions.fetching = false;
                    for (repo, result) in results {
                        let Some(src) = this
                            .state
                            .versions
                            .channel_sources
                            .iter_mut()
                            .find(|s| s.repo == repo)
                        else {
                            continue;
                        };
                        match result {
                            Ok(list) => {
                                let has_more = list.len() == svc::RELEASES_PER_PAGE as usize;
                                let mut seen: std::collections::HashSet<String> =
                                    src.fetched.iter().map(|r| r.tag_name.clone()).collect();
                                for release in list {
                                    if seen.insert(release.tag_name.clone()) {
                                        src.fetched.push(release);
                                    }
                                }
                                src.page = 1;
                                src.has_more = has_more;
                                src.loading = false;
                                src.error = None;
                            }
                            Err(e) => {
                                src.error = Some(e);
                                src.loading = false;
                            }
                        }
                    }
                    this.rebuild_available_releases();
                    this.recompute_has_more();
                    this.try_install_pending_engine(cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Fetch the next page of each needed source, then recompose the list.
    pub(crate) fn load_more_releases(&mut self, cx: &mut Context<Self>) {
        if self.state.versions.fetching || self.state.versions.loading_more {
            return;
        }
        let needed = self.needed_repos();
        let targets: Vec<(&'static str, u32)> = self
            .state
            .versions
            .channel_sources
            .iter()
            .filter(|s| needed.contains(&s.repo) && s.has_more)
            .map(|s| (s.repo, s.page + 1))
            .collect();
        if targets.is_empty() {
            self.state.versions.has_more = false;
            return;
        }

        self.state.versions.loading_more = true;
        for src in &mut self.state.versions.channel_sources {
            if needed.contains(&src.repo) {
                src.loading = true;
            }
        }
        cx.notify();

        use crate::service::installer_service as svc;
        cx.spawn(async move |entity, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    targets
                        .iter()
                        .map(|(repo, page)| (*repo, svc::fetch_repo_releases_blocking(repo, *page)))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    this.state.versions.loading_more = false;
                    for (repo, result) in results {
                        let Some(src) = this
                            .state
                            .versions
                            .channel_sources
                            .iter_mut()
                            .find(|s| s.repo == repo)
                        else {
                            continue;
                        };
                        match result {
                            Ok(list) => {
                                let page = src.page + 1;
                                let has_more = list.len() == svc::RELEASES_PER_PAGE as usize;
                                let mut seen: std::collections::HashSet<String> =
                                    src.fetched.iter().map(|r| r.tag_name.clone()).collect();
                                for release in list {
                                    if seen.insert(release.tag_name.clone()) {
                                        src.fetched.push(release);
                                    }
                                }
                                src.page = page;
                                src.has_more = has_more;
                                src.loading = false;
                                src.error = None;
                            }
                            Err(e) => {
                                src.error = Some(e);
                                src.loading = false;
                            }
                        }
                    }
                    this.rebuild_available_releases();
                    this.recompute_has_more();
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Toggle a release channel on/off and recompose the visible list.
    pub(crate) fn toggle_channel(
        &mut self,
        channel: crate::service::installer_service::ReleaseChannel,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        if selected {
            let v = &mut self.state.versions;
            if !v.selected_channels.contains(&channel) {
                v.selected_channels.push(channel);
            }
        } else {
            self.state
                .versions
                .selected_channels
                .retain(|c| *c != channel);
        }
        self.rebuild_available_releases();
        self.recompute_has_more();

        // If a newly-enabled channel's source repo was never fetched (e.g.
        // Nightly, which is off by default), go fetch its first page now.
        let needed = self.needed_repos();
        let to_fetch: Vec<&'static str> = self
            .state
            .versions
            .channel_sources
            .iter()
            .filter(|s| {
                needed.contains(&s.repo) && s.page == 0 && s.fetched.is_empty() && !s.loading
            })
            .map(|s| s.repo)
            .collect();
        if !to_fetch.is_empty() {
            self.state.versions.fetching = true;
            for src in &mut self.state.versions.channel_sources {
                if to_fetch.contains(&src.repo) {
                    src.loading = true;
                }
            }
            use crate::service::installer_service as svc;
            cx.spawn(async move |entity, cx| {
                let results = cx
                    .background_executor()
                    .spawn(async move {
                        to_fetch
                            .iter()
                            .map(|repo| (*repo, svc::fetch_repo_releases_blocking(repo, 1)))
                            .collect::<Vec<_>>()
                    })
                    .await;
                let _ = cx.update(|cx| {
                    entity.update(cx, |this, cx| {
                        this.state.versions.fetching = false;
                        for (repo, result) in results {
                            let Some(src) = this
                                .state
                                .versions
                                .channel_sources
                                .iter_mut()
                                .find(|s| s.repo == repo)
                            else {
                                continue;
                            };
                            match result {
                                Ok(list) => {
                                    let has_more = list.len() == svc::RELEASES_PER_PAGE as usize;
                                    let mut seen: std::collections::HashSet<String> =
                                        src.fetched.iter().map(|r| r.tag_name.clone()).collect();
                                    for release in list {
                                        if seen.insert(release.tag_name.clone()) {
                                            src.fetched.push(release);
                                        }
                                    }
                                    src.page = 1;
                                    src.has_more = has_more;
                                    src.loading = false;
                                    src.error = None;
                                }
                                Err(e) => {
                                    src.error = Some(e);
                                    src.loading = false;
                                }
                            }
                        }
                        this.rebuild_available_releases();
                        this.recompute_has_more();
                        cx.notify();
                    });
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// The engine version a project requires, if its `Pulsar.toml` declares one.
    pub(crate) fn required_engine_for_project(&self, path: &std::path::Path) -> Option<String> {
        ProjectService::project_engine_version(path)
    }

    /// Whether the currently installed engine(s) satisfy the project requirement.
    pub(crate) fn engine_requirement_satisfied(&self, required: &str) -> bool {
        crate::service::installer_service::any_installed_satisfies(
            &self.state.versions.installed,
            required,
        )
    }

    /// `Some(required)` if `path` needs an engine version we don't have installed.
    pub(crate) fn missing_engine_for_project(&self, path: &std::path::Path) -> Option<String> {
        let required = self.required_engine_for_project(path)?;
        if self.engine_requirement_satisfied(&required) {
            None
        } else {
            Some(required)
        }
    }

    pub(crate) fn request_engine_install(
        &mut self,
        project_path: std::path::PathBuf,
        required: String,
        cx: &mut Context<Self>,
    ) {
        self.open_engine_prompt(project_path, required, false, cx);
    }

    /// Let the user move a project to any other engine version.
    pub(crate) fn request_engine_switch(
        &mut self,
        project_path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let required = self
            .required_engine_for_project(&project_path)
            .unwrap_or_default();
        self.open_engine_prompt(project_path, required, true, cx);
        self.load_engine_choices(cx);
    }

    fn open_engine_prompt(
        &mut self,
        project_path: std::path::PathBuf,
        required: String,
        switching: bool,
        cx: &mut Context<Self>,
    ) {
        let project_name = project_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| project_path.to_string_lossy().to_string());
        self.state.ui.engine_prompt = Some(crate::core::types::EnginePrompt {
            project_name,
            project_path: project_path.to_string_lossy().to_string(),
            required,
            switching,
            choosing: switching,
            switch_to: None,
            error: None,
        });
        cx.notify();
    }

    pub(crate) fn close_engine_prompt(&mut self, cx: &mut Context<Self>) {
        self.state.ui.engine_prompt = None;
        cx.notify();
    }

    /// Leave the prompt for the Engine Versions screen, where a source build is added.
    pub(crate) fn open_versions_from_prompt(&mut self, cx: &mut Context<Self>) {
        self.state.ui.engine_prompt = None;
        // An engine's own page would cover the list.
        self.state.version_detail = None;
        self.state.ui.view = EntryScreenView::Versions;
        self.load_engine_choices(cx);
        cx.notify();
    }

    /// Fetch the releases on offer unless they are here or on their way.
    fn load_engine_choices(&mut self, cx: &mut Context<Self>) {
        if self.state.versions.available_releases.is_empty() && !self.state.versions.fetching {
            self.refresh_versions(cx);
        }
    }

    /// Open or close the prompt's list of other engine versions.
    pub(crate) fn toggle_engine_choices(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.state.ui.engine_prompt.as_mut() else {
            return;
        };
        prompt.choosing = !prompt.choosing;
        prompt.error = None;
        if prompt.choosing {
            self.load_engine_choices(cx);
        }
        cx.notify();
    }

    /// Ask for the final confirmation before moving to `choice`; `None` goes
    /// back to the prompt.
    pub(crate) fn confirm_engine_switch(
        &mut self,
        choice: Option<crate::service::engine_switch::EngineChoice>,
        cx: &mut Context<Self>,
    ) {
        if let Some(prompt) = self.state.ui.engine_prompt.as_mut() {
            prompt.choosing = prompt.switching;
            prompt.switch_to = choice;
            cx.notify();
        }
    }

    /// Point the project at the confirmed version, downloading it if needed.
    pub(crate) fn switch_engine_from_prompt(&mut self, cx: &mut Context<Self>) {
        use crate::service::engine_switch;
        let Some(prompt) = self.state.ui.engine_prompt.as_mut() else {
            return;
        };
        let Some(choice) = prompt.switch_to.take() else {
            return;
        };
        if let Err(e) = engine_switch::set_project_engine_version(
            std::path::Path::new(&prompt.project_path),
            &engine_switch::requirement_for(&choice.version),
        ) {
            tracing::error!("Failed to switch the engine version: {}", e);
            prompt.error = Some(e);
            cx.notify();
            return;
        }
        self.state.ui.engine_prompt = None;
        // The tag itself, not "whatever satisfies the new requirement": a
        // numbered requirement is a minimum and would pick the newest release.
        if !choice.installed {
            self.install_release_by_tag(choice.version, cx);
        }
        cx.notify();
    }

    /// Close the prompt and begin installing an engine that satisfies `required`.
    pub(crate) fn install_engine_from_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.state.ui.engine_prompt.take() else {
            return;
        };
        let required = prompt.required.clone();
        // If the project pins a nightly, make sure the nightly channel is enabled.
        if required.to_lowercase().starts_with("nightly-")
            && !self
                .state
                .versions
                .selected_channels
                .contains(&crate::service::installer_service::ReleaseChannel::Nightly)
        {
            self.toggle_channel(
                crate::service::installer_service::ReleaseChannel::Nightly,
                true,
                cx,
            );
        }
        self.state.ui.pending_engine_install = Some(required);
        if self.state.versions.available_releases.is_empty() && !self.state.versions.fetching {
            self.refresh_versions(cx);
        }
        self.try_install_pending_engine(cx);
        cx.notify();
    }

    /// If there's a pending engine install and a satisfying release is loaded,
    /// install it.
    fn try_install_pending_engine(&mut self, cx: &mut Context<Self>) {
        let Some(required) = self.state.ui.pending_engine_install.clone() else {
            return;
        };
        if self.engine_requirement_satisfied(&required) {
            self.state.ui.pending_engine_install = None;
            return;
        }
        let Some(tag) = self.pick_engine_tag(&required) else {
            return;
        };
        self.state.ui.pending_engine_install = None;
        self.install_release_by_tag(tag, cx);
    }

    fn pick_engine_tag(&self, required: &str) -> Option<String> {
        crate::service::installer_service::pick_release_tag(
            &self.state.versions.available_releases,
            required,
        )
    }

    /// Open the full-screen release-notes modal for the given installed engine version.
    pub(crate) fn open_release_notes(&mut self, version: String, cx: &mut Context<Self>) {
        self.state.ui.release_notes_modal = Some(crate::core::types::ReleaseNotesModal {
            title: format!("Release Notes · {}", version),
            body: "Loading release notes…".to_string(),
        });
        cx.notify();

        cx.spawn(async move |entity, cx| {
            let version = version.clone();
            let body = cx
                .background_executor()
                .spawn(async move {
                    crate::service::installer_service::release_notes_for_version(&version)
                })
                .await;
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    if let Some(modal) = &mut this.state.ui.release_notes_modal {
                        modal.body = body;
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(crate) fn close_release_notes_modal(&mut self, cx: &mut Context<Self>) {
        self.state.ui.release_notes_modal = None;
        cx.notify();
    }

    /// Start downloading + extracting the given release, driven by the tag name.
    pub(crate) fn install_release_by_tag(&mut self, tag: String, cx: &mut Context<Self>) {
        let Some(release) = self
            .state
            .versions
            .available_releases
            .iter()
            .find(|r| r.tag_name == tag)
            .cloned()
        else {
            return;
        };
        let Some(asset) = crate::service::installer_service::find_platform_asset(&release) else {
            return;
        };
        let url = asset.browser_download_url.clone();
        let digest = asset.digest.clone();
        let dest = crate::service::installer_service::version_install_path(&tag);
        let dl_id = format!("engine-{}", tag);

        let dm_view = self.state.download_manager_view.clone();
        // A second download would write to the same files.
        if dm_view.read(cx).is_downloading(&dl_id) {
            return;
        }
        dm_view.update(cx, |view, cx| {
            view.add_item(crate::core::types::DownloadItem {
                id: dl_id.clone(),
                kind: crate::core::types::DownloadKind::EngineVersion {
                    version: tag.clone(),
                },
                status: crate::core::types::DownloadStatus::Downloading {
                    bytes_downloaded: 0,
                    total_bytes: 0,
                    speed_bps: 0,
                },
                started_at: std::time::Instant::now(),
            });
            cx.notify();
        });
        self.state.versions.install_state =
            crate::service::installer_service::VersionInstallState::Downloading {
                version: tag.clone(),
                progress: 0.0,
            };
        cx.notify();

        cx.spawn(async move |entity, cx| {
            let dl_tag = tag.clone();
            let progress = std::sync::Arc::new(parking_lot::Mutex::new(
                crate::service::installer_service::DownloadProgress::default(),
            ));
            let progress_clone = progress.clone();

            let _download_task = cx.background_executor().spawn(async move {
                crate::service::installer_service::download_and_extract_with_progress(
                    &url,
                    &dest,
                    &dl_tag,
                    progress_clone,
                    digest.as_deref(),
                )
            });

            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;

                let snapshot = {
                    let p = progress.lock();
                    (
                        p.bytes_downloaded,
                        p.total_bytes,
                        p.speed_bps,
                        p.done,
                        p.error.clone(),
                    )
                };
                let (bytes, total, speed, done, _error) = snapshot;
                let _ = cx.update(|cx| {
                    let _ = entity.update(cx, |this, cx| {
                        if !done {
                            dm_view.update(cx, |view, cx| {
                                view.update_progress(&dl_id, bytes, total, speed);
                                cx.notify();
                            });
                        }
                        cx.notify();
                    });
                });

                if done {
                    break;
                }
            }

            let _ = cx.update(|cx| {
                let _ = entity.update(cx, |this, cx| {
                    let p = progress.lock();
                    if let Some(ref e) = p.error {
                        dm_view.update(cx, |view, cx| {
                            view.fail(&dl_id, e.clone());
                            cx.notify();
                        });
                        this.state.versions.install_state =
                            crate::service::installer_service::VersionInstallState::Error {
                                version: tag.clone(),
                                message: e.clone(),
                            };
                    } else {
                        dm_view.update(cx, |view, cx| {
                            view.complete(&dl_id);
                            cx.notify();
                        });
                        this.state.versions.install_state =
                            crate::service::installer_service::VersionInstallState::Complete {
                                version: tag.clone(),
                            };
                        this.reload_installed_versions(cx);
                        if this.state.ui.setup_flow.as_ref().is_some_and(|flow| {
                            flow.page == crate::core::types::SetupPage::Engine
                        }) {
                            this.setup_continue_to_plugins(cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(crate) fn install_latest_version(&mut self, cx: &mut Context<Self>) {
        if let Some(release) = self.state.versions.available_releases.first().cloned() {
            let tag = release.tag_name.clone();
            if let Some(asset) = crate::service::installer_service::find_platform_asset(&release) {
                let url = asset.browser_download_url.clone();
                let digest = asset.digest.clone();
                let dest = crate::service::installer_service::version_install_path(&tag);

                self.state.versions.install_state =
                    crate::service::installer_service::VersionInstallState::Downloading {
                        version: tag.clone(),
                        progress: 0.0,
                    };
                cx.notify();

                cx.spawn(async move |entity, cx| {
                    let dl_tag = tag.clone();
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            crate::service::installer_service::download_and_extract_blocking(
                                &url,
                                &dest,
                                &dl_tag,
                                |_| {},
                                digest.as_deref(),
                            )
                        })
                        .await;
                    let _ = cx.update(|cx| {
                        entity.update(cx, |this, cx| {
                            match result {
                                Ok(()) => {
                                    this.state.versions.install_state =
                                        crate::service::installer_service::VersionInstallState::Complete {
                                            version: tag,
                                        };
                                    this.reload_installed_versions(cx);
                                }
                                Err(e) => {
                                    this.state.versions.install_state =
                                        crate::service::installer_service::VersionInstallState::Error {
                                            version: tag,
                                            message: e,
                                        };
                                }
                            }
                            cx.notify();
                        });
                    });
                })
                .detach();
            }
        }
    }

    /// Ask before removing an engine; `confirm_remove_version` does the work.
    pub(crate) fn request_remove_version(&mut self, version: &str, cx: &mut Context<Self>) {
        let Some(engine) = self
            .state
            .versions
            .installed
            .iter()
            .find(|v| v.metadata.version == version)
        else {
            return;
        };
        let path = engine.metadata.install_path.clone();
        let projects = self
            .state
            .recent_projects
            .projects
            .iter()
            .filter(|project| {
                self.required_engine_for_project(Path::new(&project.path))
                    .and_then(|required| self.installed_engine_dir_satisfying(&required))
                    .is_some_and(|dir| dir == path)
            })
            .map(|project| project.name.clone())
            .collect();
        self.state.ui.pending_engine_removal = Some(PendingEngineRemoval {
            version: version.to_string(),
            size_bytes: engine.disk_size_bytes,
            path,
            projects,
            removing: false,
            error: None,
        });
        cx.notify();
    }

    pub(crate) fn cancel_remove_version(&mut self, cx: &mut Context<Self>) {
        // A removal in progress cannot be called off, so keep the dialog up.
        if self
            .state
            .ui
            .pending_engine_removal
            .as_ref()
            .is_some_and(|pending| !pending.removing)
        {
            self.state.ui.pending_engine_removal = None;
            cx.notify();
        }
    }

    pub(crate) fn confirm_remove_version(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.state.ui.pending_engine_removal.as_mut() else {
            return;
        };
        if pending.removing {
            return;
        }
        if pending.version.eq_ignore_ascii_case("src") {
            // The "src" entry is a configured path, not a directory to delete.
            match std::fs::remove_file(&self.state.src_engine_config_path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    pending.error = Some(format!("Could not forget the source folder: {e}"));
                }
                _ => {
                    self.state.src_engine_path = None;
                    self.state.ui.pending_engine_removal = None;
                    self.reload_installed_versions(cx);
                }
            }
            cx.notify();
            return;
        }
        pending.removing = true;
        pending.error = None;
        let path = pending.path.clone();
        let project_dirs: Vec<PathBuf> = self
            .state
            .recent_projects
            .projects
            .iter()
            .map(|project| PathBuf::from(&project.path))
            .collect();
        self.state.engine_size_task = None;
        cx.notify();
        cx.spawn(async move |entity, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    crate::service::installer_service::remove_version(&path, &project_dirs)
                })
                .await;
            let _ = cx.update(|cx| {
                entity.update(cx, |this, cx| {
                    match result {
                        Ok(()) => this.state.ui.pending_engine_removal = None,
                        Err(error) => {
                            if let Some(pending) = this.state.ui.pending_engine_removal.as_mut() {
                                pending.removing = false;
                                pending.error = Some(error);
                            }
                        }
                    }
                    this.reload_installed_versions(cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }
}

impl Render for EntryScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.state.auth.device_code.is_none() && self.state.ui.auth_device_modal_shown {
            self.state.ui.auth_device_modal_shown = false;
            window.close_modal(cx);
        }
        if let Some(ref code) = self.state.auth.device_code {
            if !self.state.ui.auth_device_modal_shown {
                self.state.ui.auth_device_modal_shown = true;
                let url = self
                    .state
                    .auth
                    .device_verification_url
                    .as_deref()
                    .unwrap_or("https://github.com/login/device")
                    .to_string();
                ui_auth::modal::open_device_code_modal(code, &url, window, cx);
            }
        }
        crate::screen::layout::render_layout(self, window, cx)
    }
}

mod layout;

impl EventEmitter<ProjectSelected> for EntryScreen {}
impl EventEmitter<GitManagerRequested> for EntryScreen {}
impl EventEmitter<SettingsRequested> for EntryScreen {}
impl EventEmitter<FabSearchRequested> for EntryScreen {}

/// Sets its flag when dropped, so background work stops with the task that
/// started it.
#[derive(Default)]
struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[cfg(target_os = "windows")]
fn native_plugin_ext() -> &'static str {
    "dll"
}
#[cfg(target_os = "macos")]
fn native_plugin_ext() -> &'static str {
    "dylib"
}
#[cfg(target_os = "linux")]
fn native_plugin_ext() -> &'static str {
    "so"
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, fs, path::PathBuf};

    use super::{
        apply_git_status_if_current, git_fetch_paths, git_fetch_status, next_git_status_generation,
        GitFetchStatus,
    };
    use crate::service::project_service::{ProjectService, RecentProject};

    fn tracking_snapshot(behind: usize) -> ui_git_manager::TrackingSnapshot {
        ui_git_manager::TrackingSnapshot {
            branch: "main".to_string(),
            upstream_oid: Some("0123456789abcdef".to_string()),
            behind,
        }
    }

    #[test]
    fn git_fetch_result_maps_to_card_status() {
        let mut untracked = tracking_snapshot(0);
        untracked.upstream_oid = None;
        assert!(matches!(
            git_fetch_status(Ok(ui_git_manager::AutoFetchOutcome::Fetched(untracked))),
            Some(GitFetchStatus::NotStarted)
        ));
        assert!(matches!(
            git_fetch_status(Ok(ui_git_manager::AutoFetchOutcome::Fetched(
                tracking_snapshot(0)
            ))),
            Some(GitFetchStatus::UpToDate)
        ));
        assert!(matches!(
            git_fetch_status(Ok(ui_git_manager::AutoFetchOutcome::Fetched(
                tracking_snapshot(3)
            ))),
            Some(GitFetchStatus::UpdatesAvailable(3))
        ));
        assert!(git_fetch_status(Ok(ui_git_manager::AutoFetchOutcome::Busy)).is_none());
        assert!(matches!(
            git_fetch_status(Err(git2::Error::from_str("network unavailable"))),
            Some(GitFetchStatus::Error(message)) if message == "network unavailable"
        ));
    }

    #[test]
    fn stale_git_status_result_does_not_replace_newer_operation() {
        let key = "C:/projects/game";
        let repository_key = PathBuf::from("C:/projects/game/.git");
        let mut statuses = HashMap::from([(key.to_string(), GitFetchStatus::Fetching)]);
        let mut generations = HashMap::new();
        let stale_generation = next_git_status_generation(&mut generations, &repository_key);
        let current_generation = next_git_status_generation(&mut generations, &repository_key);

        assert!(!apply_git_status_if_current(
            &mut statuses,
            &generations,
            key.to_string(),
            &repository_key,
            stale_generation,
            Some(GitFetchStatus::UpdatesAvailable(2)),
        ));
        assert!(matches!(statuses.get(key), Some(GitFetchStatus::Fetching)));

        assert!(apply_git_status_if_current(
            &mut statuses,
            &generations,
            key.to_string(),
            &repository_key,
            current_generation,
            Some(GitFetchStatus::UpToDate),
        ));
        assert!(matches!(statuses.get(key), Some(GitFetchStatus::UpToDate)));
    }

    #[test]
    fn busy_git_fetch_leaves_current_status_unchanged() {
        let key = "C:/projects/game";
        let repository_key = PathBuf::from("C:/projects/game/.git");
        let mut statuses = HashMap::from([(key.to_string(), GitFetchStatus::UpdatesAvailable(1))]);
        let generations = HashMap::new();

        assert!(!apply_git_status_if_current(
            &mut statuses,
            &generations,
            key.to_string(),
            &repository_key,
            0,
            None,
        ));
        assert!(matches!(
            statuses.get(key),
            Some(GitFetchStatus::UpdatesAvailable(1))
        ));
    }

    #[test]
    fn bulk_fetch_discovers_parent_repository_despite_stale_non_git_flag() {
        let temp = tempfile::tempdir().expect("create temp directory");
        git2::Repository::init(temp.path()).expect("initialize parent repository");
        let project_path = temp.path().join("nested-project");
        fs::create_dir(&project_path).expect("create nested project directory");
        let project_path_string = project_path.to_string_lossy().into_owned();
        let projects = [RecentProject {
            name: "nested-project".to_string(),
            path: project_path_string.clone(),
            last_opened: None,
            is_git: false,
        }];

        let paths = git_fetch_paths(&projects);

        assert_eq!(paths, vec![(project_path_string, project_path.clone())]);
        assert!(ProjectService::is_git_repo(&project_path));
        assert_eq!(
            ui_git_manager::canonical_repository_path(&project_path)
                .expect("discover repository from project subdirectory"),
            ui_git_manager::canonical_repository_path(temp.path())
                .expect("resolve parent repository identity"),
        );
    }

    #[test]
    fn repository_aliases_share_generation_but_keep_separate_status_keys() {
        let temp = tempfile::tempdir().expect("create temp directory");
        git2::Repository::init(temp.path()).expect("initialize repository");
        let nested_path = temp.path().join("nested-project");
        fs::create_dir(&nested_path).expect("create nested project directory");
        let root_repository_key = ui_git_manager::canonical_repository_path(temp.path())
            .expect("resolve root repository identity");
        let nested_repository_key = ui_git_manager::canonical_repository_path(&nested_path)
            .expect("resolve nested repository identity");
        let root_status_key = temp.path().to_string_lossy().into_owned();
        let nested_status_key = nested_path.to_string_lossy().into_owned();
        let mut statuses = HashMap::from([
            (root_status_key.clone(), GitFetchStatus::Fetching),
            (nested_status_key.clone(), GitFetchStatus::Fetching),
        ]);
        let mut generations = HashMap::new();

        assert_eq!(root_repository_key, nested_repository_key);
        let stale_generation = next_git_status_generation(&mut generations, &root_repository_key);
        let current_generation =
            next_git_status_generation(&mut generations, &nested_repository_key);

        assert!(!apply_git_status_if_current(
            &mut statuses,
            &generations,
            root_status_key.clone(),
            &root_repository_key,
            stale_generation,
            Some(GitFetchStatus::UpdatesAvailable(2)),
        ));
        assert!(apply_git_status_if_current(
            &mut statuses,
            &generations,
            nested_status_key.clone(),
            &nested_repository_key,
            current_generation,
            Some(GitFetchStatus::UpToDate),
        ));
        assert!(matches!(
            statuses.get(&root_status_key),
            Some(GitFetchStatus::Fetching)
        ));
        assert!(matches!(
            statuses.get(&nested_status_key),
            Some(GitFetchStatus::UpToDate)
        ));
    }
}
