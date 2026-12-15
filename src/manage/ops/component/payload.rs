//! 复合组件安装载荷：共享存储、独立安装标记与本地完整包载荷解析。

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage as package;
use crate::manage::check::interpreter;
use crate::manage::model::component::{ComponentIdentity, ComponentRef, IDENTITY_MARKER};
use crate::manage::ops::scan::{read_manifest, resolve_interpreter};
use crate::platform::paths::Paths;

use super::ComponentInstall;

/// 读取一个目录里的身份标记，并校验它与给定身份一致。
pub fn marker_matches(directory: &Path, identity: &ComponentIdentity) -> bool {
    let Ok(bytes) = std::fs::read(directory.join(IDENTITY_MARKER)) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    value.get("id").and_then(serde_json::Value::as_str) == Some(identity.id.as_str())
        && value.get("version").and_then(serde_json::Value::as_str)
            == Some(identity.version.as_str())
        && value.get("platform").and_then(serde_json::Value::as_str)
            == Some(identity.platform.as_str())
        && value.get("sha256").and_then(serde_json::Value::as_str) == Some(identity.sha256.as_str())
}

/// 在已安装目录写身份标记，供独立安装与依赖引用共享同一份载荷识别。
pub fn write_install_marker(
    version_dir: &Path,
    manifest: &package::Manifest,
    archive_sha256: &str,
) -> Result<(), ProblemError> {
    let identity = ComponentIdentity {
        id: manifest.id().to_string(),
        version: manifest.version.clone(),
        platform: manifest.platform.clone(),
        sha256: archive_sha256.to_string(),
    };
    identity.validate()?;
    let value = json!({
        "id": identity.id,
        "version": identity.version,
        "platform": identity.platform,
        "sha256": identity.sha256,
    });
    let path = version_dir.join(IDENTITY_MARKER);
    let temporary = version_dir.join(format!("{}.tmp.{}", IDENTITY_MARKER, std::process::id()));
    let data = serde_json::to_vec(&value).unwrap_or_default();
    let write = std::fs::write(&temporary, data)
        .and_then(|_| std::fs::rename(&temporary, &path))
        .map_err(|error| {
            let _ = std::fs::remove_file(&temporary);
            Problem::Internal.error(format!("write {}: {}", path.display(), error))
        });
    write
}

/// 校验一份载荷目录里的声明文件大小/哈希与 manifest 一致。
fn verify_payload_files(manifest: &package::Manifest, dir: &Path) -> Result<(), ProblemError> {
    for entry in &manifest.files {
        let path = dir.join(&entry.path);
        let data = std::fs::read(&path).map_err(|error| {
            Problem::Invalid.error(format!(
                "component payload is missing {}: {}",
                entry.path, error
            ))
        })?;
        if data.len() as u64 != entry.size
            || crate::manage::model::hex::hex_sha256(&data) != entry.sha256
        {
            return Err(Problem::Invalid.error(format!(
                "component payload file {} does not match its manifest",
                entry.path
            )));
        }
    }
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), ProblemError> {
    std::fs::create_dir_all(dst)
        .map_err(|error| Problem::Internal.error(format!("create {}: {}", dst.display(), error)))?;
    for entry in std::fs::read_dir(src)
        .map_err(|error| Problem::Internal.error(format!("read {}: {}", src.display(), error)))?
    {
        let entry = entry.map_err(|error| {
            Problem::Internal.error(format!("read {}: {}", src.display(), error))
        })?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            std::fs::copy(&from, &to).map_err(|error| {
                Problem::Internal.error(format!("copy {}: {}", from.display(), error))
            })?;
        }
    }
    Ok(())
}

/// 把一份已解包的组件载荷装进共享存储；同一身份只装一份。
pub fn install_component_payload(
    paths: &Paths,
    identity: &ComponentIdentity,
    source_dir: &Path,
) -> Result<PathBuf, ProblemError> {
    static NEXT_STAGING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dest = identity.install_dir(paths);
    if dest.join("manifest.json").is_file() {
        if marker_matches(&dest, identity) {
            return Ok(dest);
        }
        return Err(Problem::Invalid.error(format!(
            "component store {} has a mismatched identity marker",
            dest.display()
        )));
    }
    let parent = dest.parent().ok_or_else(|| {
        Problem::Internal.error(format!("install dir has no parent: {}", dest.display()))
    })?;
    std::fs::create_dir_all(parent).map_err(|error| {
        Problem::Internal.error(format!("create {}: {}", parent.display(), error))
    })?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staging = parent.join(format!(
        ".staging-{}-{}-{}",
        std::process::id(),
        nanos,
        NEXT_STAGING.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let prepared: Result<(), ProblemError> = (|| {
        copy_tree(source_dir, &staging)?;
        let manifest = read_manifest(&staging)?;
        if manifest.id() != identity.id
            || manifest.version != identity.version
            || manifest.platform != identity.platform
        {
            return Err(Problem::Invalid.error(format!(
                "component payload {} does not match its locked identity",
                source_dir.display()
            )));
        }
        verify_payload_files(&manifest, &staging)?;
        let value = json!({
            "id": identity.id,
            "version": identity.version,
            "platform": identity.platform,
            "sha256": identity.sha256,
        });
        std::fs::write(
            staging.join(IDENTITY_MARKER),
            serde_json::to_vec(&value).unwrap_or_default(),
        )
        .map_err(|error| Problem::Internal.error(format!("write identity marker: {}", error)))?;
        Ok(())
    })();
    if let Err(error) = prepared {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    match std::fs::rename(&staging, &dest) {
        Ok(()) => Ok(dest),
        Err(_) if dest.join("manifest.json").is_file() => {
            let _ = std::fs::remove_dir_all(&staging);
            if marker_matches(&dest, identity) {
                Ok(dest)
            } else {
                Err(Problem::Invalid.error(format!(
                    "component store {} has a mismatched identity marker",
                    dest.display()
                )))
            }
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(Problem::Internal.error(format!(
                "commit component payload {}: {}",
                dest.display(),
                error
            )))
        }
    }
}

fn load_install(
    dir: &Path,
    identity: &ComponentIdentity,
) -> Result<ComponentInstall, ProblemError> {
    let manifest = read_manifest(dir).map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} {}: {}",
            identity.id,
            identity.version,
            error.detail()
        ))
    })?;
    if manifest.id() != identity.id
        || manifest.version != identity.version
        || manifest.platform != identity.platform
    {
        return Err(Problem::Invalid.error(format!(
            "component install at {} is {} {} {}, expected {} {} {}",
            dir.display(),
            manifest.id(),
            manifest.version,
            manifest.platform,
            identity.id,
            identity.version,
            identity.platform
        )));
    }
    let interpreter = resolve_interpreter(&manifest, interpreter::lookup).map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} {} interpreter: {}",
            identity.id,
            identity.version,
            error.detail()
        ))
    })?;
    Ok(ComponentInstall {
        identity: identity.clone(),
        dir: dir.to_path_buf(),
        manifest,
        interpreter,
    })
}

/// 解析一个组件引用：先找共享存储；再找带同一身份标记的独立安装版本目录
/// （共用安装载荷）；最后找主插件包内的完整包载荷并落共享存储。
pub fn resolve_component(
    paths: &Paths,
    reference: &ComponentRef,
    app_version_dir: Option<&Path>,
) -> Result<ComponentInstall, ProblemError> {
    let identity = ComponentIdentity::from_ref(reference);
    identity.validate()?;
    if reference.platform != crate::platform::target() {
        return Err(Problem::UnsupportedPlatform.error(format!(
            "component {} is for {}, host {}",
            reference.id,
            reference.platform,
            crate::platform::target()
        )));
    }
    let mut tried = Vec::new();
    let store = identity.install_dir(paths);
    if store.join("manifest.json").is_file() {
        if !marker_matches(&store, &identity) {
            return Err(Problem::Invalid.error(format!(
                "component store {} has a mismatched identity marker",
                store.display()
            )));
        }
        return load_install(&store, &identity);
    }
    tried.push(store.display().to_string());
    for root in &paths.plugin_roots {
        let standalone = root.join(&reference.id).join(&reference.version);
        if standalone.join("manifest.json").is_file() && marker_matches(&standalone, &identity) {
            return load_install(&standalone, &identity);
        }
    }
    if let Some(app_version_dir) = app_version_dir {
        let relative = reference
            .path
            .clone()
            .unwrap_or_else(|| format!("payload/components/{}", reference.id));
        if crate::kernel::layout::check_path(&relative).is_ok() {
            let local = app_version_dir.join(&relative);
            if local.join("manifest.json").is_file() {
                load_install(&local, &identity)?;
                let stored = install_component_payload(paths, &identity, &local)?;
                return load_install(&stored, &identity);
            }
            tried.push(local.display().to_string());
        }
    }
    Err(Problem::Invalid.error(format!(
        "component {} {} is not installed (looked in {})",
        reference.id,
        reference.version,
        tried.join(", ")
    )))
}
