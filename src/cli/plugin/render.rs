use super::*;

pub(super) use crate::manage::{verify_host, verify_json};

pub(super) fn verify_failure(file: &str, error: &str, json: bool) -> i32 {
    if json {
        let value = json!({ "ok": false, "file": file, "error": error });
        match serde_json::to_string_pretty(&value) {
            Ok(text) => println!("{}", text),
            Err(_) => eprintln!("plugin: {}", error),
        }
    } else {
        eprintln!("plugin: {}", error);
    }
    EXIT_SERVICE_ERROR
}

pub(super) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

pub(super) fn print_status(status: Status, json: bool) -> i32 {
    client::print_status(status, json, "plugin")
}

pub(super) fn usage() {
    eprintln!("usage: plugin list");
    eprintln!("       plugin status [--json] <id>");
    eprintln!("       plugin start|stop|restart <id>");
    eprintln!("       plugin enable|disable <id>");
    eprintln!("       plugin install <file.spk> [--strategy keep-old|replace] [--allow-hooks] [--root <dir>] [--core] (default: replace, root: smallest that fits)");
    eprintln!("         --core installs into the host-managed core domain (data/cores): a signed package, upgrade-only, never listed as a plugin");
    eprintln!("       plugin verify <file.spk> [--json] [--pubkey <pem>]");
    eprintln!("       plugin uninstall <id> [--purge] [--force]");
    eprintln!("       plugin where <id> [--json]");
    eprintln!("       plugin editconfig <id> [--print|--file <path>|--reset]");
    eprintln!("       plugin export <id> [--config-only] [--out <path>]");
    eprintln!("       plugin import <file> [--config <id>] [--no-config] [--force]");
    eprintln!(
        "       plugin bundle <dir> --key <pem> [-o <file|dir>] [--id <id>] [--name <display name>] [--version <semver>] [--exec <path>] [--desc <text>] [--key-id <id>] [--from-core] [--interpreter <name>] [--interpreter-version <constraint>] [--interpreter-arg <arg>] [--compat <device[,device...]>] [--platform <triple>] [--kind plugin|core] [--unsigned] [--fat|--thin]"
    );
    eprintln!("         --fat|--thin: composite app bundle from components/*.spk, flows/*.json and payload/web/ (default thin; --fat unpacks component payloads under payload/components/<dep>/)");
    eprintln!("         --kind core stamps \"kind\": \"core\" into the manifest: a host-managed system component, routed into data/cores from any install door (the release CI derives it from CORE_LIST)");
}
