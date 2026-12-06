## 目的

`store-ui` 的页面/代理依赖宿主托管的 `store` core。维护者要求：**在清单里声明这条依赖**，`store` 未安装时启动 `store-ui` 直接报错，而不是让页面自己提示缺组件。

## 要做

- `plugins/store-ui/package/manifest.json` 加 `"dependencies": ["store"]`。
- 依赖由宿主的 `Registry::start_layers` / `missing_dependencies` 检查：`svc.start store-ui` 在 `store` 缺失时返回 `MissingDependency`（detail: `missing dependencies: store`）；`store` 是 core 服务，已安装时依赖满足，不尝试启动它。
- 保留代理里的可读错误作为兜底（core 在运行中被移除/异常），但正常路径由宿主启动检查先挡住。
- 测试：`store-ui` 的清单断言包含 `store` 依赖；宿主侧已有 `start_layers` 缺依赖测试，补一条用仓库清单做的 drift 检查（manifest dependencies 与代码常量/文档一致）。

## 验收

- [ ] `store-ui` 清单声明 `dependencies: ["store"]`。
- [ ] 没有 `store` 时 `svc.start store-ui` 失败，错误点名 `store`。
- [ ] `store` 已安装时 `store-ui` 正常启动，代理转发照旧。
- [ ] `cargo test`（store-ui）通过；不改变其它插件。
