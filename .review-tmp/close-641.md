已合入 main：`bf42fdf4`（feat `f06fb9fa`），远端 main 已确认（`bf42fdf4`）。

## 验证（合并后的 main）

- `node tools/check-console.mjs` → ok (148 checks)
- `node tools/check-console.mjs --self-test` → 148 checks, every mutation caught
- `node tools/minify-static.mjs --check` → 四个生成文件全部 current
- `CARGO_TARGET_DIR=D:/wt641 node tools/check.mjs quick` → ok (all targets)
- `node tools/check.mjs guardrail` → ok

## 结果

- 页签顺序：资源与形状、网络、日志、生命周期、安全、**系统组件**、桌面、路径、编排、关于；「安全」缺席时退回分组末尾，「关于」仍收尾。
- 列表：卡片内边距 + 页头；行是描边圆角条（版本 chip、带圆点的状态标签、配置次按钮 / 升级主按钮）；只有目录提供、尚未安装的行用虚线；空态复用插件列表 `.empty-art` 的虚线图标 + 标题 + 商店说明；读取中、读取失败各有自己的样式。
- 行为未动：仍只列 `hostManaged === true`，升级/安装仍走宿主 core install job（`domain: 'core'`），只有严格更新的目录版本才给升级，没有启停/卸载。

## 两轴 review 的处置

- 删掉了越界的目录 size chip（票面只要求名称 / id / 版本）。
- 空态改为直接复用 `.empty-art` 基类，只覆盖尺寸，避免两份虚线样式漂移。
- 状态词与状态颜色共用 `settingsSystemStateTone`，加状态只改一处。
- 页签顺序检查的注入从「删掉 insertBefore」换成「锚点永远指向关于」，能抓住真正的顺序回归；检查里也断言了锚点推导本身。
- review 发现的首屏「保存」按钮问题（直接 `openSettings('系统组件')` 时只读页仍显示保存）不属于本票，已开 #643 跟踪。

截图确认：已安装行、仅目录可安装行、空态三种状态都在本地预览里跑过（960px 与 480px 宽度），页面按预期渲染。
