//! The settings the Hub's settings window lists.

use engine_state::{ConfigManager, FieldType, NamespaceSchema, SchemaEntry, Validator};
use pulsar_settings::editor::radial_menu;

/// Register every engine setting. Safe to call again.
pub fn register(config: &'static ConfigManager) {
    // The first registration of an owner is the one that stays.
    let _ = config.register(radial_menu::NS, radial_menu::OWNER, radial_menu_schema());
    pulsar_settings::register_all_settings(config);
}

/// The radial menu's settings, with its list of actions kept but not shown.
/// The list has one action per line, and the pinned `ui_settings` puts it in a
/// one-line box, which panics on a line break in debug builds. The editor's own
/// settings window edits it. Remove this once the Pulsar-Native pin has
/// `ui_settings` honour `FieldType::TextInput::multiline`.
fn radial_menu_schema() -> NamespaceSchema {
    NamespaceSchema::new(
        "Radial Menu",
        "Hold Tab for a radial menu of quick actions in the focused editor",
    )
    .setting(
        "enabled",
        SchemaEntry::new("Open the radial menu while Tab is held", true)
            .label("Enable Radial Menu")
            .page("Radial Menu")
            .field_type(FieldType::Checkbox),
    )
    .setting(
        "hold_delay_ms",
        SchemaEntry::new(
            "How long Tab must be held before the menu opens (ms). A shorter press still moves \
             focus like a normal Tab.",
            180_i64,
        )
        .label("Hold Delay (ms)")
        .page("Radial Menu")
        .field_type(FieldType::NumberInput {
            min: Some(50.0),
            max: Some(1000.0),
            step: Some(10.0),
        })
        .validator(Validator::int_range(50, 1000)),
    )
    // Without a field type it has no row, but is still loaded and saved.
    .setting(
        "items",
        SchemaEntry::new(
            "Quick actions, one per line: `Label | namespace::Action`",
            radial_menu::DEFAULT_ITEMS,
        )
        .label("Menu Items")
        .page("Radial Menu"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upstream() -> &'static ConfigManager {
        let config = Box::leak(Box::new(ConfigManager::new()));
        pulsar_settings::register_all_settings(config);
        config
    }

    fn hub() -> &'static ConfigManager {
        let config = Box::leak(Box::new(ConfigManager::new()));
        register(config);
        config
    }

    #[test]
    fn no_text_box_is_given_several_lines() {
        for setting in hub().list_all_settings() {
            if let Some(FieldType::TextInput { multiline, .. }) = setting.field_type {
                let text = setting.default_value.as_str().unwrap_or_default();
                assert!(!multiline && !text.contains('\n'), "{}", setting.key);
            }
        }
    }

    #[test]
    fn every_upstream_setting_keeps_its_default() {
        let config = hub();
        for setting in upstream().list_all_settings() {
            let ours = config.get(&setting.namespace, &setting.owner, &setting.key);
            assert_eq!(
                ours.ok().map(|value| format!("{value:?}")),
                Some(format!("{:?}", setting.default_value)),
                "{}",
                setting.key
            );
        }
    }
}
