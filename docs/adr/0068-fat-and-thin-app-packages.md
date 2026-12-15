# 完整包与精简包：依赖锁与安装时经 store 下载

## Status

Accepted（2026-12-16，宿主直跑修订）。规格见 [webxui#135](https://github.com/webxxxxx/webxui/issues/135)；实施见 #954、#956。

## Context

复合应用包若内嵌全部依赖插件载荷，包体大但可离线安装；若只带引用，安装时依赖商城（store），但包小且依赖版本可控。用户要求两种都支持，默认精简包。

## Decision

1. 两种形态都是标准 `.spk`，发布时选择；默认精简包，本地离线/测试可切完整包。
2. 完整包把依赖插件载荷按目标平台解包进 `payload/components/<dep>/`；精简包不带依赖载荷，只带 id/version/platform/device/`.spk` 的 sha256 引用锁和聚合能力/flow/配置 tabs 元数据；两者包内都含 UI、flow 定义与组件元数据，组件运行时由 svcd 直接提供（见 ADR-0067），没有包内 supervisor。
3. 两者安装时都先按身份（`id + version + platform + sha256`）查共享组件是否已安装：已安装且哈希一致则复用，不重复安装/下载；否则完整包从包内载荷安装，精简包经 store 的精确下载能力（`download`，`kind=plugin`，`name`/`version`/`platform`/`device`）取依赖 `.spk` 到宿主临时目录，按标准流程验证结构/签名/trust，核对 sha256 后安装到宿主共享组件存储，复用完整包的组件启动路径。
4. 任一组件缺失、平台/版本无货、store 不可用、下载失败、哈希/签名/trust 不符，安装原子失败并列出缺项；离线不回退本机已装同名插件。
5. `allow_insecure_install` 只按原规则放宽签名，不跳过哈希与结构。
6. 升级主插件时锁变化才下载新版本；旧版本仍被其他主插件依赖时保留；卸载按引用计数处理（见 ADR-0067）；外层 manifest 的聚合元数据保证 UI/配置/flow 在下载前后可呈现一致。
7. 发布前核对依赖闭包的平台交集与商城可用版本；缺平台或版本在发布时报错列出。

## Considered alternatives

- 只做完整包：包体大，商城分发成本高；只做精简包：离线或触达不到商城的机器装不了。
- 精简包失败时回退本机已装同名插件：版本漂移、行为不确定，否决。

## Consequences

- 精简包安装多了网络依赖与异步下载阶段，必须原子暂存与回滚；
- 依赖的 `.spk` 哈希进入外层签名覆盖的清单，依赖自身签名仍按宿主 trust 校验；
- store 必须存在且支持精确 name/version/platform/device 下载（现有能力已覆盖）。
