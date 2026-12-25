//! `.spk` 清单的类型与默认值。解析与校验留在 `package.rs`（它们按 `Problem` 分类
//! 判定，属于 check 段；随 content 切片再搬）。

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};

use crate::kernel::registry::{Kind, Mode};
use crate::manage::model::component::{ComponentRef, ConfigTab};
use crate::platform::compat::CompatSpec;

/// 上传暂存树里携带原始 `.spk` sha256 的旁路元数据文件名；不进入安装树。
pub const STAGED_ARCHIVE_SHA256: &str = ".svcd-package-sha256";

/// Whether a `.spk` must carry a valid manifest signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureCheck {
    /// Normal installs: `signature.json` must be the second entry and verify
    /// against a key in `trust.d`.
    Required,
    /// Host-level insecure mode: a package without `signature.json` is
    /// accepted, and a signature that is present is not verified.
    AllowUnsigned,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    /// 包的种类（ADR-0050 修订）：`core` 是宿主托管的系统组件，缺省是普通插件。
    ///
    /// 打包器按 CI 的 `CORE_LIST` 写这个字段（`plugin bundle --kind core`）。
    /// 宿主按它**路由**：声明 `core` 的包从任何安装入口（插件页上传、裸
    /// `plugin install`、设置页）都落进 `data/cores`，core 域仍只接受这个声明；
    /// 声明缺省或 `plugin` 的包永远不进 core 域（那是打包错误）。缺省按插件
    /// 处理，所以旧 core 包必须重打包才能再进 `data/cores`。
    #[serde(default)]
    pub kind: Kind,
    /// Minimum svcd version this manifest is written for (`x.y.z`). A host
    /// older than this must upgrade svcd before installing the plugin; the
    /// preflight in [`crate::manage::parse_manifest`] reads it from the raw
    /// JSON and fails with an actionable message (#462).
    #[serde(default, rename = "minSvcd")]
    pub min_svcd: Option<String>,
    /// Plugin identity: the directory name, log file name, `/plugin-ui/` segment
    /// and `<id>.<cap>` tool prefix. Structurally optional only so a package
    /// without it fails with a repack hint instead of a bare serde error;
    /// [`parse_manifest`](crate::manage::parse_manifest) rejects it.
    ///
    /// Absent means "not a schema-1 package" — never fall back to `name` or the
    /// directory name.
    #[serde(default)]
    pub id: Option<String>,
    /// Display name. Human-facing only; may be any UTF-8 including Chinese, and
    /// may repeat across plugins. Defaults to `id` when a package omits it.
    pub name: String,
    pub version: String,
    pub desc: String,
    /// 展示分类（#513）：商城与编辑器分组用的单个 slug，与 `desc` 同级。
    /// 宿主只校验形态（`kernel::category`），词表不闭集合；缺省投影为 `other`。
    #[serde(default)]
    pub category: Option<String>,
    /// Who wrote the plugin: a declared attribution, not a verified identity.
    /// The store shows it next to the signature-derived publisher so a reader
    /// can tell the two apart. Optional so every existing package stays valid.
    #[serde(default)]
    pub author: Option<Author>,
    /// The project's own page, opened from the store detail view.
    #[serde(default)]
    pub homepage: Option<String>,
    /// Where the store fetches the long description from. The description is
    /// deliberately *not* in the manifest: one URL keeps every package small
    /// and lets the text change without a repack. The store renders Markdown
    /// from this address; raw HTML is never executed.
    #[serde(default, rename = "detailUrl")]
    pub detail_url: Option<String>,
    /// SPDX-ish short name (`MIT`, `Apache-2.0`); display only.
    #[serde(default)]
    pub license: Option<String>,
    pub platform: String,
    pub protocol: u32,
    /// 单插件包的受监督进程；复合应用包不要求单一 `exec`，子插件由宿主组件
    /// 运行时（#952）按 `components[]` 直接装载与监督（ADR-0067）。
    #[serde(default)]
    pub exec: Option<Exec>,
    /// 复合应用包的子插件依赖锁（ADR-0067 / ADR-0068）。空列表是普通单插件。
    #[serde(default)]
    pub components: Vec<ComponentRef>,
    /// 应用自带的 flow 定义（`flow/2.0` 文档，`id` 为 `<app>.<flow>`）；
    /// 安装时写进 flow store（#955）。空列表是普通插件。
    #[serde(default)]
    pub flows: Vec<serde_json::Value>,
    /// 子插件配置 tab 元数据（每个带 config schema 的子插件一个）。
    #[serde(default, rename = "configTabs")]
    pub config_tabs: Vec<ConfigTab>,
    /// 执行模式（#624）：`service`（默认，被监督）与 `tool`（每次调用一个短命
    /// 进程，复用 #342 的 hook 投递契约）。
    ///
    /// 省略等于 `["service"]`，旧包零改动。空列表与重复项被校验拒绝；未知值由
    /// serde 拒绝。
    #[serde(default = "default_modes")]
    pub modes: Vec<Mode>,
    /// 这个包的 hook 调用是否允许并行（默认 `true`）。
    ///
    /// `false` 表示同一个包的两个 hook 进程不能同时存在，因为它们共享文件或
    /// 配置，宿主会把它们串行化。它不是对进程模型的陈述：每次 hook 本来就是一个
    /// 短命进程。
    #[serde(default = "default_true")]
    pub concurrent: bool,
    /// Host interpreter for script payloads; absent for native executables.
    #[serde(default)]
    pub interpreter: Option<Interpreter>,
    /// Optional start/started/stop/status actions supervised like a core service.
    #[serde(default)]
    pub lifecycle: Option<Lifecycle>,
    /// A one-shot plugin: a *successful* exit means "the work is done", so the
    /// service stays `Running` with no pid (ADR-0006's RemainAfterExit).
    /// Defaults to `false`; the channel-peer and `lifecycle.started` pairings
    /// are rejected by [`check_remain_after_exit`], which the installer and the
    /// boot-time scan share.
    ///
    /// [`check_remain_after_exit`]: crate::manage::check::verify::check_remain_after_exit
    #[serde(default)]
    pub remain_after_exit: bool,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    pub ui: Option<Ui>,
    /// Package icons for desktop shells, packagers and the web storefront
    /// (`png` / `ico` / `icns` / `svg`).
    #[serde(default)]
    pub icons: Option<Icons>,
    /// One system-tray item the desktop client shows for this plugin.
    /// Optional: a plugin without it has no tray entry.
    #[serde(default)]
    pub tray: Option<Tray>,
    #[serde(default)]
    pub files: Vec<FileEntry>,
    pub hooks: Option<Hooks>,
    pub config: Option<String>,
    /// Optional `config.schema.json` the console uses to render a form. The
    /// file is a normal package file and must be in `files[]`; a missing
    /// `config` template makes the schema meaningless (rejected at install).
    #[serde(rename = "configSchema", default)]
    pub config_schema: Option<String>,
    /// 可选：包内 `agent-extensions.json` 的相对路径；声明 Agent 扩展（panel /
    /// content / interactive）。真正的扩展类型字段叫 `type`，不复用本清单的
    /// `kind`。
    #[serde(default, rename = "agentExtensions")]
    pub agent_extensions: Option<String>,
    #[serde(rename = "configCheck")]
    pub config_check: Option<ConfigCheck>,
    /// Device compatibility list. Absent means universal for this platform;
    /// present means the host id must be listed.
    #[serde(default)]
    pub compat: Option<CompatSpec>,
}

fn default_modes() -> Vec<Mode> {
    vec![Mode::Service]
}

fn default_true() -> bool {
    true
}

impl Manifest {
    /// The plugin id. A manifest that reached this point came through
    /// `parse_manifest`, which rejects a missing `id`; there is deliberately no
    /// fallback to `name` or to the install directory.
    pub fn id(&self) -> &str {
        self.id
            .as_deref()
            .expect("manifest id: parse_manifest rejects a manifest without id")
    }

    /// 是否声明了 `tool`（#624）：宿主可以按能力一次一进程地驱动它。注意
    /// `["service", "tool"]` 仍是服务，只是能力多了一条一次性投递路径。
    pub fn declares_tool(&self) -> bool {
        self.modes.contains(&Mode::Tool)
    }

    /// 旧包未声明 effect 的兼容警告；按能力声明顺序输出。
    pub fn capability_effect_warnings(&self) -> Vec<String> {
        self.capabilities
            .iter()
            .filter(|capability| capability.effect.is_none())
            .map(|capability| {
                format!(
                    "capability {} has no effect; treating it as write",
                    capability.name
                )
            })
            .collect()
    }

    /// 把旧包缺 effect 的警告加上上下文前缀后写入扫描警告。
    pub fn push_capability_effect_warnings(&self, warnings: &mut Vec<String>, prefix: &str) {
        for warning in self.capability_effect_warnings() {
            warnings.push(format!("{}: {}", prefix, warning));
        }
    }

    /// 复合应用包：外层 manifest 声明了组件依赖或应用自带 flow，不要求单一
    /// `exec`（ADR-0067）。只带一个应用 flow 或一个插件能力的应用也是复合包；
    /// 组件与 flow 都为空时才是普通单插件。
    pub fn is_composite(&self) -> bool {
        !self.components.is_empty() || !self.flows.is_empty() || !self.config_tabs.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Exec {
    pub path: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub ready: Option<String>,
    /// Only with `ready: "port"`: the port the instance must accept on.
    #[serde(default)]
    pub port: Option<u16>,
    /// Only with `ready: "port"`: the address to probe (default 127.0.0.1).
    #[serde(default)]
    pub probe_addr: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Interpreter {
    pub name: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Numeric constraint such as `>=3.10,<4`; absent/empty means presence only.
    #[serde(default)]
    pub version: Option<String>,
}

/// Plugin lifecycle actions, mirroring a core definition.
#[derive(Debug, Clone, Deserialize)]
pub struct Lifecycle {
    pub start: Option<Hook>,
    /// The post-ready action: runs once the instance is ready and before it is
    /// reported running; a failure fails this start.
    pub started: Option<Hook>,
    pub stop: Option<Hook>,
    pub status: Option<Hook>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Hook {
    pub path: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Timeout in seconds; omitted uses the action default.
    #[serde(default)]
    pub timeout: Option<u64>,
}

/// 能力对状态的影响。manifest 里省略时按 `Write` 处理并产生兼容警告；
/// 新打包的包必须显式声明。未知值在反序列化时直接拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityEffect {
    Read,
    Write,
}

impl CapabilityEffect {
    pub fn as_str(self) -> &'static str {
        match self {
            CapabilityEffect::Read => "read",
            CapabilityEffect::Write => "write",
        }
    }

    pub fn to_contract(self) -> crate::kernel::contract::Effect {
        match self {
            CapabilityEffect::Read => crate::kernel::contract::Effect::Read,
            CapabilityEffect::Write => crate::kernel::contract::Effect::Write,
        }
    }
}

impl Capability {
    /// manifest 省略 effect 时按 write 处理（旧包兼容）；新包由 bundle 校验。
    pub fn kernel_effect(&self) -> crate::kernel::contract::Effect {
        self.effect
            .map(CapabilityEffect::to_contract)
            .unwrap_or(crate::kernel::contract::Effect::Write)
    }
}

fn deserialize_capability_effect<'de, D>(
    deserializer: D,
) -> Result<Option<CapabilityEffect>, D::Error>
where
    D: Deserializer<'de>,
{
    // 字段缺席由 `#[serde(default)]` 处理；显式 null 不是合法值，必须拒绝。
    CapabilityEffect::deserialize(deserializer)
        .map(Some)
        .map_err(|error| {
            serde::de::Error::custom(format!("effect must be \"read\" or \"write\": {error}"))
        })
}

#[derive(Debug, Clone, Deserialize)]
pub struct Capability {
    pub name: String,
    pub desc: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: serde_json::Value,
    /// 省略表示旧包：按 write 处理，并由扫描 / verify 报告兼容警告。
    #[serde(default, deserialize_with = "deserialize_capability_effect")]
    pub effect: Option<CapabilityEffect>,
    /// Declarative output contract. Absent = undeclared: the result is passed
    /// through unchanged and no schema is projected. `{}` = declared-any.
    /// Schema 1 only declares and projects it; nothing validates results yet.
    #[serde(rename = "outputSchema", default)]
    pub output_schema: Option<serde_json::Value>,
    /// The one-shot action that answers a call to this capability (#342).
    ///
    /// Only for a plugin with no protocol channel (`exec.ready` = `exec` or
    /// `port`): the host runs the hook once per call, `arguments` on stdin and
    /// the result JSON on stdout. A channel peer leaves it out, unless the
    /// package declares `tool` in [`Manifest::modes`] (#624). A `tool` package
    /// may also omit it entirely: the loader then derives
    /// `{"path": exec.path, "args": [capability.name]}`.
    #[serde(default)]
    pub hook: Option<Hook>,
}

/// Declared author attribution. `url` is optional; the store links it when it
/// is an http(s) address.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Author {
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
}

/// Package icons: one package-relative path per format. Unknown keys are
/// rejected so a typo cannot silently ship an icon nobody reads. `svg` is for
/// the web storefront; desktop packagers ignore it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Icons {
    #[serde(default)]
    pub png: Option<String>,
    #[serde(default)]
    pub ico: Option<String>,
    #[serde(default)]
    pub icns: Option<String>,
    #[serde(default)]
    pub svg: Option<String>,
}

impl Icons {
    /// Every declared `(format, path)` pair, in a stable order.
    pub fn entries(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("png", self.png.as_deref()),
            ("ico", self.ico.as_deref()),
            ("icns", self.icns.as_deref()),
            ("svg", self.svg.as_deref()),
        ]
        .into_iter()
        .filter_map(|(format, path)| path.map(|path| (format, path)))
    }
}

/// A plugin's tray entry: the tooltip text plus its right-click menu (one
/// level, #449). Two shapes share the key: without `items` the entry is the
/// legacy single shell-command item, and `default` is the double-click command
/// line; with `items` every action is a flat menu item and `default` names one
/// of them.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tray {
    pub name: String,
    /// Legacy single item: without `items` this is the only menu entry and the
    /// whole menu is one shell command. Rejected together with `items`.
    #[serde(default)]
    pub command: Option<String>,
    /// Double-click action. Without `items` this is a shell command line
    /// (omitted means `svc ui --plugin <id>`); with `items` it is an item id
    /// (omitted opens the plugin window when it has a UI, otherwise the first
    /// item, #451).
    #[serde(default, rename = "default")]
    pub default: Option<String>,
    /// Optional capability that reports the live radio selection, as
    /// `{"checked": {"<group>": "<item id>"}}` (#450). The desktop client
    /// refreshes it on start, after a tray action and on a slow timer.
    #[serde(default)]
    pub state: Option<String>,
    /// Flat menu items, shown top to bottom in declaration order.
    #[serde(default)]
    pub items: Vec<TrayItem>,
}

/// One flat tray menu item: display text plus exactly one delivery (#449).
/// `call` runs a declared capability in the running plugin process; `action`
/// is a built-in client verb; `command` is the legacy shell escape hatch.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrayItem {
    /// Stable identifier inside this menu; `tray.default` names it.
    pub id: String,
    pub label: String,
    /// Capability name, delivered as `tools/call "<plugin>.<call>"`.
    #[serde(default)]
    pub call: Option<String>,
    /// Arguments for `call`; must be a JSON object.
    #[serde(default)]
    pub args: Option<serde_json::Value>,
    /// A built-in client action instead of a capability call.
    #[serde(default)]
    pub action: Option<TrayAction>,
    /// Legacy escape hatch: a shell command line, run like `tray.command`.
    #[serde(default)]
    pub command: Option<String>,
    /// Radio group: clicking this item selects it and unchecks its siblings
    /// (#449). Built-in `action` items cannot join a group.
    #[serde(default)]
    pub group: Option<String>,
    /// Initial selection of this item's group. The live selection reported by
    /// the tray `state` capability overrides it (#449, #450).
    #[serde(default)]
    pub checked: Option<bool>,
    /// `call` only: start the service first when it is not running. Defaults
    /// to `true`; `false` makes a stopped plugin an error instead of a start.
    #[serde(default)]
    pub start: Option<bool>,
}

/// Which single delivery an item declares (#449). Install-time validation and
/// the desktop projection both read it through [`TrayItem::delivery`], so the
/// two cannot drift on what "exactly one of call, action or command" means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayDelivery<'a> {
    Call {
        capability: &'a str,
        args: Option<&'a serde_json::Value>,
        start: bool,
    },
    Action(TrayAction),
    Command(&'a str),
}

impl TrayItem {
    /// The item's one delivery, or `None` when it declares zero or several.
    pub(crate) fn delivery(&self) -> Option<TrayDelivery<'_>> {
        match (self.call.as_deref(), self.action, self.command.as_deref()) {
            (Some(capability), None, None) => Some(TrayDelivery::Call {
                capability,
                args: self.args.as_ref(),
                start: self.start.unwrap_or(true),
            }),
            (None, Some(action), None) => Some(TrayDelivery::Action(action)),
            (None, None, Some(command)) => Some(TrayDelivery::Command(command)),
            _ => None,
        }
    }
}

/// The built-in tray verbs the desktop client implements itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrayAction {
    /// Open the plugin's own window.
    Open,
    /// Stop the plugin service; never starts it.
    Stop,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Ui {
    #[serde(rename = "type")]
    pub kind: String,
    pub entry: Option<String>,
    /// 仅作为嵌入/托管资源提供，不在插件列表、托盘或快捷方式中暴露入口页面。
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub mode: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Hooks {
    #[serde(rename = "postInstall", default)]
    pub post_install: Option<PostInstall>,
    #[serde(rename = "preRemove")]
    pub pre_remove: Option<String>,
}

/// `hooks.postInstall`: the original form is one script path; the extended
/// form is an ordered list of post-install actions.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum PostInstall {
    Script(String),
    Actions(Vec<PostInstallAction>),
}

#[derive(Debug, Clone, Deserialize)]
pub struct PostInstallAction {
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default, rename = "call")]
    pub call: Option<String>,
    #[serde(default)]
    pub arguments: Option<serde_json::Value>,
}

/// A validated post-install action. Script actions execute a package file;
/// call actions invoke a capability on the installed service itself.
#[derive(Debug, Clone, PartialEq)]
pub enum PostInstallActionKind {
    Script(String),
    Call {
        call: String,
        arguments: serde_json::Value,
    },
}

impl Hooks {
    pub fn post_install_scripts(&self) -> Vec<String> {
        self.post_install_actions()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|action| match action {
                PostInstallActionKind::Script(path) => Some(path),
                PostInstallActionKind::Call { .. } => None,
            })
            .collect()
    }

    /// Script paths that must be validated as package executables.
    pub fn script_paths(&self) -> Vec<String> {
        let mut paths = self.post_install_scripts();
        if let Some(pre) = self.pre_remove.as_deref() {
            paths.push(pre.to_string());
        }
        paths
    }

    pub fn has_post_install(&self) -> bool {
        self.post_install_actions()
            .map(|actions| !actions.is_empty())
            .unwrap_or(false)
    }

    pub fn post_install_actions(&self) -> Result<Vec<PostInstallActionKind>, String> {
        let Some(raw) = self.post_install.as_ref() else {
            return Ok(Vec::new());
        };
        match raw {
            PostInstall::Script(path) => Ok(vec![PostInstallActionKind::Script(path.clone())]),
            PostInstall::Actions(actions) => actions
                .iter()
                .enumerate()
                .map(|(index, action)| match (&action.script, &action.call) {
                    (Some(script), None) => {
                        if action.arguments.is_some() {
                            return Err(format!(
                                "postInstall[{index}] script action cannot carry arguments"
                            ));
                        }
                        Ok(PostInstallActionKind::Script(script.clone()))
                    }
                    (None, Some(call)) => Ok(PostInstallActionKind::Call {
                        call: call.clone(),
                        arguments: action
                            .arguments
                            .clone()
                            .unwrap_or_else(|| serde_json::json!({})),
                    }),
                    _ => Err(format!(
                        "postInstall[{index}] must declare exactly one of script or call"
                    )),
                })
                .collect(),
        }
    }
}

impl Manifest {
    pub fn post_install_actions(&self) -> Result<Vec<PostInstallActionKind>, String> {
        match self.hooks.as_ref() {
            Some(hooks) => hooks.post_install_actions(),
            None => Ok(Vec::new()),
        }
    }

    pub fn has_post_install(&self) -> bool {
        self.hooks
            .as_ref()
            .map(Hooks::has_post_install)
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConfigCheck {
    pub path: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SignatureFile {
    pub(crate) alg: String,
    #[serde(rename = "keyId")]
    pub(crate) key_id: String,
    pub(crate) sig: String,
}

/// One verified file, in package order.
#[derive(Debug, Clone)]
pub struct FileData {
    pub path: String,
    pub data: Vec<u8>,
    pub mode: u32,
}

#[derive(Debug)]
pub struct Package {
    pub manifest: Manifest,
    pub manifest_bytes: Vec<u8>,
    pub signature_bytes: Vec<u8>,
    pub files: Vec<FileData>,
    /// 原始 `.spk` 字节的 sha256；流式安装与文件校验都会带上。
    pub archive_sha256: Option<String>,
}

/// What `signature.json` says about the package itself. Trust is a separate
/// host fact, so a signature whose key is unknown is reported as `unknown-key`
/// rather than `valid`: claiming validity without having verified anything is
/// exactly the hole a CI gate would fall into. The caller decides what to do.
pub(crate) const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const MAX_FILES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureInfo {
    /// `valid`, `unknown-key`, `missing`, or `unverified` (malformed signatures
    /// are errors).
    pub state: &'static str,
    pub key_id: Option<String>,
    pub trusted: bool,
}

/// A package that passed its own integrity checks. Host-dependent facts are
/// deliberately absent: the caller compares `platform`/`compat` with its own
/// host state.
#[derive(Debug)]
pub struct Inspection {
    pub package: Package,
    pub signature: SignatureInfo,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(call: Option<&str>, action: Option<TrayAction>, command: Option<&str>) -> TrayItem {
        TrayItem {
            id: "a".into(),
            label: "A".into(),
            call: call.map(str::to_string),
            args: None,
            action,
            command: command.map(str::to_string),
            group: None,
            checked: None,
            start: None,
        }
    }

    /// #459: install-time validation and the desktop projection read the same
    /// predicate, so `None` means "zero or several deliveries" for both.
    #[test]
    fn an_item_has_exactly_one_delivery() {
        assert!(matches!(
            item(Some("mode"), None, None).delivery(),
            Some(TrayDelivery::Call { start: true, .. })
        ));
        assert!(matches!(
            item(None, Some(TrayAction::Stop), None).delivery(),
            Some(TrayDelivery::Action(TrayAction::Stop))
        ));
        assert!(matches!(
            item(None, None, Some("svc ui")).delivery(),
            Some(TrayDelivery::Command("svc ui"))
        ));
        assert!(item(None, None, None).delivery().is_none());
        assert!(item(Some("mode"), Some(TrayAction::Stop), None)
            .delivery()
            .is_none());
        assert!(item(Some("mode"), None, Some("svc ui"))
            .delivery()
            .is_none());
    }
}
