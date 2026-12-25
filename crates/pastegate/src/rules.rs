//! Reads the configuration for the settings window, and changes it there. The
//! core decides what is valid: every change goes through `ConfigFile::edit`.

use std::io::ErrorKind;
use std::path::Path;

use pastegate_core::{Config, ConfigDoc, ConfigError, ConfigFile, Direction, Kind, Policy, Preset};
use serde::Deserialize;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value, value};

use crate::command::direction_word;

/// A rule as it is written in the file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleText {
    /// Only this direction.
    pub direction: Option<Direction>,
    /// Only this kind of content.
    pub kind: Option<Kind>,
    /// Only copies from this app, by bundle id.
    pub app: Option<String>,
    /// Only from this size.
    pub min_bytes: Option<u64>,
    /// Only up to this size.
    pub max_bytes: Option<u64>,
    /// Only text that fits this regular expression.
    pub pattern: Option<String>,
    /// What happens then.
    pub policy: Policy,
}

impl RuleText {
    /// Whether the rule can be about copies in this direction.
    pub fn is_for(&self, direction: Direction) -> bool {
        self.direction.is_none_or(|wanted| wanted == direction)
    }
}

/// Every kind, in menu order.
pub const KINDS: [Kind; 5] = [Kind::Text, Kind::Link, Kind::Image, Kind::File, Kind::Other];

/// The word for a kind.
pub fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "text",
        Kind::Link => "link",
        Kind::Image => "image",
        Kind::File => "file",
        Kind::Other => "other",
    }
}

/// One valid configuration file: what the engine uses, and the rules as text.
/// Both come from the same bytes.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// For the engine.
    pub config: Config,
    /// For the settings window and the incoming gate.
    pub rules: Vec<RuleText>,
}

#[derive(Deserialize)]
struct OnlyRules {
    #[serde(default)]
    rules: Vec<RuleText>,
}

/// Reads the file.
pub fn load(path: &Path) -> Result<Loaded, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|error| match error.kind() {
        ErrorKind::NotFound => ConfigError::Missing,
        _ => ConfigError::Io(error.to_string()),
    })?;
    let config = text.parse()?;
    let only: OnlyRules = toml_edit::de::from_str(&text).map_err(|error| ConfigError::Invalid {
        line: None,
        message: error.message().to_owned(),
    })?;
    Ok(Loaded {
        config,
        rules: only.rules,
    })
}

/// One change of the configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// The default policy of a direction.
    Default(Direction, Policy),
    /// Both default policies.
    Preset(Preset),
    /// How long a prompt waits.
    AskTimeout(u64),
    /// How long `delay` waits.
    Delay(u64),
    /// Whether concealed and transient content may cross.
    AllowConcealed(bool),
    /// Adds a rule at the end.
    AddRule(RuleText),
    /// Replaces the rule at this place, if it is still the first one given.
    ChangeRule(usize, RuleText, RuleText),
    /// Removes the rule at this place, if it is still this one.
    RemoveRule(usize, RuleText),
    /// Exchanges the rule at this place, if it is still this one, with the one
    /// above it.
    MoveRuleUp(usize, RuleText),
    /// Exchanges the rule at this place, if it is still this one, with the next.
    MoveRuleDown(usize, RuleText),
}

/// Makes one change. The error is for the user.
pub fn edit(path: &Path, edit: &Edit) -> Result<(), String> {
    let file = ConfigFile::new(path);
    if let Edit::Preset(preset) = edit
        && !path.exists()
    {
        // The one way back from a lost file, and only when the user asks.
        return file
            .create(*preset)
            .map(drop)
            .map_err(|error| error.to_string());
    }
    let mut outdated = false;
    file.edit(|doc| outdated = !apply(doc, edit))
        .map_err(|error| error.to_string())?;
    if outdated {
        return Err("the rules in the file changed in the meantime; try again".to_owned());
    }
    Ok(())
}

/// False when the file no longer holds the rule that the change is about.
fn apply(doc: &mut ConfigDoc, edit: &Edit) -> bool {
    match edit {
        Edit::Default(direction, policy) => doc.set_default(*direction, *policy),
        Edit::Preset(preset) => doc.apply_preset(*preset),
        Edit::AskTimeout(seconds) => set_seconds(doc, "ask_timeout_seconds", *seconds),
        Edit::Delay(seconds) => set_seconds(doc, "delay_seconds", *seconds),
        Edit::AllowConcealed(allow) => set(doc.document_mut(), "allow_concealed", (*allow).into()),
        Edit::AddRule(_)
        | Edit::ChangeRule(..)
        | Edit::RemoveRule(..)
        | Edit::MoveRuleUp(..)
        | Edit::MoveRuleDown(..) => {
            return edit_rules(doc.document_mut(), edit);
        }
    }
    true
}

fn set_seconds(doc: &mut ConfigDoc, key: &str, seconds: u64) {
    // The core allows 3600 at most, so it refuses what does not fit here too.
    let seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
    set(doc.document_mut(), key, seconds.into());
}

/// Sets a value and keeps the comment behind it.
fn set(doc: &mut DocumentMut, key: &str, mut new: Value) {
    if let Some(old) = doc.get(key).and_then(Item::as_value) {
        *new.decor_mut() = old.decor().clone();
    }
    doc[key] = Item::Value(new);
}

fn edit_rules(doc: &mut DocumentMut, edit: &Edit) -> bool {
    // `rules = [{ … }]` is allowed too.
    let old = match doc.remove("rules") {
        None => ArrayOfTables::new(),
        Some(item) => match item.into_array_of_tables() {
            Ok(rules) => rules,
            Err(item) => {
                doc.insert("rules", item);
                return false;
            }
        },
    };
    let mut rules: Vec<Table> = old.into_iter().collect();
    let is_still = |rules: &[Table], place: usize, expected: &RuleText| {
        rules
            .get(place)
            .is_some_and(|table| text_of(table).as_ref() == Some(expected))
    };
    let done = match edit {
        Edit::AddRule(rule) => {
            let mut table = Table::new();
            write(&mut table, rule);
            table.decor_mut().set_prefix("\n");
            rules.push(table);
            true
        }
        Edit::ChangeRule(place, old, new) if is_still(&rules, *place, old) => {
            write(&mut rules[*place], new);
            true
        }
        Edit::RemoveRule(place, old) if is_still(&rules, *place, old) => {
            rules.remove(*place);
            true
        }
        Edit::MoveRuleUp(place, old) if is_still(&rules, *place, old) && *place > 0 => {
            rules.swap(*place, place - 1);
            true
        }
        Edit::MoveRuleDown(place, old)
            if is_still(&rules, *place, old) && place + 1 < rules.len() =>
        {
            rules.swap(*place, place + 1);
            true
        }
        _ => false,
    };
    if !rules.is_empty() {
        let mut all = ArrayOfTables::new();
        for (place, mut table) in rules.into_iter().enumerate() {
            // Tables are written by their position, not by their order here.
            table.set_position(Some(isize::try_from(place).unwrap_or(isize::MAX)));
            all.push(table);
        }
        doc.insert("rules", Item::ArrayOfTables(all));
    }
    done
}

fn text_of(table: &Table) -> Option<RuleText> {
    let mut doc = DocumentMut::new();
    *doc.as_table_mut() = table.clone();
    toml_edit::de::from_document(doc).ok()
}

fn write(table: &mut Table, rule: &RuleText) {
    // The core refuses a size that TOML cannot hold.
    let size = |bytes: u64| value(i64::try_from(bytes).unwrap_or(i64::MAX));
    for (key, new) in [
        (
            "direction",
            rule.direction.map(|d| value(direction_word(d))),
        ),
        ("app", rule.app.as_deref().map(value)),
        ("kind", rule.kind.map(|kind| value(kind_word(kind)))),
        ("min_bytes", rule.min_bytes.map(size)),
        ("max_bytes", rule.max_bytes.map(size)),
        ("pattern", rule.pattern.as_deref().map(value)),
        ("policy", Some(value(rule.policy.as_str()))),
    ] {
        match new {
            None => {
                table.remove(key);
            }
            Some(mut new) => {
                if let (Some(new), Some(old)) =
                    (new.as_value_mut(), table.get(key).and_then(Item::as_value))
                {
                    *new.decor_mut() = old.decor().clone();
                }
                table.insert(key, new);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"# mine
incoming = "always" # in
outgoing = "never"

# numbers
[[rules]]
pattern = '\d{6}' # codes
policy = "never"

# pictures
[[rules]]
kind = "image"
policy = "ask"
"#;

    fn file(text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        std::fs::write(&path, text).unwrap();
        (folder, path)
    }

    fn rule(policy: Policy) -> RuleText {
        RuleText {
            direction: Some(Direction::Outgoing),
            kind: None,
            app: Some("com.example.editor".into()),
            min_bytes: None,
            max_bytes: Some(10),
            pattern: None,
            policy,
        }
    }

    #[test]
    fn every_setting_reaches_the_file_and_comments_stay() {
        let (_folder, path) = file(FILE);
        for change in [
            Edit::Default(Direction::Incoming, Policy::Ask),
            Edit::AskTimeout(7),
            Edit::Delay(8),
            Edit::AllowConcealed(true),
            Edit::AddRule(rule(Policy::Manual)),
        ] {
            edit(&path, &change).unwrap();
        }
        let loaded = load(&path).unwrap();
        let config = &loaded.config;
        assert_eq!(config.default_policy(Direction::Incoming), Policy::Ask);
        assert_eq!(config.ask_timeout().as_secs(), 7);
        assert_eq!(config.delay().as_secs(), 8);
        assert!(config.allow_concealed());
        assert_eq!(loaded.rules.len(), 3);
        assert_eq!(loaded.rules[2], rule(Policy::Manual));
        let text = std::fs::read_to_string(&path).unwrap();
        for comment in ["# mine", "# in", "# numbers", "# codes", "# pictures"] {
            assert!(text.contains(comment), "{comment} is gone:\n{text}");
        }
    }

    #[test]
    fn rules_move_with_their_comments_and_can_go() {
        let (_folder, path) = file(FILE);
        let before = load(&path).unwrap().rules;
        edit(&path, &Edit::MoveRuleDown(0, before[0].clone())).unwrap();
        let after = load(&path).unwrap().rules;
        assert_eq!(after, [before[1].clone(), before[0].clone()]);
        let text = std::fs::read_to_string(&path).unwrap();
        let place = |part: &str| text.find(part).unwrap_or_else(|| panic!("{part}\n{text}"));
        assert!(place("# pictures") < place("image"));
        assert!(place("image") < place("# numbers"));
        assert!(place("# numbers") < place("# codes"));

        edit(&path, &Edit::RemoveRule(0, after[0].clone())).unwrap();
        edit(&path, &Edit::RemoveRule(0, after[1].clone())).unwrap();
        assert!(load(&path).unwrap().rules.is_empty());
    }

    #[test]
    fn only_the_selected_rule_moves_up() {
        let (_folder, path) = file(FILE);
        let [first, second] = load(&path).unwrap().rules.try_into().unwrap();
        // Another program changed the selected rule, and not the one above it.
        let other = rule(Policy::Manual);
        edit(&path, &Edit::ChangeRule(1, second.clone(), other.clone())).unwrap();
        assert!(edit(&path, &Edit::MoveRuleUp(1, second)).is_err());
        let rules = || load(&path).unwrap().rules;
        assert_eq!(rules(), [first.clone(), other.clone()]);
        edit(&path, &Edit::MoveRuleUp(1, other.clone())).unwrap();
        assert_eq!(rules(), [other.clone(), first]);
        assert!(edit(&path, &Edit::MoveRuleUp(0, other)).is_err());
    }

    #[test]
    fn a_change_keeps_what_it_is_not_about_and_refuses_an_outdated_rule() {
        let (_folder, path) = file(FILE);
        let old = load(&path).unwrap().rules[0].clone();
        let new = RuleText {
            policy: Policy::Ask,
            ..old.clone()
        };
        edit(&path, &Edit::ChangeRule(0, old.clone(), new.clone())).unwrap();
        assert_eq!(load(&path).unwrap().rules[0], new);
        assert!(std::fs::read_to_string(&path).unwrap().contains("# codes"));

        let text = std::fs::read_to_string(&path).unwrap();
        for change in [
            Edit::ChangeRule(0, old.clone(), new),
            Edit::RemoveRule(0, old.clone()),
            Edit::MoveRuleDown(0, old),
        ] {
            assert!(edit(&path, &change).is_err());
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn rules_in_one_line_can_be_edited() {
        let (_folder, path) = file(
            "incoming = \"ask\"\noutgoing = \"ask\"\nrules = [{ kind = \"file\", policy = \"never\" }]\n",
        );
        edit(&path, &Edit::AddRule(rule(Policy::Never))).unwrap();
        let rules = load(&path).unwrap().rules;
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].kind, Some(Kind::File));
    }

    #[test]
    fn an_invalid_rule_leaves_the_file_as_it_was() {
        let (_folder, path) = file(FILE);
        let wrong = RuleText {
            pattern: Some("(".into()),
            ..rule(Policy::Never)
        };
        let error = edit(&path, &Edit::AddRule(wrong)).unwrap_err();
        assert!(error.contains("rule 3"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), FILE);
    }

    #[test]
    fn a_lost_file_comes_back_only_with_a_preset() {
        let (_folder, path) = file(FILE);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(load(&path).unwrap_err(), ConfigError::Missing);
        assert!(edit(&path, &Edit::Delay(5)).is_err());
        assert!(!path.exists());
        edit(&path, &Edit::Preset(Preset::Nothing)).unwrap();
        let config = load(&path).unwrap().config;
        assert_eq!(config.default_policy(Direction::Incoming), Policy::Never);
    }
}
