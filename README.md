# svcd

**单机服务运行时**：把一份定义或一个签名的 `.spk` 包变成服务，让它在后台活着、崩溃能重启、能被调用，并把这些服务通过命令行、网页和 MCP 暴露出来。

- 一个二进制，五个入口：`svcd`（守护进程）· `svc`（服务管理）· `plugin`（包管理）· `flow`（编排）· `mcp`（stdio 桥）
- Linux / macOS / Windows；非 root 进程自动进入 **user mode**，所有状态落在自己的目录
- 核心资产是**服务契约**：只要实现契约就是服务，载体（进程 / 内置 / 未来的复合、远程）由装配点注册
- 内存有**不变式**：`worst_case ≤ 预算`，连接数、流数、订阅数都由预算反推，不是拍脑袋的上限
- 两条执行线共用同一个准入与预算：**插件**（外部进程）与**编排**（`flow/2.0` 定义）

![svcd 控制台：已安装 / 可安装 / 待更新三个视图，插件列表与运行状态、开机自启开关，以及配置 / 更新 / 日志 / 删除图标操作](docs/images/console.png)

## 编译

需要 stable Rust（edition 2021）。仓库不依赖第三方 HTTP / 异步运行时，编译很快。

```sh
cargo build --release                 # 默认 features = http + flow
target/release/svcd version           # 打印版本、目标三元组与构建带上的 features
```

可选构建：

```sh
cargo build --release --features gui                     # 桌面壳（Windows/macOS 归档用）
cargo build --release --no-default-features              # lean：只留 CLI + 监督 + 契约线（小内存设备）
cargo build --release --no-default-features --features http   # 只带 HTTP 面
node tools/check.mjs features                            # 一次编译默认 / lean / http / flow（Windows 另加 gui）
```

改代码之后先跑本地守卫，推 CI 之前它们必须全绿：

```sh
node tools/check.mjs quick    # cargo check（编译门）
node tools/check.mjs lint     # clippy -D warnings
node tools/check.mjs size     # 单文件行数预算
node tools/check.mjs linux    # 在 WSL 里真跑 Linux 测试（Windows 主机）
```

## 安装

一条命令装到系统目录并注册开机自启（Windows 用 SCM，Linux 走 systemd，macOS 走 launchd）：

```sh
sudo ./svcd --install                # root / Administrator：装成系统服务
./svcd --install                     # 非 root：自动进入 user mode，只服务当前用户
./svcd --install --no-service        # 只装文件，不注册服务（前台调试用）
```

`--install` 会做四件事：把二进制装到前缀目录（系统安装 Windows 默认 `%ProgramFiles%\svcd`、Linux/macOS 默认 `/usr/sbin`，可用 `--prefix` 改；user mode 装到 `<data>/bin`，即 `$HOME/.local/share/svcd/bin` 或 `%LOCALAPPDATA%\svcd\bin`）、建 `svc` / `plugin` / `flow` / `mcp` 四个别名、写 `svcd.conf` 与目录树、把发布公钥写进 `<config>/trust.d/`。装了系统服务之后：

```sh
svcd start && svcd status            # 起服务、看状态
svcd restart                         # 重启（服务模式交给 init 系统，user mode 用 detached helper）
svcd shutdown                        # 连它监督的服务一起停
```

> 手工替换二进制时（例如把 `target/release/svcd.exe` 覆盖到 `d:\svcd\`），`svc` / `plugin` / `flow` / `mcp` 是安装时建的硬链接或副本，**要重跑 `svcd --install` 或一起替换**，否则新子命令在旧别名里不存在。

## 启动并自检

```sh
svcd run --foreground                # 前台跑，日志直接打终端（调试用）
curl http://127.0.0.1:8787/api/v1/version
```

默认只监听 `127.0.0.1:8787`。要对局域网开放：在 `svcd.conf` 里改 `bind`，再执行 `svc lan passwd <密码>`；没设密码时 daemon 会退回回环地址。浏览器打开 `http://127.0.0.1:8787/` 就是控制台。

资源派生是每次启动现算的，两条命令看结果：

```sh
svc config tune                      # 这台机器建议的配置（每个键后面跟派生说明）
svc status --resources               # 上一次启动实际生效的值与所有覆盖说明
```

## 装第一个插件

`svcd --install` 已经写入了商店的发布公钥，装商店里的包不用手动加信任根；自己签的包要先加自己的公钥：

```sh
svc trust add my-key.pub             # 一次
plugin install demo-1.0.0.spk        # 校验 → 解包 → 落盘（结构、平台三元组、签名）
svc start demo
svc list                             # [auto] 表示开机自启
```

控制台点「打开」会现签一个 1 小时有效的 UI token，地址形如 `/plugin-ui/demo/<token>/`，插件页面与它的 SSE / WebSocket 都走 daemon 托管。

要装**未签名**的 `.spk`（自己用 `plugin bundle --unsigned` 打的包），先在配置里打开 `allow_insecure_install = true` 再重启：

```ini
# ~/.config/svcd/svcd.conf（Windows: %APPDATA%\svcd\svcd.conf）
allow_insecure_install = true
```

它只放松「验签」这一步：有签名的包照常验签，结构校验（manifest、平台三元组、路径、大小）不放松。正式分发仍应签名，装完记得改回 `false`。

## 跑第一条 flow

`flow/2.0` 定义是普通 JSON，放 `<data>/flows/<id>.json`，或者用 `flow upsert` 校验后写进去。最小的例子（把输入翻倍，不调用任何外部服务）：

```json
{
  "ir": "flow/2.0",
  "id": "double",
  "version": "1.0.0",
  "meta": {"title": "把输入翻倍"},
  "contract": {
    "input": {
      "type": "object",
      "required": ["n"],
      "properties": {"n": {"type": "integer"}}
    },
    "output": {"type": "integer"}
  },
  "interface": {},
  "graph": {
    "nodes": [
      {"id": "double", "kind": "value", "out": {"$mul": [{"$from": "/input/n"}, 2]}}
    ]
  }
}
```

```sh
flow validate double.flow.json       # 本地校验 + 编译 Plan，不连 daemon
flow upsert double.flow.json         # 校验后原子写入，返回版本令牌
flow run double --input '{"n":21}'   # 起一条 run，返回 run id
flow runs                            # 最近 run 的状态
flow show-run <run-id>               # run 记录：节点状态、preview、失败类别
```

上面三条实测的输出是：`upsert` 回一个版本令牌，`run` 回 `run-…-0`，`show-run` 里 `"status": "succeeded"`、`"preview": "42"`。更多样例在 [samples/flows/](samples/flows/README.md)，编排的完整语义见 [docs/flow-semantics.md](docs/flow-semantics.md)。

## 控制台

控制台是 daemon 自己托管的单页（`http://127.0.0.1:8787/`），不依赖 Node，也没有外部前端构建。

- **插件页**：已安装 / 可安装 / 待更新三个视图，列表给出运行状态、开机自启开关，以及配置 / 更新 / 日志 / 删除。
- **编排页**：定义列表给出流名称、版本、启用开关、校验状态、触发器、最新状态与耗时；「新建」把 `flow/2.0` 文档交给 v4 编辑器，「上传」先校验 JSON，通过后直接写入并刷新列表；点流名称打开同一个编辑器。运行列表按时间倒序，可起一条 run（按 `bindings` 选 provider）、暂停 / 继续 / 取消；运行详情走 run 级 SSE 并显示节点状态；「日志」打开 `flows.log` 的 tail，「清空」删掉已结束 run 的运行数据。截图见[编排](#编排flow)。
- **设置页**：按本次构建带上的 features 隐藏未编译的分组（`编排` 跟 `flow`，`桌面` 跟 `gui`）。

实时通道只有一条：每个标签页一条 `GET /api/v1/ws`（JSON 信封，`version` 递增），连上先拿 `services` / `flows` / `runs` 全量快照，之后每次列表变化推最新快照；`runs` 只含每个流最新一条和活跃 run 的摘要。它走独立预算（复用 `max_subscriptions`），不占 `max_streams`，所以下载和插件 UI 的流不会把控制台挤掉。WebSocket 不受同源策略约束，跨站 `Origin` 一律 403。

源码在 `src/assets/console/`：`index.html` 只是薄壳，各页面的 HTML / CSS / JS 按模块放在 `modules/base|plugins|catalog|flows|settings/`，拼装顺序写在 `console.manifest.json`。`node tools/assemble-console.mjs` 打印拼装后的可读整页；改完运行 `node tools/minify-static.mjs` 把压缩结果写进 `src/assets/static/`（`build.rs` 嵌入的是后者）；`node tools/check-console.mjs --self-test` 跑页面契约检查。

## 能力一览

| 能力 | 做什么 | 入口 |
| --- | --- | --- |
| 监督 | 启停、崩溃重启与退避、开机自启、daemon 重启后接管、依赖先启动 | `svc start/stop/enable/disable/status` |
| 编排 | `flow/2.0` 定义：节点图、`uses` 绑定、输入输出映射与触发器；校验 + 编译 Plan，每条 run 一条线程推进，journal 是恢复的权威 | `flow …`、`/api/v1/flows`、控制台编排页 |
| 包管理 | 签名 `.spk` 的安装、校验、导出、卸载；信任根管理；包内配置与 hooks | `plugin …`、`svc trust` |
| 控制面 | JSON HTTP API、内嵌网页控制台、MCP（Streamable HTTP + stdio）、命令行 | `http://127.0.0.1:8787`、`/mcp`、`mcp` |
| 插件 UI | `/plugin-ui/{id}/{token}/` 托管插件的静态页面，并把 SSE / WebSocket 桥到插件进程 | 控制台「打开」 |
| 静态站点 | 把一个本地目录只读地托管在 `/static/`；按扩展名给 MIME，带 ETag/304 | `svcd.conf` 的 `static_root` |
| 大对象 | `$blob` 引用：大参数/结果不进帧，上传、下载、断点续传 | `POST /api/v1/blobs` |
| 资源 | 内存预算（字节、百分比、自动）、CPU 预算（软闸 + 内核硬限）、部署档决定派生口径 | `svcd.conf`、`svc config tune` |

## 编排（flow）

编排是 daemon 的第二个执行线：一份 `flow/2.0` 文档描述节点图，daemon 按图调度、把步骤绑定到插件能力、把 run 的每一步写进 journal，崩溃后从 journal 恢复。run **不是**注册表里的服务——没有复合入口、没有 launcher、没有监督槽，它是一份可回放的执行记录。

![控制台「编排」页：流名称、版本、启用开关、校验状态、触发器、最新状态与耗时、更新时间，右侧是编辑 / 起 run / 历史 / 删除；顶部有搜索、日志、清空数据与新建](docs/images/orchestration-console.png)

点流名称或「编辑」打开 v4 编辑器：左边是节点面板（`task` / `value` / `region` / `subflow` / `recursion` / `human` / `wait` / `opaque`）与流、能力、MCP 工具搜索；中间是画布，拖节点、从右侧端口拉线、双击 `region` / `recursion` 进入 body；右边是选中节点的属性（节点 id、聚合、失败处理、扩展，递归还有模式、首轮状态、最大轮数、最大深度、总调用上限、初始值）。顶栏「校验」跑与 `flow validate` 同一套规则，「保存」写回定义，「表达式参考」给出 `$…` 算子表，导入 / 导出走 JSON。

![flow 编辑器：左边节点面板与搜索，中间是 aggregate 这条流的画布（io、sum、serial、loop、part、approve、pause、final），右边是 loop 节点的属性（递归、iterate、首轮状态 {n:0,sum:0}、最大轮数 200），顶栏校验 / 保存 / 表达式参考 / 导入 / 导出](docs/images/flow-editor.png)

### 定义与校验

- 定义放 `<data>/flows/<id>.json`（控制面写入时文件名就是 `<id>.json`），`ir` 必须是 `flow/2.0`。
- 顶层字段：`ir` / `id` / `version` / `meta` / `contract` / `interface` / `const` / `graph` / `extensions` / `requires` / `layout`。`layout` 只给编辑器，不参与语义。
- 节点 `kind`：`task`（`uses` 调一个能力）、`value`（只求值 `out`）、`region`（子图 / loop）、`subflow`、`recursion`、`human`、`wait`、`opaque`（编辑器保留的未知节点）。
- `task.uses` 形如 `<capability>@<major>`；`bindings`（`uses -> {provider}`）在 run 起点解析并写进 `run.bound`，飞行中不替换。
- 加载分三步：schema 校验 → 部署档检查（`contract.limits` / `contract.requirements` 超档位拒绝，嵌套节点数超 `max_nodes` 也拒绝）→ 编译 DAG（输出 Plan：`order` / `roots` / `hash`）。`flow validate` 与 `POST /api/v1/flows/validate` 只做这三步。

### 触发器

`interface.triggers` 只支持两种 `kind`：

```json
{"triggers": [
  {"id": "daily", "kind": "schedule", "cron": "0 2 * * *", "tz": "Asia/Shanghai"},
  {"id": "poll", "kind": "interval", "every_secs": 300}
]}
```

调度器在定义变更或每 30 秒重扫时武装；`flow.def.arm`（控制台开关）写 `<flows>/<id>.config.json` 的 `triggers_armed`，停用只影响触发器，手动起 run 不受影响。触发没有调用方，所以每条 `uses` 必须恰好有一个声明该能力且主版本匹配的 provider，否则跳过并记 `flows.log`；停机期间错过的不补跑。

### 命令行

```sh
flow validate <file> [--json]        # 本地校验 + 编译 Plan，不连 daemon
flow list                            # 列出 flows 目录的定义
flow show <id>                       # 定义与版本令牌
flow upsert <file> [--if-match T]    # 校验后原子替换（T 是 show 给的版本令牌）
flow delete <id>

flow runs [--flow ID] [--limit N]    # 最近的 run
flow run <id> [--binding uses=provider…] [--input JSON] [--params JSON] [--version V]
flow show-run <run>                  # run 记录：节点状态、preview、失败类别
flow cancel <run> [--reason TEXT]
flow pause <run>                     # 操作员暂停：在飞调用收尾，下一次派发前停
flow continue <run>                  # 继续（不重跑已完成节点；journal_limit 暂停会先 compact）
flow compact <run>                   # 压缩 journal_limit 暂停的 run 并继续
flow recover <run> <node> --action retry|fail|success [--output JSON] [--note TEXT]
flow logs [--lines N] [--level L]    # 读 flows.log
flow clear [--flow ID]               # 清掉已结束 run 的运行数据
```

人工节点走三条命令：`flow submit <run> <wait_id> --values JSON`（表单）、`flow approve <run> <wait_id>`（闸门）、`flow signal <run> <wait_id> [--payload JSON]`（信号）。同一批动作在控制面是 `flow.runs.*` 方法，在 MCP 是 `svcd.flow_*` 工具，见下文表格。

### 运行期

- **状态**：`queued` → `running` → `paused`（`pause_reason` 为 `gate` / `wait_input` / `wait` / `interrupted` / `manual` / `journal_limit`）/ `succeeded` / `failed` / `cancelled`。节点状态是 `started` / `succeeded` / `failed` / `skipped` / `pending` / `cancelled`；`partial` 只是「有被 `on_error: continue` 容忍的失败」这个记录标志，不是终态。
- **journal 是唯一权威**（[ADR-0055](docs/adr/0055-flow-journal-is-the-authority.md)）：每条 run 在 `<data>/run/flow/<run>/` 下写 append-only journal，起跑时冻结 `<run>.flow.json` 文档快照；恢复用快照，不用当前 `flows/` 里的同名文档。
- **恢复**：daemon 启动重放未结束的 run——`queued` 重新入队、`paused` 恢复等待、`running` 里未知的在飞调用写成 `paused(interrupted)` 等操作员用 `flow.runs.recover` 裁决。只恢复根 run：子 run 由父引擎打开并驱动。
- **子流**是独立 run：父 run 在 subflow 节点在飞时崩溃，会按确定性 child id reattach；父 run 已终态时仍在跑的子 run 收口为 `failed(parent_gone)`。语义见 [docs/flow-subflows.md](docs/flow-subflows.md)。
- **journal 上限**：`flow_journal_max_events` / `flow_journal_max_bytes` 到顶默认 `pause`（停在安全边界等 `flow compact`），也可以 `compact`（自动切段丢旧前缀）或 `fail`（终态失败、保留现场）。
- **输出保留**：`flow_output_inline_bytes` 之上的节点输入/输出写内容寻址 blob，事件与视图只留引用 + preview；`flow_retention_loop_items` / `flow_retention_step_output` 决定循环项与 run 终态之后哪些 blob 释放（释放写 `output.pruned` 审计事件）。
- **并发**：`flow_max_runs` 是根 run 数的硬顶（默认 4），子 run 不计入。
- **求值上限**：`flow_eval_max_ops` / `flow_eval_max_collection_items` / `flow_eval_max_reduce_bytes`，部署档按档位表夹取（不随内存预算等比缩小；它们是防跑飞的语义上限，不是内存预留）。

### 样例

[samples/flows/](samples/flows/README.md) 里两份可直接跑的定义，同时是集成测试的固定输入：

| 文件 | 覆盖 |
|---|---|
| `aggregate.flow.json` + `aggregate-part.flow.json` | 读一行一个数字的 1 MiB 文本并按行聚合；`file.read` 分块循环读、每块后 wait 1s；覆盖 task / value / region（并发与串行）/ recursion / subflow / human / wait，并演示循环读与暂停点的崩溃恢复 |
| `fib.flow.json` | `recursion`（`recurse` 模式）的尾递归状态 `{a,b,k}` 计算 `fib(n)` |

```sh
# 先放子流再放主 flow：控制面写入时会按当前目录里的定义校验 subflow 引用
cp samples/flows/aggregate-part.flow.json <data>/flows/aggregate-part.json
cp samples/flows/aggregate.flow.json      <data>/flows/aggregate.json
flow run aggregate --binding file.read@0=file --binding file.list@0=file --input '{"path":"numbers.txt"}'
```

## 插件

### 包与信任根

`.spk` 就是 ustar tar 加一份签名清单：`plugin bundle` 打包并签名，`plugin verify` 独立做结构校验，`plugin install` 校验通过后解包落盘。

```sh
plugin bundle <dir> --key key.pem -o demo.spk   # 打包 + 签名（--unsigned 打未签名包）
plugin verify demo.spk [--pubkey key.pub]       # 清单、签名状态、宿主平台匹配
plugin install demo.spk --strategy keep-old     # keep-old 保留旧树；默认 replace
plugin export demo --config-only --out conf     # 导出（--config-only 只导配置）
plugin uninstall demo [--purge]                 # 卸载；--purge 连数据一起删
svc trust list | add key.pub | remove <keyId>   # 信任根
```

安装包体积没有固定上限：真正的绑定是「安装开始时可用空间的 90%」（安装会留 10% 余量）；显式写 `max_package_bytes` 才是绝对策略上限。同一时刻只允许一个安装，第二个上传得到 409。

### 插件配置表单（可选 schema）

插件配置默认是原文编辑器。想要字段级表单，就在包里放一份 `config.schema.json`（或在 manifest 用 `configSchema` 指路），和配置模板一起签名：

```json
{
  "schema": 2,
  "title": "动态 DNS",
  "format": "toml",
  "definitions": {
    "Provider": {
      "type": "object",
      "fields": [
        {"key": "zone", "label": "根域名", "type": "string", "required": true},
        {"key": "token", "label": "Token", "type": "string", "secret": true}
      ]
    }
  },
  "fields": [
    {"key": "provider", "label": "服务商", "type": "array",
     "minItems": 1, "titleKey": "zone", "items": {"ref": "Provider"}}
  ]
}
```

控制台按 schema 递归渲染：标量出文本框 / 下拉框 / 复选框组 / 开关 / 多行框，`object` 成节，`array` 出卡片列表并支持增删。服务端校验必填、类型、范围、`minItems` 和只读字段，再跑插件的 `configCheck`。`format` 支持 `json`、`ini`、`yaml`、`toml`、`text`；遇到解释器不支持的嵌套或解析失败时自动切回原文编辑器并说明原因。`secret` 只是 UI 防误看，`GET /config/{id}` 仍是明文。没有 schema 的插件行为完全不变。

### 插件商店

初版商店就是一个普通插件：读发布表、只列本机 `platform` 能装的包，下载后经 `$blob` 与 `POST /api/v1/plugins` 交给宿主安装——签名与平台校验仍由 svcd 做。

- 源码：[plugins/store](https://github.com/webxxxxx/plugins/tree/main/plugins/store)（后端）+ [plugins/store-ui](https://github.com/webxxxxx/plugins/tree/main/plugins/store-ui)（界面）
- 插件列表：[docs/plugins.md](https://github.com/webxxxxx/plugins/blob/main/docs/plugins.md)——CI 生成，只列每个插件 / 平台的最新稳定版

```sh
plugin install store-ui-0.1.0-x86_64-pc-windows-msvc.spk   # 版本与三元组按最新的换
svc start store-ui
```

装好后在控制台点「打开」：按本机 platform 过滤、每页 50 条、已装版本低于目录版本时操作列显示「升级」。列表仍是一份 CI 生成的静态 Markdown，还没有远端目录服务与审核协议。

### 静态站点

把一个目录写进 `svcd.conf`，重启后以只读方式托管在 `/static/`：

```ini
# ~/.config/svcd/svcd.conf（路径相对 svcd.conf 所在目录）
static_root = ./public
```

```sh
curl http://127.0.0.1:8787/static/
curl http://127.0.0.1:8787/static/assets/app.js
```

`/static/` 与 `/static/<目录>/` 返回该目录的 `index.html`；无尾斜杠目录 308 到带斜杠形式。缺失文件严格 404，不做 SPA fallback；只接受 `GET` / `HEAD`，不列目录、不服务点文件。静态资源跟着 daemon 的认证走，且不计入 `max_streams`。

### 桌面客户端（`svc ui`）

`svc ui` 是桌面客户端，不是 daemon：主窗口直接加载网页控制台 `/`，在独立窗口里打开插件的 `/plugin-ui/` 页面，关窗 / 退出都不停止服务。桌面壳在可选 `gui` feature 里（wry + tao），默认与嵌入式构建不编译：

```sh
cargo build --release --features gui
svc ui                      # 网页控制台 + 托盘（必要时先启动 svcd）
svc ui --plugin meow        # 打开插件独立窗口；插件 stopped 时先启动
svc ui shortcut add meow    # 在该用户桌面创建启动这条插件窗口的快捷方式
svc ui shortcut list / remove / prune
```

- 一个用户一个客户端进程 + 一个托盘；再次运行只把 `show` / `open <id>` 转发给已有实例。
- 插件声明 `tray: {name, command, default?}` 后有自己的托盘图标，菜单项执行 `command`，双击执行 `default`。
- `close_action` 配置关窗行为：`tray` / `1` 只关窗口保留托盘，`hide` / `2` 关窗口并移除托盘项，`quit` / `3` 连进程一起结束。
- 快捷方式按需写到当前用户桌面，索引只清理自己创建的文件；`SVCD_UI_STATE_DIR` / `SVCD_UI_DESKTOP_DIR` 可覆盖目录（便携 / 测试用）。
- 运行依赖：Windows 用 WebView2，macOS 用 WKWebView，Linux 需 `libwebkit2gtk-4.1-0`。

## 接入 MCP 客户端

两种接法，看客户端支持什么：

```yaml
# Streamable HTTP：多个客户端共用一个 daemon。与 /api/v1 同一套准入：
# 回环监听免登录，只有对局域网开放（bind 非回环）时才要 Bearer 密码
transport: streamable-http
url: http://127.0.0.1:8787/mcp
headers:
  Authorization: Bearer <密码>   # 仅 bind 非回环时需要
```

```json
// stdio：一次一个客户端；`mcp` 是安装时硬链出来的入口，自己不拉起 svcd
{"mcpServers": {"svcd": {"command": "mcp"}}}
```

`tools/list` 三部分：每个插件的 `<id>.start`（只有被监督的进程才会停在「死」上）、插件按契约声明的能力（`<id>.<capability>`，带 `inputSchema` / `outputSchema`）、以及 svcd 自己的管理工具 **23 条 + 编排工具 24 条**（编排工具只在 `flow` 构建里出现）。表按名字稳定排序，任何调用方看到同一张表。

准入两条路，和调用方是不是管理员无关：HTTP `/mcp` 与 `/api/v1` 同一个准入，判据只有 `bind`；stdio 桥走控制通道端点，按方法分 User / Admin 档（[ADR-0038](docs/adr/0038-management-tools-are-the-control-surface.md)、[ADR-0043](docs/adr/0043-local-authority-is-not-split-by-endpoint.md)）——两个端点都对本地用户开放，所以本地都是全档，远程 HTTP 仍要 Bearer 密码。

### 管理工具（`svcd.*`）

每条工具就是一条控制方法，参数名和返回体原样透传，MCP 面只补 envelope。

| 工具 | 控制方法 | 档位 | 参数 |
| --- | --- | --- | --- |
| `svcd.services` | `svc.list` | User | — |
| `svcd.describe` | `svc.status` | User | `id`、`probe?`（顺带探一次状态动作） |
| `svcd.start` / `stop` / `restart` | `svc.start` / `stop` / `restart` | User | `id`（`stop` 先礼后兵） |
| `svcd.enable` / `disable` | `svc.enable` / `svc.disable` | Admin | `id` |
| `svcd.reload` | `svc.reload` | User | —（重读定义并对账） |
| `svcd.logs` | `svc.logs` | User | `id?`、`lines?` 0..=2000、`level?` |
| `svcd.logs_clear` | `svc.logs.clear` | Admin | `id?` |
| `svcd.install` | `plugin.install` | Admin | `path`、`strategy?` `replace`\|`keep-old`、`allowHooks?`、`root?` |
| `svcd.uninstall` | `plugin.uninstall` | Admin | `id`、`purge?`、`force?` |
| `svcd.where` | `plugin.where` | User | `id`（未知 id 是错误） |
| `svcd.config` | `plugin.config` | User | `id` |
| `svcd.config_write` | `plugin.config.write` | Admin | `id` + `text` \| `file` \| `reset` |
| `svcd.export` | `plugin.export` | Admin | `id`、`out`（绝对路径）、`configOnly?` |
| `svcd.verify` | `plugin.verify` | Admin | `path`、`pubkey?` |
| `svcd.bundle` | `plugin.bundle` | Admin | `dir`、`out`、`key?` 三个绝对路径，另有 `id?`、`version?`、`exec?`、`platform?`、`unsigned?` 等 |
| `svcd.compat` | `svcd.compat` | User | —（宿主平台 + 接受的 schema） |
| `svcd.auth_status` / `auth_password` | `auth.status` / `auth.passwd` | User / Admin | `password`（空串 = 清密码并停监听） |
| `svcd.restart_daemon` | `svcd.restart` | Admin | —（user mode 真的重启） |
| `svcd.shutdown` | `svcd.shutdown` | Admin | —（连它监督的服务一起停） |

### 编排工具（`svcd.flow_*`）

| 组 | 工具 → 方法 | 档位 | 参数 |
| --- | --- | --- | --- |
| 定义 | `svcd.flow_defs` → `flow.defs`；`svcd.flow_def` → `flow.def` | User | 省略 / `id`（原始文档 + revision） |
| 定义 | `svcd.flow_def_put` → `flow.def.put` | Admin | `id`、`definition`、`revision?`（乐观并发令牌） |
| 定义 | `svcd.flow_def_delete` → `flow.def.delete`；`svcd.flow_def_validate` → `flow.def.validate` | Admin / User | `id` / `definition`（只校验不落盘） |
| 定义 | `svcd.flow_def_arm` → `flow.def.arm` | Admin | `id`、`armed`（写 `<id>.config.json`） |
| 目标 | `svcd.flow_targets` → `flow.targets` | User | `service?`（可被 `uses` 命中的能力与 schema） |
| 日志 | `svcd.flow_logs` / `flow_logs_clear` → `flow.logs` / `flow.logs.clear` | User / Admin | `lines?`、`level?` |
| 起跑 | `svcd.flow_runs_start` → `flow.runs.start` | User | `flow`、`bindings`、`version?`、`input?`、`params?`、`trigger?` |
| 读 | `svcd.flow_runs_list` → `flow.runs.list`；`svcd.flow_run` → `flow.runs.get`；`svcd.flow_run_input` → `flow.runs.input` | User | `flow?`、`limit?` / `id` |
| 人工 | `svcd.flow_run_submit` / `flow_run_approve` / `flow_run_signal` → `flow.runs.submit` / `approve` / `signal` | User | `id`、`wait_id`、`values` / `payload?` |
| 裁决 | `svcd.flow_run_recover` / `flow_run_retry` → `flow.runs.recover` / `retry` | User | `id`、`node`、`action` `retry`\|`fail`\|`success`、`output?` |
| 控制 | `svcd.flow_run_cancel` → `flow.runs.cancel`；`svcd.flow_pause` / `flow_continue` / `flow_compact` → `flow.runs.pause` / `continue` / `compact` | User | `id`、`reason?` |
| 清理 | `svcd.flow_run_delete` → `flow.runs.delete`；`svcd.flow_runs_clear` → `flow.runs.clear` | Admin | `id` / `flow?`（只删已结束的 run） |

几点行为：

- **返回体不另造字段**：`svcd.services` 就是 `svc.list` 的 `{services:[…]}`，`svcd.describe` 就是 `svc.status` 的 `{summary,details}`，只是序列化成 `content[0].text`。
- **失败是工具执行失败**（`isError: true` + 文本），失败时带 `_meta["io.svcd/call"]`，能对应上 `svcd.log` 里的那一行；`svcd.verify` 的失败体与 `plugin verify --json` 同形。
- **档位不够**时得到点名 `tool.tier` 的 PermissionDenied 工具错误，桥不退出——同一个会话里还能用它调得动的工具。
- **`svc` 与 `svcd` 是保留 id**：插件不能叫这两个名字；`flow` 构建里 `file` / `script` / `url` 也是保留 id。
## 资源与预算

每次启动，daemon 读本机（可用内存、cgroup v2 额度、CPU 数）算出一份**内存预算**，再按部署档把它分给各键：

- **`profile`（部署档）** 决定**预算上限**与**派生口径**，默认由预算推导：`<256 MiB` → `edge`，`<2 GiB` → `pc`，否则 `server`。
  - `edge`：预算被编译期 `MEM_LEVEL` 封顶（128 MiB / 512 MiB / 8 GiB），派生走三列形状表（`tiny` / `interactive` / `streaming`）。
  - `pc` / `server`：预算上限是运行时事实「可用内存 − 保留」（pc 留 25%、server 留 50%），派生走**容量模式**：目标函数是「固定预算下并发最大」，每连接预留压在 80 KiB 地板上，`workload` 只剩两种模式（`interactive` / `streaming`），`tiny` 按 `interactive` 派生并在启动报告记一条 `workload-mode` 覆盖说明。
- **连接数**不是份额，而是不变量剩下的余量：`per = max(body + stream_buffer, 80 KiB)`，`per_slot = per + stream_buffer + 128 B`，连接数 = `(预算 − 其余各项) / per_slot`，上限 4096。容量模式下 `max_complete_body = 80 KiB − stream_buffer`（`interactive` 72 KiB / `streaming` 64 KiB），body 压得更小不会多出连接，只会缩小功能上限。
- **CPU 预算**是活策略：`cpu_budget_percent > 0` 时装内核硬限（Linux `cpu.max`、Windows Job Object CPU rate），并始终在自身实测用量超目标时拒绝**新**连接；在飞请求跑完。

```ini
# svcd.conf
mem_budget_bytes = 536870912        # 512 MiB；或
mem_budget_percent = 90             # 可用内存的 90%
profile = auto                      # edge / pc / server；留空按预算推导
workload = interactive              # edge 上是形状，pc/server 上是模式
cpu_budget_percent = 90             # 软闸 + 内核硬限
```

预算决定一切：`svc config tune` 打印派生结果（连接数、流数、订阅数、阻塞线程、单体上限），`svc status --resources` 看上一次启动实际生效的值与所有覆盖说明。不变量 `worst_case ≤ 预算` 不满足时按「缩单体 → 缩并发（下限 8）→ 拒绝启动」处理，每一步都产生覆盖说明。

## 配置项

`svcd.conf` 的每个 live 键都在下表里。默认值写的是**派生规则**：预算是每次启动按本机算出来的，表里给的是参照预算下的期望值（`edge` 的三列是 tiny 128 MiB / interactive 512 MiB / streaming 2 GiB；`pc` / `server` 的容量模式给单列）。显式写的值只在允许范围内原样生效，越界会回落到当前形状/模式的期望值并在日志里记一条 `override:`。

改完都要重启 daemon（`svcd restart` 两种安装模式都管用）；例外是 `auth_passwd`，用 `svc lan passwd <password>` 写它并立即生效。

### 资源与形状

| 键 | 默认 | 干什么 |
| --- | --- | --- |
| `mem_budget_bytes` | auto（可用内存 25%，再受档位上限约束） | 本进程可规划的峰值内存。写数字则按原样（只被档位上限压低）。 |
| `mem_budget_percent` | 未设（与 `mem_budget_bytes` 二选一） | 用可用内存的百分比表达同一件事，1..100，每次启动重新解析。 |
| `profile` | auto（<256 MiB edge、<2 GiB pc、否则 server） | 部署档：决定预算上限（edge 用 `MEM_LEVEL`，pc/server 用「可用内存 − 保留」）与派生口径（三列形状表 / 容量模式），也夹取 `flow_*` 上限。 |
| `workload` | edge 由预算派生；pc/server 默认 `interactive` | `edge` 上是形状（tiny / interactive / streaming）；pc/server 上是模式（interactive / streaming），只换每连接预留、流缓冲、idle 超时与线程池。 |
| `cpu_budget_percent` | 0（不设限） | 本进程可用的 CPU 份额，0..100；>0 时装平台硬限并在超限时拒绝新连接。 |
| `request_stack_bytes` | 128/192/256 KiB（形状表） | 每个请求线程的栈。不随预算变。 |
| `io_stack_bytes` | 64/96/128 KiB（形状表） | 每个 IO 线程的栈。 |
| `blocking_threads` | edge 4/8/16；pc/server 按核数；2..32 | 阻塞池线程数（安装、上传、下载、API 等慢路由）。 |
| `host_blocking_threads` | 2（tiny 1），1..8 | daemon 自己的阻塞池 worker 数：日志 tail、配置读写、verify / bundle / export 等纯 I/O。 |
| `watchdog` | tiny 关闭，其余开启 | 事件循环心跳采样线程：每 200 ms 看一次，1 s 没心跳记 warn、5 s 记 error 并写明卡在哪个阶段。 |
| `blocking_queue` | 由连接数解算（min(连接数, 4096)），1..4096 | 阻塞池可排队的作业数；满了回 503 busy + Retry-After。 |
| `max_body_bytes` | 预算 1/16、1/8、1/4（64 MiB..1 GiB） | 请求体在内存里的上限；更大的完整请求体走落盘。 |
| `max_json_body_bytes` | 预算 1/2048（4 KiB..64 MiB） | JSON 请求体的上限，超出回 413。分片清单（blob / file 的 `complete`）也走它。 |
| `max_complete_body_bytes` | edge 64 KiB / 1 MiB / 2 MiB；pc/server 73728 / 65536 | 每个连接常驻的请求体上界，是容量公式里的一项。 |
| `max_header_bytes` | 8 / 16 / 64 KiB | 请求头上限，超出回 431。 |
| `max_streams` | 由连接数解算，1..4096 | 长连接与传输流的上限：SSE、WS、raw WS、MCP SSE、上传 / 下载、导入导出；一次性静态资源不计。 |
| `stream_buffer_bytes` | edge 8 / 32 / 128 KiB；pc/server 8 / 16 KiB | 单个处理器的输出缓冲高水位；慢读者到点就停止输入而不是继续涨内存。 |
| `max_connections` | 由预算解算（下限 8，上限 4096） | 同时准入的连接数。显式值会被不变量再压一次。 |
| `max_connections_per_ip` | 默认等于连接数，1..4096 | 单个来源 IP 的连接上限。 |
| `max_subscriptions` | 64 / 128 / 256 | 整个 daemon 的订阅数上限（每个订阅只花一个游标）。 |
| `max_subscribers_per_plugin` | 16 / 32 / 64 | 单个插件的订阅者上限。 |
| `pending_queue` | 预算/4 MiB，8..4096 | 服务器循环到监督循环之间排队的管理请求数。 |
| `progress_queue` | 预算/8 MiB，4..1024 | reactor 到单个 MCP 流之间排队的进度事件数。 |
| `max_package_bytes` | 未设 = 安装时可用空间的 90% | 显式值才是安装包的绝对策略上限。 |
| `probe_available_memory` / `probe_cgroup_remaining` / `probe_cpus` / `probe_install_free_disk` / `probe_temp_free_disk` | 未设（读操作系统） | 声明对应探测值并跳过 OS 读取；`0` 表示未知且不回退探测。 |

### 网络

| 键 | 默认 | 干什么 |
| --- | --- | --- |
| `bind` | 127.0.0.1:8787 | HTTP 监听地址。绑定非回环地址时必须有 `auth_passwd`，否则回退到回环。 |
| `http_idle_timeout_secs` | edge 30/60/120；pc/server 60/120 | 空闲连接的超时。 |
| `transfer_timeout_secs` | 120 秒 | 单次传输（上传/下载/导入导出）的超时。 |
| `control_timeout_secs` | 30 秒，1..300 | 一条管理路由等控制通道回包的时限，超时回 504。 |
| `default_timeout` / `max_timeout` | 30000 / 300000 毫秒 | 一次能力调用的默认预算与硬上限。 |
| `ws_max_message_bytes` | 1 MiB | 单条 WebSocket 消息的上限，超出以 1009 关闭。 |
| `ws_inflight_bytes` / `ws_inflight_requests` | 预算/64、预算/32 MiB | 所有插件未确认的 raw 字节总量 / 帧数。 |
| `ws_buffer_shrink_bytes` | 64 KiB | WebSocket 缓冲区回缩阈值。 |
| `ws_raw_enabled` / `ws_raw_max_bytes` / `ws_raw_queue` | on / 1 MiB / 预算/16 MiB | 协议 3 的 raw 通道开关、单帧上限、单插件 stdin 排队帧数。 |
| `mcp_streaming` | off | 同时接受 JSON 与 SSE 的 MCP 客户端是否走流；off 时给一条 JSON（省一个流槽与一次 reactor 跳转）。 |

### 日志与生命周期

| 键 | 默认 | 干什么 |
| --- | --- | --- |
| `log_max_bytes` / `log_rotations` | 64 KiB / 3 | 单文件轮转阈值与保留份数。 |
| `log_to_file` / `log_level` / `log` | on / info / on | 是否写文件、最低级别、总开关（off 时既不写文件也不写 stderr）。 |
| `temp_retention_secs` / `temp_cleanup_interval_secs` | 7200 / 300 秒 | `data/temp` 下临时文件的保留时长与清理线程间隔（0 关闭）。 |
| `stats_interval_secs` | 300 秒（0 = 关闭） | 调用统计的落盘周期，每周期给每个服务写一行 `stats.log`；读取用 `svc stats` 或 `svc logs stats --follow`。 |
| `rescan_interval_ms` | 5000 毫秒（0 = 不周期重扫） | 监督循环比对定义根（`services.d` 与 `<data>/flows`）指纹并收敛的周期；`svc reload` 仍可手动触发。 |

### 编排（flow）

| 键 | 默认 | 干什么 |
| --- | --- | --- |
| `flow_max_runs` | 4（1..64） | 并发**根** run 数的硬顶；子 run 不计入。 |
| `flow_journal_fsync` | tick | 强制 journal 事件的落盘时机：`tick` 同一 tick 一次 commit，`event` 每条立即 fsync。 |
| `flow_journal_max_events` / `flow_journal_max_bytes` | 50000 / 64 MiB（0 = 不限） | 单 run 保留段的事件与字节上限，先到先触发。 |
| `flow_journal_on_exceed` | pause | 超限动作：`pause`（等 `flow compact`）/ `compact` / `fail`（终态失败并保留现场）。 |
| `flow_journal_max_event_bytes` | 64 KiB | 单条 journal 事件的序列化字节上限；大输出走 blob，一般不必调高。 |
| `flow_output_inline_bytes` | 8192（0..1 MiB） | 节点输入与节点 / run 输出的内联上限，超过写内容寻址 blob；档位会夹取（edge 4 KiB / pc 16 KiB / server 64 KiB）。 |
| `flow_retention` / `flow_retention_loop_items` / `flow_retention_step_output` | on / failed / keep | 输出保留与 prune：循环项与 run 终态之后释放哪些 blob。 |
| `flow_eval_max_ops` / `flow_eval_max_collection_items` / `flow_eval_max_reduce_bytes` | 100000 / 1000 / 1 MiB | 一次表达式求值的步数、集合项数、`$reduce` 累加值字节上限；由档位表取，不随内存预算等比缩小。 |

### 安全

| 键 | 默认 | 干什么 |
| --- | --- | --- |
| `file_roots` | 调用方数据目录 + `<data>/temp` + 本项 | 内置 file 能力的附加根目录（逗号 / 分号分隔的绝对路径）。 |
| `script_allow` | 空 | 内置 script 能力允许执行的程序白名单。 |
| `allow_insecure_install` | false | 允许安装未签名 `.spk`（只放松验签这一步）。 |
| `auth_passwd` | 未设 | LAN 访问的口令，用 `svc lan passwd` 写。 |

## 性能

数据来自 [docs/perf/](docs/perf/)，只认 100% 成功。这里各留**两个口径里指标最好的那一组**——旧口径是 `workload` 形状表，新口径是 `profile` 容量模式：

| 口径 | 固定 512 MiB 预算下的最大连接 | 最大流 | 峰值 RSS | 每连接预留 |
| --- | ---: | ---: | ---: | ---: |
| 旧：`workload` 形状表（2026-11） | 421 | 421 | 10.0 MiB | 1.07 MiB（body 1 MiB + stream 32 KiB） |
| 新：`profile` 容量模式（2026-12） | **4094** | **4094** | 18.2 MiB | 88 KiB（body 72 KiB + stream 8 KiB） |

同一台机器（i7-1260P / 16 GB）、同一份 512 MiB 预算、同一个脚本（[http_concurrency.mjs](tools/perf/http_concurrency.mjs)）：新口径在 512 MiB 就把连接推到 4096 天花板，约 9.7 倍；再往上加预算只增加每连接预留的余量，不再增加并发。4096 档新请求的 p99 是 15 ms（421 档约 1 ms），瓶颈从内存变成 server loop 的调度。旧口径在 2 GiB 预算能到 797（`streaming`），只作历史参考。原始数据：[HTTP 并发基线](docs/perf/2026-12-11-http-concurrency-baseline.md) §5。

吞吐与插件规模（五面同时压 + 只开 WebSocket 两种场景，旧口径下测得；容量模式改变的是并发名额，不是单请求成本）：

| 场景 | 最好成绩 |
| --- | --- |
| 50 MB 预算 / 40 插件 / 五面混合 | **1425 ops/s**，p50 / p99 = 15.4 / 36.9 ms，daemon RSS 7.4 MB |
| 40 插件 / 每插件 12 并发（50 MB） | 1305 ops/s，480 个客户端全部成功 |
| 只开 WebSocket，每插件 1 条常驻连接（50 MB） | **405 / 405** 插件成功，daemon RSS 34.3 MB |

口径提醒：压测客户端是 Python 线程（一个 GIL），高并发点的 p50 / p99 含客户端排队；daemon 自己单次服务时间在 1.4 ms p50。插件数最终由插件运行时决定，不是 daemon——这台 5.8 GiB 的机器上 1400 个 bash 插件已吃掉 4.7 GB 整树内存。

## 体积

体积直接决定能不能装进 16 / 32 MB rootfs 的路由器，所以 CI 有门禁：嵌入式 **≤ 2,455,560 B**（以 aarch64 musl http-only 实测为锚），桌面归档 **≤ 30,000,000 B**，超出 fail，基线 +2% 只 warning。当前基线见 [ci/size-baseline.json](ci/size-baseline.json)：

| 构建 | 目标 | 体积（stripped） |
| --- | --- | ---: |
| 全功能（默认 features） | `x86_64-unknown-linux-musl` | 1,364,944 B ≈ 1.3 MiB |
| 全功能 + 桌面壳（`--features gui`） | `x86_64-pc-windows-msvc` | 4,327,424 B ≈ 4.1 MiB |

`--no-default-features` 的 lean 构建更小：没有 HTTP 面（控制台、插件 UI、MCP HTTP），也没有编排，只留 CLI + 监督 + 契约线；要远程管理就装全功能版。

`svcd version` 把构建带上的特性打在版本行里（如 `svcd 0.1.92 (x86_64-unknown-linux-musl, protocol 3, features flow,http)`；lean 构建是 `features none`），`GET /api/v1/version` 以 `features` 数组返回同一份列表，控制台按它隐藏未编译特性的分组。

## 架构

分层总图与一次调用的完整路径在 [docs/architecture.md](docs/architecture.md)，这里只给骨架。

| 层 | 写什么 | 不知道什么（更重要） |
| --- | --- | --- |
| L0 平台 | `platform/`：路径、配置、日志、探测与内存预算、进程 / socket / 文件 / 时钟 | 「服务」这个词 |
| L1 线格式 | `wire/`：HTTP / WS / SSE / MCP 的字节层，契约帧编解码 | 这条消息是什么意思 |
| L2 内核 | `kernel/`：服务契约、能力、一次调用、失败类别、预算 | 进程、socket、HTTP、文件 |
| L3 领域 | `manage/` `supervise/` `flow/`：包、监督、编排 | HTTP 头、JSON 字节 |
| L4 服务器 | `server/`：连接、握手、鉴权、流式 | 插件是什么 |
| L5 对外面 | `face/` `cli/`：HTTP 面、插件 UI、命令行、桌面壳 | 不拥有连接、不持有资源（桌面例外） |

依赖方向只能自上而下（`dep-lint` 检查），任何向上的边都是违规。

三条只在本仓内部成立的线（没有外部标准可比）：

| 线路 | 形状 | 约束 |
| --- | --- | --- |
| 控制线 | unix socket / 命名管道上的 JSON 行 | 方法集固定：`svcd.*` / `registry.*` / `svc.*` / `plugin.*` / `tools.*` / `flow.*` |
| 契约线 | 子进程 stdio 上的 NDJSON JSON-RPC 子集 | 没有握手、没有批处理；单帧上限 1 MiB |
| 原始通道 | 二进制 WebSocket，帧内 `u32 len + u32 stream_id + payload` | 只给自家插件；订阅队列与在途预算都有上限 |

连接是 **wait set 条目**，不是线程：监督循环与 server loop 两条线程跑所有连接，Windows 从 2026-11-22 起跑与 Unix 同一个 poll loop（[ADR-0027](docs/adr/0027-windows-runs-the-same-poll-loop.md)），所以两端同预算派生同一组名额。平台差异只剩系统集成：Windows 用 SCM 与命名管道，Linux 用 systemd 与 unix socket，macOS 用 launchd。

## 协议一致性

没有依赖三方库，协议栈也是（没有 hyper / tokio / tungstenite），每条线都要和标准逐项对。下表来自 [#106 的协议一致性审计](https://github.com/webxxxxx/plugin-manager/issues/106#issuecomment-7055759922)，图例：✅ 有 raw socket / 独立客户端的线格式测试；🟡 已实现但只有仓内测试或实现偏宽松；❌ 未实现或不符合规范；— 明确不在范围。

| 面 | 项 | 状态 | 证据 / 说明 |
| --- | --- | --- | --- |
| HTTP | keep-alive、HEAD、chunked、`Expect: 100-continue` | ✅ | `tests/http/protocol.rs` |
| HTTP | 重复 / 冲突 Content-Length、TE+CL | ✅ | `model.rs::framing` 单测 |
| HTTP | 413 / 431 | ✅ | `oversized_upload_is_rejected_before_the_body`、`--compat` 两条向量 |
| HTTP | Range / If-Range / ETag / 304 / 412 / 416 | ✅ | `blob_download_supports_range_etag_and_conditionals` |
| HTTP | 请求行与 header 解析 | 🟡 | 自写解析器偏宽松：无冒号行忽略、字段名不校验、版本可缺省 |
| HTTP | 多段 Range | 🟡 | 按整段 200 返回，不生成 `multipart/byteranges` |
| HTTP | 414 / pipelining | ❌ | 没有单独 URI 上限；一次一个请求 |
| HTTP | HTTP/1.0 / HTTP/2 / TLS | 🟡 / — | 1.0 有分支无用例；h2 与 TLS 不在范围（前置代理做 TLS） |
| WS | 握手、文本 JSON-RPC / 二进制 raw、分片与控制帧、Origin 403 | ✅ | `src/wire/ws/accept.rs` + `plugin_ui_*` |
| WS | Autobahn | 🟡 | 二进制子集 63 OK / 19 FAILED（全是文本用例）/ 3 INFORMATIONAL，文本全量待补 |
| WS | 子协议 / 压缩 | — | 不协商 |
| SSE | `event` / `id` / `data` + chunked、Last-Event-ID 回放、心跳 | ✅ | `src/wire/sse.rs`；ring 256 条 / 2 MiB，溢出发 `event: reset` |
| SSE | retry、多行 `data` | 🟡 | 不发 retry；payload 是压缩 JSON 不会换行，编码器不拆分 |
| MCP | modern 2026-07-28：discover / list / call、头体镜像、进度与 SSE 流式回复 | ✅ | `tests/mcp.rs`；官方 SDK 实测协商到 `2026-07-28` |
| MCP | 多版本协商 | 🟡 | 只实现 2026-07-28 |

## 路线图

架构文档把系统对服务的四件事定为 manage / supervise / flow / cluster；今天**前三件是跑通的**（[docs/architecture.md](docs/architecture.md)），cluster 仍是方向。下面这些是方向，不是承诺。

| 方向 | 状态 | 要做成什么 | 现在的地基 |
| --- | --- | --- | --- |
| **集群** cluster | 方向，无票 | 决定服务在哪台机器上跑；对编排透明——编排只认契约，不知道背后是本机还是远程 | 契约的 `ImplRef` 只差一个远程 adapter；远程节点的注册、健康、调度、跨机调用都还没有 |
| **AI agent** | 方向，无票 | ① 运维 agent：查状态、启停、读日志、定位失败、按预算调整；② 按需求生成插件——产出 manifest + payload，签好名再走安装 | ① 的地基已经在了：`/mcp` 暴露管理工具与编排工具，接一个 agent 就能用；② 的地基是 `plugin verify` + `plugin bundle` + 安装校验链 |
| **插件商城** | 网页侧初版已开源（[store](https://github.com/webxxxxx/plugins/tree/main/plugins/store) + [store-ui](https://github.com/webxxxxx/plugins/tree/main/plugins/store-ui)） | 按 `platform` 三元组过滤、签名分发、更新与审核；桌面 / 网页都能逛 | `.spk` 签名 + `svc trust` + `plugin verify` / `export` / `bundle` + 全三元组平台校验；初版商店已跑通「列表 → 下载 → 安装」，还缺远端目录服务、审核与更新协议 |
| **OpenWrt ipk → spk** | 方向，无票 | 把 OpenWrt 的 opkg/apk 包转成 `.spk`：`depends` → `dependencies`、init 脚本 → `lifecycle`、架构 → `platform` 三元组 | `.spk` 就是 ustar tar + manifest，`plugin verify` 已能独立做结构校验 |

这些方向都不在核心层规格里（[core-selection-spec.md](docs/core-selection-spec.md) 把商城、ipk2spk、AI 建插件流水线列为 out of scope），所以没有时间表；要动哪个，先拆票。

## 插件模板与共建

想写插件，从模板仓库开始：[webxxxxx/plugins](https://github.com/webxxxxx/plugins)。

- **四种语言模板**：Rust / C / POSIX sh / PowerShell，每种都带一个协议壳 SDK（协议循环、并发、取消、MCP 返回形状、文件收发），作者只写核心逻辑；
- **浏览器侧 toolkit**：`sdk/web/` 是 ESM、无构建步骤，提供 invoke / SSE / WS / 上传下载，直接配合 `/plugin-ui/{id}/{token}/` 用；
- **一个工具链**：`plugin-tools`（单个 Rust 二进制，不需要 Node / Python）管 `template` / `build` / `dev` / `devkey` / `sync` / `check`，打包仍调宿主的 `plugin bundle`；
- **四份样例**：`samples/hello-{rust,c,shell,powershell}` 是同一套「五能力 + 配置 + 通知 + UI」的四种写法；
- **给 AI 的手册**：`skills/` 描述插件开发的语言、toolkit 与边界；
- **自带 CI**：每个插件带上自己的 `build.yml`，平台列表从 `.plugin.json` 读，构建后跑 `plugin verify` 再上传 `.spk`。

```sh
cd tools/cli && cargo build --release        # 一次性；产物 plugin-tools 放进 PATH
plugin-tools template wireguard              # 选语言（1-4）与平台（1-7）
cd plugins/wireguard && plugin-tools build   # 构建 + 打包；不带 --key 就是未签名包
```

模板是唯一真源，样例由模板生成；`plugin-tools check <file.spk>` 走的就是 `plugin verify`。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/architecture.md](docs/architecture.md) | 分层总图、监督状态机、契约与一次调用的路径 |
| [docs/flow-semantics.md](docs/flow-semantics.md) | `flow/2.0` 的运行语义：journal 权威、run 状态、暂停 / 恢复、触发器与控制方法 |
| [docs/flow-subflows.md](docs/flow-subflows.md) | 子流的父子关系与失败 / 取消语义 |
| [docs/testing.md](docs/testing.md) | 测试分层、内存预算矩阵与 WSL 真跑方式 |
| [docs/user-mode.md](docs/user-mode.md) | 用户模式安装、目录与安全边界 |
| [docs/perf/](docs/perf/) | 全部性能矩阵与复现命令 |
| [docs/adr/](docs/adr/) | 架构决策记录（含 [ADR-0066](docs/adr/0066-capacity-mode-for-pc-and-server.md) 容量模式） |
| [samples/flows/](samples/flows/README.md) | 两份可跑的 `flow/2.0` 样例与崩溃恢复测试口径 |
| [webxxxxx/plugins](https://github.com/webxxxxx/plugins) | 插件模板、四语言 SDK、`plugin-tools`、四份样例 |

## 测试

```sh
node tools/check.mjs quick           # 编译门
node tools/check.mjs lint            # clippy -D warnings
node tools/check.mjs size            # 单文件行数预算
cargo test --bins                    # 单元与契约测试
cargo test --test http               # HTTP / WS / SSE / MCP 面
cargo test --test cli                # 命令行
node tools/check.mjs linux           # 在 WSL 里真跑 Linux 测试（Windows 主机）
python3 tools/spk_smoke.py --binary target/debug/svcd   # 安装真实 .spk 并跑六组检查
```

## License

[LICENSE](LICENSE)
