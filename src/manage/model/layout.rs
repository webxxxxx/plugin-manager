//! 插件在磁盘上的布局：版本目录、`current` 指针与 Web 资产入口。

use std::fs;
use std::path::{Path, PathBuf};

use crate::kernel::layout::plugin_dir;
#[cfg(feature = "http")]
use crate::manage::ops::scan::read_manifest;
use crate::platform::paths::Paths;

/// Where an installed plugin's declared web UI lives on disk.
#[derive(Clone, Debug)]
#[cfg(feature = "http")]
pub struct WebAssets {
    /// `payload/web/` inside the current version directory.
    pub root: PathBuf,
    /// Entry file relative to `root`; defaults to `index.html`.
    pub entry: String,
}

pub fn current_version(paths: &Paths, id: &str) -> Option<String> {
    current_version_at(&plugin_dir(paths, id))
}

/// The `current` pointer of one plugin directory.
///
/// Scanning already holds the directory it walked (`<root>/<id>` for any
/// root), so it must not re-derive the path from the default root.
pub(crate) fn current_version_at(directory: &Path) -> Option<String> {
    let text = fs::read_to_string(directory.join("current")).ok()?;
    let version = text.trim();
    if version.is_empty()
        || version.split('.').count() != 3
        || version
            .split('.')
            .any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()))
    {
        None
    } else {
        Some(version.to_string())
    }
}

/// The directory of an installed package, whichever domain owns it.
///
/// Ids are unique across domains (`ensure_domain_available` refuses a second
/// owner), so the package is the one carrying a `current` pointer. Config lives
/// beside it in both domains (`<root>/<id>/config`), which is why every config
/// verb resolves through here instead of the plugin root alone (ADR-0050).
pub fn package_dir(paths: &Paths, id: &str) -> Option<PathBuf> {
    let plugins = plugin_dir(paths, id);
    if plugins.join("current").is_file() {
        return Some(plugins);
    }
    let cores = paths.cores_dir.join(id);
    cores.join("current").is_file().then_some(cores)
}

/// The installed package directory and its current version.
pub fn package_version(paths: &Paths, id: &str) -> Option<(PathBuf, String)> {
    let directory = package_dir(paths, id)?;
    let version = current_version_at(&directory)?;
    Some((directory, version))
}

pub fn active_config(paths: &Paths, id: &str) -> Option<PathBuf> {
    let path = package_dir(paths, id)?.join("config");
    path.is_file().then_some(path)
}

/// Resolve the web UI declared by `manifest.ui`.
///
/// Only `web` and `gui` UIs are browser-loadable (the desktop WebView loads the
/// same files); `headerless` and unknown types have no UI to serve. The entry is
/// relative to `payload/web/` and defaults to `index.html`.
/// Whether the plugin's web/gui UI should be exposed as a user-facing entry
/// in the console, tray, shortcuts, and service summaries. Hidden UIs remain
/// servable through `/plugin-ui` (e.g. for an Agent panel iframe) but have no
/// standalone list entry.
#[cfg(feature = "http")]
pub fn web_ui_public(paths: &Paths, id: &str) -> bool {
    let Some(version) = current_version(paths, id) else {
        return false;
    };
    let version_dir = plugin_dir(paths, id).join(version);
    let Ok(manifest) = read_manifest(&version_dir) else {
        return false;
    };
    let Some(ui) = manifest.ui.as_ref() else {
        return false;
    };
    (ui.kind == "web" || ui.kind == "gui") && !ui.hidden
}

#[cfg(feature = "http")]
pub fn web_assets(paths: &Paths, id: &str) -> Option<WebAssets> {
    let version = current_version(paths, id)?;
    let version_dir = plugin_dir(paths, id).join(version);
    let manifest = read_manifest(&version_dir).ok()?;
    let ui = manifest.ui.as_ref()?;
    if ui.kind != "web" && ui.kind != "gui" {
        return None;
    }
    Some(WebAssets {
        root: version_dir.join("payload/web"),
        entry: ui.entry.clone().unwrap_or_else(|| "index.html".to_string()),
    })
}

/// Where an installed plugin's browser-readable icon lives on disk.
#[derive(Clone, Debug)]
#[cfg(feature = "http")]
pub struct IconAsset {
    pub path: PathBuf,
    pub mime: &'static str,
}

/// Resolve the icon declared by `manifest.icons` for the console list.
///
/// Preference is svg, then png, then ico: the three formats a browser renders.
/// `icns` is a desktop packager format and is skipped. The declared path is
/// checked against the package rules before it is joined, so a tampered
/// installed manifest cannot point this route at an arbitrary file.
#[cfg(feature = "http")]
pub fn icon_asset(paths: &Paths, id: &str) -> Option<IconAsset> {
    let version = current_version(paths, id)?;
    let version_dir = plugin_dir(paths, id).join(version);
    let manifest = read_manifest(&version_dir).ok()?;
    let icons = manifest.icons.as_ref()?;
    let (relative, mime) = [
        (icons.svg.as_deref(), "image/svg+xml"),
        (icons.png.as_deref(), "image/png"),
        (icons.ico.as_deref(), "image/x-icon"),
    ]
    .into_iter()
    .find_map(|(path, mime)| path.map(|path| (path, mime)))?;
    if crate::kernel::layout::check_path(relative).is_err() {
        return None;
    }
    let path = version_dir.join(relative);
    path.is_file().then_some(IconAsset { path, mime })
}

/// 已安装包 manifest 的展示视图（#447）：控制台详情弹框读取作者/许可/主页/
/// 大小与能力；这是视图而非完整清单，`outputSchema` 有意不投影。
///
/// Agent 扩展摘要由调用方传入运行时索引（`/api/v1/plugins/{id}/manifest` 从
/// `svc.status` 的 `summary.agentExtensions` 取），不在这里重新读取声明文件。
#[cfg(feature = "http")]
pub fn manifest_view_with_agent_extensions(
    paths: &Paths,
    id: &str,
    agent_extensions: Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    let version = current_version(paths, id)?;
    let version_dir = plugin_dir(paths, id).join(version);
    let manifest = read_manifest(&version_dir).ok()?;
    Some(build_manifest_view(id, &manifest, agent_extensions))
}

#[cfg(feature = "http")]
fn build_manifest_view(
    id: &str,
    manifest: &crate::manage::model::manifest::Manifest,
    agent_extensions: Option<serde_json::Value>,
) -> serde_json::Value {
    let capabilities = manifest
        .capabilities
        .iter()
        .map(|capability| {
            serde_json::json!({
                "name": capability.name,
                "desc": capability.desc,
                "inputSchema": capability.input_schema,
            })
        })
        .collect::<Vec<_>>();
    let size = manifest.files.iter().map(|file| file.size).sum::<u64>();
    let mut view = serde_json::json!({
        "id": manifest.id.clone().unwrap_or_else(|| id.to_string()),
        "name": manifest.name,
        "version": manifest.version,
        "desc": manifest.desc,
        "category": crate::kernel::category::label(manifest.category.as_deref()),
        "platform": manifest.platform,
        "protocol": manifest.protocol,
        "license": manifest.license,
        "homepage": manifest.homepage,
        "detailUrl": manifest.detail_url,
        "author": manifest.author.as_ref().map(|author| serde_json::json!({
            "name": author.name,
            "url": author.url,
        })),
        "size": size,
        "capabilities": capabilities,
        "dependencies": manifest.dependencies,
    });
    if let Some(extensions) = agent_extensions {
        view.as_object_mut()
            .expect("manifest view is an object")
            .insert("agentExtensions".into(), extensions);
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    /// 测试专用：从已安装目录读取声明文件再构造清单视图；生产清单 API 使用
    /// 运行时索引，不走这条磁盘路径。
    fn manifest_view_from_disk(paths: &Paths, id: &str) -> Option<serde_json::Value> {
        let version = current_version(paths, id)?;
        let version_dir = plugin_dir(paths, id).join(version);
        let manifest = read_manifest(&version_dir).ok()?;
        let agent_extensions =
            crate::manage::model::agent_extensions::read_from_version_dir(&version_dir, &manifest)
                .ok()
                .flatten()
                .map(|summary| crate::manage::model::agent_extensions::summary_value(&summary));
        Some(build_manifest_view(id, &manifest, agent_extensions))
    }

    /// Install a minimal `demo` version directory under a fresh root.
    fn installed(temp: &TempDir, icons: Option<serde_json::Value>) -> Paths {
        let paths = Paths::under(temp.path());
        let directory = paths.default_plugin_root().join("demo");
        let version_dir = directory.join("1.0.0");
        std::fs::create_dir_all(version_dir.join("payload/icons")).expect("icon dir");
        for (name, body) in [
            ("icon.svg", b"<svg></svg>".as_slice()),
            ("icon.png", b"\x89PNG\r\n\x1a\n".as_slice()),
            ("icon.icns", b"icns".as_slice()),
        ] {
            std::fs::write(version_dir.join("payload/icons").join(name), body).expect("icon");
        }
        let mut manifest = serde_json::json!({
            "schema": 1,
            "id": "demo",
            "name": "demo",
            "version": "1.0.0",
            "desc": "icon test",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/demo", "ready": "exec"}
        });
        if let Some(icons) = icons {
            manifest["icons"] = icons;
        }
        std::fs::write(version_dir.join("manifest.json"), manifest.to_string()).expect("manifest");
        std::fs::write(directory.join("current"), b"1.0.0\n").expect("current");
        paths
    }

    #[test]
    fn hidden_web_ui_is_served_but_not_public() {
        let temp = TempDir::with_prefix("svcd-hidden-ui");
        let paths = Paths::under(temp.path());
        let directory = paths.default_plugin_root().join("demo");
        let version_dir = directory.join("1.0.0");
        std::fs::create_dir_all(version_dir.join("payload/web")).expect("ui dir");
        std::fs::write(version_dir.join("payload/web/index.html"), b"<html></html>")
            .expect("entry");
        let mut manifest = serde_json::json!({
            "schema": 1,
            "id": "demo",
            "name": "demo",
            "version": "1.0.0",
            "desc": "hidden ui",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/demo", "ready": "exec"},
            "ui": {"type": "web", "entry": "index.html", "hidden": true}
        });
        std::fs::write(version_dir.join("manifest.json"), manifest.to_string()).expect("manifest");
        std::fs::write(directory.join("current"), b"1.0.0\n").expect("current");
        assert!(web_assets(&paths, "demo").is_some());
        assert!(!web_ui_public(&paths, "demo"));
        manifest["ui"]["hidden"] = serde_json::json!(false);
        std::fs::write(version_dir.join("manifest.json"), manifest.to_string()).expect("manifest");
        assert!(web_ui_public(&paths, "demo"));
    }

    #[test]
    fn the_icon_prefers_svg_then_png_and_skips_icns() {
        let temp = TempDir::with_prefix("svcd-icon");
        let paths = installed(
            &temp,
            Some(serde_json::json!({
                "icns": "payload/icons/icon.icns",
                "png": "payload/icons/icon.png",
                "svg": "payload/icons/icon.svg"
            })),
        );
        let icon = icon_asset(&paths, "demo").expect("icon");
        assert_eq!(icon.mime, "image/svg+xml");
        assert!(icon.path.ends_with("payload/icons/icon.svg"));
    }

    #[test]
    fn png_is_the_fallback_when_no_svg_is_declared() {
        let temp = TempDir::with_prefix("svcd-icon");
        let paths = installed(
            &temp,
            Some(serde_json::json!({"png": "payload/icons/icon.png"})),
        );
        let icon = icon_asset(&paths, "demo").expect("icon");
        assert_eq!(icon.mime, "image/png");
    }

    #[test]
    fn a_desktop_only_icon_is_not_served_to_the_browser() {
        let temp = TempDir::with_prefix("svcd-icon");
        let paths = installed(
            &temp,
            Some(serde_json::json!({"icns": "payload/icons/icon.icns"})),
        );
        assert!(icon_asset(&paths, "demo").is_none());
    }

    #[test]
    fn an_icon_path_must_stay_inside_the_package() {
        let temp = TempDir::with_prefix("svcd-icon");
        let paths = installed(&temp, Some(serde_json::json!({"svg": "../outside.svg"})));
        assert!(icon_asset(&paths, "demo").is_none());
    }

    #[test]
    fn a_missing_icon_file_is_not_advertised() {
        let temp = TempDir::with_prefix("svcd-icon");
        let paths = installed(
            &temp,
            Some(serde_json::json!({"svg": "payload/icons/missing.svg"})),
        );
        assert!(icon_asset(&paths, "demo").is_none());
    }

    #[test]
    fn a_plugin_without_icons_has_none() {
        let temp = TempDir::with_prefix("svcd-icon");
        let paths = installed(&temp, None);
        assert!(icon_asset(&paths, "demo").is_none());
    }

    /// A manifest carrying every field the detail dialog shows, including the
    /// schemas it must not receive.
    fn installed_for_detail(temp: &TempDir) -> Paths {
        let paths = Paths::under(temp.path());
        let directory = paths.default_plugin_root().join("demo");
        let version_dir = directory.join("1.0.0");
        std::fs::create_dir_all(&version_dir).expect("version dir");
        let manifest = serde_json::json!({
            "schema": 1,
            "id": "demo",
            "name": "演示插件",
            "version": "1.0.0",
            "desc": "把一句话说明白",
            "category": "storage",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/demo", "ready": "exec"},
            "author": {"name": "webx", "url": "https://example.com/webx"},
            "homepage": "https://example.com/demo",
            "detailUrl": "https://example.com/demo/README.md",
            "license": "Apache-2.0",
            "capabilities": [{
                "name": "status",
                "desc": "报告当前状态",
                "inputSchema": {"type": "object", "properties": {"kind": {"enum": ["plugin", "core"]}}, "additionalProperties": false},
                "outputSchema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}
            }],
            "files": [
                {"path": "manifest.json", "size": 700, "sha256": "aa", "mode": 420},
                {"path": "payload/bin/demo", "size": 300, "sha256": "bb", "mode": 493}
            ]
        });
        std::fs::write(version_dir.join("manifest.json"), manifest.to_string()).expect("manifest");
        std::fs::write(directory.join("current"), b"1.0.0\n").expect("current");
        paths
    }

    #[test]
    fn the_manifest_view_carries_the_fields_the_dialog_renders() {
        let temp = TempDir::with_prefix("svcd-manifest");
        let paths = installed_for_detail(&temp);
        let view = manifest_view_from_disk(&paths, "demo").expect("view");
        assert_eq!(view["id"], "demo");
        assert_eq!(view["name"], "演示插件");
        assert_eq!(view["version"], "1.0.0");
        assert_eq!(view["desc"], "把一句话说明白");
        assert_eq!(view["category"], "storage");
        assert_eq!(view["license"], "Apache-2.0");
        assert_eq!(view["homepage"], "https://example.com/demo");
        assert_eq!(view["detailUrl"], "https://example.com/demo/README.md");
        assert_eq!(view["author"]["name"], "webx");
        assert_eq!(view["size"], 1000);
        assert_eq!(view["capabilities"][0]["name"], "status");
        assert_eq!(view["capabilities"][0]["desc"], "报告当前状态");
        assert_eq!(
            view["capabilities"][0]["inputSchema"]["properties"]["kind"]["enum"],
            serde_json::json!(["plugin", "core"])
        );
    }

    /// The console gates the check-update dialog's changelog row on this:
    /// dropping `inputSchema` made every store look like it only knew
    /// `kind: plugin`, so svcd's notes never rendered (#479).
    #[test]
    fn the_manifest_view_keeps_the_input_schema_but_drops_the_output_schema() {
        let temp = TempDir::with_prefix("svcd-manifest");
        let paths = installed_for_detail(&temp);
        let view = manifest_view_from_disk(&paths, "demo").expect("view");
        let text = view.to_string();
        assert!(text.contains("inputSchema"), "{text}");
        assert!(!text.contains("outputSchema"), "{text}");
    }

    /// 旧包没有 `category` 时详情视图落到 `other`（#513），不返回 null。
    #[test]
    fn an_old_package_without_a_category_projects_other() {
        let temp = TempDir::with_prefix("svcd-manifest");
        let paths = installed_for_detail(&temp);
        let manifest_path = paths
            .default_plugin_root()
            .join("demo")
            .join("1.0.0")
            .join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest"))
                .expect("manifest json");
        manifest.as_object_mut().expect("object").remove("category");
        std::fs::write(&manifest_path, manifest.to_string()).expect("write manifest");

        let view = manifest_view_from_disk(&paths, "demo").expect("view");
        assert_eq!(view["category"], crate::kernel::category::OTHER);
    }

    #[test]
    fn the_manifest_view_includes_agent_extensions_only_when_declared() {
        let temp = TempDir::with_prefix("svcd-manifest");
        let paths = installed_for_detail(&temp);
        let view = manifest_view_from_disk(&paths, "demo").expect("view");
        assert!(view.get("agentExtensions").is_none());

        let manifest_path = paths
            .default_plugin_root()
            .join("demo")
            .join("1.0.0")
            .join("manifest.json");
        let web = paths
            .default_plugin_root()
            .join("demo")
            .join("1.0.0")
            .join("payload/web");
        std::fs::create_dir_all(web.join("extensions")).expect("web dir");
        std::fs::write(web.join("extensions/index.js"), "export default {};\n").expect("entry");
        std::fs::write(
            web.join("agent-extensions.json"),
            serde_json::json!({
                "protocol": 1,
                "extensions": [{
                    "id": "board",
                    "title": "任务板",
                    "type": "panel",
                    "entry": "extensions/index.js",
                    "permissions": ["context.read"]
                }]
            })
            .to_string(),
        )
        .expect("declaration");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("json");
        manifest["agentExtensions"] = serde_json::json!("payload/web/agent-extensions.json");
        manifest["files"].as_array_mut().expect("files").extend([
            serde_json::json!({"path": "payload/web/agent-extensions.json", "size": 100, "sha256": "00", "mode": 420}),
            serde_json::json!({"path": "payload/web/extensions/index.js", "size": 20, "sha256": "00", "mode": 420}),
        ]);
        std::fs::write(&manifest_path, manifest.to_string()).expect("write manifest");

        let view = manifest_view_from_disk(&paths, "demo").expect("view");
        assert_eq!(view["agentExtensions"]["count"], 1);
        assert_eq!(
            view["agentExtensions"]["extensions"][0]["qualifiedId"],
            "demo/board"
        );
        assert_eq!(
            view["agentExtensions"]["extensions"][0]["entry"],
            "extensions/index.js"
        );
        assert_eq!(
            view["agentExtensions"]["types"],
            serde_json::json!(["panel"])
        );
    }

    #[test]
    fn the_indexed_manifest_view_uses_the_runtime_summary_without_reading_the_file() {
        let temp = TempDir::with_prefix("svcd-manifest");
        let paths = installed_for_detail(&temp);
        let extra = serde_json::json!({
            "count": 1,
            "types": ["panel"],
            "permissions": ["context.read"],
            "extensions": [{
                "id": "board",
                "qualifiedId": "demo/board",
                "title": "任务板",
                "type": "panel",
                "entry": "extensions/index.js",
                "permissions": ["context.read"]
            }]
        });
        let view = manifest_view_with_agent_extensions(&paths, "demo", Some(extra))
            .expect("view from index");
        assert_eq!(view["agentExtensions"]["count"], 1);
        assert_eq!(
            view["agentExtensions"]["extensions"][0]["qualifiedId"],
            "demo/board"
        );
        // 不声明扩展的清单即使传入空索引也不多出字段。
        let plain = manifest_view_with_agent_extensions(&paths, "demo", None).expect("view");
        assert!(plain.get("agentExtensions").is_none());
    }

    #[test]
    fn an_uninstalled_plugin_has_no_manifest_view() {
        let temp = TempDir::with_prefix("svcd-manifest");
        let paths = Paths::under(temp.path());
        assert!(manifest_view_from_disk(&paths, "demo").is_none());
    }
}
