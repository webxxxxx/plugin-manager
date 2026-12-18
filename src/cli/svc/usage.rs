//! `svc` 的用法文案。
//!
//! 从 `svc.rs` 搬出来：入口文件有 629 行生产行预算（`tools/size-budget.json`），
//! 用法表只增不减，放在这里不挤占命令分派的行数。

/// 打印全部用法到 stderr（用法错误时由 `run` 调用）。
pub(super) fn print() {
    eprintln!("usage: svc list");
    eprintln!("       svc status [--json] <id>");
    eprintln!("       svc <start|stop|restart|enable|disable> <id>");
    eprintln!("       svc install <file.spk> [--strategy keep-old|replace] [--allow-hooks] [--root <dir>]");
    eprintln!("       svc uninstall <id> [--purge] [--force]");
    eprintln!("       svc reload");
    eprintln!("       svc compat [--json]");
    eprintln!("       svc compat init --device <id> [--dry-run]");
    eprintln!("       svc logs <id> [--follow|-f] [--lines N] [--level L]");
    eprintln!("       svc logs --all [--lines N] [--level L]");
    eprintln!("       svc logs stats [--follow|-f] [--lines N]");
    eprintln!("       svc stats [--json]");
    eprintln!("       svc lan status|passwd <password>");
    eprintln!("       svc auth ...  (deprecated alias of svc lan)");
    eprintln!("       svc trust list|add <file.pub>|remove <keyId>");
    eprintln!("       svc status --resources [--json]");
    eprintln!("       svc config tune [--write]");
    eprintln!("       svc ui [--plugin <id>]");
    eprintln!("       svc ui shortcut add <id> | --all");
    eprintln!("       svc ui shortcut remove <id> | prune | list");
}
