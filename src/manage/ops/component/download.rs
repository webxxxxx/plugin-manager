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
#[cfg(feature = "http")]
use crate::platform::config::Config;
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

pub(crate) fn component_failure(reference: &ComponentRef, error: ProblemError) -> ProblemError {
    ProblemError::new(
        error.problem,
        format!(
            "component {} {}: {}",
            reference.id,
            reference.version,
            error.detail()
        ),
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

/// 校验一个从 store 下载到宿主临时目录的组件 `.spk`：按标准包流程校验结构、
/// 签名与 trust，再核对归档哈希（哈希不受 `allow_insecure_install` 影响），
/// 最后核对身份与设备锁。
pub fn verify_downloaded_component(
    paths: &Paths,
    reference: &ComponentRef,
    downloaded: &Path,
    allow_insecure: bool,
    opt_in_hooks: bool,
) -> Result<package::Package, ProblemError> {
    let metadata = fs::metadata(downloaded).map_err(|error| {
        Problem::Invalid.error(format!(
            "read downloaded component {}: {}",
            downloaded.display(),
            error
        ))
    })?;
    if metadata.len() > crate::manage::MAX_PACKAGE_BYTES {
        return Err(Problem::TooLarge.error(format!(
            "component {} package exceeds {} MiB",
            reference.id,
            crate::manage::MAX_PACKAGE_BYTES / (1024 * 1024)
        )));
    }
    let verified = crate::manage::verify(
        paths,
        downloaded,
        crate::manage::Domain::Plugin,
        allow_insecure,
        opt_in_hooks,
    )?;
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

/// 上传面已下载并预检的组件集合；Drop 时删除宿主临时文件。
#[cfg(feature = "http")]
pub struct DownloadedComponents {
    files: Vec<(ComponentRef, PathBuf)>,
}

#[cfg(feature = "http")]
impl DownloadedComponents {
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&ComponentRef, &Path)> {
        self.files
            .iter()
            .map(|(reference, path)| (reference, path.as_path()))
    }
}

#[cfg(feature = "http")]
impl Drop for DownloadedComponents {
    fn drop(&mut self) {
        for (_, path) in &self.files {
            let _ = fs::remove_file(path);
        }
    }
}

/// 精简包的上传事务：列出缺失组件，经 store 下载到宿主临时目录并预检；
/// 任一组件失败时合并缺项与原因，且清理已下载的临时文件。
#[cfg(feature = "http")]
pub fn download_thin_components(
    config: &Config,
    manifest: &package::Manifest,
    staged_root: &Path,
    allow_hooks: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<DownloadedComponents, ProblemError> {
    let refs = thin_component_refs(&config.paths, manifest, staged_root);
    if refs.is_empty() {
        return Ok(DownloadedComponents { files: Vec::new() });
    }
    let store = crate::selfinstall::upgrade::STORE_ID;
    let mut downloader = crate::manage::ops::component::store::StoreComponentDownloader::new(
        config,
        store,
        Some(cancelled),
    );
    let mut files = Vec::with_capacity(refs.len());
    let mut failures = Vec::new();
    for reference in &refs {
        let path = match downloader.download(reference) {
            Ok(path) => path,
            Err(error) => {
                failures.push(component_failure(reference, error));
                continue;
            }
        };
        let verified = verify_downloaded_component(
            &config.paths,
            reference,
            &path,
            config.settings.allow_insecure_install,
            allow_hooks,
        );
        if let Err(error) = verified {
            let _ = fs::remove_file(&path);
            failures.push(component_failure(reference, error));
            continue;
        }
        files.push((reference.clone(), path));
    }
    if failures.is_empty() {
        Ok(DownloadedComponents { files })
    } else {
        drop(DownloadedComponents { files });
        Err(combine_component_errors(failures))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::model::component::ComponentRef;
    use crate::manage::model::hex::hex_sha256;
    use crate::manage::test_support::{
        install_test_trust, package_at, package_from, test_signing_key,
    };
    use crate::platform::test_support::TempDir;
    use serde_json::json;

    fn test_paths() -> (TempDir, Paths) {
        let dir = TempDir::new();
        let paths = Paths::under(&dir.path().join("data"));
        install_test_trust(&paths.trust_dir);
        (dir, paths)
    }

    fn reference(id: &str, version: &str, sha256: String) -> ComponentRef {
        ComponentRef {
            id: id.to_string(),
            version: version.to_string(),
            platform: crate::platform::target().to_string(),
            device: None,
            sha256,
            path: None,
            source: None,
        }
    }

    #[test]
    fn a_downloaded_component_with_a_mismatched_device_lock_is_refused() {
        let (dir, paths) = test_paths();
        let bytes = package_at("dep-a", "1.0.0", Some(&test_signing_key()));
        let path = dir.path().join("dep-a.spk");
        fs::write(&path, &bytes).expect("write package");
        let mut locked = reference("dep-a", "1.0.0", hex_sha256(&bytes));
        locked.device = Some("dev-a".to_string());
        let error = verify_downloaded_component(&paths, &locked, &path, false, false)
            .expect_err("device lock mismatch");
        assert!(error.detail().contains("device lock"), "{error}");
    }

    #[test]
    fn a_downloaded_nested_composite_component_is_refused() {
        let (dir, paths) = test_paths();
        let file = b"<!doctype html><html><body>nested</body></html>".to_vec();
        let entries = vec![json!({
            "path": "payload/web/index.html",
            "size": file.len(),
            "sha256": hex_sha256(&file),
            "mode": 0o644
        })];
        let manifest = json!({
            "schema": 1,
            "id": "nested",
            "name": "nested",
            "version": "1.0.0",
            "desc": "nested composite",
            "platform": crate::platform::target(),
            "protocol": 1,
            "components": [{
                "id": "dep-a",
                "version": "1.0.0",
                "platform": crate::platform::target(),
                "sha256": "a".repeat(64)
            }],
            "capabilities": [],
            "ui": {"type": "web", "entry": "index.html"},
            "files": entries
        });
        let manifest_bytes = serde_json::to_vec(&manifest).expect("manifest");
        let bytes = package_from(
            &test_signing_key(),
            "test",
            &manifest_bytes,
            &[("payload/web/index.html", file, 0o644)],
        );
        let path = dir.path().join("nested.spk");
        fs::write(&path, &bytes).expect("write package");
        let locked = reference("nested", "1.0.0", hex_sha256(&bytes));
        let error = verify_downloaded_component(&paths, &locked, &path, false, false)
            .expect_err("nested composite must be refused");
        assert!(
            error
                .detail()
                .contains("nested composites are not supported"),
            "{error}"
        );
    }
}
