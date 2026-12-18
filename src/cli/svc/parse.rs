//! Sub-verb argument parsers for "svc" (#499 split).
//!
//! Kept out of "svc.rs" so the command table stays under the file budget. Every
//! function turns one verb's arguments into the parent module's Command.

use std::path::PathBuf;

use crate::platform::log::Level;

use super::{AuthAction, Command, DaemonVerb, TrustAction};

pub(super) fn parse(args: &[String]) -> Result<Command, ()> {
    let Some(command) = args.first().map(String::as_str) else {
        return Err(());
    };

    match command {
        "list" => {
            if args.len() == 1 {
                Ok(Command::List)
            } else {
                Err(())
            }
        }
        "status" => {
            let mut id = None;
            let mut json = false;
            let mut resources = false;
            for arg in &args[1..] {
                if arg == "--json" {
                    json = true;
                } else if arg == "--resources" {
                    resources = true;
                } else if arg.starts_with('-') || id.is_some() {
                    return Err(());
                } else {
                    id = Some(arg.clone());
                }
            }
            if resources {
                return match id {
                    None => Ok(Command::Resources { json }),
                    Some(_) => Err(()),
                };
            }
            id.map(|id| Command::Status { id, json }).ok_or(())
        }
        "start" | "stop" | "restart" | "enable" | "disable" => {
            if args.len() != 2 || args[1].starts_with('-') {
                return Err(());
            }
            let verb = match command {
                "start" => DaemonVerb::Start,
                "stop" => DaemonVerb::Stop,
                "restart" => DaemonVerb::Restart,
                "enable" => DaemonVerb::Enable,
                "disable" => DaemonVerb::Disable,
                _ => unreachable!("matched daemon command"),
            };
            Ok(Command::Daemon {
                verb,
                id: args[1].clone(),
            })
        }
        "install" => install(&args[1..]),
        "uninstall" => uninstall(&args[1..]),
        "logs" => logs(&args[1..]),
        "stats" => {
            if args.len() > 2 || args.get(1).is_some_and(|arg| arg != "--json") {
                return Err(());
            }
            Ok(Command::Stats {
                json: args.get(1).is_some_and(|arg| arg == "--json"),
            })
        }
        "compat" => compat(&args[1..]),
        "reload" if args.len() == 1 => Ok(Command::Reload),
        "auth" | "lan" => auth(&args[1..]),
        "trust" => trust(&args[1..]),
        "config" => config(&args[1..]),
        "ui" => Ok(Command::Ui {
            args: args[1..].to_vec(),
        }),
        _ => Err(()),
    }
}

pub(super) fn install(args: &[String]) -> Result<Command, ()> {
    let mut path = None;
    let mut strategy = "replace".to_string();
    let mut allow_hooks = false;
    let mut root = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--strategy" {
            index += 1;
            strategy = args.get(index).ok_or(())?.clone();
        } else if let Some(value) = arg.strip_prefix("--strategy=") {
            strategy = value.to_string();
        } else if arg == "--allow-hooks" {
            allow_hooks = true;
        } else if arg == "--root" {
            index += 1;
            root = Some(PathBuf::from(args.get(index).ok_or(())?));
        } else if let Some(value) = arg.strip_prefix("--root=") {
            root = Some(PathBuf::from(value));
        } else if arg.starts_with('-') || path.is_some() {
            return Err(());
        } else {
            path = Some(PathBuf::from(arg));
        }
        index += 1;
    }
    if strategy != "keep-old" && strategy != "replace" {
        return Err(());
    }
    path.map(|path| Command::Install {
        path,
        strategy,
        allow_hooks,
        root,
    })
    .ok_or(())
}

pub(super) fn uninstall(args: &[String]) -> Result<Command, ()> {
    let mut id = None;
    let mut purge = false;
    let mut force = false;
    for arg in args {
        if arg == "--purge" {
            purge = true;
        } else if arg == "--force" {
            force = true;
        } else if arg.starts_with('-') || id.is_some() {
            return Err(());
        } else {
            id = Some(arg.clone());
        }
    }
    id.map(|id| Command::Uninstall { id, purge, force })
        .ok_or(())
}

pub(super) fn config(args: &[String]) -> Result<Command, ()> {
    match args {
        [action] if action == "tune" => Ok(Command::ConfigTune { write: false }),
        [action, flag] if action == "tune" && flag == "--write" => {
            Ok(Command::ConfigTune { write: true })
        }
        _ => Err(()),
    }
}

pub(super) fn trust(args: &[String]) -> Result<Command, ()> {
    let action = match args {
        [action] if action == "list" => TrustAction::List,
        [action, path] if action == "add" && !path.starts_with('-') => {
            TrustAction::Add(PathBuf::from(path))
        }
        [action, id] if action == "remove" && !id.starts_with('-') => {
            TrustAction::Remove(id.clone())
        }
        _ => return Err(()),
    };
    Ok(Command::Trust { action })
}

pub(super) fn auth(args: &[String]) -> Result<Command, ()> {
    match args {
        [action] if action == "status" => Ok(Command::Auth {
            action: AuthAction::Status,
        }),
        [action, password]
            if action == "passwd" && !password.is_empty() && !password.starts_with('-') =>
        {
            Ok(Command::Auth {
                action: AuthAction::Passwd(password.clone()),
            })
        }
        _ => Err(()),
    }
}

pub(super) fn compat(args: &[String]) -> Result<Command, ()> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(Command::Compat { json: false });
    };
    if first == "--json" {
        return if args.len() == 1 {
            Ok(Command::Compat { json: true })
        } else {
            Err(())
        };
    }
    if first != "init" {
        return Err(());
    }
    let mut device = None;
    let mut dry_run = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--device" => {
                index += 1;
                let value = args.get(index).ok_or(())?;
                device = Some(value.clone());
            }
            "--dry-run" => dry_run = true,
            other => {
                if let Some(value) = other.strip_prefix("--device=") {
                    if value.is_empty() {
                        return Err(());
                    }
                    device = Some(value.to_string());
                } else {
                    return Err(());
                }
            }
        }
        index += 1;
    }
    device
        .map(|device| Command::CompatInit { device, dry_run })
        .ok_or(())
}

pub(super) fn logs(args: &[String]) -> Result<Command, ()> {
    let mut id = None;
    let mut follow = false;
    let mut lines = 200usize;
    let mut level = None;
    let mut all = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--follow" || arg == "-f" {
            follow = true;
        } else if arg == "--all" {
            all = true;
        } else if arg == "--lines" {
            index += 1;
            let value = args.get(index).ok_or(())?;
            lines = lines_arg(value)?;
        } else if let Some(value) = arg.strip_prefix("--lines=") {
            lines = lines_arg(value)?;
        } else if arg == "--level" {
            index += 1;
            level = Some(level_arg(args.get(index).ok_or(())?)?);
        } else if let Some(value) = arg.strip_prefix("--level=") {
            level = Some(level_arg(value)?);
        } else if arg.starts_with('-') || id.is_some() {
            return Err(());
        } else {
            id = Some(arg.clone());
        }
        index += 1;
    }
    if all && (id.is_some() || follow) {
        return Err(());
    }
    if !all && id.is_none() {
        return Err(());
    }
    Ok(Command::Logs {
        id,
        follow,
        lines,
        level,
        all,
    })
}

fn level_arg(value: &str) -> Result<Level, ()> {
    Level::parse(value).ok_or(())
}

fn lines_arg(value: &str) -> Result<usize, ()> {
    let lines = value.parse::<usize>().map_err(|_| ())?;
    if lines > crate::platform::log::MAX_TAIL_LINES {
        return Err(());
    }
    Ok(lines)
}
