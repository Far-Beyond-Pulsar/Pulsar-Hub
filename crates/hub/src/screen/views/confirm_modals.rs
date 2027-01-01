//! "Are you sure?" dialogs for actions that cannot be undone.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::*;
use ui::{
    button::Button, button::ButtonVariants as _, h_flex, v_flex, ActiveTheme as _, Disableable as _,
};

use crate::screen::EntryScreen;
use crate::util::formatters::format_size;

pub fn render_remove_engine_modal(
    screen: &mut EntryScreen,
    cx: &mut Context<EntryScreen>,
) -> AnyElement {
    let Some(pending) = screen.state.ui.pending_engine_removal.clone() else {
        return Empty.into_any_element();
    };
    let is_source = pending.version.eq_ignore_ascii_case("src");
    let (title, explanation, confirm) = if is_source {
        (
            "Forget source checkout?".to_string(),
            "The Hub stops listing this folder. No files are deleted.".to_string(),
            "Forget",
        )
    } else {
        (
            format!(
                "Remove engine {}?",
                crate::service::installer_service::version_label(&pending.version)
            ),
            format!(
                "This permanently deletes the folder and everything in it ({}).",
                pending
                    .size_bytes
                    .map(format_size)
                    .unwrap_or_else(|| "size unknown".to_string())
            ),
            "Remove",
        )
    };
    let theme = cx.theme();
    let content = v_flex()
        .gap_3()
        .child(
            div()
                .text_sm()
                .text_color(theme.foreground)
                .child(explanation),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(pending.path.display().to_string()),
        )
        .when(!pending.projects.is_empty(), |this| {
            this.child(div().text_sm().text_color(theme.warning).child(format!(
                "Projects using this engine: {}",
                pending.projects.join(", ")
            )))
        })
        .when_some(pending.error.clone(), |this, error| {
            this.child(div().text_sm().text_color(theme.danger).child(error))
        })
        .child(
            h_flex()
                .gap_2()
                .justify_end()
                .child(
                    Button::new("cancel-remove-engine")
                        .label("Cancel")
                        .ghost()
                        .disabled(pending.removing)
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_remove_version(cx))),
                )
                .child(
                    Button::new("confirm-remove-engine")
                        .label(confirm)
                        .danger()
                        .disabled(pending.removing)
                        .loading(pending.removing)
                        .on_click(cx.listener(|this, _, _, cx| this.confirm_remove_version(cx))),
                ),
        );

    crate::component::render_modal(
        title,
        content,
        Some(Rc::new(|this: &mut EntryScreen, _, cx| {
            this.cancel_remove_version(cx)
        })),
        cx,
    )
    .into_any_element()
}

pub fn render_delete_cloud_project_modal(
    screen: &mut EntryScreen,
    cx: &mut Context<EntryScreen>,
) -> AnyElement {
    let Some(pending) = screen.state.ui.pending_cloud_delete.clone() else {
        return Empty.into_any_element();
    };
    let theme = cx.theme();
    let content = v_flex()
        .gap_3()
        .child(div().text_sm().text_color(theme.foreground).child(
            "This deletes the project on the server, for everyone who uses it. It cannot be undone.",
        ))
        .child(
            h_flex()
                .gap_2()
                .justify_end()
                .child(
                    Button::new("cancel-delete-cloud-project")
                        .label("Cancel")
                        .ghost()
                        .on_click(
                            cx.listener(|this, _, _, cx| this.cancel_delete_cloud_project(cx)),
                        ),
                )
                .child(
                    Button::new("confirm-delete-cloud-project")
                        .label("Delete")
                        .danger()
                        .on_click(
                            cx.listener(|this, _, _, cx| this.confirm_delete_cloud_project(cx)),
                        ),
                ),
        );

    crate::component::render_modal(
        format!("Delete {}?", pending.name),
        content,
        Some(Rc::new(|this: &mut EntryScreen, _, cx| {
            this.cancel_delete_cloud_project(cx)
        })),
        cx,
    )
    .into_any_element()
}
