//! 复合应用包的组件身份、共享载荷目录与运行实例目录（ADR-0067）。
//!
//! 安装载荷身份是 `id + version + platform + sha256`；运行实例身份在它之上再
//! 加配置指纹，开启 `app_component_isolation` 时再加主插件 id。这里只定义纯值
//! 和目录布局，不碰进程与注册表，`manage/ops/component` 与 `supervise` 共用。

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::registry::valid_id;
use crate::manage::model::hex::hex_sha256;
use crate::platform::paths::Paths;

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

/// 配置文件内容指纹：完整 sha256；实例目录用其 128 bit 前缀，日志里显示短值。
pub fn config_fingerprint(bytes: &[u8]) -> String {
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

/// 主插件对某个子插件的私有配置目录：`<app_dir>/components/<dep>/config`。
pub fn app_component_config_path(paths: &Paths, app_id: &str, dep_id: &str) -> Option<PathBuf> {
    let app_dir = crate::manage::model::layout::package_dir(paths, app_id)?;
    Some(app_dir.join("components").join(dep_id).join("config"))
}

/// 主插件对子插件的配置；没有保存过时返回组件自带的配置模板（若有）。
pub fn effective_app_component_config(
    paths: &Paths,
    app_id: &str,
    dep_id: &str,
    component_install_dir: &Path,
    manifest: &crate::manage::model::manifest::Manifest,
) -> Vec<u8> {
    if let Some(path) = app_component_config_path(paths, app_id, dep_id) {
        if let Ok(data) = std::fs::read(&path) {
            return data;
        }
    }
    let template = manifest.config.as_deref().unwrap_or("config/config");
    std::fs::read(component_install_dir.join(template)).unwrap_or_default()
}

/// 原子写入主插件对子插件的配置；返回写入的字节。
pub fn write_app_component_config(
    paths: &Paths,
    app_id: &str,
    dep_id: &str,
    data: &[u8],
) -> Result<(), ProblemError> {
    if data.len() > 1024 * 1024 {
        return Err(Problem::TooLarge.error("config exceeds 1 MiB"));
    }
    let path = app_component_config_path(paths, app_id, dep_id)
        .ok_or_else(|| Problem::UnknownPlugin.error(format!("unknown app plugin: {}", app_id)))?;
    let directory = path.parent().expect("config path has a parent");
    std::fs::create_dir_all(directory).map_err(|error| {
        Problem::Internal.error(format!("create {}: {}", directory.display(), error))
    })?;
    let temporary = directory.join(format!("config.tmp.{}", std::process::id()));
    std::fs::write(&temporary, data).map_err(|error| {
        Problem::Internal.error(format!("write {}: {}", temporary.display(), error))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o640));
    }
    std::fs::rename(&temporary, &path).map_err(|error| {
        Problem::Internal.error(format!("replace {}: {}", path.display(), error))
    })?;
    Ok(())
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
