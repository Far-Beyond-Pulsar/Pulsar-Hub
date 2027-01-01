use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::*;
use ui::{
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollbarAxis,
    v_flex, ActiveTheme as _, Icon, IconName, StyledExt as _,
};

use crate::core::types::{format_bytes, DownloadItem, DownloadKind, DownloadStatus, ProjectActivity, SrcBuild};
use crate::service::installer_service::{self, BuildProgress};

/// "Try again" on a source build that failed.
pub struct RetrySrcBuild {
    pub src: PathBuf,
    pub open: Vec<Option<PathBuf>>,
}

pub struct DownloadManagerView {
    focus_handle: FocusHandle,
    pub items: Vec<DownloadItem>,
    /// Engine checkouts being built, or whose build failed; one entry each.
    src_builds: Vec<SrcBuild>,
}

impl DownloadManagerView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            items: Vec::new(),
            src_builds: Vec::new(),
        }
    }

    pub fn active_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.status, DownloadStatus::Downloading { .. }))
            .count()
    }

    /// Whether the download `id` is still running.
    pub fn is_downloading(&self, id: &str) -> bool {
        self.items
            .iter()
            .any(|i| i.id == id && matches!(i.status, DownloadStatus::Downloading { .. }))
    }

    pub fn add_item(&mut self, item: DownloadItem) {
        self.items.insert(0, item);
    }

    pub fn update_progress(
        &mut self,
        id: &str,
        bytes_downloaded: u64,
        total_bytes: u64,
        speed_bps: u64,
    ) {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.status = DownloadStatus::Downloading {
                bytes_downloaded,
                total_bytes,
                speed_bps,
            };
        }
    }

    pub fn complete(&mut self, id: &str) {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.status = DownloadStatus::Complete;
        }
    }

    pub fn fail(&mut self, id: &str, error: String) {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.status = DownloadStatus::Failed(error);
        }
    }

    pub fn clear_completed(&mut self) {
        self.items.retain(|i| {
            !matches!(
                i.status,
                DownloadStatus::Complete | DownloadStatus::Failed(_)
            )
        });
    }

    /// Lists a build of `src` and gives the progress for it to fill in. `None` when one is
    /// already running: that one then opens `open` too.
    pub fn begin_src_build(
        &mut self,
        src: &Path,
        open: Vec<Option<PathBuf>>,
    ) -> Option<Arc<parking_lot::Mutex<BuildProgress>>> {
        if let Some(running) = self
            .src_builds
            .iter_mut()
            .find(|b| b.src == src && b.is_running())
        {
            for target in open {
                running.also_open(target);
            }
            return None;
        }
        self.src_builds.retain(|b| b.src != src);
        let build = SrcBuild::new(src.to_path_buf(), open);
        let progress = build.progress.clone();
        self.src_builds.push(build);
        Some(progress)
    }

    /// What the build of `src` opens when it is done.
    pub fn src_build_targets(&self, src: &Path) -> Vec<Option<PathBuf>> {
        self.src_builds
            .iter()
            .find(|b| b.src == src)
            .map(|b| b.open.clone())
            .unwrap_or_default()
    }

    /// Takes the build of `src` off the list, or keeps it with its `error` and what it has yet
    /// to open.
    pub fn finish_src_build(
        &mut self,
        src: &Path,
        open: Vec<Option<PathBuf>>,
        error: Option<String>,
    ) {
        if error.is_none() {
            self.src_builds.retain(|b| b.src != src);
        } else if let Some(build) = self.src_builds.iter_mut().find(|b| b.src == src) {
            build.open = open;
            build.error = error;
        }
    }

    /// A few words on the source build for the title bar, and whether it failed.
    pub fn src_build_summary(&self) -> Option<(String, bool)> {
        if let Some(build) = self.src_builds.iter().find(|b| b.is_running()) {
            let p = build.progress.lock();
            if p.stopped && build.open.is_empty() {
                return Some(("Stopping…".to_string(), false));
            }
            let text = match p.fraction() {
                Some(fraction) => format!("Building engine {}%", (fraction * 100.0) as u32),
                None => "Building engine".to_string(),
            };
            return Some((text, false));
        }
        (!self.src_builds.is_empty()).then(|| ("Engine build failed".to_string(), true))
    }

    /// How a source build stands for `project`.
    pub fn activity_of(&self, project: &Path) -> Option<ProjectActivity> {
        // A build that runs says more than one that failed before it.
        let (running, failed): (Vec<_>, Vec<_>) =
            self.src_builds.iter().partition(|b| b.is_running());
        running
            .into_iter()
            .chain(failed)
            .find_map(|b| b.activity_of(project))
    }

    /// `project` is opened again: a build that failed for it no longer matters to it.
    pub fn forget_failure(&mut self, project: &Path) {
        for build in self.src_builds.iter_mut().filter(|b| !b.is_running()) {
            build.open.retain(|t| t.as_deref() != Some(project));
        }
        self.src_builds
            .retain(|b| b.is_running() || !b.open.is_empty());
    }

    /// Do not open `project` after all, and stop a build that was only for it.
    pub fn stop_opening(&mut self, project: &Path) {
        let target = Some(project.to_path_buf());
        for build in self.src_builds.iter_mut().filter(|b| b.is_running()) {
            build.no_longer_open(&target);
        }
    }

    /// Stop the build of `src`, whatever it was to open.
    fn stop_src_build(&mut self, src: &Path) {
        for build in self.src_builds.iter_mut().filter(|b| b.src == src) {
            build.open.clear();
            installer_service::stop_build(&build.progress);
        }
    }

    /// Whether a build of `src` is running.
    pub fn is_building(&self, src: &Path) -> bool {
        self.src_builds
            .iter()
            .any(|b| b.src == src && b.is_running())
    }

    /// The folder `from`, a project or a checkout, is now at `to`.
    pub fn folder_moved(&mut self, from: &Path, to: &Path) {
        for build in &mut self.src_builds {
            build.folder_moved(from, to);
        }
    }
}

impl EventEmitter<DismissEvent> for DownloadManagerView {}
impl EventEmitter<RetrySrcBuild> for DownloadManagerView {}

impl Focusable for DownloadManagerView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DownloadManagerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let items = self.items.clone();
        let src_builds = self.src_builds.clone();
        let active_count = self.active_count();

        v_flex()
            .id("download-manager-panel")
            .w(px(400.))
            .max_h(px(520.))
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.clear_completed();
                if this.items.is_empty() || !this.src_builds.is_empty() {
                    cx.emit(DismissEvent);
                }
            }))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .p_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::new(IconName::Download)
                                    .size(px(14.))
                                    .text_color(theme.foreground),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(if active_count > 0 {
                                        format!("Downloads ({})", active_count)
                                    } else {
                                        "Downloads".to_string()
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("dm-clear")
                                    .label("Clear")
                                    .compact()
                                    .ghost()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.clear_completed();
                                        this.src_builds.retain(SrcBuild::is_running);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("dm-close")
                                    .icon(IconName::Close)
                                    .compact()
                                    .ghost()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(DismissEvent);
                                    })),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("dm-items-list")
                    .w_full()
                    .flex_1()
                    .scrollable(ScrollbarAxis::Vertical)
                    .when(items.is_empty() && src_builds.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .w_full()
                                .items_center()
                                .justify_center()
                                .py_10()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Download)
                                        .size(px(20.))
                                        .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("No downloads"),
                                ),
                        )
                    })
                    .children(
                        src_builds
                            .into_iter()
                            .enumerate()
                            .map(|(ix, build)| render_src_build(ix, build, cx)),
                    )
                    .children(items.into_iter().map(|item| render_download_item(item, cx))),
            )
    }
}

/// A source build: how far it is, or why it failed and what to do about it.
fn render_src_build(
    ix: usize,
    build: SrcBuild,
    cx: &mut Context<DownloadManagerView>,
) -> impl IntoElement {
    let theme = cx.theme();
    let (done, total, fraction, current, stopped) = {
        let p = build.progress.lock();
        (p.done, p.total, p.fraction(), p.current.clone(), p.stopped)
    };
    // Opened again while it was stopping, it goes on.
    let stopping = stopped && build.open.is_empty();
    let count = if total > 0 {
        format!("{} / {} crates", done.min(total), total)
    } else {
        "Preparing…".to_string()
    };

    v_flex()
        .w_full()
        .p_3()
        .gap_1p5()
        .border_b_1()
        .border_color(theme.border.opacity(0.5))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(IconName::Package)
                                .size(px(14.))
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.foreground)
                                .child("Engine from source"),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if build.is_running() {
                            theme.muted_foreground
                        } else {
                            theme.danger
                        })
                        .child(if stopping {
                            "Stopping…".to_string()
                        } else if build.is_running() {
                            count
                        } else {
                            "Failed".to_string()
                        }),
                ),
        )
        .map(|this| match build.error.clone() {
            None if stopping => this,
            None => this
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(build.outcome()),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(3.))
                        .rounded_full()
                        .bg(theme.border)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(theme.accent)
                                .w(relative(fraction.unwrap_or(0.0))),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(current),
                )
                .child(
                    h_flex().w_full().justify_end().child(
                        Button::new(("src-build-stop", ix))
                            .icon(IconName::Square)
                            .label("Stop")
                            .compact()
                            .ghost()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.stop_src_build(&build.src);
                                cx.notify();
                            })),
                    ),
                ),
            Some(error) => this
                .child(
                    div()
                        .id(("src-build-error", ix))
                        .w_full()
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(error),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_end()
                        .child({
                            let progress = build.progress.clone();
                            Button::new(("src-build-copy", ix))
                                .label("Copy log")
                                .compact()
                                .ghost()
                                .on_click(move |_, _, cx| {
                                    let log = progress.lock().logs.join("\n");
                                    cx.write_to_clipboard(ClipboardItem::new_string(log));
                                })
                        })
                        .child(
                            Button::new(("src-build-retry", ix))
                                .label("Try again")
                                .primary()
                                .compact()
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(RetrySrcBuild {
                                        src: build.src.clone(),
                                        open: build.open.clone(),
                                    });
                                })),
                        ),
                ),
        })
}

fn render_download_item(
    item: DownloadItem,
    cx: &mut Context<DownloadManagerView>,
) -> impl IntoElement {
    let theme = cx.theme();
    let label = item.label();
    let is_downloading = matches!(item.status, DownloadStatus::Downloading { .. });
    let progress = item.progress_fraction();
    let downloaded_text = item.downloaded_display();
    let speed_text = item.speed_display();

    v_flex()
        .w_full()
        .p_3()
        .gap_1p5()
        .border_b_1()
        .border_color(theme.border.opacity(0.5))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(match &item.kind {
                                DownloadKind::EngineVersion { .. } => IconName::Package,
                                DownloadKind::TemplateClone { .. } => IconName::Folder,
                            })
                            .size(px(14.))
                            .text_color(theme.muted_foreground),
                        )
                        .child(div().text_sm().text_color(theme.foreground).child(label)),
                )
                .child(match &item.status {
                    DownloadStatus::Downloading { speed_bps, .. } => {
                        if *speed_bps > 0 {
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(speed_text)
                                .into_any_element()
                        } else {
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child("Starting...")
                                .into_any_element()
                        }
                    }
                    DownloadStatus::Complete => h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            Icon::new(IconName::Check)
                                .size(px(12.))
                                .text_color(theme.success),
                        )
                        .child(div().text_xs().text_color(theme.success).child("Done"))
                        .into_any_element(),
                    DownloadStatus::Failed(e) => h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            Icon::new(IconName::Close)
                                .size(px(12.))
                                .text_color(theme.danger),
                        )
                        .child(div().text_xs().text_color(theme.danger).child(e.clone()))
                        .into_any_element(),
                }),
        )
        .when(is_downloading, |this| {
            this.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(downloaded_text),
            )
            .child(
                div()
                    .w_full()
                    .h(px(3.))
                    .rounded_full()
                    .bg(theme.border)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(theme.accent)
                            .w(relative(progress)),
                    ),
            )
        })
}

#[cfg(test)]
mod tests {
    // Named imports: `super::*` brings in `gpui::test`, which replaces `#[test]`.
    use super::{BuildProgress, ProjectActivity, SrcBuild};
    use std::path::PathBuf;

    #[test]
    fn a_running_build_takes_on_what_else_to_open() {
        let a = Some(PathBuf::from("games/Alpha"));
        let b = Some(PathBuf::from("games/Beta"));
        let mut build = SrcBuild::new("engine".into(), vec![a.clone()]);
        build.also_open(a.clone());
        build.also_open(b.clone());
        assert_eq!(build.open, vec![a, b]);
        assert_eq!(build.outcome(), "Opens Alpha, Beta when it is ready");

        let alone = SrcBuild::new("engine".into(), vec![None]);
        assert_eq!(alone.outcome(), "The engine starts when it is ready");
    }

    #[test]
    fn a_build_follows_moved_folders() {
        let mut build = SrcBuild::new(
            "engine".into(),
            vec![None, Some("games/Alpha".into()), Some("games/Beta".into())],
        );
        build.folder_moved("games/Alpha".as_ref(), "other/Alpha".as_ref());
        build.folder_moved("engine".as_ref(), "other/engine".as_ref());
        assert_eq!(build.src, PathBuf::from("other/engine"));
        assert_eq!(
            build.open,
            vec![None, Some("other/Alpha".into()), Some("games/Beta".into())]
        );
    }

    #[test]
    fn a_build_stops_with_the_last_project_it_was_for() {
        let (a, b) = (PathBuf::from("games/Alpha"), PathBuf::from("games/Beta"));
        let mut build = SrcBuild::new("engine".into(), vec![Some(a.clone()), Some(b.clone())]);
        build.progress.lock().current = "Compiling ui".into();
        let building = Some(ProjectActivity::Building {
            fraction: None,
            step: "Compiling ui".into(),
        });
        assert_eq!(build.activity_of(&a), building);

        build.no_longer_open(&Some(a.clone()));
        assert_eq!(build.activity_of(&a), None);
        assert_eq!(build.activity_of(&b), building);
        assert!(!build.progress.lock().stopped);

        build.no_longer_open(&Some(b.clone()));
        assert!(build.progress.lock().stopped);

        build.also_open(Some(b.clone()));
        build.error = Some("error: no".into());
        assert_eq!(
            build.activity_of(&b),
            Some(ProjectActivity::Failed("error: no".into()))
        );
    }

    #[test]
    fn progress_is_known_once_the_crates_are_counted() {
        let mut progress = BuildProgress::default();
        assert_eq!(progress.fraction(), None);
        progress.total = 4;
        progress.done = 1;
        assert_eq!(progress.fraction(), Some(0.25));
        // Crates with several targets count more than once.
        progress.done = 9;
        assert_eq!(progress.fraction(), Some(1.0));
    }
}
