//! `svc ui` argument grammar.
//!
//! The grammar lives here, not in `cli/svc.rs`, so it can be tested without the
//! `gui` feature and without starting an event loop.

use crate::kernel::registry::valid_id;

pub(crate) const USAGE: &str = "\
usage: svc ui [--plugin <id>]
       svc ui shortcut add
       svc ui shortcut add <id>
       svc ui shortcut add --all
       svc ui shortcut remove
       svc ui shortcut remove <id>
       svc ui shortcut prune
       svc ui shortcut list";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    /// Open the service list, optionally opening one plugin window as well.
    Open {
        plugin: Option<String>,
    },
    Shortcut(ShortcutAction),
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShortcutAction {
    /// The shortcut for the client itself: `svc ui` without a plugin.
    AddApp,
    Add(String),
    AddAll,
    /// Remove the client shortcut recorded by [`ShortcutAction::AddApp`].
    RemoveApp,
    Remove(String),
    /// Drop the records whose plugin is gone or lost its UI, and delete the
    /// files this client created for them.
    Prune,
    List,
}

/// Parse the words after `svc ui`.
///
/// An unknown or malformed shape is a usage error. A syntactically valid but
/// structurally invalid plugin id is also a usage error: the shortcut would
/// never open a window.
pub(crate) fn parse(args: &[String]) -> Result<Action, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] => Ok(Action::Open { plugin: None }),
        ["--help" | "-h"] => Ok(Action::Help),
        ["--plugin", id] => Ok(Action::Open {
            plugin: Some(plugin_id(id)?),
        }),
        [flag] if flag.starts_with("--plugin=") => {
            let id = flag.trim_start_matches("--plugin=");
            Ok(Action::Open {
                plugin: Some(plugin_id(id)?),
            })
        }
        ["shortcut", "add"] => Ok(Action::Shortcut(ShortcutAction::AddApp)),
        ["shortcut", "add", "--all"] => Ok(Action::Shortcut(ShortcutAction::AddAll)),
        ["shortcut", "add", id] => Ok(Action::Shortcut(ShortcutAction::Add(plugin_id(id)?))),
        ["shortcut", "remove"] => Ok(Action::Shortcut(ShortcutAction::RemoveApp)),
        ["shortcut", "remove", id] => Ok(Action::Shortcut(ShortcutAction::Remove(plugin_id(id)?))),
        ["shortcut", "prune"] => Ok(Action::Shortcut(ShortcutAction::Prune)),
        ["shortcut", "list"] => Ok(Action::Shortcut(ShortcutAction::List)),
        _ => Err(USAGE.to_string()),
    }
}

fn plugin_id(value: &str) -> Result<String, String> {
    if valid_id(value) {
        Ok(value.to_string())
    } else {
        Err(format!(
            "invalid plugin id {value:?} (expected [a-z0-9][a-z0-9_-]{{0,63}})\n{USAGE}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn the_bare_command_opens_the_list() {
        assert_eq!(parse(&[]).expect("bare"), Action::Open { plugin: None });
        assert_eq!(parse(&args(&["--help"])).expect("help"), Action::Help);
    }

    #[test]
    fn a_plugin_can_be_named_in_both_flag_spellings() {
        let expected = Action::Open {
            plugin: Some("demo".into()),
        };
        assert_eq!(
            parse(&args(&["--plugin", "demo"])).expect("space"),
            expected
        );
        assert_eq!(parse(&args(&["--plugin=demo"])).expect("equals"), expected);
    }

    #[test]
    fn shortcut_verbs_are_explicit() {
        assert_eq!(
            parse(&args(&["shortcut", "add"])).expect("add app"),
            Action::Shortcut(ShortcutAction::AddApp)
        );
        assert_eq!(
            parse(&args(&["shortcut", "remove"])).expect("remove app"),
            Action::Shortcut(ShortcutAction::RemoveApp)
        );
        assert_eq!(
            parse(&args(&["shortcut", "add", "demo"])).expect("add"),
            Action::Shortcut(ShortcutAction::Add("demo".into()))
        );
        assert_eq!(
            parse(&args(&["shortcut", "add", "--all"])).expect("all"),
            Action::Shortcut(ShortcutAction::AddAll)
        );
        assert_eq!(
            parse(&args(&["shortcut", "remove", "demo"])).expect("remove"),
            Action::Shortcut(ShortcutAction::Remove("demo".into()))
        );
        assert_eq!(
            parse(&args(&["shortcut", "prune"])).expect("prune"),
            Action::Shortcut(ShortcutAction::Prune)
        );
        assert_eq!(
            parse(&args(&["shortcut", "list"])).expect("list"),
            Action::Shortcut(ShortcutAction::List)
        );
    }

    #[test]
    fn malformed_shapes_and_ids_are_usage_errors() {
        for bad in [
            vec!["--plugin"],
            vec!["--plugin", "Demo"],
            vec!["--plugin", "../demo"],
            vec!["shortcut"],
            vec!["shortcut", "prune", "extra"],
            vec!["shortcut", "add", "ok", "extra"],
            vec!["--wat"],
        ] {
            assert!(parse(&args(&bad)).is_err(), "{bad:?} must be rejected");
        }
    }
}
