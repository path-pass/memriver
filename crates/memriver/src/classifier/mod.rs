//! The optional check of what an agent or a dream writes. It is not built yet: where the
//! settings ask for it, this stands in and refuses every text it would have to check --
//! never lets one through unchecked.

use memriver_core::content_policy::{ContentClassifier, Verdict};
use memriver_core::settings::Env;

use crate::settings::ClassifierSettings;

/// Whether the settings ask for a check of what `changed_by` writes. What the user types
/// is never checked.
pub fn checks(table: Option<&ClassifierSettings>, changed_by: &str) -> bool {
    table.is_some_and(|table| {
        table.enabled
            && match changed_by {
                "human" => false,
                "mcp" => table.agent_writes,
                "dream" => table.dream_writes,
                _ => true,
            }
    })
}

/// The classifier the `[classifier]` table asks for; None when it asks for none.
pub fn build_classifier(
    table: Option<&ClassifierSettings>,
    _env: &Env,
) -> Option<Box<dyn ContentClassifier>> {
    let table = table.filter(|table| table.enabled)?;
    Some(Box::new(NotBuilt(table.clone())))
}

struct NotBuilt(ClassifierSettings);

impl ContentClassifier for NotBuilt {
    fn classify(&self, _text: &str, changed_by: &str) -> Verdict {
        match checks(Some(&self.0), changed_by) {
            true => Verdict::Unavailable {
                detail: "not-built".to_string(),
            },
            false => Verdict::Allowed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_is_never_checked_and_each_switch_rules_its_own_writer() {
        let table = |enabled, agent_writes, dream_writes| {
            let text = format!(
                "[classifier]\nexecutor = \"jev\"\nenabled = {enabled}\nagent_writes = {agent_writes}\n\
                 dream_writes = {dream_writes}\n"
            );
            let sandbox = memriver_test_support::Sandbox::new();
            let root = sandbox.dir.path();
            std::fs::write(root.join("settings.toml"), text).unwrap();
            crate::settings::load_classifier_settings(root)
                .unwrap()
                .unwrap()
        };
        let asked = |table: Option<&ClassifierSettings>| {
            ["human", "mcp", "dream", "another"].map(|changed_by| checks(table, changed_by))
        };
        assert_eq!(asked(None), [false; 4]);
        assert_eq!(asked(Some(&table(false, true, true))), [false; 4]);
        assert_eq!(
            asked(Some(&table(true, true, true))),
            [false, true, true, true]
        );
        assert_eq!(
            asked(Some(&table(true, false, true))),
            [false, false, true, true]
        );
        assert_eq!(
            asked(Some(&table(true, true, false))),
            [false, true, false, true]
        );
    }
}
