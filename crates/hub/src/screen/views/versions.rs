use gpui::prelude::*;
use gpui::*;
use ui::menu::{PopupMenu, context_menu::ContextMenuExt as _};
use ui::{
    ActiveTheme as _, Icon, IconName, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollbarAxis,
    v_flex,
};

use crate::EntryScreen;
use crate::core::types::format_bytes;
use crate::service::installer_service;
use crate::service::launch_flags::{KNOWN_FLAGS, LaunchFlags};

pub fn render_versions(
    screen: &mut EntryScreen,
    _window: &mut Window,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    render_installed_grid(screen, cx).into_any_element()
}

fn render_installed_grid(
    screen: &mut EntryScreen,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let installed = screen.state.versions.installed.clone();

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .px_8()
        .pt_6()
        .pb_6()
        .gap_4()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    v_flex()
                        .child(
                            div()
                                .text_2xl()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .child("Engine Versions"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child(format!("{} installed", installed.len())),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("btn-refresh")
                                .label("Refresh")
                                .icon(IconName::Refresh)
                                .ghost()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.refresh_versions(cx);
                                })),
                        )
                        .child(
                            Button::new("btn-install")
                                .label("Install")
                                .icon(IconName::Download)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.ui.show_install_modal = true;
                                    if this.state.versions.available_releases.is_empty() {
                                        this.refresh_versions(cx);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("btn-add-src")
                                .label("Add src")
                                .icon(IconName::Folder)
                                .ghost()
                                .tooltip("Add a local engine source checkout as the 'src' engine version")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.prompt_add_src(cx);
                                })),
                        ),
                ),
        )
        .child(section_title("Installed", &theme))
        .child(
            // A scroll area takes all the height it is offered, so size it to
            // the rows and cap it to leave room for the Available list.
            div()
                .w_full()
                .flex_shrink_0()
                .h(px((installed.len() as f32 * 72.0).clamp(48.0, 288.0)))
                .child(
                    v_flex()
                        .id("installed-versions-list")
                        .size_full()
                        .scrollable(ScrollbarAxis::Vertical)
                        .gap_2()
                .when(installed.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .w_full()
                            .items_center()
                            .justify_center()
                            .py_4()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("No engines installed yet. Pick one below."),
                            ),
                    )
                })
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .children(installed.iter().enumerate().map(|(idx, ver)| {
                    let version = ver.metadata.version.clone();
                    let date = ver.metadata.install_date.clone();
                    let size = ver
                        .disk_size_bytes
                        .map(format_bytes)
                        .unwrap_or_else(|| "Calculating\u{2026}".to_string());
                    let path = ver.metadata.install_path.clone();
                    let is_src = version.eq_ignore_ascii_case("src");
                    let menu_weak = cx.entity().downgrade();
                    let menu_path = path.clone();
                    // Cargo is working in it, so it stays where it is.
                    let can_move = !screen.is_building_src(&path, cx);
                    let menu_version = version.clone();

                    h_flex()
                        .id(format!("version-row-{}", idx))
                        .w_full()
                        .px_4()
                        .py_3()
                        .gap_4()
                        .items_center()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .hover(|this| this.bg(theme.accent.opacity(0.05)))
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(120.))
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .truncate()
                                .child(installer_service::version_label(&version)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .child(if date.is_empty() {
                                            size
                                        } else {
                                            format!("{} \u{00B7} {}", size, date)
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(path.display().to_string()),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1()
                                .items_center()
                                .child({
                                    let (manage_path, manage_version) =
                                        (path.clone(), version.clone());
                                    Button::new(format!("manage-{}", idx))
                                        .label("Plugins & themes")
                                        .icon(IconName::Package)
                                        .compact()
                                        .ghost()
                                        .tooltip("Manage this version's plugins and the shared themes")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_version_detail(
                                                manage_path.clone(),
                                                manage_version.clone(),
                                                cx,
                                            );
                                        }))
                                })
                                .child({
                                    let v = version.clone();
                                    Button::new(format!("info-{}", idx))
                                        .icon(IconName::Settings)
                                        .compact()
                                        .ghost()
                                        .tooltip("View release notes")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_release_notes(v.clone(), cx);
                                        }))
                                })
                                .child({
                                    let launch_path = path.clone();
                                    Button::new(format!("launch-{}", idx))
                                        .label("Launch")
                                        .icon(IconName::Play)
                                        .primary()
                                        .compact()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            launch_installed(this, launch_path.clone(), is_src, cx);
                                        }))
                                })
                                .child({
                                            let p = path.clone();
                                            Button::new(format!("folder-{}", idx))
                                                .icon(IconName::FolderOpen)
                                                .compact()
                                                .ghost()
                                                .tooltip("Open folder")
                                                .on_click(move |_, _, _| {
                                                    installer_service::open_install_dir(&p);
                                                })
                                        })
                                .child({
                                            let v = version.clone();
                                            Button::new(format!("remove-{}", idx))
                                                .icon(IconName::Trash)
                                                .compact()
                                                .ghost()
                                                .tooltip("Remove engine")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.request_remove_version(&v, cx);
                                                }))
                                        })
                        )
                        .context_menu(move |mut menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
                            let (weak, path, version) =
                                (menu_weak.clone(), menu_path.clone(), menu_version.clone());
                            let launch_weak = weak.clone();
                            let launch_path = path.clone();
                            let launch_src = version.eq_ignore_ascii_case("src");
                            menu = menu.menu_handler_with_icon("Launch", IconName::Play, move |_, cx| {
                                let _ = launch_weak.update(cx, |this, cx| {
                                    launch_installed(this, launch_path.clone(), launch_src, cx);
                                });
                            });

                            // Source checkouts store flags beside the release binary.
                            let flags_dir = if version.eq_ignore_ascii_case("src") {
                                installer_service::src_flags_dir(&path)
                            } else {
                                path.clone()
                            };
                            menu = menu.submenu("Launch Flags", window, cx, move |mut submenu, _, _| {
                                let flags = LaunchFlags::load(&flags_dir);
                                for flag in KNOWN_FLAGS {
                                    let checked = flags.checked(flag);
                                    let env = flag.env;
                                    let label = flag.label;
                                    let install_dir = flags_dir.clone();
                                    let toggle = move |_window: &mut Window, _cx: &mut App| {
                                        let mut flags = LaunchFlags::load(&install_dir);
                                        flags.set(env, !checked);
                                        if let Err(error) = flags.save(&install_dir) {
                                            tracing::error!(
                                                "Failed to save launch flags for {}: {}",
                                                install_dir.display(),
                                                error
                                            );
                                        }
                                    };
                                    submenu = if checked {
                                        submenu.menu_handler_with_icon(label, IconName::Check, toggle)
                                    } else {
                                        submenu.menu_handler(label, toggle)
                                    };
                                }
                                submenu
                            });

                            if !can_move {
                                return menu;
                            }
                            menu.menu_handler_with_icon("Move…", IconName::Folder, move |_, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.move_engine_install(path.clone(), version.clone(), cx);
                                });
                            })
                        })
                                .into_any_element()
                    })),
                ),
                ),
        )
        // The install modal shows the same list view, so only draw it once.
        .when(!screen.state.ui.show_install_modal, |this| {
            this.child(section_title("Available", &theme)).child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h(px(200.))
                    .child(render_install_panel(screen, cx)),
            )
        })
}

fn section_title(label: &'static str, theme: &ui::Theme) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.foreground)
        .child(label)
}

fn launch_installed(
    screen: &mut EntryScreen,
    path: std::path::PathBuf,
    is_src: bool,
    cx: &mut Context<EntryScreen>,
) {
    if is_src {
        screen.launch_src_standalone(path, cx);
    } else {
        cx.spawn(async move |_, _| {
            if let Err(error) = installer_service::launch_engine(&path) {
                tracing::error!("Launch failed: {}", error);
            }
        })
        .detach();
    }
}

/// Channel and refresh controls above the release list, for the Install Engine
/// modal and the setup flow.
pub(crate) fn render_install_panel(
    screen: &mut EntryScreen,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    v_flex()
        .size_full()
        .gap_3()
        .child(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .justify_end()
                .children(screen.channel_menu.clone().map(|menu| {
                    ui::popover::Popover::<crate::screen::views::channel_menu::ChannelMenuView>::new(
                        "install-channels-popover",
                    )
                    .anchor(Corner::TopRight)
                    .trigger(
                        Button::new("btn-channels")
                            .label("Channels")
                            .icon(IconName::Settings)
                            .compact()
                            .ghost()
                            .tooltip("Select release channels"),
                    )
                    .content(move |_, _| menu.clone())
                }))
                .child(
                    Button::new("btn-refresh-releases")
                        .label("Refresh")
                        .icon(IconName::Refresh)
                        .compact()
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.refresh_versions(cx);
                        })),
                ),
        )
        .child(
            div()
                .w_full()
                .flex_1()
                .min_h_0()
                .child(screen.release_list.clone()),
        )
}
