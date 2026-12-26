## 语言规范

除非任务另有说明，开发过程中所有文档与注释一律用中文：`docs/`、`README.md`、`GLOSSARY.md`、ADR、票面与设计说明、代码注释都按此执行。

- 代码标识符、命令、配置键、日志字段、URL、第三方 API 名保持原文，不做硬译；引用外部原文时保留英文并补中文说明。
- 既有英文内容不强制回译；改动到哪一部分，就把那一部分写成中文。

## 开发流程（强制）

任何开发任务（新功能、修复、重构）都必须按以下顺序，缺一不可：

1. **先落 ADR 与事实文档**：在 `docs/adr/` 写或更新 ADR，记录背景、当前代码/运行事实（文件、路径、行为与约束）、决策、取舍和验证方式；同步相关文档（runbook、能力/接口说明、README、GLOSSARY 等）。ADR 和相关文档必须留事实依据，不能只写方案或愿望；不得先写代码再补文档。
2. **再开票**：在 issue tracker 建票，写明范围、验收、依赖和 ADR/文档链接；没有票不开工。
3. **最后实现**：在票的 worktree/分支里按 ADR 契约实现并补测试；合并前回写验证结果、未解决次要项和事实变化。

## 落盘边界

即使会话拿到完全权限（danger-full-access），也不得在项目空间之外落盘任何文件或目录：不新建、不修改 `$HOME` / `%USERPROFILE%`、系统临时目录、桌面、其他盘或仓库外同级目录里的东西；临时脚本、日志、缓存、截图、备份一律放仓库内（优先 `.scratch/`、`tmp/`、`target/`），用完清掉。

- 「项目空间」指仓库根目录及其下的工作树与构建目录（`.worktrees/`、`target/`、`.scratch/` 等）。
- 读操作不受限；工具链自身的缓存（cargo registry、pnpm store、`node_modules`）与测试运行时写系统临时目录属于运行时行为，不算主动落盘；能配置到项目内的仍要配置到项目内。
- 确实要写仓库外（系统级安装、全局配置、跨仓库改动）时，先停下来说明，由用户决定，不要默认执行。

## Agent skills

### Issue tracker

Issues and specs live in this repo's GitHub Issues, driven by the `gh` CLI. See `docs/agents/issue-tracker.md`.

### 并行开发 / worktree

每个票在自己的 worktree 里做；worktree 放仓库内 `.worktrees/`（已 git 忽略，默认 `.worktrees/<票号>`），不要放 `target/`（`cargo clean` 会连它一起删）；共享 main 只做集成。开工前读 [docs/agents/parallel-work.md](docs/agents/parallel-work.md)。关票前先把代码合入 main、推送远程，并清掉该票 worktree；只推分支不算完成。

### Triage labels

Default five triage roles: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

This repo is single-context: one `GLOSSARY.md` at the repo root and ADRs in `docs/adr/`. See `docs/agents/domain.md`.

## 决策流程

要我做决策、或你要用 `ask_user_question` 提问前，先按 [docs/agents/decisions.md](docs/agents/decisions.md) 画执行流程图；那份文件写明图里必须标什么、哪些边算已接线。

## 实现标准

除非任务明确说明只是原型、演示或一次性验证，默认直接实现生产级代码：

- 处理错误路径、边界条件、并发/背压和资源释放；
- 新行为要有测试，跨平台代码分别验证；
- 不把测试桩、伪实现或“仅本地可用”的路径当作完成；
- 配置项写入 `svcd.conf.example` 和生成配置的注释；
- 改动完成后跑对应平台测试并报告结果；Windows 宿主的 Linux 半用 `node tools/check.mjs linux` 真跑（细节见 `docs/testing.md` §6），`cross` 只算编译。
- **测试并发**：多个会话并行开发时，集成测试必须全机串行——同一时刻只允许一套，Windows 与 WSL（`check.mjs linux`）两侧不得并发；单会话任务不受限制。开跑前按 [docs/agents/parallel-work.md](docs/agents/parallel-work.md) 的「测试并发」一节确认另一侧空闲。
- **有界队列/背压**：新增、删除或修改 bounded channel 时必须带满队列测试；删除一条背压路径时，在同一处说明替代背压。
- **跨平台测试**：行为测试必须平台中立；`/proc`、Win32 等 OS 细节测试只能做补充，不能替代另一平台的验证。
- **测试 helper**：不得伪造生产失败类别；实现没回调、没结果时直接失败，不要编一个 `Timeout` / `NotRunning`。
- **提交边界**：行为改动与 dead-code 清理、`#[cfg(test)]` gating 分开提交；review 的 Spec 轴会把混入的清理列为 scope creep。
- **不做历史迁移**：除非任务明确要求，不为旧数据、旧配置、旧接口、旧版本保留兼容层、迁移脚本、双写或灰度分支，文档里也不写升级/迁移步骤；直接按当前目标形态实现，确有破坏性变更就在票面或提交信息里写清影响。
- **无用代码即删**：失去调用方的代码、配置项、测试和文档一并删除；不留注释掉的代码块、「以后可能用到」的兜底或非 feature 边界需要的 `#[allow(dead_code)]`。确需暂留的写明理由并开票跟踪，不要静默保留。
- **评审节奏**：每提交两次必须做一次 `code-review`（Standards + Spec 两轴），范围是自上次评审以来的 diff；一次提交指一张票的 feat 提交或它的 merge（同一张票的两条算一次）。**review 后必须把主要问题全部修掉才允许关票**；次要问题可以开票，但要在票面或当轮回复里逐条列明理由与去处，不允许沉默。**由 review finding 开出的修复票（含直接修掉 finding 的提交）不再触发新的 code-review**——它的验证就是原 finding 被关闭，别让审查变成无限递归。
- **宽改**：重命名 / 改类型 / 搬符号这类「一处机械改、几百个调用点」先读 `docs/agents/wide-refactor.md`，用 `node tools/codemod.mjs` 的清单 + 编译门，搬整块 item 用 `node tools/move-item.mjs`；不要手写 `str.replace` 或提取脚本。
- **guardrail 改动**：改 `dep-lint` / `check.mjs` / `merge-guard` 这类检查工具，必须附**注入测试**——先证明新增检查在坏输入上会红，再证明恢复后绿，并把注入方式写进票面；没有注入测试按未完成处理。
- **文档一致性**：改 `docs/architecture.md` 的「当前/下一步」时同步 §8 seam 表；`tools/arch-map.json` 的过期/缺失映射与 stdio seam 不变量由 `dep-lint` 检查（CI `guardrails` job 会跑）。
- **CI 边界**：除非用户明确要求 GitHub CI 或全链路测试，不主动触发、等待或观察 GitHub Actions；先用本地 `node tools/check.mjs`。

