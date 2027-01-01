//! Loads the saved settings the Hub's settings window shows.

use std::path::Path;

use engine_state::{global_config, GlobalSettings, ProjectSettings};

/// Make the registered settings what is on disk: the editor's and, if given,
/// the project's. Saving writes every setting, so anything not loaded first
/// would be replaced by its default.
pub fn load(project: Option<&Path>) {
    let project = project
        // Opening the window should not create the folder.
        .filter(|path| path.join(".pulsar").is_dir())
        .and_then(ProjectSettings::new);
    load_from(&GlobalSettings::new(), project.as_ref());
}

fn load_from(editor: &GlobalSettings, project: Option<&ProjectSettings>) {
    // Loading leaves settings that a file does not name as they are, such as
    // those of the project whose window was open before.
    for (namespace, owner) in global_config().list_all_owners() {
        if let Some(handle) = global_config().owner_handle(&namespace, &owner.join("/")) {
            for setting in handle.list_settings() {
                let _ = handle.reset_to_default(&setting.key);
            }
        }
    }
    editor.load_all();
    if let Some(project) = project {
        project.load_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, as the registered settings are shared by the whole process.
    #[test]
    fn saving_keeps_what_was_saved_before() {
        engine_state::register_default_settings();
        let editor_dir = tempfile::tempdir().unwrap();
        let menu = editor_dir.path().join("editor/radial_menu.toml");
        std::fs::create_dir_all(menu.parent().unwrap()).unwrap();
        std::fs::write(&menu, "items = \"Mine | my::Action\"\n").unwrap();
        let editor = GlobalSettings::with_dir(editor_dir.path());

        let changed = tempfile::tempdir().unwrap();
        let graphics = changed.path().join(".pulsar/project/graphics.toml");
        std::fs::create_dir_all(graphics.parent().unwrap()).unwrap();
        std::fs::write(&graphics, "bloom_enabled = false\n").unwrap();
        let project = ProjectSettings::new(changed.path()).unwrap();
        let bloom = || {
            let value = global_config().get("project", "graphics", "bloom_enabled");
            value.unwrap().as_bool().unwrap()
        };

        load_from(&editor, Some(&project));
        editor.save_all().unwrap();
        project.save_all().unwrap();
        let saved = std::fs::read_to_string(&menu).unwrap();
        assert!(saved.contains("Mine | my::Action"), "{saved}");
        assert!(!bloom());
        let saved = std::fs::read_to_string(&graphics).unwrap();
        assert!(saved.contains("bloom_enabled = false"), "{saved}");

        // Another project does not get this one's settings.
        load_from(&editor, None);
        assert!(bloom());
    }
}
