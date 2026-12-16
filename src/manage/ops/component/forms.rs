//! 复合应用包配置 tab 的表单读写（#955）。
//!
//! 每个带 config schema 的子插件一个 tab；表单的 schema/值解析与普通插件
//! 共用 `config_form`，只是配置落点是主插件自己的 `<app>/components/<dep>/config`。

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage::model::config_schema::{parse_schema, schema_path};
use crate::manage::model::layout::{current_version_at, package_dir};
use crate::manage::ops::config_form::{self, FormError, FormView};
use crate::manage::ops::scan::read_manifest;
use crate::platform::paths::Paths;

use super::app_component_effective_config;
use super::payload::resolve_component;

fn app_manifest(paths: &Paths, app: &str) -> Result<crate::manage::Manifest, ProblemError> {
    let directory = package_dir(paths, app)
        .ok_or_else(|| Problem::UnknownPlugin.error(format!("unknown app: {}", app)))?;
    let version = current_version_at(&directory)
        .ok_or_else(|| Problem::UnknownPlugin.error(format!("unknown app: {}", app)))?;
    read_manifest(&directory.join(version))
}

fn component_schema_bytes(
    paths: &Paths,
    manifest: &crate::manage::Manifest,
    dep: &str,
) -> Result<Option<Vec<u8>>, ProblemError> {
    let reference = manifest
        .components
        .iter()
        .find(|reference| reference.id == dep)
        .ok_or_else(|| {
            Problem::UnknownPlugin.error(format!(
                "{} does not depend on component {}",
                manifest.id(),
                dep
            ))
        })?;
    if let Some(tab) = manifest.config_tabs.iter().find(|tab| tab.dep == dep) {
        let bytes = serde_json::to_vec(&tab.schema)
            .map_err(|error| Problem::Internal.error(format!("encode config schema: {error}")))?;
        return Ok(Some(bytes));
    }
    let install = resolve_component(paths, reference)?;
    let Some(path) = schema_path(&install.manifest, |candidate| {
        install.dir.join(candidate).is_file()
    }) else {
        return Ok(None);
    };
    let bytes = std::fs::read(install.dir.join(&path)).map_err(|error| {
        Problem::Internal.error(format!("read component config schema: {error}"))
    })?;
    Ok(Some(bytes))
}

/// 读取一个应用组件 tab 的表单视图。
pub fn read_component_form(paths: &Paths, app: &str, dep: &str) -> Result<FormView, FormError> {
    let manifest = app_manifest(paths, app).map_err(FormError::Problem)?;
    let schema = component_schema_bytes(paths, &manifest, dep)
        .map_err(FormError::Problem)?
        .ok_or(FormError::NoSchema)?;
    let raw = app_component_effective_config(paths, app, dep).map_err(FormError::Problem)?;
    Ok(config_form::read_form_bytes(&schema, &raw))
}

/// 保存一个应用组件 tab 的表单；写进主插件自己的组件配置路径后由运行时
/// 按配置指纹切换实例。
pub fn apply_component_form(
    paths: &Paths,
    app: &str,
    dep: &str,
    body: &[u8],
    guard: &dyn Fn(&[u8]) -> Result<(), ProblemError>,
) -> Result<usize, FormError> {
    let manifest = app_manifest(paths, app).map_err(FormError::Problem)?;
    let schema_bytes = component_schema_bytes(paths, &manifest, dep)
        .map_err(FormError::Problem)?
        .ok_or(FormError::NoSchema)?;
    let schema = parse_schema(&schema_bytes).map_err(FormError::Schema)?;
    let raw = app_component_effective_config(paths, app, dep).map_err(FormError::Problem)?;
    let text = String::from_utf8(raw).map_err(|_| FormError::BadRequest {
        message: "配置文件不是 UTF-8，不能用 schema 表单保存".to_string(),
        fields: Vec::new(),
    })?;
    let (next, changed) = config_form::apply_form_text(&schema, &text, body)?;
    if changed == 0 {
        return Ok(0);
    }
    guard(next.as_bytes()).map_err(FormError::Problem)?;
    super::write_app_component_config(paths, app, dep, next.as_bytes())
        .map_err(FormError::Problem)?;
    Ok(changed)
}
