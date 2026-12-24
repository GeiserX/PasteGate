//! The configuration file and the state file.

mod common;

use std::fs;

use common::*;
use pastegate_core::*;

const GOOD: &str = "incoming = \"always\"\noutgoing = \"never\"\n";

#[test]
fn a_full_file_is_read() {
    let config = config(
        "incoming = \"manual\"\noutgoing = \"delay\"\nask_timeout_seconds = 5\n\
         delay_seconds = 3600\nallow_concealed = true\n\
         [[rules]]\ndirection = \"outgoing\"\nkind = \"text\"\napp = \"a.b\"\n\
         min_bytes = 1\nmax_bytes = 2\npattern = 'x'\npolicy = \"ask\"\n",
    );
    assert_eq!(config.default_policy(Direction::Incoming), Policy::Manual);
    assert_eq!(config.default_policy(Direction::Outgoing), Policy::Delay);
    assert_eq!(config.ask_timeout().as_secs(), 5);
    assert_eq!(config.delay().as_secs(), 3600);
    assert!(config.allow_concealed());
}

#[test]
fn mistakes_are_errors_with_a_clear_message() {
    let rule = |body: &str| format!("{GOOD}[[rules]]\n{body}\n");
    for (text, expected) in [
        (
            format!("{GOOD}colour = 1\n"),
            "line 3: unknown field `colour`",
        ),
        (
            rule("kind = \"text\"\npolicy = \"never\"\nap = \"x\""),
            "line 6: unknown field `ap`",
        ),
        ("incoming = \"always\"\n".into(), "missing field `outgoing`"),
        (String::new(), "missing field `incoming`"),
        (
            "incoming = \"allways\"\noutgoing = \"never\"\n".into(),
            "line 1: unknown variant `allways`",
        ),
        (
            format!("{GOOD}outgoing = \"always\"\n"),
            "line 3: duplicate key",
        ),
        (format!("{GOOD}this is not toml\n"), "line 3: "),
        (
            format!("{GOOD}ask_timeout_seconds = 0\n"),
            "`ask_timeout_seconds` must be from 1 to 3600",
        ),
        (
            format!("{GOOD}delay_seconds = 3601\n"),
            "`delay_seconds` must be from 1 to 3600",
        ),
        (format!("{GOOD}delay_seconds = -1\n"), "line 3: "),
        (
            format!("{GOOD}allow_concealed = \"yes\"\n"),
            "line 3: invalid type",
        ),
        (rule("kind = \"text\""), "missing field `policy`"),
        (rule("policy = \"never\""), "rule 1: has no condition"),
        (
            rule("app = \"a.b\"\npolicy = \"never\""),
            "rule 1: `app` needs `direction",
        ),
        (
            rule("direction = \"incoming\"\napp = \"a.b\"\npolicy = \"never\""),
            "rule 1: `app` needs `direction",
        ),
        (
            rule("direction = \"outgoing\"\napp = \" \"\npolicy = \"never\""),
            "rule 1: `app` is empty",
        ),
        (
            rule("min_bytes = 2\nmax_bytes = 1\npolicy = \"never\""),
            "rule 1: `min_bytes` is larger",
        ),
        (
            rule("kind = \"image\"\npattern = 'x'\npolicy = \"never\""),
            "rule 1: `pattern` works only",
        ),
        (
            rule("pattern = '('\npolicy = \"never\""),
            "rule 1: `pattern` is not valid",
        ),
    ] {
        let message = text.parse::<Config>().expect_err(&text).to_string();
        assert!(message.contains(expected), "{message:?} for\n{text}");
    }
}

#[test]
fn presets() {
    use Policy::{Always, Ask, Never};
    let expected = [
        (Always, Never),
        (Never, Always),
        (Ask, Ask),
        (Always, Always),
        (Never, Never),
    ];
    for (preset, (incoming, outgoing)) in Preset::ALL.into_iter().zip(expected) {
        assert_eq!(preset.defaults(), PerDirection { incoming, outgoing });
        assert!(!Config::from(preset).allow_concealed());
        let folder = tempfile::tempdir().unwrap();
        let file = ConfigFile::new(folder.path().join("new folder/config.toml"));
        file.create(preset).unwrap();
        let config = file.load().unwrap();
        assert_eq!(config.default_policy(Direction::Incoming), incoming);
        assert_eq!(config.default_policy(Direction::Outgoing), outgoing);
    }
    assert_eq!(Preset::default(), Preset::FromIphoneOnly);
}

#[test]
fn an_edit_keeps_comments_and_rules() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("config.toml");
    let before = "# my setup\nincoming = \"always\"  # from the phone\noutgoing = \"never\"\n\n\
                  # no big files\n[[rules]]\nkind = \"file\" # any\nmin_bytes = 1_000\npolicy = \"never\"\n";
    fs::write(&path, before).unwrap();
    let file = ConfigFile::new(&path);
    let config = file
        .edit(|doc| doc.apply_preset(Preset::AskBothWays))
        .unwrap();
    assert_eq!(config.default_policy(Direction::Incoming), Policy::Ask);
    let after = before
        .replacen("\"always\"", "\"ask\"", 1)
        .replacen("\"never\"", "\"ask\"", 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), after);
}

#[test]
fn an_edit_with_an_invalid_result_changes_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("config.toml");
    fs::write(&path, GOOD).unwrap();
    let file = ConfigFile::new(&path);
    let error = file.edit(|doc| doc.document_mut()["outgoing"] = toml_edit::value("open"));
    assert!(matches!(error, Err(ConfigError::Invalid { .. })));
    assert_eq!(fs::read_to_string(&path).unwrap(), GOOD);
    let mut names: Vec<_> = fs::read_dir(folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["config.toml", "config.toml.lock"],
        "no temporary file stays"
    );
}

#[test]
fn edits_at_the_same_time_are_all_kept() {
    let folder = tempfile::tempdir().unwrap();
    let file = ConfigFile::new(folder.path().join("config.toml"));
    file.create(Preset::Nothing).unwrap();
    std::thread::scope(|scope| {
        for number in 0..8 {
            let file = &file;
            scope.spawn(move || {
                file.edit(|doc| {
                    let rule: toml_edit::Table =
                        format!("min_bytes = {number}\npolicy = \"never\"\n")
                            .parse::<toml_edit::DocumentMut>()
                            .unwrap()
                            .as_table()
                            .clone();
                    doc.document_mut()
                        .entry("rules")
                        .or_insert(toml_edit::Item::ArrayOfTables(Default::default()))
                        .as_array_of_tables_mut()
                        .unwrap()
                        .push(rule);
                })
                .unwrap();
            });
        }
    });
    let text = fs::read_to_string(folder.path().join("config.toml")).unwrap();
    assert_eq!(text.matches("[[rules]]").count(), 8);
}

#[test]
fn create_never_replaces_a_file_and_load_reports_a_missing_one() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("config.toml");
    let file = ConfigFile::new(&path);
    assert_eq!(file.load().unwrap_err(), ConfigError::Missing);
    fs::write(&path, "mine").unwrap();
    assert!(matches!(
        file.create(Preset::Everything),
        Err(ConfigError::Io(_))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
}

#[cfg(unix)]
#[test]
fn an_edit_follows_a_link_and_keeps_the_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let folder = tempfile::tempdir().unwrap();
    let real = folder.path().join("real.toml");
    let link = folder.path().join("config.toml");
    fs::write(&real, GOOD).unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&real, &link).unwrap();
    ConfigFile::new(&link)
        .edit(|doc| doc.set_default(Direction::Incoming, Policy::Never))
        .unwrap();
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(
        fs::read_to_string(&real)
            .unwrap()
            .contains("incoming = \"never\"")
    );
    assert_eq!(
        fs::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
fn windows_are_stored_and_a_damaged_file_means_none() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("state.toml");
    let state = StateFile::new(&path);
    assert_eq!(state.load(), PerDirection::default());
    let windows = PerDirection {
        incoming: None,
        outgoing: Some(Window {
            opened: Wall(BASE),
            ends: Wall(BASE + 60_000),
            deadline: Mono(60_005),
            boot: BootId(u128::MAX - 1),
        }),
    };
    state.save(&windows).unwrap();
    assert_eq!(state.load(), windows);
    for damaged in [
        "[outgoing]\nopened_ms = 1\n",
        "[outgoing]\nopened_ms = -1\nends_ms = 5\n",
        "\0",
        // One good window and one that ends before it starts.
        "[outgoing]\nopened_ms = 1\nends_ms = 5\ndeadline_ms = 4\nboot = \"1\"\n\
         [incoming]\nopened_ms = 5\nends_ms = 1\ndeadline_ms = 4\nboot = \"1\"\n",
        "[outgoing]\nopened_ms = 1\nends_ms = 5\ndeadline_ms = 4\nboot = \"x\"\n",
    ] {
        fs::write(&path, damaged).unwrap();
        assert_eq!(state.load(), PerDirection::default());
    }
    state.save(&PerDirection::default()).unwrap();
    assert_eq!(state.load(), PerDirection::default());
}

#[test]
fn the_example_in_the_design_is_valid() {
    let design = include_str!("../../../docs/DESIGN.md");
    let example = design
        .split("```toml\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("DESIGN.md has a TOML example");
    config(example);
}

/// The lock must not be the configuration, whatever its name is, and it must not
/// empty a file that has the name of the lock.
#[test]
fn the_lock_never_damages_a_file() {
    let folder = tempfile::tempdir().unwrap();
    for name in ["settings.lock", "lock", "settings"] {
        let path = folder.path().join(name);
        fs::write(&path, GOOD).unwrap();
        let file = ConfigFile::new(&path);
        assert!(
            file.edit(|doc| *doc.document_mut() = Default::default())
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), GOOD, "{name}");
        file.edit(|doc| doc.apply_preset(Preset::Nothing)).unwrap();
        assert!(file.load().is_ok(), "{name}");
    }
    // The lock of `settings` has the name of the first file.
    let first = ConfigFile::new(folder.path().join("settings.lock"));
    assert!(first.load().is_ok());
}

#[cfg(unix)]
#[test]
fn writers_through_a_link_and_through_the_file_share_one_lock() {
    let folder = tempfile::tempdir().unwrap();
    let real = folder.path().join("real.toml");
    let link = folder.path().join("config.toml");
    fs::write(&real, GOOD).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    for path in [&real, &link] {
        ConfigFile::new(path)
            .edit(|_| {
                let lock = fs::File::open(folder.path().join("real.toml.lock")).unwrap();
                assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
            })
            .unwrap();
    }
}
