# 插件生成 / 签名 / 安装链的现状

> 调研日期：2026-12-13（Asia/Shanghai）。
>
> 关联：父地图 #927「AI agent 插件：从需求到 flow、编程工作区与生成插件」，
> 本票 #931「插件生成/签名/安装链的现状」，被阻塞的决策票 #940「生成插件的范围与质量门」。
>
> 工作副本：`plugin-manager` 的 worktree `.worktrees/wayfinder-research-gen`，
> 分支 `research/agent-plugin-gen`，基线 `b16b47f8`；插件侧只读
> `D:/learn/harmess_workspace/plugins`（下文以 `plugins:` 前缀引用）。
>
> 方法：读源码、仓库文档、CI 与模板；只读运行 `plugin-tools units` 和宿主
> `plugin verify`；未构建、未安装、未改仓库。凡「当前是这样的」都以本机源码为准，
> 文档与源码冲突时另行注明。

## 0. 摘要

1. **链条是存在的，但是面向插件作者和发布 CI 的，不是面向 agent 的生成器。** 「按需求生成插件」
   这一步目前只有一份给 AI/开发者的执行手册（`plugins:skills/svcd-plugin/SKILL.md`）和五种
   静态模板；没有「一句需求 → 项目与清单」的命令或 agent 工具。
2. **`plugin-tools` 与宿主 `plugin` 是两个角色。** `plugin-tools` 负责脚手架、运行
   `build.json`、按平台 staging、算产物名；真正的 `plugin bundle` / `plugin verify` /
   `plugin install` 都来自宿主 `svcd`（安装到 PATH 时通常命名为 `plugin`）。因此
   `plugin-tools build` 必须能找到宿主 CLI，`plugin install` 还必须有一个运行中的 daemon。
3. **签名、验签、信任是三件不同的事。**
   - `plugin bundle --key` 签 manifest；`--unsigned` 产出本地包，安装时依赖宿主
     `allow_insecure_install = on`。
   - `plugin verify` 是 **Inspect** 语义：只报事实（`signature.state`、`trusted`、
     `host.matchesHost`），结构自洽的未签名包也可能 `ok: true`、退出码 0。
   - `plugin install` 才是严格门禁：要求 `signature.json` 是第二项、keyId 在
     `<config>/trust.d/<keyId>.pub`、平台等于本机、script/interpreter/hook 规则通过。
4. **从一句需求到可安装 `.spk` 的最小闭环可以在一台机器上走通，但有两个人工/密钥闸门：**
   签名钥与信任根（`svc trust add` 要 root/Administrator，或改宿主 conf 开
   `allow_insecure_install` 后重启）；或者接受未签名 + 不安全开关。发布级「可信包」还额外
   需要插件仓成员、tag、`release` environment 的发布私钥与审批。
5. **模板与 CI 的复用程度高，但复用的是「工程骨架 + 发布流水线」**：模板生成独立项目
   自带 GitHub Actions；插件仓的 release 按 `.plugin.json` 生成矩阵，构建 job 只产出未签名
   `package/`，签名 job 用 `secrets.PLUGIN_SIGNING_KEY` 重打并 `verify --pubkey`。生成物要
   进入这条流水线，仍要人把它合进 `plugins/<id>` 并打 tag。

## 1. 角色与现有命令

| 组件 | 位置 | 做什么 | 是否直接服务 agent |
| --- | --- | --- | --- |
| 宿主 CLI（`svcd`，多调用入口 `plugin`） | `plugin-manager` 源码；本机 `/d/svcd/plugin.exe` | `list/status/start/stop/restart/install/verify/bundle/...`（[usage](../../src/cli/plugin/render.rs#L27-L41)） | 命令可被 agent 调用，但无自然语言入口 |
| `plugin-tools` | `plugins:tools/cli`（v0.2.16） | `template` / `build` / `units` / `dev` / `devkey` / `sync` / `check`（`plugins:tools/cli/src/main.rs:92-138`） | 是插件开发主入口，但不含 `bundle/verify/install` |
| SDK | `plugins:sdk/{rust,c,shell,powershell,web}` | 协议循环、worker、取消、blob/file、UI toolkit（`plugins:README.md:79-86`） | 写代码时用 |
| 模板 | `plugins:templates/{rust,c,shell,powershell,script}` | 项目骨架 + `build.json` + `package/manifest.json` + 自带 CI | `template` 复制它 |
| 插件仓发布 CI | `plugins:.github/workflows/release.yml` | 按 `.plugin.json` 平台矩阵构建未签名包；sign job 用私钥重打、验签、汇总目录 | 不直接服务 agent |
| 信任根 | `<config>/trust.d/<keyId>.pub` | 安装期唯一的信任来源（[trust.rs](../../src/manage/check/trust.rs#L1-L10)） | 人要提供/导入 |

`plugin-tools` 自己不做打包：`pack()` 拼出 `plugin bundle ...` 命令并执行
（`plugins:tools/cli/src/lib.rs:1166-1188`）；`build` 编排 `build.json` 后调用它
（`plugins:tools/cli/src/main.rs:788-826`）。文档也明确「`plugin-tools build` 只负责编排，
真正的 `plugin bundle` / `plugin verify` 来自宿主」（`plugins:README.md:102`）。

## 2. 打包：`plugin bundle` 与签名

### 2.1 输入输出

- **不需要 daemon，也不需要可用的 `svcd.conf`**：`Command::Bundle` 在
  `Config::bootstrap_or_report` 之前直接执行（[commands.rs](../../src/cli/plugin/commands.rs#L11-L20)）。
  这意味着离线/纯 CI 环境只要能跑宿主的 `plugin bundle` 就能出包。
- 输入是一个**打包根目录**（必须是 `package/`，里面有什么就打什么）和一把私钥，或
  `--unsigned`；`--unsigned` 与 `--key`/`--key-id` 互斥（[bundle.rs](../../src/manage/ops/bundle.rs#L48-L68)）。
- 私钥必须在打包根目录之外（[bundle.rs](../../src/manage/ops/bundle.rs#L57-L62)）；私钥文件名
  的 stem 默认当 keyId（`plugins:tools/cli/src/lib.rs` 的 `devkey` 写 `dev.pem`/`dev.pub`；
  宿主 `signing.rs` 的 `default_key_id` 取文件名；发布流水线因此强制私钥叫 `signing.pem`，
  `plugins:.github/scripts/sign-packages.sh:32-40`）。
- `files[]` 由目录重算，作者写的 `manifest.json` 只提供作者字段；`platform`、`files[]`、
  `signature.json` 由打包器盖（[bundle 模块注释](../../src/manage/ops/bundle.rs#L1-L18)、
  `plugins:templates/rust/README.md` 的布局说明）。
- 产物默认名 `<id>-<version>-<platform>[-<device>].spk`，设备后缀取
  `compat.devices[0]`；输出不允许落在打包根里（[bundle.rs](../../src/manage/ops/bundle.rs#L108-L134)）。
- 归档布局固定 `manifest.json`、`signature.json`（有签名时）再 payload；`signature.json`
  必须是第二项，这是安装期硬规则（[bundle.rs](../../src/manage/ops/bundle.rs#L155-L163)、
  [verify.rs 的 unsigned 错误](../../src/manage/check/verify.rs#L55-L75)）。

### 2.2 签名与未签名

- 签名是 Ed25519 over **序列化后的 manifest 字节**（排序键、无尾随换行），
  `signature.json` 写 `{alg, keyId, sig}`（[bundle.rs](../../src/manage/ops/bundle.rs#L137-L153)）。
- 不给 `--key` 时产物未签名；`plugin-tools build` 同样默认 `--unsigned`
  （`plugins:tools/cli/src/lib.rs:1184-1187`）。**但模板 README 说「默认用
  `~/.svcd-dev/dev.pem`」（`plugins:templates/rust/README.md:70`），与当前代码不符**：
  `plugin-tools build` 不自动找 devkey，`devkey` 只生成 `~/.svcd-dev/dev.pem` 和
  `dev.pub`（`plugins:tools/cli/src/lib.rs:1614-1655`）。
- 未签名包能装的条件是宿主 `allow_insecure_install = on`：安装路径先严格验签，失败才降级
  重试；未签名包不写 `signature.json`，带签名但 key 未知/签名无效的包保留原
  `signature.json` 且不标记为可信（ADR-0009；代码见
  [verify_bytes_with_fallback](../../src/manage/check/verify.rs#L125-L146)）。
- 发布级签名不是 `plugin-tools` 做的：发布 CI 先构建未签名 `package/`，再由独立 `sign` job
  用 `secrets.PLUGIN_SIGNING_KEY` 重新 `plugin bundle --key` 并 `plugin verify --pubkey`
  （`plugins:.github/workflows/release.yml:401-426`、
  `plugins:.github/scripts/sign-packages.sh:108-124`）。签名钥只出现在这个受保护 job 里。

### 2.3 失败类别

宿主用 `Problem` 分类（[failure.rs](../../src/kernel/failure.rs#L187-L207)），打包相关常见：
`Invalid`（manifest 字段/路径/私钥位置/版本号）、`UnsupportedPlatform`（非法 target triple）、
`TooLarge`（文件数/包体上限）、`Internal`（读文件/写产物）。`plugin-tools` 自己则统一打印
`plugin-tools: <message>` 并 `exit(1)`，不携带 `Problem` 类别
（`plugins:tools/cli/src/main.rs:22-25`）。

## 3. 验包：`plugin verify` 只报事实

- CLI `plugin verify <file> [--json] [--pubkey <pem>]`（[usage](../../src/cli/plugin/render.rs#L31)）。
  `--pubkey` 是给没有 `trust.d` 的 CI runner 用的（[parse.rs](../../src/cli/plugin/parse.rs#L32-L43)）。
- 它走 `SignatureMode::Inspect`：没有签名不拒绝；有签名时用 `--pubkey` 或 trust.d 里碰巧
  存在的 key 验；都没有则报 `unknown-key`，但**不判失败**
  （[signature.rs](../../src/manage/check/verify/signature.rs#L79-L121)）。
- `--json` 顶层固定 `"ok": true`（结构/manifest 解析通过时），签名与平台只是事实字段：
  `signature.state`、`signature.trusted`、`host.matchesHost`、`host.interpreter`
  （[report.rs](../../src/manage/check/report.rs#L74-L110)）。
- 本机实测：对 `plugins/dist/meow-1.3.28-x86_64-pc-windows-msvc.spk`（未签名、平台匹配）
  执行 `plugin verify --json`，返回 `"ok": true`、`"signature": {"state":"missing"}`、退出码 0；
  对旧 schema 的 `samples/spk/clock-...spk` 返回 `"ok": false`、退出码 1（2026-12-13 本机
  `/d/svcd/plugin.exe`）。
- **旧文档已过期**：`plugins:templates/rust/README.md:78-90` 说 `plugin verify` 强制信任根、
  强制平台等于本机，并建议加 `--expect-platform` / `--require-trust`。当前源码是 Inspect +
  `--pubkey`，没有这两个参数；平台不匹配只写在 `host.matchesHost` 里（见上）。
  本票不据此认定实现缺口，只记录文档漂移。

### 3.1 `plugin-tools check` 和 `build` 的验签位置

- `plugin-tools check <file.spk>` 只是 `plugin verify <file>` 的包装，宿主退出非零才失败
  （`plugins:tools/cli/src/main.rs:1031-1045`）。由于 verify 是 Inspect，**它不检查 trust、
  不检查平台**；结构合法就过。
- `plugin-tools build` 在打包后跑一次 `plugin verify ... --json`，但**丢弃退出码**
  （`let _ = ...status();`，`plugins:tools/cli/src/main.rs:1017-1020`），所以 build 本身不是
  验签门禁。模板自带的 CI 在名为「Build and verify」的步骤里只跑 `plugin-tools build`
  （`plugins:templates/rust/.github/workflows/build.yml:72-73`）。
- 真正把 `ok` 当门禁用是 `plugins` 仓的样例 CI：它对每个产出包跑
  `verify --json` 并 `jq -e '.ok == true'`（`plugins:.github/workflows/build.yml:121-133`）。

安装路径不经过 Inspect：`plugin install` 由 daemon 重新做 `Required` 验签与
`check_platform`（[install.rs](../../src/manage/ops/install.rs#L386-L397)），客户端只是把路径/
策略发过去（[commands.rs](../../src/cli/plugin/commands.rs#L128-L160)）。

## 4. 安装：`plugin install` 的严格门禁

- 安装是控制通道 RPC（`plugin.install`），要求 daemon 在运行、`svcd.conf` 可读；CLI 在
  客户端做路径 canonicalize，随后交给 daemon 校验（[commands.rs](../../src/cli/plugin/commands.rs#L128-L160)）。
- 默认策略 `replace`；可选 `keep-old`、`--root <dir>`（默认选最小可容纳的插件根）、
  `--allow-hooks`、`--core`（装进宿主管理的 core 域，不是普通插件）。
- 严格校验顺序（流式 staging 与整包读取共用）：
  1. manifest 解析 + `validate_manifest` + `check_platform`——平台必须等于本机三元组
     （[install.rs](../../src/manage/ops/install.rs#L386-L397)、[manifest.rs](../../src/manage/check/verify/manifest.rs#L621-L630)）；
  2. 每个 `files[]` 路径/size/sha256/mode；
  3. `signature.json`（第二项）用 `trust.d/<keyId>.pub` 验；未签名或未知 key 在
     `allow_insecure_install = off` 时直接拒绝（[verify.rs](../../src/manage/check/verify.rs#L47-L75)、
     [signature.rs](../../src/manage/check/verify/signature.rs#L36-L77)）；
  4. script/interpreter、hook、capability 投递规则；带 hooks 的包在嵌入式构建
     （`--no-default-features`）默认拒绝，要 `--allow-hooks`；桌面/http 构建默认放行
     （`plugins:README.md:1980`、[plugin.rs](../../src/manage/check/plugin.rs#L128-L130)）；
  5. staging 完整后再提交版本目录。
- 首装受监督插件**不自启**（要 `plugin start`）；只有 core 域包和 tool-only 包在落地时
  被标记 enabled（[install_plugin.rs](../../src/manage/ops/install_plugin.rs#L408-L426)）。
- 失败类别沿用 `Problem`：`Invalid`（字段/哈希/签名/解释器）、`UnsupportedPlatform`、
  `TooLarge`、`Conflict`、`InsufficientSpace`、`Internal` 等；这类错误经控制通道
  `error.data.kind` 回传，但 `plugin install` CLI 没有人读的 `--json` 输出（usage 里没有）。

### 4.1 信任根怎么来

- 路径是 `<config>/trust.d/<keyId>.pub`（[paths.rs](../../src/platform/paths.rs#L108-L110)），
  只接受 Ed25519 SPKI PEM（[signature.rs](../../src/manage/check/verify/signature.rs#L153-L186)）。
- 三个入口：`svc trust add <file.pub>`、Web 控制台上传、手工放文件
  （[trust.rs](../../src/manage/check/trust.rs#L1-L10)）。`svc trust add` 的 keyId 取文件
  stem（[svc.rs](../../src/cli/svc.rs#L579-L583)），所以公钥文件名必须和签名 keyId 一致。
- `svc trust add` 需要 root / Administrator；user-mode 下例外
  （[svc.rs](../../src/cli/svc.rs#L617-L623)）。这正是「agent 自动安装」的第一个硬闸门：
  生成者即使有 dev key，也通常没有权限把公钥放进系统 trust.d。

## 5. manifest、capability、platform 与 minSvcd

- schema 固定 `1`；必填 `id`、`name`、`version`、`desc`、`platform`、`protocol`、`exec`；
  `files[]` 由打包器生成。可选字段包括 `minSvcd`、`capabilities`、`compat`、`lifecycle`、
  `interpreter`、`modes`、`config`、`icons`、`tray`、`hooks` 等
  （[manifest.rs](../../src/manage/model/manifest.rs#L20-L125)）。
- `platform` 只能是七个三元组之一：`x86_64-unknown-linux-musl`、`aarch64-unknown-linux-musl`、
  `armv7-unknown-linux-musleabihf`、`x86_64-unknown-linux-gnu`、`x86_64-pc-windows-msvc`、
  `aarch64-apple-darwin`、`x86_64-apple-darwin`
  （`plugins:tools/cli/src/lib.rs:31-39`；打包器拒非法值，见
  [bundle.rs](../../src/manage/ops/bundle.rs#L70-L75)）。安装期再要求等于本机
  （[manifest.rs](../../src/manage/check/verify/manifest.rs#L621-L630)）。
- `compat.devices` 把包收窄到设备 id；同一三元组可以有「通用包 + 设备变体」，变体名带
  `-<device>`；包含内核模块的包必须声明 compat（`plugins:templates/rust/README.md` 的
  「七个会咬人的点」第 6 条）。`plugin-tools units` 是一行一个包的权威清单
  （`plugins:tools/cli/src/main.rs:121-133`）。
- `minSvcd`：作者声明的宿主最低版本（`x.y.z`）。宿主解析 manifest 前先做 raw preflight：
  schema 过高或 `minSvcd > 当前 svcd` 报「upgrade svcd」；格式错报 `minSvcd is not semver`；
  版本不够时不再进入字段反序列化（[manifest.rs](../../src/manage/check/verify/manifest.rs#L59-L95)）。
  它只是作者声明，不验证插件实际用了哪个版本的哪个特征（ADR-0042 的 Consequences）；
  `tools/tag.py` 只 bump `version`，不会推导 `minSvcd`（`plugins:README.md:476`）。
- capabilities：`name/desc/inputSchema` 必填，`outputSchema` 可选；名字不能是 `start`、
  不能带 `svc.` 前缀、不能重名；有协议通道（`exec.ready=notify`）的能力由通道投递，
  没有通道（`exec`/`port`）的每个能力必须给 `capabilities[].hook`；`modes:["tool"]` 是
  允许两种投递并存/默认 `exec <cap>` 的例外
  （[capability.rs](../../src/manage/check/verify/capability.rs#L33-L125)）。
  Rust SDK 要求 `Plugin::CAPABILITIES` 与 manifest 的 `capabilities[].name` 一致，模板带
  drift test（`plugins:skills/svcd-plugin/SKILL.md:149-162` 与 `:118`）。

## 6. 从一句需求到可安装 `.spk` 的最小闭环

下面只描述现有步骤与它们要求的输入/输出/失败类别；不涉及实现方案。

| # | 步骤 | 命令 / 载体 | 输入 → 输出 | 失败类别 / 前置 |
| --- | --- | --- | --- | --- |
| 1 | 需求 → 插件决策 | 无工具；`plugins:skills/svcd-plugin/SKILL.md` 的决策表 | 一句需求 → 语言、平台、UI、协议、就绪方式、是否需要配置/生命周期 | 决策错误通常到 2/4 才暴露；没有自动校验 |
| 2 | 脚手架 | `plugin-tools template <id> --platforms ... --lang ... --ui ... --dir plugins` | 模板仓 + id → 项目目录（`package/manifest.json`、`build.json`、`.plugin.json`、已 vendor 的 SDK） | 非交互时必须给 `--platforms`/`--lang`；未知平台/语言、目录已存在、找不到模板仓、git clone 失败（`plugins:tools/cli/src/main.rs:321-517`、`lib.rs:47-127`） |
| 3 | 写代码与清单 | 编辑器/agent | 决策 + 骨架 → `src/`、`package/manifest.json` 的 capabilities/config/exec | 没有「只验 manifest」的独立命令；错误在 bundle 才出现 |
| 4 | 构建 + 打包 | `plugin-tools build --platform <triple> [--key ...]` | 源码 + 宿主 `plugin` 二进制 + 本机/交叉工具链 + `build.json` → `dist/<id>-<version>-<triple>.spk`（默认未签名） | `build.json` 命令非零、产物缺失、宿主 CLI 不存在、pack 的 `Invalid/UnsupportedPlatform/TooLarge`（`plugins:tools/cli/src/main.rs:865-1025`） |
| 5 | 签名（可选） | `build --key <pem>` 或后续 `plugin bundle --key ...` | 私钥 → 带 `signature.json` 的 `.spk` | key 不存在/在包内/格式错；keyId 非法；生产私钥只有 CI 的 `release` environment 有（`bundle.rs:48-68`、`release.yml:401-426`） |
| 6 | 验包 | `plugin verify <spk> --json [--pubkey <pem>]` | 包 → `ok`、`signature.state/trusted`、`host.matchesHost`、capabilities 等 | 结构/manifest 错 → `ok:false` 且退出 1；未签名/未知 key/平台不符仍可能 `ok:true`，调用方必须自己判读（`report.rs:74-110`） |
| 7 | 信任或开不安全开关 | `svc trust add <keyId>.pub`，或宿主 conf `allow_insecure_install = on` + 重启 | 公钥或配置 → trust.d 文件 / 降级许可 | 需要 root/Administrator（或 user-mode）；改 conf 要能写宿主配置并重启（`svc.rs:617-623`、ADR-0009） |
| 8 | 安装 | `plugin install <spk> [--allow-hooks]` | `spk` → 版本目录 + 注册表记录（受监督插件不自动启动） | daemon 未运行、`Invalid`（签名/哈希/解释器/平台）、`TooLarge`、`Conflict`、`InsufficientSpace`（`install.rs:386-397`、`install_plugin.rs:408-426`） |
| 9 | 启动与调用 | `plugin start <id>`；MCP/HTTP/CLI 调 `<id>.<cap>` | 已安装 id → Running / 能力结果 | 就绪超时、缺解释器、嵌入式构建下 hook 未授权、能力名与 manifest 不一致（`SKILL.md:426`、`:477`） |

**最短成功路径（本机、可安装、可调用）**：

```
需求 → template → 写代码/清单 → plugin-tools build（unsigned 或 --key dev.pem）
     → 宿主 allow_insecure_install=on 或 svc trust add dev.pub
     → plugin install → plugin start → 调用 <id>.<cap>
```

`plugin-tools dev` 把第 4/8/9 步串成一条命令（build → 选本机三元组的包 →
`plugin install` → `plugin start`），但它同样要求 daemon 已运行，且 PATH 上有 `plugin`
或设置了 `SVCD_PLUGIN_BIN`（`plugins:tools/cli/src/main.rs:828-863`）。

**签名 + 受信路径**把第 5/7 步换成：`devkey` → `plugin-tools build --key ~/.svcd-dev/dev.pem`
→ `svc trust add ~/.svcd-dev/dev.pub`（root/Administrator）→ install。发布路径则把第 7 步
换成「在插件仓合入 → 打 tag → CI 的 sign job 用发布私钥签 → 用户机器已有 `signing.pub`」。

## 7. 缺口

1. **没有自然语言生成入口。** 只有 `plugin-tools template`（静态复制 + 占位符替换，
   `plugins:tools/cli/src/lib.rs:1254-1297`）和一份执行手册；没有「需求 → manifest/代码/能力」
   的命令、API 或 agent 工具。`#940` 仍在决策「生成什么、质量门是什么」。
2. **工具链依赖宿主 CLI，且默认不保证在同一环境。** `plugin-tools build` 需要 PATH 上
   （或 `SVCD_PLUGIN_BIN`）有宿主 `plugin`；`template` 需要找到 `plugins` 仓的
   `templates/`+`sdk/`，否则要 `--template-repo` + git/网络
   （`plugins:tools/cli/src/lib.rs:47-127`）。CI 里这两个依赖都是现场 `git clone` +
   `cargo install` 得到的（`plugins:templates/rust/.github/workflows/build.yml:48-70`）。
3. **签名钥与信任根是人工持有物。** 开发钥在 `~/.svcd-dev`（仓库外），信任导入要 root；
   发布私钥在 `release` environment secret，构建 job 看不到。agent 无法在没有人的情况下
   产出「别的设备默认信任」的包。
4. **`plugin verify` 不是发布门禁。** 它默认 Inspect，未签名/未知 key/平台不符都可能
   `ok:true`；`plugin-tools check` 只透传退出码，`plugin-tools build` 直接丢弃 verify 的
   退出码；模板 CI 也没有独立 verify 步骤。真正把 `ok` 当门禁的只有样例 CI 和发布 sign job。
5. **没有打包前的 manifest 校验入口。** manifest 的字段/能力/interpreter/hook 规则在
   `bundle` 或 install 才跑；agent 写完清单要打一次包才知道错，而 bundle 可能依赖编译
   出的 payload。
6. **`plugin install` 缺少机器可读输出。** usage 没有 `--json`；成功只打印状态，失败由
   daemon 的 `error.data.kind` 分类但 CLI 以文本呈现。agent 要把「签名/平台/空间」分开处理，
   只能解析文本或改走 HTTP API（本票未展开 HTTP 路径）。
7. **跨平台闭环要矩阵，不是单机命令。** 一次 build 一个三元组；交叉编译需要
   `tools/cross/install.sh` 或 CI runner；verify 只报告 `matchesHost`，不能在本机替目标平台
   做严格结论。七个平台的生产级产物在现有设计里由 CI 矩阵完成。
8. **文档/样例与实现漂移，会误导 agent：**
   - 模板 README 说 verify 强制 trust.d/platform（`:78-90`），并说 build 默认 dev key（`:70`）；
     当前实现分别是不强制、默认未签名。
   - 插件 README 说包类型 `kind` 从 `build.json` 来（`plugins:README.md:1030`），但
     `plugin-tools` 的 `Recipe` 不读 `kind`（`plugins:tools/cli/src/lib.rs:383-395`），发布签名
     实际按 `CORE_LIST` 传 `--kind`（`sign-packages.sh:41-55`）。
   - `plugin-manager` 的 `samples/spk/clock-0.1.0-...spk` 仍是 schema 2，当前宿主 verify
     直接拒绝（本机实测），说明样例包未跟随 schema 1。
9. **release 信任链只在插件仓内。** 想发布到「用户默认信任」的渠道，需要合入
   `plugins/<id>`、用 `tools/tag.py` 打 tag、走 `release` environment 审批；自建渠道要用户
   手动导入公钥。生成物没有独立的自发布/自签名信任路径。
10. **`minSvcd` 只是声明。** 写低了仍可能在旧宿主运行期撞未知字段；写高了直接拒装。没有
    从所用特征推导最低版本的检查，也没有发布前自动校验（`plugins:README.md:462-476`）。

## 8. 已实现 / 仅文档 / 仅测试 的边界

| 能力 | 状态 | 证据 |
| --- | --- | --- |
| `plugin bundle`（签名/未签名、重算 files、平台/设备名） | 已实现，有单测 | `src/manage/ops/bundle.rs` + `bundle/tests.rs` |
| `plugin verify --json`（Inspect、`--pubkey`） | 已实现，有单测；本机实测 | `src/manage/check/verify/signature.rs`、`report.rs` |
| `plugin install`（严格签名/平台/hook/interpreter/staging） | 已实现，有测试 | `src/manage/ops/install.rs`、`install_plugin.rs` |
| `trust.d` 读/加/删、`svc trust add` 权限检查 | 已实现 | `src/manage/check/trust.rs`、`src/cli/svc.rs` |
| `plugin-tools template/build/units/dev/devkey/sync/check` | 已实现，有测试 | `plugins:tools/cli/src/{main,lib}.rs`、`tools/cli` 的 `cargo test` |
| 模板 + 自带 CI + `.plugin.json` 平台矩阵 | 已实现 | `plugins:templates/*`、`release.yml:225-385` |
| 发布签名 job（私钥隔离、verify --pubkey、keyId 核对） | 已实现 | `plugins:.github/workflows/release.yml:401-426`、`sign-packages.sh` |
| `minSvcd` preflight | 已实现，有测试 | `src/manage/check/verify/manifest.rs:59-95`、`:683-693` |
| 「按需求生成插件」的 agent 命令/API | **未实现** | 只有 `plugins:skills/svcd-plugin/SKILL.md` 手冊 |
| `plugin verify --expect-platform` / `--require-trust` | **未实现**（旧文档建议） | 当前 usage 只有 `--json`/`--pubkey` |
| `plugin-tools build` 默认 dev key | **未实现**（旧文档说默认） | `pack()` 无 key 时传 `--unsigned` |
| `plugin-tools` 读 `build.json` 的 `kind` | **未实现** | `Recipe` 无 kind 字段；签名脚本从 `CORE_LIST` 传入 |

## 9. 未确认与下一步

- **#940 的生成范围尚未决策**（该票 blocked-by #931）：第一版只做单语言模板还是完整
  UI+配置包、质量门由谁跑，都会改变上面「最小闭环」的成本；本票只给现状。
- **agent 运行环境**：`svcd-plugin` 手册只是插件仓文件，当前会话可见的 DSH skill 列表里
  没有它；agent 能否把 `plugins` 仓 checkout 到工作区、是否有宿主 `plugin` 二进制、是否能
  写 `~/.svcd-dev`，取决于未来的工作区/权限设计，未在本票验证。
- **HTTP/Web 安装路径**：本票只追到 daemon 的 `plugin.install` 通道；Web 上传是否复用完全
  相同的 `StagingInstaller`/trust 检查（从 `daemon/plugins.rs` 看是同一套），未逐入口验证。
- **生产宿主是否普遍预置 `signing.pub`**：`plugins:docs/release.md:91` 说 `svcd --install`
  会写发布公钥，但发行物（商店/镜像）是否都走这一步，未核对。
- **发布 environment 的 required reviewers** 只是文档建议（`release.md:79`），仓库内没有
  可见的 GitHub 环境配置，无法从源码确认是否启用。
- **`plugin-tools` 的预编译分发**：release 产出 `plugin-tools-<version>-<target>.tar.gz/zip`
  （`release.yml:225-287`），但仓库文档没有面向终端用户的安装说明；agent 是否应依赖预编译
  包还是 `cargo install --path tools/cli`，未定。
- **未做的验证**：按任务约束没有构建、安装、启动任何插件，也没有运行 end-to-end 的
  `template → build → install` 闭环；上述命令语义来自源码与只读 `verify`/`units`。
  若下一票需要，建议在开发机上用 `allow_insecure_install` 跑一遍最小 hello 包并记录每一步
  的实际错误类别。
