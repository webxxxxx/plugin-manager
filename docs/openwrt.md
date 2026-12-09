# OpenWrt 嵌入式发行

本文是 [core-selection-spec.md](core-selection-spec.md) §9「嵌入式目标」的落地说明：
OpenWrt 上怎么构建、装什么、为什么 `/var` 不能直接写、以及哪些验收必须上真机。
版本清单在仓库根的 [targets.toml](../targets.toml)，打包脚本是
[tools/openwrt_package.py](../tools/openwrt_package.py)，guardrail 是
[tools/check-openwrt.mjs](../tools/check-openwrt.mjs)。

## 1. 支持矩阵

`targets.toml` pin 当前 stable + 上一 stable 两条线；EOL 的线把 `eol` 置
`true`，打包与 CI 都跳过它。当前清单（2026-12 刷新）：

| 版本线 | 状态 | 包管理器 | 产物 | 架构 |
| --- | --- | --- | --- | --- |
| 25.12 | active（当前 stable） | apk | `.apk` | x86_64、aarch64、armv7 |
| 24.10 | active（上一 stable） | opkg | `.ipk` | x86_64、aarch64、armv7 |
| 23.05 | EOL 墓碑，生成跳过 | opkg | — | 仅作记录 |

- libc 固定 musl；内核按 spec §9 不低于 5.15。`kernel` 字段不是包依赖，
  打包/CI 只做清单校验。
- mips、非 Linux 嵌入式、OpenWrt 之外的 BusyBox 系统都不在承诺范围（best-effort）。
- EOL 线保留一个发布周期作记录（也就是这里的 23.05），下一次刷新版本时删除。

架构标签到 rust target 的映射（`tools/openwrt_package.py` 的 `RUST_TARGETS`）：

| 标签 | rust target |
| --- | --- |
| x86_64 | `x86_64-unknown-linux-musl` |
| aarch64 | `aarch64-unknown-linux-musl` |
| armv7 | `armv7-unknown-linux-musleabihf` |

OpenWrt 实际包架构字符串会带 subtarget 后缀（例如 `aarch64_cortex-a53`）；
本仓库按票面统一用三个标签。需要按 subtarget 分包时，在打包脚本里加映射，
不要把标签直接当 OpenWrt 架构字符串写进其它文档。

## 2. 构建：保留 UI 与 mcp，不链 TLS，不编 WebView

OpenWrt 包只发一个静态 musl 二进制 `svcd`（multicall；`svc` / `plugin` / `mcp`
是包内软链）。feature 选择：

```sh
cargo zigbuild --locked --release --target <rust-target> \
  --no-default-features --features http
```

- **UI 与 mcp 保留**：`http` feature 带 HTTP 管理 API、内嵌控制台、插件 Web
  UI、LAN 鉴权与 MCP HTTP；`mcp` 的 stdio 入口由 `/usr/bin/mcp` 软链提供。
- **不链 TLS**：`--no-default-features` 去掉 `flow`，而 `rustls` / `ureq` /
  `webpki-roots` 只由 `flow` 依赖。核心本身不提供 TLS（spec §9 / C5），HTTPS
  交给前置反代。CI 用 `tools/check_features.py --expect no-flow` 兜底：它读
  二进制里的 lean 标记，不信任 cargo 参数。
- **不编 WebView**：`gui` 是桌面专用 feature（wry + tao + tray-icon），默认不
  解析；CI 用 `--expect no-gui` 断言。
- 三架构都用同一条 `--no-default-features --features http` 命令；`build.yml`
  里 x86_64 musl 行是默认 feature（带 flow），所以 `openwrt.yml` 复用它之前
  先用 `no-flow` / `no-gui` 验一遍，不匹配就重编。

体积：嵌入式核心二进制门禁 2,000,000 B（spec §7）。`openwrt.yml` 打包前跑
`tools/measure_size.py --limit 2000000`；体积上限只约束二进制，包体积单列记录。

## 3. 包格式与包内布局

`--openwrt` 选版本线，`--target` 选架构，包管理器由 `targets.toml` 决定：

```sh
# apk 线（25.12）
python3 tools/openwrt_package.py --binary target/x86_64-unknown-linux-musl/release/svcd \
    --target x86_64 --openwrt 25.12 --version 0.1.92 --outdir dist
# opkg 线（24.10）-> .ipk
python3 tools/openwrt_package.py --binary target/armv7-unknown-linux-musleabihf/release/svcd \
    --target armv7 --openwrt 24.10 --version 0.1.92 --outdir dist
```

产物：

- `.ipk`（opkg / 24.10）：ar 归档，成员依次是 `debian-binary`（`2.0\n`）、
  `control.tar.gz`、`data.tar.gz`。
- `.apk`（apk / 25.12）：gzip 压缩的 tar，根目录 `.PKGINFO` + 文件；安装脚本用
  apk 的 `.pre-install` / `.post-install` / `.pre-deinstall` 命名。

包内布局（两种格式相同）：

| 路径 | 作用 | 权限 |
| --- | --- | --- |
| `/usr/sbin/svcd` | musl 单二进制 | 0755 |
| `/usr/bin/{svc,plugin,mcp}` | 指向 `/usr/sbin/svcd` 的软链 | 0777 |
| `/etc/init.d/svcd` | procd 启动脚本 | 0755 |
| `/etc/svcd/svcd.conf` | 运行时配置（data/logs 指向持久目录） | 0644，conffile |
| `/etc/svcd/svcd.conf.example` | 仓库的配置示例原样打包 | 0644 |
| `/usr/share/doc/svcd/LICENSE` | 许可证 | 0644 |

确定性：固定 mtime（1980-01-01）与 uid/gid，tar 按名字排序，gzip 头不写时间戳；
`--selftest` 会断言同一输入两次产出的 sha256 相同。`--check` 解包后断言 procd
脚本、空间检查脚本、配置文件与 tar 元数据；缺任何一项都退出 1。

`--check` / `--selftest` / `--check-targets` / `--matrix` 的退出码：0 通过，
1 包或清单不符合约束，2 参数或 I/O 错误。

## 4. 安装、升级、卸载

opkg 线（24.10）：

```sh
opkg install /tmp/svcd_0.1.92-r1_x86_64.ipk
opkg install /tmp/svcd_0.1.93-r1_x86_64.ipk   # 升级
opkg remove svcd                              # 卸载（配置按 conffile 语义处理）
```

apk 线（25.12）：

```sh
apk add --allow-untrusted /tmp/svcd-0.1.92-r1.x86_64.apk
apk add --allow-untrusted /tmp/svcd-0.1.93-r1.x86_64.apk
apk del svcd
```

`--allow-untrusted` 只因为本地文件没有仓库签名；正式分发时由包仓库签名，不要把
它写进自动化脚本。安装脚本行为：

- `preinst`（apk：`.pre-install`）：在持久文件系统上检查剩余空间，不足就退出 1
  并打印 `需要多少 KiB`。离线 rootfs（`IPKG_INSTROOT` 非空）跳过。
- `postinst`（apk：`.post-install`）：`/etc/init.d/svcd enable && start`。
- `prerm`（apk：`.pre-deinstall`）：`stop` 后 `disable`；卸载与升级都先停服务。
- `/overlay/svcd/{data,logs}` 不属于包，升级/卸载都不动它；要清数据得手工删。

## 5. procd

`/etc/init.d/svcd` 是标准 procd 脚本（`USE_PROCD=1`），`start_service` 里：

1. 选持久目录（见下一节），`mkdir -p` 出 `data` 与 `logs`；
2. `procd_open_instance`；
3. `command /usr/sbin/svcd run --foreground --conf /etc/svcd/svcd.conf`；
4. `procd_set_param env SVCD_DATA_DIR=... SVCD_LOGS_DIR=...`；
5. `respawn 3600 5 5`，stdout/stderr 交给 procd，`procd_close_instance`。

开机自启由 `enable` 生成的 `/etc/rc.d/S90svcd` 保证；`start_service` 失败时
procd 会按 respawn 参数重试，超过阈值就放弃并在系统日志里留下失败记录。
升级后由 `postinst` 重新 `start`，不需要手工 `enable`。

## 6. overlay 与 `/var`

OpenWrt 的 `/var` 默认指向 `/tmp`（tmpfs），重启后日志、run 目录、配置副本都会
消失。判断与回退写在两个地方，规则一致：

1. `/var` 是符号链接且 `readlink -f /var` 为 `/tmp` → **易失**；
2. 否则 `df -T /var` 的第 2 列是 `tmpfs` → **易失**；
3. 易失时用 `/overlay/svcd`（overlayfs 的持久挂载点；不存在就报错，不回退到
   `/var`）；持久时用 `/var/lib/svcd`。

`/etc/svcd/svcd.conf` 默认写 `/overlay/svcd/{data,logs}`；init 脚本再用
`SVCD_DATA_DIR` / `SVCD_LOGS_DIR` 覆盖成实际选择。`svcd.conf` 的约定是环境变量
优先于文件，所以两种布局都成立。`/overlay` 是持久层，日志与配置在重启后仍在；
`data/` 里的插件、flow 定义与 `run/` 控制 socket 也都在持久层（控制 socket 允许
在重启后重建）。

## 7. 8 MiB 空间门槛

spec §9 要求「安装后至少留 8 MiB 给插件 + 日志 + 配置」。`preinst` 的门槛是：

```
free_kb >= 8192 (8 MiB 余量) + PAYLOAD_KB (本次写入的载荷)
```

`PAYLOAD_KB` 在打包时按包内文件字节数算好写进脚本；不够时 `exit 1`，消息里同时
给出实际剩余与需要多少。检查对象是 `/overlay`（存在时）或持久的 `/var`；两者都
不可用就拒绝安装，避免把数据写进 tmpfs。

## 8. hooks：默认拒绝与 `--allow-hooks`

带 hooks 的 `.spk` 在**嵌入式构建**里默认拒绝，必须
`plugin install --allow-hooks`（或 HTTP `POST /api/v1/plugins?...&allow_hooks=true`）
才放行。门禁在 `src/manage/check/plugin.rs::hooks_allowed`，由单测
`hooks_are_allowed_by_default_only_with_the_hooks_feature` 固定：

```rust
assert_eq!(hooks_allowed(false), cfg!(feature = "hooks"));
```

门禁挂在独立的 `hooks` feature 上，而不是 `http`：OpenWrt 包为保留 UI/MCP 必须编
`http`，如果按 `http` 放行，发售的这个包就会默认允许 hooks。现在：

| 构建 | `http` | `hooks` | 带 hooks 的包 |
| --- | --- | --- | --- |
| 桌面默认（`cargo build`） | 有 | 有 | 默认放行 |
| OpenWrt / ARM（`--no-default-features --features http`） | 有 | 无 | 默认拒绝，`--allow-hooks` 才放行 |
| lean supervisor（`--no-default-features`） | 无 | 无 | 默认拒绝，`--allow-hooks` 才放行 |

`openwrt.yml` 用 `--no-default-features --features http` 构建，所以发售的 ipk/apk
落在第二行；`docs/core-selection-spec.md` §7 的「嵌入式默认拒绝」因此在真正
发售的那个构建上成立。

## 9. 体积预算与取舍

- 嵌入式核心二进制 ≤ 2,000,000 B，超限 fail；基线 +2% 只警告。musl 三架构的
  实测基线在 `ci/size-baseline.json`，由 `size.yml` 维护。
- UI 走内嵌控制台（HTTP），不额外带 WebView 引擎；`gui` feature 不参与 OpenWrt
  构建，包体积因此不会出现 wry/tao 这类系统依赖。
- TLS 不链：核心只提供明文 HTTP，LAN 访问靠前置反代。省下的 rustls/ring 体积
  是嵌入式 2 MB 预算成立的前提之一（见 spec §9 与体积账本）。

## 10. 本地检查与 CI

```sh
python3 tools/openwrt_package.py --selftest        # 确定性 + 坏包/坏 targets 注入测试
python3 tools/openwrt_package.py --check-targets   # targets.toml 清单校验
node tools/check-openwrt.mjs --self-test           # guardrail（坏 targets 必须红）
node tools/check.mjs guardrail                     # 上面这条已接入 guardrail 列表
python3 tools/check_workflows.py                   # 工作流 YAML 必须能解析
```

`.github/workflows/openwrt.yml` 由 `workflow_dispatch` 与 `pull_request` 触发，
**不在 tag 上跑**。流程：

1. `targets` job 跑打包脚本自检、`--check-targets`、guardrail，再用 `--matrix`
   生成「未 EOL 线 × 架构」矩阵；
2. `package` job 按矩阵优先下载同一 commit 上 `build.yml` 的 `svcd-<triple>`
   产物，用 `no-flow` / `no-gui` 验过才复用；验不过或没有产物就用
   `cargo zigbuild --no-default-features --features http` 重编；
3. 跑 2 MB 体积门禁，打包，`--check` 校验，上传 `svcd-openwrt-<线>-<架构>`。

## 11. 需要真机验证的验收项

下面这些在 Windows/Linux 宿主上只能做到「包结构 + 脚本内容 + 构建」，
**必须上真机 OpenWrt**：

- 装完 `svcd` 被 procd 拉起：`/etc/init.d/svcd status`、`logread | grep svcd`；
- `/var` 落 overlay：确认 `/var` 是 tmpfs 时实际数据在 `/overlay/svcd`，且
  `/etc/svcd/svcd.conf` 与 `SVCD_DATA_DIR` / `SVCD_LOGS_DIR` 一致；
- 重启后日志与配置仍在：`/overlay/svcd/logs`、`/overlay/svcd/data` 内容保留，
  控制台可重新打开；
- 8 MiB 门槛：在小分区设备上制造 `free < 8192 + PAYLOAD_KB` 的场景，确认
  `preinst` 拒绝并打印所需 KiB；恢复空间后能装；
- 升级/卸载：opkg 与 apk 两条线各做一次，确认服务先停、升级后自启、卸载后
  不再拉起；
- 带 hooks 的包在**实际发售的那个构建**上的行为（见 §8 的注意：当前 http-only
  包默认放行；真机验证要记录实际行为，别照抄 lean 构建的结论）。
