//! 安装树里的名字：主程序、别名，以及清扫要认的全部可执行名。

/// 别名：`svcd` 之外的名字，用同一份二进制（Unix 硬链接、Windows 复制）。
pub(crate) fn alias_names() -> Vec<&'static str> {
    if cfg!(windows) {
        vec!["svc.exe", "plugin.exe", "mcp.exe", "flow.exe"]
    } else {
        vec!["svc", "plugin", "mcp", "flow"]
    }
}

/// 安装树里的全部可执行名：主程序加每一个别名。
///
/// 别名列表是唯一来源——启动清扫要按这张表删上一轮让开的映像，漏一个名字
/// 就会在安装目录里留下永远没人清的 `.old` 文件（#899）。
pub(crate) fn executable_names() -> Vec<String> {
    let mut names = Vec::with_capacity(1 + alias_names().len());
    names.push(format!("svcd{}", std::env::consts::EXE_SUFFIX));
    names.extend(alias_names().into_iter().map(str::to_string));
    names
}
