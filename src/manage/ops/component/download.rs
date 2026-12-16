//! 精简包的组件来源：下载边界、待下载引用识别与下载载荷校验（#956）。

use std::fs;
use std::path::{Path, PathBuf};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage as package;
use crate::manage::model::component::ComponentRef;
#[cfg(feature = "http")]
use crate::manage::model::component::{component_payload_dir, ComponentIdentity};
#[cfg(feature = "http")]
use crate::manage::ops::component::payload::existing_component_dir;
use crate::platform::paths::Paths;

/// 精简包缺失组件的下载边界：宿主组合层把 `id/version/platform/device`
/// 交给 store，返回宿主临时目录里的 `.spk` 路径。
pub trait ComponentDownloader {
    fn download(&mut self, reference: &ComponentRef) -> Result<PathBuf, ProblemError>;
}

/// 下载以及校验下载载荷所需的宿主策略。
pub struct ComponentFetch<'a> {
    pub downloader: &'a mut dyn ComponentDownloader,
    pub allow_insecure: bool,
    pub opt_in_hooks: bool,
}

/// 把多个组件的失败合并成一条安装错误，保留每项的组件名/版本与原因。
pub fn combine_component_errors(mut failures: Vec<ProblemError>) -> ProblemError {
    if failures.len() == 1 {
        return failures.remove(0);
    }
    let first = failures[0].problem;
    let details: Vec<String> = failures
        .iter()
        .map(|error| error.detail().to_string())
        .collect();
    ProblemError::new(
        first,
        format!("component dependencies failed: {}", details.join("; ")),
    )
}

/// 精简包里尚未安装、也没有内嵌载荷的组件；已按同一身份安装的组件不在此列。
#[cfg(feature = "http")]
pub fn thin_component_refs(
    paths: &Paths,
    manifest: &package::Manifest,
    staged_root: &Path,
) -> Vec<ComponentRef> {
    if !manifest.is_composite() {
        return Vec::new();
    }
    manifest
        .components
        .iter()
        .filter(|reference| {
            if reference.platform != crate::platform::target() || reference.path.is_some() {
                return false;
            }
            let identity = ComponentIdentity::from_ref(reference);
            if identity.validate().is_err() || existing_component_dir(paths, &identity).is_some() {
                return false;
            }
            let relative = component_payload_dir(&reference.id);
            !staged_root.join(relative).join("manifest.json").is_file()
        })
        .cloned()
        .collect()
}

/// 校验一个从 store 下载到宿主临时目录的组件 `.spk`：先核对归档哈希（不受
/// `allow_insecure_install` 影响），再走标准包校验、签名/trust、身份与设备锁。
pub fn verify_downloaded_component(
    paths: &Paths,
    reference: &ComponentRef,
    downloaded: &Path,
    allow_insecure: bool,
    opt_in_hooks: bool,
) -> Result<package::Package, ProblemError> {
    let bytes = fs::read(downloaded).map_err(|error| {
        Problem::Invalid.error(format!(
            "read downloaded component {}: {}",
            downloaded.display(),
            error
        ))
    })?;
    if bytes.len() as u64 > crate::manage::MAX_PACKAGE_BYTES {
        return Err(Problem::TooLarge.error(format!(
            "component {} package exceeds {} MiB",
            reference.id,
            crate::manage::MAX_PACKAGE_BYTES / (1024 * 1024)
        )));
    }
    let actual = crate::manage::hex_sha256(&bytes);
    if actual != reference.sha256 {
        return Err(Problem::Invalid.error(format!(
            "component {} {} sha256 mismatch: lock {}, downloaded {}",
            reference.id, reference.version, reference.sha256, actual
        )));
    }
    let verified = crate::manage::verify(
        paths,
        downloaded,
        crate::manage::Domain::Plugin,
        allow_insecure,
        opt_in_hooks,
    )?;
    let package = verified.package;
    if verified.domain != crate::manage::Domain::Plugin
        || package.manifest.kind != crate::kernel::registry::Kind::Plugin
    {
        return Err(Problem::Invalid.error(format!(
            "component {} {} is not a plugin package",
            reference.id, reference.version
        )));
    }
    if package.manifest.is_composite() {
        return Err(Problem::Invalid.error(format!(
            "component {} {} is a composite package; nested composites are not supported",
            reference.id, reference.version
        )));
    }
    if package.manifest.id() != reference.id
        || package.manifest.version != reference.version
        || package.manifest.platform != reference.platform
    {
        return Err(Problem::Invalid.error(format!(
            "component {} {} {} downloaded as {} {} {}",
            reference.id,
            reference.version,
            reference.platform,
            package.manifest.id(),
            package.manifest.version,
            package.manifest.platform
        )));
    }
    let device = package
        .manifest
        .compat
        .as_ref()
        .and_then(|compat| compat.devices.first())
        .cloned();
    if reference.device != device {
        return Err(Problem::Invalid.error(format!(
            "component {} device lock {:?} does not match manifest compat device {:?}",
            reference.id, reference.device, device
        )));
    }
    Ok(package)
}
