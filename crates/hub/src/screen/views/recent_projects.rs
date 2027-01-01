use gpui::prelude::*;
use gpui::*;
use std::path::{Path, PathBuf};
use ui::{Sizable as _, 
    button::Button, button::ButtonVariants as _, h_flex, menu::context_menu::ContextMenuExt as _,
    menu::PopupMenu, v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, StyledExt,
};

use crate::core::state::ProjectFilter;
use crate::core::types::{EntryScreenView, GitFetchStatus, ProjectActivity};
use crate::screen::EntryScreen;
use crate::service::installer_service::{is_src_version, version_label};
use crate::service::project_service::RecentProject;
use crate::util::formatters::format_timestamp;
use crate::util::path_helpers::normalize_project_path;

pub fn render_recent_projects(
    screen: &mut EntryScreen,
    available_width: f32,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let columns = screen.calculate_columns(px(available_width + 220.0 + 64.0));

    let total_count = screen.state.recent_projects.projects.len();
    let query = screen
        .state
        .input
        .project_search_query
        .trim()
        .to_lowercase();
    let is_filtering = !query.is_empty();
    let filter = screen.state.ui.project_filter;
    let grid = screen.state.ui.projects_grid;
    let projects: Vec<RecentProject> = screen
        .state
        .recent_projects
        .projects
        .clone()
        .into_iter()
        .filter(|project| {
            !is_filtering
                || project.name.to_lowercase().contains(&query)
                || project.path.to_lowercase().contains(&query)
        })
        .filter(|project| match filter {
            ProjectFilter::All => true,
            ProjectFilter::Updates => matches!(
                screen.state.git_fetch_statuses.lock().get(&project.path),
                Some(GitFetchStatus::UpdatesAvailable(_))
            ),
            ProjectFilter::NeedsEngine => screen
                .missing_engine_for_project(Path::new(&project.path))
                .is_some(),
        })
        .collect();
    // Timestamps are "%Y-%m-%d %H:%M", so they order as text.
    let last_opened = screen
        .state
        .recent_projects
        .projects
        .iter()
        .filter(|project| project.last_opened.is_some())
        .max_by(|a, b| a.last_opened.cmp(&b.last_opened))
        .cloned()
        .filter(|_| !is_filtering && filter == ProjectFilter::All);
    let project_count = projects.len();
    let is_empty = total_count == 0;
    let no_matches = !is_empty && project_count == 0;

    v_flex()
        .w_full()
        .px_8()
        .pt_5()
        .pb_6()
        .children(last_opened.map(|project| {
            let activity = screen.project_activity(Path::new(&project.path), cx);
            v_flex()
                .w_full()
                .mb_5()
                .gap_2()
                .child(render_continue_card(&project, activity.as_ref(), cx))
                .children(
                    render_activity(activity.as_ref(), &theme)
                        .map(|activity| div().w_full().px_4().child(activity)),
                )
        }))
        .child(
            h_flex()
                .w_full()
                .pb_4()
                .gap_3()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .text_2xl()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(theme.foreground)
                        .child("Projects"),
                )
                .child(
                    div()
                        .w(px(260.))
                        .child(ui::input::Input::new(&screen.inputs().project_search.clone())),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(if is_filtering {
                            format!("{} of {} project{}", project_count, total_count,
                                if total_count == 1 { "" } else { "s" })
                        } else {
                            format!(
                                "{} project{}",
                                project_count,
                                if project_count == 1 { "" } else { "s" }
                            )
                        }),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(view_button("view-list", "List", IconName::List, !grid).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.state.ui.projects_grid = false;
                                cx.notify();
                            },
                        )))
                        .child(view_button("view-grid", "Grid", IconName::LayoutDashboard, grid).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.state.ui.projects_grid = true;
                                cx.notify();
                            },
                        ))),
                )
                .child(
                    Button::new("refresh-projects")
                        .icon(IconName::Refresh)
                        .compact()
                        .ghost()
                        .disabled(screen.state.is_fetching_updates)
                        .tooltip("Check for git updates")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.start_git_fetch_all(cx);
                        })),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .pb_4()
                .gap_2()
                .items_center()
                .children(
                    [
                        ("filter-all", "All", ProjectFilter::All),
                        ("filter-updates", "Updates", ProjectFilter::Updates),
                        ("filter-engine", "Needs engine", ProjectFilter::NeedsEngine),
                    ]
                    .map(|(id, label, value)| {
                        choice_button(id, label, filter == value).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.state.ui.project_filter = value;
                                cx.notify();
                            },
                        ))
                    }),
                )
                .child(div().flex_1())
                .child(
                    Button::new("home-clone-git")
                        .icon(IconName::GitBranch)
                        .label("Clone from Git")
                        .compact()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_clone_git_modal(cx);
                        })),
                )
                .child(
                    Button::new("home-open-folder")
                        .icon(IconName::FolderOpen)
                        .label("Open folder")
                        .compact()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_folder_dialog(cx);
                        })),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .when(is_empty, |this| {
                    this.child(
                        v_flex()
                            .w_full()
                            .min_h(px(190.))
                            .items_center()
                            .justify_center()
                            .gap_3()
                            .child(
                                Icon::new(IconName::FolderOpen)
                                    .size(px(48.))
                                    .text_color(theme.muted_foreground.opacity(0.4)),
                            )
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child("No projects yet"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground.opacity(0.7))
                                    .child("Open a folder or choose a template to get started"),
                            ),
                    )
                })
                .when(no_matches, |this| {
                    this.child(
                        v_flex()
                            .w_full()
                            .min_h(px(140.))
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .child(
                                Icon::new(IconName::Search)
                                    .size(px(36.))
                                    .text_color(theme.muted_foreground.opacity(0.4)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(if is_filtering {
                                        format!("No projects match \u{201C}{}\u{201D}", query)
                                    } else if filter == ProjectFilter::Updates {
                                        "No projects have updates".to_string()
                                    } else {
                                        "No projects need an engine".to_string()
                                    }),
                            ),
                    )
                })
                .when(!is_empty && !no_matches && grid, |this| {
                    this.child(
                        h_flex().flex_wrap().gap_6().children(
                            projects
                                .iter()
                                .map(|project| render_project_card(screen, project, columns, cx)),
                        ),
                    )
                })
                .when(!is_empty && !no_matches && !grid, |this| {
                    this.child(
                        v_flex().w_full().gap_2().children(
                            projects
                                .iter()
                                .map(|project| render_project_row(screen, project, cx)),
                        ),
                    )
                }),
        )
}

/// One half of the List/Grid switch, sized to be easy to see and hit.
fn view_button(id: &'static str, label: &'static str, icon: IconName, selected: bool) -> Button {
    let button = Button::new(id).icon(icon).label(label).large();
    if selected {
        button.primary()
    } else {
        button.ghost()
    }
}

/// A compact toggle for the filters.
fn choice_button(id: &'static str, label: &'static str, selected: bool) -> Button {
    let button = Button::new(id).label(label).compact();
    if selected {
        button.primary()
    } else {
        button.ghost()
    }
}

/// The icon and label of the project's Play button, which stops the engine's build while it runs.
fn play_button(activity: Option<&ProjectActivity>) -> (IconName, &'static str) {
    match activity {
        Some(ProjectActivity::Building { .. }) => (IconName::Square, "Stop build"),
        _ => (IconName::Play, "Open project"),
    }
}

/// What the project is busy with, for the space below it: the progress of the engine's build, why
/// it did not open, or that its editor is running.
fn render_activity(activity: Option<&ProjectActivity>, theme: &ui::Theme) -> Option<AnyElement> {
    let (text, color, bar) = match activity? {
        ProjectActivity::Building { fraction, step } => (
            format!("Building the engine · {step}"),
            theme.muted_foreground,
            Some(*fraction),
        ),
        ProjectActivity::Failed(error) => (
            error.lines().next().unwrap_or("It did not open").to_string(),
            theme.danger,
            None,
        ),
        ProjectActivity::Running => ("Editor running".to_string(), theme.muted_foreground, None),
    };
    let percent = bar.flatten().map(|f| format!("{}%", (f * 100.0) as u32));
    Some(
        v_flex()
            .w_full()
            .gap_1()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .text_xs()
                    .text_color(color)
                    .child(div().flex_1().min_w_0().truncate().child(text))
                    .children(percent.map(|percent| div().flex_shrink_0().child(percent))),
            )
            .children(bar.map(|fraction| {
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(theme.border)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(theme.primary)
                            .w(relative(fraction.unwrap_or(0.0))),
                    )
            }))
            .into_any_element(),
    )
}

fn render_continue_card(
    project: &RecentProject,
    activity: Option<&ProjectActivity>,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    let menu = project_menu(cx.entity().downgrade(), project.path.clone());
    let theme = cx.theme();
    let path_open = project.path.clone();
    let path_git = project.path.clone();
    let (play_icon, play_label) = play_button(activity);

    h_flex()
        .id("continue-card")
        .w_full()
        .p_4()
        .gap_3()
        .items_center()
        .rounded_xl()
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary.opacity(0.08))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("CONTINUE"),
                )
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(project.name.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(normalize_project_path(&project.path)),
                ),
        )
        .child(
            Button::new("continue-git")
                .icon(IconName::GitBranch)
                .label("Git")
                .compact()
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_git_manager(PathBuf::from(&path_git), cx);
                })),
        )
        .child(
            Button::new("continue-open")
                .icon(play_icon)
                .label(play_label)
                .primary()
                .compact()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_or_stop_project(PathBuf::from(&path_open), cx);
                })),
        )
        .context_menu(menu)
}

/// The right-click menu shared by project rows and cards.
fn project_menu(
    weak: WeakEntity<EntryScreen>,
    path: String,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let m_path = path;
    move |mut menu: PopupMenu, _window: &mut Window, _cx: &mut Context<PopupMenu>| {
        let (w, p) = (weak.clone(), m_path.clone());
        menu = menu.menu_handler_with_icon("Open", IconName::Play, move |_, cx| {
            let _ = w.update(cx, |this, cx| this.launch_project(PathBuf::from(&p), cx));
        });
        let (w, p) = (weak.clone(), m_path.clone());
        menu = menu.menu_handler_with_icon("Git Manager", IconName::GitBranch, move |_, cx| {
            let _ = w.update(cx, |this, cx| this.open_git_manager(PathBuf::from(&p), cx));
        });
        let (w, p) = (weak.clone(), m_path.clone());
        menu = menu.menu_handler_with_icon("Project Settings", IconName::Settings, move |_, cx| {
            let _ = w.update(cx, |this, cx| {
                this.open_project_settings(PathBuf::from(&p), cx)
            });
        });
        let (w, p) = (weak.clone(), m_path.clone());
        menu = menu.menu_handler_with_icon(
            "Switch Engine Version…",
            IconName::Refresh,
            move |_, cx| {
                let _ = w.update(cx, |this, cx| {
                    this.request_engine_switch(PathBuf::from(&p), cx)
                });
            },
        );
        menu = menu.separator();
        let (w, p) = (weak.clone(), m_path.clone());
        menu = menu.menu_handler_with_icon("Move…", IconName::Folder, move |_, cx| {
            let _ = w.update(cx, |this, cx| this.move_project(PathBuf::from(&p), cx));
        });
        let p = m_path.clone();
        menu = menu.menu_handler_with_icon(
            "Reveal in File Explorer",
            IconName::FolderOpen,
            move |_, _| {
                let _ = open::that(&p);
            },
        );
        let p = m_path.clone();
        menu = menu.menu_handler_with_icon("Copy Path", IconName::Copy, move |_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(p.clone()));
        });
        menu = menu.separator();
        let (w, p) = (weak.clone(), m_path.clone());
        menu = menu.menu_handler_with_icon("Remove from Recent", IconName::Close, move |_, cx| {
            let _ = w.update(cx, |this, cx| {
                this.remove_recent_project(&p, cx);
            });
        });
        menu
    }
}

/// Git status of a project, when it is a repository.
fn project_git_status(
    screen: &EntryScreen,
    project: &RecentProject,
) -> Option<GitFetchStatus> {
    let statuses = screen.state.git_fetch_statuses.lock();
    let found = statuses.get(&project.path).cloned();
    (project.is_git || found.is_some()).then(|| found.unwrap_or(GitFetchStatus::NotStarted))
}

fn render_project_row(
    screen: &mut EntryScreen,
    project: &RecentProject,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    let path = project.path.clone();
    let thumbnail = screen
        .state
        .project_thumbnails
        .get(&path)
        .and_then(|t| t.clone());
    let required = screen.required_engine_for_project(Path::new(&path));
    let missing_engine = screen.missing_engine_for_project(Path::new(&path));
    let git_status = project_git_status(screen, project);
    let git = git_status.map(|status| {
        render_git_status(status, path.clone(), screen, cx).into_any_element()
    });
    let formatted_time = format_timestamp(project.last_opened.as_deref().unwrap_or(""));
    let activity = screen.project_activity(Path::new(&path), cx);
    let (play_icon, play_label) = play_button(activity.as_ref());
    let menu = project_menu(cx.entity().downgrade(), path.clone());
    let theme = cx.theme();
    let path_open = path.clone();
    let path_launch = path.clone();
    let path_git = path.clone();
    let path_settings = path.clone();
    let path_remove = path.clone();

    let columns = h_flex()
        .w_full()
        .gap_3()
        .items_center()
        .child(
            div()
                .flex_shrink_0()
                .size(px(40.))
                .rounded_md()
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.secondary.opacity(0.2))
                .map(|this| match thumbnail {
                    Some(image) => this.child(
                        gpui::img(ImageSource::Render(image))
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    ),
                    None => this.child(
                        Icon::new(IconName::Folder)
                            .size(px(18.))
                            .text_color(theme.muted_foreground.opacity(0.5)),
                    ),
                }),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(project.name.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(normalize_project_path(&path)),
                ),
        )
        // Engine: the version the project asks for, or a prompt to install it.
        // A source build is not installed but added on the versions screen.
        .child(
            h_flex()
                .flex_shrink_0()
                .w(px(150.))
                .gap_2()
                .items_center()
                .map(|this| match (missing_engine, required) {
                    (Some(missing), _) if is_src_version(&missing) => this
                        .child(
                            Icon::new(IconName::WarningTriangle)
                                .size(px(14.))
                                .text_color(theme.warning),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.warning)
                                .child("Source build not set up"),
                        ),
                    (Some(missing), _) => {
                        let p = path.clone();
                        let label = format!("Install {}", missing);
                        this.child(
                            Button::new(SharedString::from(format!("row-install-{}", p)))
                                .icon(IconName::WarningTriangle)
                                .label(label)
                                .compact()
                                .tooltip("This engine version is not installed")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    window.prevent_default();
                                    this.request_engine_install(
                                        PathBuf::from(&p),
                                        missing.clone(),
                                        cx,
                                    );
                                })),
                        )
                    }
                    (None, Some(version)) => this.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(format!("Engine {}", version_label(&version))),
                    ),
                    (None, None) => this,
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .w(px(130.))
                .items_center()
                .overflow_hidden()
                .capture_any_mouse_up(|_, window, _| window.prevent_default())
                .children(git),
        )
        .child(
            div()
                .flex_shrink_0()
                .w(px(70.))
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(formatted_time),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .capture_any_mouse_up(|_, window, _| window.prevent_default())
                .child(
                    Button::new(SharedString::from(format!("row-open-{}", path)))
                        .icon(play_icon)
                        .compact()
                        .ghost()
                        .tooltip(play_label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_or_stop_project(PathBuf::from(&path_launch), cx);
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("row-git-{}", path)))
                        .icon(IconName::GitBranch)
                        .compact()
                        .ghost()
                        .tooltip("Git Manager")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_git_manager(PathBuf::from(&path_git), cx);
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("row-settings-{}", path)))
                        .icon(IconName::Settings)
                        .compact()
                        .ghost()
                        .tooltip("Project Settings")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_project_settings(PathBuf::from(&path_settings), cx);
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("row-remove-{}", path)))
                        .icon(IconName::Close)
                        .compact()
                        .ghost()
                        .tooltip("Remove from recent")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_recent_project(&path_remove, cx);
                        })),
                ),
        );

    v_flex()
        .id(SharedString::from(format!("project-row-{}", project.path)))
        .w_full()
        .px_3()
        .py_2()
        .gap_2()
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary.opacity(0.08))
        .cursor_pointer()
        .hover(|this| {
            this.bg(theme.secondary.opacity(0.15))
                .border_color(theme.accent.opacity(0.4))
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            if !window.default_prevented() {
                this.launch_project(PathBuf::from(&path_open), cx);
            }
        }))
        .child(columns)
        .children(render_activity(activity.as_ref(), cx.theme()))
        .context_menu(menu)
}

fn render_project_card(
    screen: &mut EntryScreen,
    project: &crate::service::project_service::RecentProject,
    _columns: usize,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    let theme = cx.theme();
    let path = project.path.clone();
    let path_open = path.clone();
    let path_git = path.clone();
    let path_settings = path.clone();
    let path_remove = path.clone();
    let name = project.name.clone();
    let normalized = normalize_project_path(&path);
    let timestamp = project.last_opened.as_deref().unwrap_or("").to_string();
    let formatted_time = format_timestamp(&timestamp);
    let (fetch_status, has_discovered_git_status) = {
        let statuses = screen.state.git_fetch_statuses.lock();
        (
            statuses
                .get(&path)
                .cloned()
                .unwrap_or(GitFetchStatus::NotStarted),
            statuses.contains_key(&path),
        )
    };
    let show_git_status = project.is_git || has_discovered_git_status;

    let thumbnail = screen
        .state
        .project_thumbnails
        .get(&path)
        .and_then(|t| t.clone());

    let missing_engine = screen.missing_engine_for_project(Path::new(&path));

    let menu = project_menu(cx.entity().downgrade(), path.clone());
    let activity = screen.project_activity(Path::new(&path), cx);
    let path_stop = path.clone();

    let card = v_flex()
        .id(SharedString::from(format!("project-card-{}", path)))
        .w(px(320.))
        .rounded_xl()
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary.opacity(0.08))
        .overflow_hidden()
        .cursor_pointer()
        .hover(|this| {
            this.bg(theme.secondary.opacity(0.15))
                .border_color(theme.accent.opacity(0.4))
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            if !window.default_prevented() {
                this.launch_project(std::path::PathBuf::from(&path_open), cx);
            }
        }))
        .child(
            div()
                .w_full()
                .h(px(140.))
                .relative()
                .overflow_hidden()
                .bg(theme.secondary.opacity(0.2))
                .rounded_t_xl()
                .group("card-image")
                .when_some(thumbnail.clone(), |this, render_img| {
                    this.child(
                        gpui::img(ImageSource::Render(render_img))
                            .w_full()
                            .h_full()
                            .rounded_t_xl()
                            .object_fit(gpui::ObjectFit::Cover),
                    )
                })
                .when(thumbnail.is_none(), |this| {
                    this.child(
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::Folder)
                                    .size(px(36.))
                                    .text_color(theme.muted_foreground.opacity(0.3)),
                            ),
                    )
                })
                .child(
                    h_flex()
                        .absolute()
                        .top_2()
                        .right_2()
                        .gap_1()
                        .opacity(0.0)
                        .group_hover("card-image", |this| this.opacity(1.0))
                        .capture_any_mouse_up(|_, window, _| {
                            window.prevent_default();
                        })
                        .child(
                            Button::new(SharedString::from(format!("git-{}", path)))
                                .icon(IconName::GitBranch)
                                .compact()
                                .ghost()
                                .tooltip("Git Manager")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_git_manager(std::path::PathBuf::from(&path_git), cx);
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("settings-{}", path)))
                                .icon(IconName::Settings)
                                .compact()
                                .ghost()
                                .tooltip("Project Settings")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_project_settings(
                                        std::path::PathBuf::from(&path_settings),
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("remove-{}", path)))
                                .icon(IconName::Close)
                                .compact()
                                .ghost()
                                .tooltip("Remove from recent")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_recent_project(&path_remove, cx);
                                })),
                        ),
                ),
        )
        .child(
            v_flex()
                .p_4()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(normalized),
                )
                .when_some(missing_engine, |this, required| {
                    let p = path.clone();
                    let req = required.clone();
                    let is_src = is_src_version(&required);
                    this.child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .py_1()
                            .px_2()
                            .rounded_md()
                            .bg(theme.warning.opacity(0.12))
                            .child(
                                Icon::new(IconName::WarningTriangle)
                                    .size(px(14.))
                                    .text_color(theme.warning),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.warning)
                                    .flex_1()
                                    .child(if is_src {
                                        "Add a source build in Engine Versions".to_string()
                                    } else {
                                        format!("Engine {} needed", required)
                                    }),
                            )
                            .when(!is_src, |this| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "install-engine-{}",
                                        p
                                    )))
                                    .label("Install")
                                    .compact()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request_engine_install(
                                            std::path::PathBuf::from(&p),
                                            req.clone(),
                                            cx,
                                        );
                                    })),
                                )
                            }),
                    )
                })
                .children(render_activity(activity.as_ref(), theme))
                // A card opens on a click: it has no Play button to turn into this one.
                .when(
                    matches!(activity, Some(ProjectActivity::Building { .. })),
                    |this| {
                        this.child(
                            h_flex()
                                .capture_any_mouse_up(|_, window, _| window.prevent_default())
                                .child(
                                    Button::new(SharedString::from(format!("stop-{}", path)))
                                        .icon(IconName::Square)
                                        .label("Stop build")
                                        .compact()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_or_stop_project(
                                                PathBuf::from(&path_stop),
                                                cx,
                                            );
                                        })),
                                ),
                        )
                    },
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground.opacity(0.7))
                                .child(formatted_time),
                        )
                        .when(show_git_status, |this| {
                            this.child(
                                h_flex()
                                    .flex_1()
                                    .justify_end()
                                    .gap_1()
                                    .items_center()
                                    .child(render_git_status(
                                        fetch_status,
                                        path.clone(),
                                        screen,
                                        cx,
                                    )),
                            )
                        }),
                ),
        );

    card.context_menu(menu)
}

fn render_git_status(
    status: GitFetchStatus,
    path: String,
    screen: &mut EntryScreen,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    let theme = cx.theme();
    h_flex().gap_2().children(match status {
        GitFetchStatus::Fetching => {
            vec![
                Icon::new(IconName::Refresh)
                    .size(px(12.))
                    .into_any_element(),
                div()
                    .text_xs()
                    .text_color(theme.foreground)
                    .child("fetching")
                    .into_any_element(),
            ]
        }
        GitFetchStatus::UpToDate => {
            vec![Icon::new(IconName::Check)
                .size(px(12.))
                .text_color(theme.success_foreground)
                .into_any_element()]
        }
        GitFetchStatus::UpdatesAvailable(count) => {
            vec![
                Icon::new(IconName::ArrowUp)
                    .size(px(12.))
                    .text_color(theme.warning)
                    .into_any_element(),
                div()
                    .text_xs()
                    .text_color(theme.warning)
                    .child(format!(
                        "{} update{}",
                        count,
                        if count == 1 { "" } else { "s" }
                    ))
                    .into_any_element(),
                Button::new(SharedString::from(format!("pull-{}", path)))
                    .compact()
                    .ghost()
                    .icon(IconName::Download)
                    .tooltip("Pull updates")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pull_project_updates(PathBuf::from(path.clone()), cx);
                    }))
                    .into_any_element(),
            ]
        }
        GitFetchStatus::NotStarted => {
            vec![]
        }
        GitFetchStatus::Error(e) => {
            vec![
                Icon::new(IconName::WarningTriangle)
                    .size(px(12.))
                    .text_color(gpui::red())
                    .into_any_element(),
                div()
                    .text_xs()
                    .text_color(gpui::red())
                    .child(div().child(e))
                    .into_any_element(),
            ]
        }
    })
}
