//! The release list of the Install Engine modal and of the setup flow: one row
//! of the same shape per release, each with its Install button, opening to
//! show that release's notes in a pane that scrolls on its own.
//!
//! Nothing above the notes may call `track_scroll` (or ui's `scrollable`):
//! GPUI makes such a container a retained layer, keys the elements retained
//! in it by their ids, and Markdown gives sibling paragraphs and list items
//! the same ids, which panics while scrolling. Hence the `list` element for
//! the rows and an untracked scroll container for the notes.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::*;
use ui::{
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::{Scrollbar, ScrollbarState},
    text::TextView,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName,
};

use crate::core::types::{format_bytes, DownloadItem, DownloadStatus};
use crate::screen::views::download_manager::DownloadManagerView;
use crate::screen::views::release_notes::{parse_notes, NoteBlock};
use crate::service::installer_service::{self, GitHubRelease, ReleaseChannel};
use crate::EntryScreen;

/// Height of a row's always-visible part.
const ROW_HEIGHT: f32 = 62.;
/// The tallest a row's notes get before they scroll.
const NOTES_MAX_HEIGHT: f32 = 340.;
/// The widest a screenshot is drawn.
const IMAGE_MAX_WIDTH: f32 = 560.;
/// The room given to a screenshot whose notes do not state its size.
const UNSIZED_IMAGE_HEIGHT: f32 = 240.;
const BUTTON_WIDTH: f32 = 112.;
/// How far past the view rows are laid out; the next page is fetched when the
/// end of the list comes within it.
const OVERDRAW: f32 = 400.;
const ROW_GAP: f32 = 8.;

/// What a row's button offers.
#[derive(Debug, Clone, PartialEq)]
enum InstallStatus {
    Available,
    Downloading {
        done: u64,
        total: u64,
        speed: u64,
    },
    Installed,
    Failed(String),
    /// The release has nothing to install on this platform.
    NoBinary,
}

fn install_status(
    tag: &str,
    has_asset: bool,
    installed: &HashSet<String>,
    download: Option<&DownloadStatus>,
) -> InstallStatus {
    match download {
        Some(DownloadStatus::Downloading {
            bytes_downloaded,
            total_bytes,
            speed_bps,
        }) => InstallStatus::Downloading {
            done: *bytes_downloaded,
            total: *total_bytes,
            speed: *speed_bps,
        },
        _ if installed.contains(bare_version(tag)) => InstallStatus::Installed,
        Some(DownloadStatus::Failed(error)) => InstallStatus::Failed(error.clone()),
        _ if has_asset => InstallStatus::Available,
        _ => InstallStatus::NoBinary,
    }
}

/// What a release with nothing to install says: the platform that was looked for.
fn no_binary_text(platform: &str) -> String {
    format!("No engine download for {platform}")
}

/// A tag or recorded version without its leading `v`: installs made by the Hub
/// record the tag, folders found on disk may not carry the prefix.
fn bare_version(version: &str) -> &str {
    version.trim().trim_start_matches(['v', 'V'])
}

fn channel_of(release: &GitHubRelease, from_nightly: bool) -> ReleaseChannel {
    if from_nightly
        || release
            .tag_name
            .to_ascii_lowercase()
            .starts_with("nightly-")
    {
        ReleaseChannel::Nightly
    } else if ReleaseChannel::Stable.includes(release) {
        ReleaseChannel::Stable
    } else {
        ReleaseChannel::Alpha
    }
}

fn release_date(published_at: &str) -> Option<String> {
    let date = chrono::DateTime::parse_from_rfc3339(published_at).ok()?;
    Some(date.format("%b %-d, %Y").to_string())
}

struct Row {
    tag: String,
    name: String,
    channel: ReleaseChannel,
    prerelease: bool,
    date: Option<String>,
    size: Option<u64>,
    status: InstallStatus,
}

struct Notes {
    body: String,
    blocks: Rc<[NoteBlock]>,
}

pub struct ReleaseListView {
    screen: WeakEntity<EntryScreen>,
    downloads: Entity<DownloadManagerView>,
    list: ListState,
    scrollbar: ScrollbarState,
    /// Tags of the rows `list` was last told about; the tail follows them.
    listed: Vec<String>,
    /// Tags of the open rows.
    open: HashSet<String>,
    /// Open `<details>` sections, by tag and position in the notes.
    open_sections: HashSet<String>,
    notes: HashMap<String, Notes>,
}

impl ReleaseListView {
    pub fn new(
        screen: &Entity<EntryScreen>,
        downloads: Entity<DownloadManagerView>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(screen, |_, _, cx| cx.notify()).detach();
        cx.observe(&downloads, |_, _, cx| cx.notify()).detach();
        Self {
            screen: screen.downgrade(),
            downloads,
            list: ListState::new(1, ListAlignment::Top, px(OVERDRAW)),
            scrollbar: ScrollbarState::default(),
            listed: Vec::new(),
            open: HashSet::new(),
            open_sections: HashSet::new(),
            notes: HashMap::new(),
        }
    }

    fn rows(&self, screen: &EntryScreen, cx: &App) -> Vec<Row> {
        let versions = &screen.state.versions;
        let installed: HashSet<String> = versions
            .installed
            .iter()
            .map(|v| bare_version(&v.metadata.version).to_string())
            .collect();
        let nightly: HashSet<&str> = versions
            .channel_sources
            .iter()
            .filter(|source| source.repo == ReleaseChannel::Nightly.repo())
            .flat_map(|source| source.fetched.iter().map(|r| r.tag_name.as_str()))
            .collect();
        let downloads: &[DownloadItem] = &self.downloads.read(cx).items;

        versions
            .available_releases
            .iter()
            .map(|release| {
                let tag = release.tag_name.clone();
                let asset = installer_service::find_platform_asset(release);
                let id = format!("engine-{tag}");
                // The newest download of a tag is listed first.
                let download = downloads.iter().find(|d| d.id == id).map(|d| &d.status);
                Row {
                    name: release.name.trim().to_string(),
                    channel: channel_of(release, nightly.contains(tag.as_str())),
                    prerelease: release.prerelease,
                    date: release_date(&release.published_at),
                    size: asset.map(|a| a.size).filter(|size| *size > 0),
                    status: install_status(&tag, asset.is_some(), &installed, download),
                    tag,
                }
            })
            .collect()
    }

    /// Tells the list which rows changed, keeping its scroll position.
    fn sync_list(&mut self, rows: &[Row]) {
        let old = &self.listed;
        if old.len() == rows.len() && old.iter().zip(rows).all(|(tag, row)| *tag == row.tag) {
            return;
        }
        let start = old
            .iter()
            .zip(rows)
            .take_while(|(tag, row)| **tag == row.tag)
            .count();
        let end = old[start..]
            .iter()
            .rev()
            .zip(rows[start..].iter().rev())
            .take_while(|(tag, row)| **tag == row.tag)
            .count();
        self.list
            .splice(start..old.len() - end, rows.len() - start - end);
        self.listed = rows.iter().map(|row| row.tag.clone()).collect();
    }

    /// Has the list measure row `index` again after its height changed.
    fn remeasure(&self, index: usize) {
        self.list.splice(index..index + 1, 1);
    }

    fn toggle_row(&mut self, tag: &str, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open.remove(tag) {
            self.open.insert(tag.to_string());
            // Bring the notes into view once the open row has been measured.
            cx.on_next_frame(window, move |_, window, cx| {
                cx.on_next_frame(window, move |this, _, cx| {
                    this.list.scroll_to_reveal_item(index);
                    cx.notify();
                });
            });
        }
        self.remeasure(index);
        cx.notify();
    }

    fn toggle_section(&mut self, row: usize, key: &str, cx: &mut Context<Self>) {
        if !self.open_sections.remove(key) {
            self.open_sections.insert(key.to_string());
        }
        self.remeasure(row);
        cx.notify();
    }

    fn install(&mut self, tag: String, cx: &mut Context<Self>) {
        if let Some(screen) = self.screen.upgrade() {
            screen.update(cx, |screen, cx| screen.install_release_by_tag(tag, cx));
        }
        cx.notify();
    }

    /// The parsed notes of `tag`, parsed again only when its body changed.
    fn notes_for(&mut self, tag: &str, cx: &App) -> Rc<[NoteBlock]> {
        let screen = self.screen.upgrade();
        let body = screen
            .as_ref()
            .and_then(|screen| {
                let releases = &screen.read(cx).state.versions.available_releases;
                releases.iter().find(|r| r.tag_name == tag)
            })
            .map(|r| r.body.as_str())
            .unwrap_or_default();
        match self.notes.get(tag) {
            Some(notes) if notes.body == body => notes.blocks.clone(),
            _ => {
                let blocks: Rc<[NoteBlock]> = parse_notes(body).into();
                self.notes.insert(
                    tag.to_string(),
                    Notes {
                        body: body.to_string(),
                        blocks: blocks.clone(),
                    },
                );
                blocks
            }
        }
    }

    fn render_row(
        &mut self,
        index: usize,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let open = self.open.contains(&row.tag);

        let subtitle = match &row.status {
            InstallStatus::Downloading { done, total, speed } => {
                if *total == 0 {
                    "Starting download…".to_string()
                } else if done >= total {
                    "Installing…".to_string()
                } else {
                    let mut text = format!(
                        "Downloading · {} of {}",
                        format_bytes(*done),
                        format_bytes(*total)
                    );
                    if *speed > 0 {
                        text.push_str(&format!(" · {}/s", format_bytes(*speed)));
                    }
                    text
                }
            }
            InstallStatus::Failed(error) => format!("Install failed: {error}"),
            _ => {
                let mut parts = Vec::new();
                if !row.name.is_empty() && row.name != row.tag {
                    parts.push(row.name.clone());
                }
                if let Some(date) = &row.date {
                    parts.push(date.clone());
                }
                if let Some(size) = row.size {
                    parts.push(format_bytes(size));
                }
                if row.status == InstallStatus::NoBinary {
                    parts.push(no_binary_text(&installer_service::platform_label()));
                }
                parts.join(" · ")
            }
        };
        let failed = matches!(row.status, InstallStatus::Failed(_));

        let badge = |text: &'static str, color: Hsla| {
            div()
                .flex_shrink_0()
                .px_1p5()
                .rounded_md()
                .border_1()
                .border_color(color.alpha(0.45))
                .text_xs()
                .text_color(color)
                .child(text)
        };

        let summary = h_flex()
            .id(SharedString::from(format!("release-toggle-{}", row.tag)))
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_3()
            .px_3()
            .items_center()
            .cursor_pointer()
            .on_click(cx.listener({
                let tag = row.tag.clone();
                move |this, _, window, cx| this.toggle_row(&tag, index, window, cx)
            }))
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(14.))
                .flex_shrink_0()
                .text_color(theme.muted_foreground),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(row.tag.clone()),
                            )
                            .child(badge(row.channel.label(), theme.muted_foreground))
                            .when(row.prerelease, |this| {
                                this.child(badge("Pre-release", theme.warning))
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if failed {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(subtitle),
                    ),
            );

        let button = Button::new(SharedString::from(format!("release-install-{}", row.tag)))
            .w(px(BUTTON_WIDTH));
        let installable = |button: Button, label: &'static str| {
            let tag = row.tag.clone();
            button
                .label(label)
                .icon(IconName::Download)
                .primary()
                .on_click(cx.listener(move |this, _, _, cx| this.install(tag.clone(), cx)))
        };
        let button = match &row.status {
            InstallStatus::Available => installable(button, "Install"),
            InstallStatus::Failed(error) => installable(button, "Retry").tooltip(error.clone()),
            InstallStatus::Installed => button
                .label("Installed")
                .icon(IconName::Check)
                .ghost()
                .disabled(true),
            InstallStatus::NoBinary => button
                .label("No binary")
                .ghost()
                .disabled(true)
                .tooltip(no_binary_text(&installer_service::platform_label())),
            InstallStatus::Downloading { done, total, .. } => {
                let label = if *total == 0 {
                    "Starting…".to_string()
                } else if done >= total {
                    "Installing…".to_string()
                } else {
                    format!("{}%", done * 100 / total)
                };
                button.label(label).disabled(true)
            }
        };

        let progress = match &row.status {
            InstallStatus::Downloading { done, total, .. } if *total > 0 => {
                Some((*done as f32 / *total as f32).clamp(0., 1.))
            }
            _ => None,
        };

        let notes = open.then(|| self.render_notes(index, &row.tag, window, cx));

        v_flex()
            .w_full()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .relative()
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .pr_3()
                    .gap_2()
                    .items_center()
                    .hover(|this| this.bg(theme.accent.opacity(0.08)))
                    .child(summary)
                    .child(div().flex_shrink_0().child(button))
                    .when_some(progress, |this, fraction| {
                        this.child(
                            div()
                                .absolute()
                                .left_0()
                                .bottom_0()
                                .h(px(2.))
                                .w(relative(fraction))
                                .bg(theme.primary),
                        )
                    }),
            )
            .children(notes)
            .into_any_element()
    }

    fn render_notes(
        &mut self,
        index: usize,
        tag: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocks = self.notes_for(tag, cx);
        let content = if blocks.is_empty() {
            vec![div()
                .text_color(cx.theme().muted_foreground)
                .child("This release has no notes.")
                .into_any_element()]
        } else {
            self.render_blocks(index, tag, &blocks, window, cx)
        };
        let theme = cx.theme();

        v_flex()
            .id(SharedString::from(format!("release-notes-{tag}")))
            .w_full()
            .max_h(px(NOTES_MAX_HEIGHT))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(theme.border)
            .px_4()
            .py_3()
            .gap_3()
            .text_sm()
            .text_color(theme.foreground)
            .children(content.into_iter().map(|block| {
                // A flex child may shrink below its content, which would clip
                // the notes instead of scrolling them.
                div().w_full().min_w_0().flex_shrink_0().child(block)
            }))
            .into_any_element()
    }

    /// `path` names the blocks' place in the notes, for element ids.
    fn render_blocks(
        &mut self,
        row: usize,
        path: &str,
        blocks: &[NoteBlock],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        blocks
            .iter()
            .enumerate()
            .map(|(index, block)| {
                let path = format!("{path}/{index}");
                match block {
                    NoteBlock::Markdown(text) => TextView::markdown(
                        SharedString::from(format!("release-md-{path}")),
                        text.clone(),
                        window,
                        cx,
                    )
                    .into_any_element(),
                    // The box is sized here and the image fills it: left to
                    // itself, an image takes its pixel height.
                    NoteBlock::Image { url, aspect } => div()
                        .w_full()
                        .max_w(px(IMAGE_MAX_WIDTH))
                        .map(|frame| match aspect {
                            Some(aspect) => frame.aspect_ratio(*aspect),
                            None => frame.h(px(UNSIZED_IMAGE_HEIGHT)),
                        })
                        .child(
                            img(url.clone())
                                .size_full()
                                .object_fit(ObjectFit::Contain)
                                .rounded_md(),
                        )
                        .into_any_element(),
                    NoteBlock::Details { summary, blocks } => {
                        let open = self.open_sections.contains(&path);
                        let inner =
                            open.then(|| self.render_blocks(row, &path, blocks, window, cx));
                        let theme = cx.theme();
                        v_flex()
                            .w_full()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!("release-section-{path}")))
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .gap_2()
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(|this| this.bg(theme.accent.opacity(0.08)))
                                    .on_click(cx.listener({
                                        let path = path.clone();
                                        move |this, _, _, cx| this.toggle_section(row, &path, cx)
                                    }))
                                    .child(
                                        Icon::new(if open {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .size(px(12.))
                                        .flex_shrink_0()
                                        .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(summary.clone()),
                                    ),
                            )
                            .when_some(inner, |this, inner| {
                                this.child(
                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .p_3()
                                        .gap_3()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .children(inner),
                                )
                            })
                            .into_any_element()
                    }
                }
            })
            .collect()
    }

    /// What follows the last row: the next page on its way, or why it is not.
    /// Laying it out means the end is near, so it fetches that page.
    fn render_tail(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(screen) = self.screen.upgrade() else {
            return div().into_any_element();
        };
        let state = screen.read(cx);
        let versions = &state.state.versions;
        let busy = versions.loading_more || versions.fetching;
        let has_more = versions.has_more;
        let error = source_error(state);
        let color = cx.theme().muted_foreground;
        let line = || {
            h_flex()
                .w_full()
                .py_2()
                .gap_2()
                .justify_center()
                .items_center()
                .text_xs()
                .text_color(color)
        };

        if busy {
            return line()
                .child(ui::spinner::Spinner::new().color(color))
                .child("Loading releases…")
                .into_any_element();
        }
        if let Some(error) = error {
            let screen = screen.downgrade();
            return line()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(format!("Some releases could not be loaded: {error}")),
                )
                .child(
                    Button::new("release-load-retry")
                        .label("Try again")
                        .compact()
                        .ghost()
                        .on_click(move |_, _, cx| {
                            let _ = screen.update(cx, |screen, cx| {
                                if screen.state.versions.has_more {
                                    screen.load_more_releases(cx);
                                } else {
                                    screen.refresh_versions(cx);
                                }
                            });
                        }),
                )
                .into_any_element();
        }
        if has_more {
            let screen = screen.downgrade();
            cx.defer(move |cx| {
                let _ = screen.update(cx, |screen, cx| screen.load_more_releases(cx));
            });
        }
        div().w_full().h(px(1.)).into_any_element()
    }

    fn render_empty(&self, screen: &Entity<EntryScreen>, cx: &mut Context<Self>) -> AnyElement {
        let state = &screen.read(cx).state.versions;
        let (fetching, no_channels) = (
            state.fetching || state.loading_more,
            state.selected_channels.is_empty(),
        );
        let has_more = state.has_more;
        let message = if fetching {
            "Fetching releases…".to_string()
        } else if no_channels {
            "No channels selected. Pick one under Channels.".to_string()
        } else if let Some(error) = source_error(screen.read(cx)) {
            format!("Could not load releases: {error}. Click Refresh to try again.")
        } else if has_more {
            "No releases loaded yet. Click Refresh to fetch them.".to_string()
        } else {
            "No releases in the selected channels.".to_string()
        };
        let color = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p_6()
            .gap_3()
            .when(fetching, |this| {
                this.child(ui::spinner::Spinner::new().color(color))
            })
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_sm()
                    .text_color(color)
                    .child(message),
            )
            .into_any_element()
    }
}

/// The first fetch error among the sources of the selected channels.
fn source_error(screen: &EntryScreen) -> Option<String> {
    let versions = &screen.state.versions;
    versions
        .channel_sources
        .iter()
        .filter(|source| {
            versions
                .selected_channels
                .iter()
                .any(|channel| channel.repo() == source.repo)
        })
        .find_map(|source| source.error.clone())
}

impl Render for ReleaseListView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(screen) = self.screen.upgrade() else {
            return div().into_any_element();
        };
        let rows = self.rows(screen.read(cx), cx);
        self.sync_list(&rows);
        if rows.is_empty() {
            return self.render_empty(&screen, cx);
        }
        let view = cx.entity();

        div()
            .relative()
            .size_full()
            .child(
                list(self.list.clone(), move |index, window, cx| {
                    view.update(cx, |this, cx| {
                        let item = match rows.get(index) {
                            Some(row) => this.render_row(index, row, window, cx),
                            None => this.render_tail(cx),
                        };
                        div()
                            .w_full()
                            .pr_3()
                            .pb(px(ROW_GAP))
                            .child(item)
                            .into_any_element()
                    })
                })
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(Scrollbar::vertical(&self.scrollbar, &self.list)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI exports a `test` attribute of its own.
    use super::{bare_version, channel_of, install_status, release_date, InstallStatus};
    use crate::core::types::DownloadStatus;
    use crate::service::installer_service::{GitHubRelease, ReleaseChannel};
    use std::collections::HashSet;

    fn release(tag: &str) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.to_string(),
            name: String::new(),
            body: String::new(),
            assets: Vec::new(),
            prerelease: false,
            published_at: String::new(),
        }
    }

    #[test]
    fn a_hub_install_recorded_with_the_tag_shows_as_installed() {
        for recorded in ["v0.3.0", "0.3.0"] {
            let installed = HashSet::from([bare_version(recorded).to_string()]);
            assert_eq!(
                install_status("v0.3.0", true, &installed, None),
                InstallStatus::Installed
            );
        }
    }

    #[test]
    fn a_running_download_wins_and_a_failed_one_can_be_retried() {
        let installed = HashSet::from(["0.3.0".to_string()]);
        let running = DownloadStatus::Downloading {
            bytes_downloaded: 1,
            total_bytes: 4,
            speed_bps: 2,
        };
        assert_eq!(
            install_status("v0.3.0", true, &installed, Some(&running)),
            InstallStatus::Downloading {
                done: 1,
                total: 4,
                speed: 2
            }
        );
        let failed = DownloadStatus::Failed("offline".into());
        assert_eq!(
            install_status("v0.4.0", true, &installed, Some(&failed)),
            InstallStatus::Failed("offline".into())
        );
        assert_eq!(
            install_status("v0.4.0", false, &installed, None),
            InstallStatus::NoBinary
        );
        assert_eq!(
            install_status("v0.4.0", true, &installed, Some(&DownloadStatus::Complete)),
            InstallStatus::Available
        );
    }

    #[test]
    fn channels_and_dates_come_from_the_release() {
        assert_eq!(
            channel_of(&release("v1.2.0"), false),
            ReleaseChannel::Stable
        );
        assert_eq!(channel_of(&release("v0.3.0"), false), ReleaseChannel::Alpha);
        assert_eq!(
            channel_of(&release("v2.0.0"), true),
            ReleaseChannel::Nightly
        );
        assert_eq!(
            channel_of(&release("nightly-abc"), false),
            ReleaseChannel::Nightly
        );
        assert_eq!(
            release_date("2026-12-03T09:58:47Z").as_deref(),
            Some("Dec 3, 2026")
        );
        assert_eq!(release_date(""), None);
    }
}
