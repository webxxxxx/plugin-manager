//! 复合应用包安装事务的接线与顶层服务投影（#955）。

use super::*;

/// 安装一个已校验的包；单插件与复合包共用同一条写入/回滚路径。
#[allow(clippy::too_many_arguments)] // The strategy split already carries every install input.
pub fn install_package(
    paths: &Paths,
    limits: &crate::platform::limits::Limits,
    package: &Package,
    strategy: Strategy,
    opt_in_hooks: bool,
    host_interpreter: Option<Interpreter>,
    requested_root: Option<&Path>,
    domain: Domain,
    hooks: &mut dyn Hooks,
) -> Result<Service, InstallFailure> {
    install_package_with(
        paths,
        limits,
        package,
        strategy,
        opt_in_hooks,
        host_interpreter,
        requested_root,
        domain,
        hooks,
        None,
        false,
    )
}

/// 安装落盘后生成的顶层服务：复合应用包投影为组件应用条目，单插件走原有
/// `service_from_manifest`。
pub(super) fn installed_service(
    paths: &Paths,
    limits: &crate::platform::limits::Limits,
    version_dir: &Path,
    manifest: &package::Manifest,
    enabled: bool,
    interpreter: Option<&Interpreter>,
) -> Result<Service, ProblemError> {
    if !manifest.is_composite() {
        return service_from_manifest(limits, version_dir, manifest, enabled, interpreter);
    }
    let mut warnings = Vec::new();
    let service = crate::manage::ops::component::app_service(
        paths,
        limits,
        version_dir,
        manifest,
        enabled,
        &mut warnings,
    )?;
    for warning in warnings {
        warn!("{}", warning);
    }
    Ok(service)
}

/// 给安装目录写安装身份标记；没有归档哈希（内存构造的包）时跳过。
pub(super) fn write_marker(
    version_dir: &Path,
    manifest: &package::Manifest,
    archive_sha256: Option<&str>,
) -> Result<(), ProblemError> {
    if let Some(sha) = archive_sha256 {
        crate::manage::ops::component::write_install_marker(version_dir, manifest, sha)?;
    }
    Ok(())
}

/// 一次安装里复合资源的准备/提交/回滚句柄；单插件安装是空句柄。
pub(super) struct CompositeTxn {
    inner: Option<crate::manage::ops::component::lifecycle::CompositeInstall>,
}

impl CompositeTxn {
    pub(super) fn prepare_package(
        paths: &Paths,
        plugin_dir: &Path,
        package: &Package,
        fetch: Option<crate::manage::ops::component::ComponentFetch<'_>>,
    ) -> Result<Self, InstallFailure> {
        let inner =
            crate::manage::ops::component::begin_package_with(paths, plugin_dir, package, fetch)
                .map_err(InstallFailure::Refused)?;
        Self::create_dir(paths, plugin_dir, inner).map_err(InstallFailure::Refused)
    }

    pub(super) fn prepare_staged(
        paths: &Paths,
        plugin_dir: &Path,
        staged: &package::StagedPackage,
        fetch: Option<crate::manage::ops::component::ComponentFetch<'_>>,
    ) -> Result<Self, ProblemError> {
        let inner =
            crate::manage::ops::component::begin_staged_with(paths, plugin_dir, staged, fetch)?;
        Self::create_dir(paths, plugin_dir, inner)
    }

    fn create_dir(
        paths: &Paths,
        plugin_dir: &Path,
        inner: Option<crate::manage::ops::component::lifecycle::CompositeInstall>,
    ) -> Result<Self, ProblemError> {
        if let Err(error) = fs::create_dir_all(plugin_dir) {
            if let Some(tx) = inner {
                tx.rollback(paths);
            }
            return Err(Problem::Internal.error(format!(
                "create {}: {}",
                plugin_dir.display(),
                error
            )));
        }
        Ok(CompositeTxn { inner })
    }

    /// 主插件落盘成功就提交复合资源；失败则回滚本次改动，原样返回错误。
    pub(super) fn settle<T, E>(
        self,
        result: Result<T, E>,
        paths: &Paths,
        plugin_dir: &Path,
    ) -> Result<T, E> {
        match result {
            Ok(value) => {
                if let Some(tx) = self.inner {
                    tx.commit(paths, plugin_dir);
                }
                Ok(value)
            }
            Err(error) => {
                if let Some(tx) = self.inner {
                    tx.rollback(paths);
                }
                Err(error)
            }
        }
    }
}
