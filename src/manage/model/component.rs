//! 复合应用包的组件身份、共享载荷目录与运行实例目录（ADR-0067）。
//!
//! 安装载荷身份是 `id + version + platform + sha256`；运行实例身份在它之上再
//! 加配置指纹，开启 `app_component_isolation` 时再加主插件 id。这里只定义纯值
//! 和目录布局，不碰进程与注册表，`manage/ops/component` 与 `supervise` 共用。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::registry::valid_id;
use crate::manage::model::hex::hex_sha256;
use crate::platform::paths::Paths;

/// 安装版本目录里的身份标记文件名；包载荷不得声明这个路径。
pub const IDENTITY_MARKER: &str = "component-identity.json";

/// 完整包内组件解包目录的统一前缀（`payload/components/<dep>/`）。
pub const COMPONENT_PAYLOAD_PREFIX: &str = "payload/components/";

/// 一个组件在完整包里的解包目录。
pub fn component_payload_dir(id: &str) -> String {
    format!("{COMPONENT_PAYLOAD_PREFIX}{id}")
}

/// 应用 flow 内部 id 的合法性（与 flow store 同一规则；无 flow feature 时
/// 保留相同形状检查，避免打包/校验在精简构建里静默放行非法 id）。
pub(crate) fn valid_flow_id(id: &str) -> bool {
    #[cfg(feature = "flow")]
    {
        return crate::flow::store::valid_id(id);
    }
    #[cfg(not(feature = "flow"))]
    {
        !id.is_empty()
            && id.len() <= 64
            && !id.starts_with('.')
            && !id.ends_with(".config")
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    }
}

/// 读取一份 config schema 的原始 JSON 值（允许 UTF-8 BOM）；调用前应已通过
/// `config_schema::parse_schema` 校验。
pub(crate) fn schema_value(bytes: &[u8]) -> Result<serde_json::Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "config schema is not UTF-8".to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str::<serde_json::Value>(text)
        .map_err(|error| format!("config schema is not JSON: {error}"))
}

/// 按规范 `.spk` 布局（manifest、signature、按路径排序的 files[]）重建组件
/// 归档字节，用于核对完整包里的 `components[].sha256` 锁与解包内容一致。
/// 依赖 `.spk` 必须是 `plugin bundle` 产出的可复现归档。
pub(crate) fn canonical_component_archive(
    manifest_bytes: &[u8],
    signature_bytes: Option<&[u8]>,
    files: &[(&str, &[u8], u32)],
) -> Result<Vec<u8>, ProblemError> {
    let mut ordered: Vec<(&str, &[u8], u32)> = files.to_vec();
    ordered.sort_by(|left, right| left.0.cmp(right.0));
    let mut entries: Vec<(&str, &[u8], u32)> = Vec::with_capacity(ordered.len() + 2);
    entries.push(("manifest.json", manifest_bytes, 0o644));
    if let Some(signature) = signature_bytes {
        entries.push(("signature.json", signature, 0o644));
    }
    entries.extend(ordered);
    crate::manage::model::ustar::write_tar(&entries)
}

/// 复合包 manifest 里的一个子插件依赖锁。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ComponentRef {
    pub id: String,
    pub version: String,
    pub platform: String,
    /// 设备兼容变体（可选），与 `compat.devices` 同形。
    #[serde(default)]
    pub device: Option<String>,
    /// `.spk` 的 sha256；与 id/version/platform 一起构成安装身份。
    pub sha256: String,
    /// 完整包里内嵌载荷的相对目录；缺省按 `payload/components/<id>/` 约定。
    #[serde(default)]
    pub path: Option<String>,
    /// 精简包的下载来源元数据；运行时只读身份，不解释它。
    #[serde(default)]
    pub source: Option<serde_json::Value>,
}

/// 复合应用包 manifest 里的一个配置 tab（ADR-0067 / #954）。
///
/// 每个带 config schema 的子插件一个 tab：`dep` 对应 `components[].id`，
/// `title` 优先取 schema 的 title，否则取组件显示名，`schema` 保留组件原始
/// config schema（`config_schema::parse_schema` 可直接解析），让精简包在不下载
/// 组件载荷时也能呈现完整的配置表单元数据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigTab {
    pub dep: String,
    pub title: String,
    pub schema: serde_json::Value,
}

/// 子插件的安装身份（ADR-0067）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ComponentIdentity {
    pub id: String,
    pub version: String,
    pub platform: String,
    pub sha256: String,
}

impl ComponentIdentity {
    pub fn from_ref(reference: &ComponentRef) -> Self {
        ComponentIdentity {
            id: reference.id.clone(),
            version: reference.version.clone(),
            platform: reference.platform.clone(),
            sha256: reference.sha256.clone(),
        }
    }

    pub fn validate(&self) -> Result<(), ProblemError> {
        if !valid_id(&self.id) {
            return Err(Problem::Invalid.error(format!(
                "invalid component id: {} (expected [a-z0-9][a-z0-9_-]{{0,63}})",
                self.id
            )));
        }
        if !crate::manage::check::verify::valid_version(&self.version) {
            return Err(Problem::Invalid.error(format!(
                "component {} version is not semver: {}",
                self.id, self.version
            )));
        }
        if !self.platform.contains('-') {
            return Err(Problem::Invalid.error(format!(
                "component {} platform must be a target triple: {}",
                self.id, self.platform
            )));
        }
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(Problem::Invalid.error(format!(
                "component {} sha256 must be 64 lowercase hex characters",
                self.id
            )));
        }
        Ok(())
    }

    pub fn install_dir(&self, paths: &Paths) -> PathBuf {
        components_root(paths)
            .join("installs")
            .join(&self.id)
            .join(&self.version)
            .join(short_hash(&self.sha256))
    }
}

/// 配置内容指纹：完整 sha256；实例目录用其 128 bit 前缀，日志里显示短值。
///
/// JSON 配置先按语义规范化（键顺序、空白、换行不改变“配置相同”的判定，
/// 这样表单保存后的 pretty JSON 能复用模板同值的实例）；其它格式按原文。
pub fn config_fingerprint(bytes: &[u8]) -> String {
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) {
        if let Ok(canonical) = serde_json::to_vec(&value) {
            return hex_sha256(&canonical);
        }
    }
    hex_sha256(bytes)
}

pub fn short_hash(hash: &str) -> String {
    hash.chars().take(32).collect()
}

pub fn components_root(paths: &Paths) -> PathBuf {
    paths.data_dir.join("components")
}

/// 一个运行实例自己的目录：配置目录与配置字节都在这里。
pub fn instance_dir(
    paths: &Paths,
    identity: &ComponentIdentity,
    config_fingerprint: &str,
    isolation_app: Option<&str>,
) -> PathBuf {
    let mut directory = components_root(paths)
        .join("instances")
        .join(&identity.id)
        .join(&identity.version)
        .join(short_hash(&identity.sha256))
        .join(short_hash(config_fingerprint));
    if let Some(app) = isolation_app {
        directory = directory.join(app);
    }
    directory
}

/// 实例目录里的配置文件路径；slot 通过 `SVCD_CONFIG` 注入它。
pub fn instance_config(instance_dir: &Path) -> PathBuf {
    instance_dir.join("config")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference() -> ComponentRef {
        ComponentRef {
            id: "dep".into(),
            version: "1.2.3".into(),
            platform: "x86_64-pc-windows-msvc".into(),
            device: None,
            sha256: "a".repeat(64),
            path: None,
            source: None,
        }
    }

    #[test]
    fn a_component_identity_round_trips_and_validates() {
        let identity = ComponentIdentity::from_ref(&reference());
        identity.validate().expect("valid identity");
        let bad = ComponentIdentity {
            sha256: "xyz".into(),
            ..identity.clone()
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn the_shared_install_and_instance_directories_are_content_keyed() {
        let root = crate::platform::test_support::TempDir::new();
        let paths = Paths::under(root.path());
        let identity = ComponentIdentity::from_ref(&reference());
        let install = identity.install_dir(&paths);
        assert!(install.ends_with(
            std::path::Path::new("dep")
                .join("1.2.3")
                .join(short_hash(&identity.sha256))
        ));
        let shared = instance_dir(&paths, &identity, &config_fingerprint(b"one"), None);
        let scoped = instance_dir(
            &paths,
            &identity,
            &config_fingerprint(b"one"),
            Some("app-a"),
        );
        assert_ne!(shared, scoped);
        assert!(scoped.ends_with(std::path::Path::new("app-a")));
    }
}
