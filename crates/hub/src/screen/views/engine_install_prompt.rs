use gpui::prelude::*;
use gpui::*;
use ui::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, ActiveTheme as _, Icon, IconName,
};

use crate::component::render_modal;
use crate::core::types::EnginePrompt;
use crate::screen::EntryScreen;
use crate::service::engine_switch::{self, EngineChoice};
use crate::service::installer_service::{is_nightly, is_src_version, unavailable_nightly};

pub fn render_engine_install_prompt(
    screen: &mut EntryScreen,
    cx: &mut Context<EntryScreen>,
) -> gpui::AnyElement {
    let Some(prompt) = screen.state.ui.engine_prompt.clone() else {
        return div().into_any_element();
    };
    match prompt.switch_to.clone() {
        Some(choice) => render_switch_warning(&prompt, choice, cx),
        None => render_required(screen, &prompt, cx),
    }
}

fn warning_title(text: &'static str, color: Hsla) -> impl IntoElement {
    h_flex()
        .gap_2()
        .items_center()
        .child(
            Icon::new(IconName::WarningTriangle)
                .size(px(18.))
                .text_color(color),
        )
        .child(div().child(text))
}

fn render_required(
    screen: &mut EntryScreen,
    prompt: &EnginePrompt,
    cx: &mut Context<EntryScreen>,
) -> gpui::AnyElement {
    let choices = prompt.choosing.then(|| {
        engine_switch::engine_choices(
            &screen.state.versions.installed,
            &screen.state.versions.available_releases,
            &prompt.required,
        )
    });
    let fetching = screen.state.versions.fetching;
    let dropdown = Button::new("engine-prompt-switch")
        .label("Switch engine version")
        .icon(if prompt.choosing {
            IconName::ChevronUp
        } else {
            IconName::ChevronDown
        })
        .compact()
        .ghost()
        .on_click(cx.listener(|this, _, _, cx| this.toggle_engine_choices(cx)));
    let list = choices.map(|choices| render_choices(choices, fetching, cx));
    let theme = cx.theme();
    let name = &prompt.project_name;
    let needs_src = !prompt.switching && is_src_version(&prompt.required);
    let versions = &screen.state.versions;
    let unavailable = (!prompt.switching)
        .then(|| unavailable_nightly(&versions.channel_sources, &prompt.required))
        .flatten();
    // Until the releases are read, whether a nightly can be installed is not known.
    let checking = fetching && is_nightly(&prompt.required);
    let installable = !needs_src && !prompt.switching && unavailable.is_none() && !checking;
    let (title, message, hint) = if prompt.switching {
        (
            div().child("Switch Engine Version").into_any_element(),
            if prompt.required.is_empty() {
                format!("“{name}” doesn’t name an engine version.")
            } else {
                format!("“{name}” uses engine “{}”.", prompt.required)
            },
            "Pick the version to switch to. Add a source build in Engine Versions to see it here.",
        )
    } else if needs_src {
        (
            warning_title("Source Build Required", theme.warning).into_any_element(),
            format!("“{name}” uses a source build of the engine, and none is set up."),
            "Add your Pulsar-Native checkout with “Add src” in Engine Versions.",
        )
    } else if let Some(reason) = unavailable {
        (
            warning_title("Engine No Longer Available", theme.warning).into_any_element(),
            reason,
            "Switch to another engine version to open the project.",
        )
    } else {
        (
            warning_title("Engine Required", theme.warning).into_any_element(),
            format!(
                "“{name}” requires engine “{}”, which isn’t installed.",
                prompt.required
            ),
            if checking {
                "Checking that it can still be downloaded…"
            } else {
                "Would you like to install it automatically?"
            },
        )
    };

    render_modal(
        title,
        v_flex()
            .gap_4()
            .child(div().text_sm().text_color(theme.foreground).child(message))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(hint),
            )
            .children(list)
            .children(prompt.error.clone().map(|error| {
                div().text_sm().text_color(theme.danger).child(error)
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_between()
                    .child(div().when(!prompt.switching, |this| this.child(dropdown)))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("engine-prompt-cancel")
                                    .label(if prompt.switching { "Cancel" } else { "Not now" })
                                    .compact()
                                    .ghost()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_engine_prompt(cx);
                                    })),
                            )
                            .when(needs_src, |this| {
                                this.child(
                                    Button::new("engine-prompt-versions")
                                        .label("Open Engine Versions")
                                        .primary()
                                        .compact()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_versions_from_prompt(cx);
                                        })),
                                )
                            })
                            .when(installable, |this| {
                                this.child(
                                    Button::new("engine-prompt-install")
                                        .label("Install")
                                        .primary()
                                        .compact()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.install_engine_from_prompt(cx);
                                        })),
                                )
                            }),
                    ),
            ),
        Some(std::rc::Rc::new(|this, _, cx| {
            this.close_engine_prompt(cx);
        })),
        cx,
    )
    .into_any_element()
}

/// The dropped-down list of versions, inside the dialog's own card.
fn render_choices(
    choices: Vec<EngineChoice>,
    fetching: bool,
    cx: &mut Context<EntryScreen>,
) -> impl IntoElement {
    let (muted, border, hover) = {
        let theme = cx.theme();
        (
            theme.muted_foreground,
            theme.border,
            theme.secondary.opacity(0.4),
        )
    };
    let note = if fetching {
        Some("Loading releases…")
    } else if choices.is_empty() {
        Some("No other engine versions found.")
    } else {
        None
    };
    let rows = choices.into_iter().enumerate().map(|(index, choice)| {
        let status = if is_src_version(&choice.version) {
            "Source build"
        } else if choice.installed {
            "Installed"
        } else {
            "Download"
        };
        h_flex()
            .id(("engine-choice", index))
            .flex_shrink_0()
            .w_full()
            .px_3()
            .py_2()
            .gap_3()
            .justify_between()
            .text_sm()
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(div().min_w_0().truncate().child(choice.version.clone()))
            .child(div().text_xs().text_color(muted).child(status))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.confirm_engine_switch(Some(choice.clone()), cx);
            }))
    });
    v_flex()
        .id("engine-choices")
        .w_full()
        .max_h(px(220.))
        .overflow_y_scroll()
        .rounded_md()
        .border_1()
        .border_color(border)
        .children(rows)
        .children(note.map(|note| div().px_3().py_2().text_sm().text_color(muted).child(note)))
}

/// The last stop before the project's engine version is rewritten.
fn render_switch_warning(
    prompt: &EnginePrompt,
    choice: EngineChoice,
    cx: &mut Context<EntryScreen>,
) -> gpui::AnyElement {
    let requirement = engine_switch::requirement_for(&choice.version);
    let confirm = if choice.installed {
        "Switch anyway"
    } else {
        "Switch and install"
    };
    let made_for = if prompt.required.is_empty() {
        format!("“{}” doesn’t name an engine version.", prompt.project_name)
    } else {
        format!(
            "“{}” was made for engine “{}”.",
            prompt.project_name, prompt.required
        )
    };
    let theme = cx.theme();

    render_modal(
        warning_title("Switching Engine Is Dangerous", theme.danger),
        v_flex()
            .gap_4()
            .child(div().text_sm().text_color(theme.foreground).child(format!(
                "{made_for} Its Pulsar.toml will be changed to “{requirement}”."
            )))
            .child(div().text_sm().text_color(theme.danger).child(
                "A different engine may fail to open the project, break scenes, assets or \
                 plugins, or save them in a form the old engine can’t read. Commit or back up \
                 the project first.",
            ))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("engine-switch-back")
                            .label("Cancel")
                            .compact()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_engine_switch(None, cx);
                            })),
                    )
                    .child(
                        Button::new("engine-switch-confirm")
                            .label(confirm)
                            .danger()
                            .compact()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.switch_engine_from_prompt(cx);
                            })),
                    ),
            ),
        Some(std::rc::Rc::new(|this, _, cx| {
            this.confirm_engine_switch(None, cx);
        })),
        cx,
    )
    .into_any_element()
}
