//! "Are you sure?" dialogs for actions that cannot be undone.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::*;
use ui::{button::Button, button::ButtonVariants as _, h_flex, v_flex, ActiveTheme as _};

use crate::screen::EntryScreen;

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
