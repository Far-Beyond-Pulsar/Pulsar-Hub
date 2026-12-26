use gpui::prelude::*;
use gpui::*;
use ui::{
    button::Button, button::ButtonVariants as _, h_flex, v_flex, ActiveTheme as _, Disableable as _, Icon,
    IconName,
};

use crate::screen::EntryScreen;

pub fn render_new_project_modal(
    screen: &mut EntryScreen,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    crate::component::render_modal(
        "New Project",
        render_new_project_content(screen, cx),
        Some(std::rc::Rc::new(|this, _, cx| {
            this.close_new_project_modal(cx);
        })),
        cx,
    )
}

fn render_new_project_content(
    screen: &mut EntryScreen,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    let name = screen.state.input.new_project_name_text.clone();
    let location = screen.new_project_location();
    let checked = crate::service::project_service::ProjectService::check_new_project(
        &location, &name,
    );
    // Say nothing about an empty box; the disabled button is enough.
    let error = screen.state.input.new_project_error.clone().or_else(|| {
        checked
            .as_ref()
            .err()
            .filter(|_| !name.is_empty())
            .cloned()
    });
    let creating = screen.state.input.creating_project;
    let theme = cx.theme();
    let project_name_input = screen.inputs().new_project_name.clone();

    v_flex()
        .gap_4()
        .child(
            v_flex()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Create a new Pulsar Engine project from scratch"),
                ),
        )
        .child(
            v_flex()
                .max_w(px(600.))
                .gap_4()
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child("Project Name"),
                        )
                        .child(
                            ui::input::Input::new(&project_name_input).w_full(),
                        ),
                )
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child("Location"),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .px_3()
                                        .py_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_sm()
                                        .text_color(theme.foreground)
                                        .child(location.to_string_lossy().to_string()),
                                )
                                .child(
                                    Button::new("browse-location")
                                        .label("Browse")
                                        .ghost()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.browse_project_location(cx);
                                        })),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .p_4()
                        .gap_2()
                        .rounded_lg()
                        .bg(theme.secondary.opacity(0.12))
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("What\u{2019}s Created"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .line_height(relative(1.6))
                                .child("A Pulsar.toml manifest file\nassets/ scenes/ scripts/ prefabs/ directories\na Git repository initialized"),
                        ),
                )
                .when_some(error, |this, error| {
                    this.child(div().text_sm().text_color(theme.danger).child(error))
                })
                .child(
                    h_flex()
                        .pt_2()
                        .child(
                            Button::new("create-project-btn")
                                .label("Create Project")
                                .primary()
                                .disabled(checked.is_err() || creating)
                                .loading(creating)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.create_new_project(window, cx);
                                })),
                        ),
                ),
        )
}
