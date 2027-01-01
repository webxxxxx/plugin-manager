# svcd

**单机服务运行时**：把一份定义或一个签名的 `.spk` 包变成服务，让它在后台活着、崩溃能重启、能被调用，并把这些服务通过命令行、网页和 MCP 暴露出来。

- 一个二进制，五个入口：`svcd`（守护进程）· `svc`（服务管理）· `plugin`（包管理）· `flow`（编排）· `mcp`（stdio 桥）
- Linux / macOS / Windows；非 root 进程自动进入 **user mode**，所有状态落在自己的目录
- 核心资产是**服务契约**：只要实现契约就是服务，载体（进程 / 内置 / 未来的复合、远程）由装配点注册
- 内存有**不变式**：`worst_case ≤ 预算`，连接数、流数、订阅数都由预算反推
- 两条执行线共用同一个准入与预算：**插件**（外部进程）与**编排**（`flow/2.0` 定义）

![svcd 控制台：已安装 / 可安装 / 待更新三个视图，插件列表与运行状态、开机自启开关，以及配置 / 更新 / 日志 / 删除图标操作](docs/images/console.png)

## 编译

需要 stable Rust（edition 2021）。仓库不依赖第三方 HTTP / 异步运行时，编译很快。

```sh
cargo build --release      # 默认 features = http + flow
target/release/svcd version
```

`--features gui` 加桌面壳，`--no-default-features` 出 lean 版（只留 CLI + 监督 + 契约线），`--features http` 只带 HTTP 面；`node tools/check.mjs features` 一次编译四种组合。

改完代码先跑本地守卫：

```sh
node tools/check.mjs quick    # cargo check
node tools/check.mjs lint     # clippy -D warnings
node tools/check.mjs size     # 单文件行数预算
node tools/check.mjs linux    # 在 WSL 里真跑 Linux 测试（Windows 主机）
```

## 安装

```sh
sudo ./svcd --install           # root / Administrator：装成系统服务并开机自启
./svcd --install                # 非 root：自动进入 user mode，只服务当前用户
./svcd --install --no-service   # 只装文件，不注册服务
```

`--install` 装二进制、建 `svc` / `plugin` / `flow` / `mcp` 四个别名、写 `svcd.conf` 与目录树、把发布公钥写进 `<config>/trust.d/`。系统安装默认前缀是 `%ProgramFiles%\svcd` / `/usr/sbin`，`--prefix` 可改；user mode 装到 `<data>/bin`。

```sh
svcd start && svcd status
svcd restart
svcd shutdown                   # 连它监督的服务一起停
```

> 手工替换二进制时，`svc` / `plugin` / `flow` / `mcp` 是安装时建的硬链接或副本，**要重跑 `svcd --install` 或一起替换**。

## 启动并自检

```sh
svcd run --foreground           # 前台跑，日志直接打终端
curl http://127.0.0.1:8787/api/v1/version
```

默认只监听 `127.0.0.1:8787`，浏览器打开就是控制台。要对局域网开放：改 `bind`，再 `svc lan passwd <密码>`；没设密码时 daemon 会退回回环地址。资源派生是每次启动现算的：

```sh
svc config tune                 # 这台机器建议的配置（每个键后面跟派生说明）
svc status --resources          # 上次启动实际生效的值与所有覆盖说明
```

## 装第一个插件

`svcd --install` 已写入商店发布公钥；自己签的包先加自己的公钥：

```sh
svc trust add my-key.pub
plugin install demo-1.0.0.spk   # 校验签名与结构 → 解包落盘
svc start demo
svc list                        # [auto] 表示开机自启
```

控制台点「打开」会现签一个 1 小时有效的 UI token（`/plugin-ui/demo/<token>/`）。要装未签名包（插件或 core），先在配置里打开 `allow_insecure_install = true` 再重启——它只放松验签，结构校验不放松。

## 跑第一条 flow

`flow/2.0` 定义是普通 JSON，放 `<data>/flows/<id>.json`，或用 `flow upsert` 写进去。最小的例子（把输入翻倍，不调用外部服务）：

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
flow validate double.flow.json   # 本地校验 + 编译 Plan，不连 daemon
flow upsert double.flow.json     # 校验后原子写入，返回版本令牌
flow run double --input '{"n":21}'
flow runs                        # 最近 run 的状态
flow show-run <run-id>           # 节点状态、preview、失败类别
```

实测 `show-run` 里是 `"status": "succeeded"`、`"preview": "42"`。更多样例在 [samples/flows/](samples/flows/README.md)，完整语义见 [docs/flow-semantics.md](docs/flow-semantics.md)；编辑器只读拖入契约（`GET /api/v1/editor/descriptors`）与共享表单 schema 夹具见 [docs/editor-descriptor-contract.md](docs/editor-descriptor-contract.md)；run 的起跑快照、同步校验错误、wait_id 幂等、固定 bindings、暂停/继续/取消与共享事件夹具见 [docs/run-contract.md](docs/run-contract.md)。

## 控制台

控制台是 daemon 自己托管的单页（`http://127.0.0.1:8787/`），不依赖 Node，也没有外部前端构建。

- **插件页**：已安装 / 可安装 / 待更新三个视图，列表给出运行状态、开机自启开关与配置 / 更新 / 日志 / 删除。
- **编排页**：流列表（版本、启用开关、校验、触发器、最新状态）、新建 / 上传、编辑、起 run、历史、清空数据；运行详情走 run 级 SSE。截图见[编排](#编排flow)。
- **设置页**：按本次构建带上的 features 隐藏未编译的分组。

每个标签页只有一条实时通道 `GET /api/v1/ws`（JSON 信封，连上先拿全量快照，之后推变化），走独立预算（复用 `max_subscriptions`），不占 `max_streams`；跨站 `Origin` 一律 403。源码在 `src/assets/console/`，`node tools/minify-static.mjs` 生成嵌入的静态资源。

## 能力一览

| 能力 | 做什么 | 入口 |
| --- | --- | --- |
| 监督 | 启停、崩溃重启与退避、开机自启、daemon 重启后接管、依赖先启动 | `svc start/stop/enable/disable/status` |
| 编排 | `flow/2.0` 定义：节点图、`uses` 绑定、映射与触发器；校验 + 编译 Plan，每条 run 一条线程推进，journal 是恢复的权威 | `flow …`、`/api/v1/flows`、控制台编排页 |
| 包管理 | 签名 `.spk` 的安装、校验、导出、卸载；信任根；包内配置与 hooks | `plugin …`、`svc trust` |
| 控制面 | JSON HTTP API、内嵌网页控制台、MCP（Streamable HTTP + stdio）、命令行 | `http://127.0.0.1:8787`、`/mcp`、`mcp` |
| 插件 UI | `/plugin-ui/{id}/{token}/` 托管插件页面，并把 SSE / WebSocket 桥到插件进程 | 控制台「打开」 |
| 静态站点 | 把本地目录只读托管在 `/static/`，带 ETag/304 | `svcd.conf` 的 `static_root` |
| 大对象 | `$blob` 引用：大参数 / 结果不进帧，上传、下载、断点续传 | `POST /api/v1/blobs` |
| 资源 | 内存预算、CPU 预算、按部署档选派生口径 | `svcd.conf`、`svc config tune` |

## 编排（flow）

编排是 daemon 的第二个执行线：一份 `flow/2.0` 文档描述节点图，daemon 按图调度、把步骤绑定到插件能力、把 run 的每一步写进 journal，崩溃后从 journal 恢复。run **不是**注册表里的服务——没有复合入口、没有 launcher、没有监督槽，它是一份可回放的执行记录。

![控制台「编排」页：流名称、版本、启用开关、校验状态、触发器、最新状态与耗时、更新时间，右侧是编辑 / 起 run / 历史 / 删除；顶部有搜索、日志、清空数据与新建](docs/images/orchestration-console.png)

点流名称或「编辑」打开 v4 编辑器：左边是节点面板（`task` / `activity` / `value` / `region` / `subflow` / `recursion` / `human` / `wait` / `opaque`）与流、能力、MCP 工具搜索，中间画布（拖节点、从右侧端口拉线、双击 `region` / `recursion` 进 body），右边是选中节点的属性。顶栏「校验」跑的规则与 `flow validate` 同一套，「保存」写回定义。`activity` 只能在根 run 顶层平铺图使用，检查器提供 `uses`、`in`、`out` 与 `policy` 的 `timeout_secs` / `retry`；它由 Worker 插件领取执行，需先有实现 `flow.worker.*` 的 provider。

![flow 编辑器：左边节点面板与搜索，中间是 aggregate 这条流的画布（io、sum、serial、loop、part、approve、pause、final），右边是 loop 节点的属性（递归、iterate、首轮状态 {n:0,sum:0}、最大轮数 200），顶栏校验 / 保存 / 表达式参考 / 导入 / 导出](docs/images/flow-editor.png)

### 定义与校验

定义放 `<data>/flows/<id>.json`，`ir` 必须是 `flow/2.0`。顶层字段：`ir` / `id` / `version` / `meta` / `contract` / `interface` / `const` / `graph` / `extensions` / `requires` / `layout`（`layout` 只给编辑器）。节点 `kind` 见上面编辑器面板；`task.uses` 形如 `<capability>@<major>`，`bindings`（`uses -> {provider}`）在 run 起点解析，飞行中不替换。

加载分三步：schema 校验 → 部署档检查（`contract.limits` / `contract.requirements` 超档位拒绝）→ 编译 DAG 出 Plan。`flow validate` 与 `POST /api/v1/flows/validate` 只做这三步。

### 触发器

`interface.triggers` 支持 `schedule`（6 段 cron + `tz`）与 `interval`（`every_secs` 1..=604800）：

```json
{"triggers": [
  {"id": "daily", "kind": "schedule", "cron": "0 2 * * *", "tz": "Asia/Shanghai"},
  {"id": "poll", "kind": "interval", "every_secs": 300}
]}
```

控制台开关（`flow.def.arm`）写 `<flows>/<id>.config.json` 的 `triggers_armed`，停用只影响触发器。触发没有调用方，所以每条 `uses` 必须恰好有一个主版本匹配的 provider；停机期间错过的不补跑。

### 命令行

```sh
flow validate <file> [--json]        # 本地校验 + 编译 Plan，不连 daemon
flow list / show <id> / delete <id>
flow upsert <file> [--if-match T]    # 校验后原子替换；T 是 show 给的版本令牌

flow runs [--flow ID] [--limit N]
flow run <id> [--binding uses=provider…] [--input JSON] [--params JSON]
flow show-run <run>                  # 节点状态、preview、失败类别
flow pause / continue / compact <run>
flow cancel <run> [--reason TEXT]
flow recover <run> <node> --action retry|fail|success [--output JSON]
flow submit <run> <wait_id> --values JSON     # 人工表单
flow approve <run> <wait_id>                  # 人工闸门
flow signal <run> <wait_id> [--payload JSON]
flow requests [--run ID] [--flow ID] [--kind KIND] [--provider ID] [--status STATUS]
             [--deadline N|true|false] [--work-unit-id ID] [--cursor CURSOR] [--limit N]
flow show-request <id> [--run RUN]
flow answer (--group-id ID | --request-id ID) --submission-id ID --answers JSON [--run RUN]
flow logs [--lines N] / flow logs clear / flow clear [--flow ID]
```

同一批动作在控制面是 `flow.runs.*` 方法，在 MCP 是 `svcd.flow_*` 工具（见「接入 MCP」）。

durable activity 的 Request 待办经 operator 入口查询/回答：HTTP `GET /api/v1/flow/requests`、`GET /api/v1/flow/requests/{id}`、`POST /api/v1/flow/requests/answer`，CLI `flow requests` / `flow show-request` / `flow answer`，MCP `svcd.flow_requests_list` / `svcd.flow_request` / `svcd.flow_request_answer`。`submission_id` 是幂等键，整组答案一次校验/一次提交；recovery 组只能由 operator 裁决，Worker 插件仍经保留服务 `flow` 只访问自己 provider 的 Request。

### 运行期

- **状态**：`queued` → `running` → `parked`（等待 Worker / Request，无 `pause_reason`）/ `paused`（`gate` / `wait_input` / `wait` / `interrupted` / `manual` / `journal_limit`）/ `succeeded` / `failed` / `cancelled`。含 durable activity 的根 run 可能进入 `parked`，控制台显示「等待 Worker/请求」并允许取消。
- **journal 是唯一权威**（[ADR-0055](docs/adr/0055-flow-journal-is-the-authority.md)）：`<data>/run/flow/<run>/` 下 append-only，起跑时冻结文档快照；恢复用快照。重启时 `queued` 重新入队、`paused` 恢复等待、`running` 里未知的在飞调用写成 `paused(interrupted)`，由 `flow recover` 裁决；子 run 由父引擎驱动（[docs/flow-subflows.md](docs/flow-subflows.md)）。
- **上限**：`flow_max_runs`（根 run 并发，默认 4）、journal 的事件 / 字节上限（默认 `pause`，`flow compact` 继续）、求值上限（`flow_eval_max_*`，按部署档夹取）。
- **输出**：超过 `flow_output_inline_bytes` 的节点输入 / 输出写内容寻址 blob，事件与视图只留引用 + preview；`flow_retention_*` 决定循环项与 run 终态之后释放哪些。

### 样例

[samples/flows/](samples/flows/README.md) 里两份可直接跑的定义，同时是集成测试的输入：

| 文件 | 覆盖 |
|---|---|
| `aggregate.flow.json` + `aggregate-part.flow.json` | 读 1 MiB 数字文件并按行聚合；`file.read` 分块循环读、每块 wait 1s；覆盖 task / value / region / recursion / subflow / human / wait 与崩溃恢复 |
| `fib.flow.json` | `recursion`（`recurse`）尾递归算 `fib(n)` |

```sh
cp samples/flows/aggregate-part.flow.json <data>/flows/aggregate-part.json
cp samples/flows/aggregate.flow.json      <data>/flows/aggregate.json
flow run aggregate --binding file.read@0=file --binding file.list@0=file
```

## 插件

`.spk` 就是 ustar tar 加一份签名清单。打包、校验、安装、导出、信任根：

```sh
plugin bundle <dir> --key key.pem -o demo.spk   # --unsigned 打未签名包
plugin bundle <dir> --key key.pem --fat -o app.spk  # 复合应用包：从 components/*.spk、flows/*.json 打包；默认精简包，--fat 内嵌依赖组件载荷
plugin verify demo.spk [--pubkey key.pub]
plugin install demo.spk [--strategy keep-old]   # 默认 replace
plugin export demo --config-only --out conf
plugin uninstall demo [--purge]
svc trust list | add key.pub | remove <keyId>
```

安装包体积没有固定上限，绑定是「安装开始时可用空间的 90%」（留 10% 余量）；显式 `max_package_bytes` 才是绝对策略上限。同一时刻只允许一个安装。

**配置表单**：包里放 `config.schema.json`（或 manifest 的 `configSchema` 指路）就能让配置页出字段级表单：`schema: 2`、`format`（json / ini / yaml / toml / text）、`fields` 树、`definitions` + `ref` 复用、`secret` 防误看、`titleKey` 控数组卡片标题；服务端校验必填、类型、范围与只读字段后再跑插件的 `configCheck`。没有 schema 的插件行为不变。

**Agent 扩展声明**：插件可在 manifest 写 `agentExtensions`（固定指向 `payload/web/agent-extensions.json` 并登记在 `files[]`），声明自己的 panel / content / interactive 扩展；宿主在安装校验与启动扫描时解析成索引，挂在插件列表与清单接口的 `agentExtensions` 摘要上，插件列表图标右下角显示拼图角标，悬停与详情列出扩展 id、类型、权限。启用/停用归 Agent 设置 → 扩展，宿主不提供开关；非扩展插件不显示角标、不暴露该字段。

**复合应用包（完整包与精简包）**：安装完整包时宿主按组件锁身份（`id+version+platform+sha256`）解析依赖载荷，已装则复用，否则把包内载荷落共享存储；精简包不带组件载荷，安装时对缺失组件经 store 精确下载到宿主临时目录，校验结构、签名/trust 与归档哈希后落同一份共享存储（已按同身份安装则跳过下载；离线或任一组件失败整体失败并列出缺项，不回退本机同名插件；`allow_insecure_install` 只放宽签名规则）。应用只占一个顶层服务条目，子插件实例由组件运行时按应用配置指纹拉起（控制台主列表可展开手风琴查看依赖状态/版本/配置/UI 入口）。应用自带 flow 写入 flow store，内部 id 为 `<app>.<flow>`，编排页按应用分组、只读且可复制到根级，bindings 固定，触发器默认停用可手动启用。应用配置页按有 schema 的子插件分 tab，每个应用独立保存配置；相同配置（JSON 按语义比较）默认共用实例，`app_component_isolation = true` 时每个应用独立进程。卸载/升级按两层引用计数处理：仍被其他应用依赖的共享载荷与旧版本保留，卸载主插件会移除它的依赖边、flow 与组件配置，仍被依赖的独立子插件拒绝卸载并列出依赖者。

**商店**：初版商店就是一个普通插件（[store](https://github.com/webxxxxx/plugins/tree/main/plugins/store) + [store-ui](https://github.com/webxxxxx/plugins/tree/main/plugins/store-ui)），读 CI 生成的发布表、只列本机 `platform` 能装的包，下载后交给宿主安装，签名与平台校验仍由 svcd 做。

**静态站点**：`static_root = ./public` 把目录只读挂在 `/static/`，带 `index.html` 与 308 尾斜杠、严格 404、只认 `GET` / `HEAD`，跟着 daemon 的认证走。

**桌面客户端**：`svc ui`（`gui` feature）不是 daemon——主窗口加载网页控制台，插件页面在独立窗口打开，关窗不退服务；`svc ui --plugin <id>` 直接开插件窗口，`svc ui shortcut add/remove/list/prune` 管桌面快捷方式，插件声明 `tray` 后有托盘菜单，`close_action` 决定关窗行为。

## 接入 MCP

```yaml
# Streamable HTTP：多个客户端共用一个 daemon，与 /api/v1 同一套准入
transport: streamable-http
url: http://127.0.0.1:8787/mcp
headers:
  Authorization: Bearer <密码>   # 仅 bind 非回环时需要
```

```json
// stdio：一次一个客户端；`mcp` 是安装时硬链出来的入口，自己不拉起 svcd
{"mcpServers": {"svcd": {"command": "mcp"}}}
```

`tools/list` 三部分：每个插件的 `<id>.start`、插件按契约声明的能力（`<id>.<capability>`）、svcd 自己的工具表（按名字稳定排序，不按连接裁剪）：

- **23 条管理工具**：`svcd.services` `describe` `start` `stop` `restart` `enable` `disable` `reload` `logs` `logs_clear` `install` `uninstall` `where` `config` `config_write` `export` `verify` `bundle` `compat` `auth_status` `auth_password` `restart_daemon` `shutdown`。每条就是一条控制方法，参数与返回体原样透传。
- **30 条编排工具**（只在 `flow` 构建里）：`svcd.flow_defs` / `flow_def` / `flow_def_put` / `flow_def_delete` / `flow_def_rename` / `flow_def_validate` / `flow_def_arm` / `flow_targets` / `flow_descriptors` / `flow_logs` / `flow_logs_clear` / `flow_runs_start` / `flow_runs_list` / `flow_run` / `flow_run_input` / `flow_run_definition` / `flow_run_submit` / `flow_run_approve` / `flow_run_signal` / `flow_run_recover` / `flow_run_retry` / `flow_cancel` / `flow_pause` / `flow_continue` / `flow_compact` / `flow_run_delete` / `flow_runs_clear` / `flow_requests_list` / `flow_request` / `flow_request_answer`，与上面的 `flow` 子命令同属一层控制面投影（`flow_def_rename` / `flow_descriptors` / `flow_run_definition` 由编辑器与控制台使用）。

准入两条路，和调用方是不是管理员无关：HTTP `/mcp` 与 `/api/v1` 同一个准入（判据只有 `bind`），stdio 桥按方法分 User / Admin 档（[ADR-0038](docs/adr/0038-management-tools-are-the-control-surface.md)）。失败是工具执行失败（`isError` + 文本），档位不够时得到点名 `tool.tier` 的错误而不是断会话。

## 资源与预算

每次启动，daemon 读本机（可用内存、cgroup v2 额度、CPU 数）算出一份**内存预算**，再按部署档（`profile`）选一套派生口径。两种模式都是当前行为，按机器自动选：

| 模式 | 适用 | 预算上限 | 派生 | 目标 |
| --- | --- | --- | --- | --- |
| **形状表**（`edge`） | 受限资源设备（路由器、小盒子） | 编译期 `MEM_LEVEL`（128 MiB / 512 MiB / 8 GiB） | 三列形状表（`tiny` / `interactive` / `streaming`），每连接预留按形状份额 | 可预测的上界，稳定优先 |
| **容量模式**（`pc` / `server`） | 资源充足设备（工作站、服务器） | 运行时事实「可用内存 − 保留」（pc 留 25%、server 留 50%） | 单列，每连接预留压在 80 KiB 地板内，`workload` 只剩 `interactive` / `streaming` 两种模式 | 固定预算下并发与吞吐最大 |

`profile` 留空时按预算推导：`<256 MiB` → `edge`，`<2 GiB` → `pc`，否则 `server`。

连接数不是份额，而是最坏内存不变量剩下的余量：

```
per       = max(max_complete_body + stream_buffer, 80 KiB)
per_slot  = per + stream_buffer + 128 B
连接数     = (预算 − 其余各项) / per_slot        # 上限 4096
```

所以容量模式下 `max_complete_body = 80 KiB − stream_buffer`（`interactive` 72 KiB / `streaming` 64 KiB）：压得更小不会多出连接，只会缩小功能上限。CPU 预算（`cpu_budget_percent`）是活策略：>0 时装内核硬限，并始终在自身实测用量超目标时拒绝新连接。

```ini
mem_budget_bytes = 536870912     # 或 mem_budget_percent = 90
profile = auto                   # edge / pc / server
workload = interactive           # edge 上是形状，pc/server 上是模式
cpu_budget_percent = 90
```

显式写的键只在允许范围内原样生效，越界会回落到当前模式的期望值并记一条 `override:`；`svc status --resources` 看上次启动的全部覆盖说明。

## 配置项

`svcd.conf` 的键在 [svcd.conf.example](svcd.conf.example) 里逐条带注释，`svc config tune` 打印这台机器建议的全套值。日常会动的这些：

| 键 | 默认 | 干什么 |
| --- | --- | --- |
| `mem_budget_bytes` / `mem_budget_percent` | auto（可用内存 25%，再受档位上限） | 进程可规划的峰值内存，两种写法二选一。 |
| `profile` | auto | 部署档，决定模式（形状表 / 容量模式）与预算上限。 |
| `workload` | edge 由预算派生；pc/server `interactive` | edge 上是形状，pc/server 上是模式（`interactive` / `streaming`）。 |
| `cpu_budget_percent` | 0（不设限） | 本进程 CPU 份额；>0 时装平台硬限并在超限时拒绝新连接。 |
| `blocking_threads` | edge 4/8/16；pc/server 按核数 | 阻塞池线程数（安装、上传、下载、API），夹 2..32。 |
| `hook_parallel` / `hook_queue` | 4 / 16 | 同一个包同时最多跑几个一次性 hook 进程（夹 1..32）；`concurrent: false` 的包固定串行，`hook_queue` 是串行队列深度（夹 1..1024）。 |
| `max_connections` / `max_streams` | 由预算解算 | 准入连接数（下限 8、上限 4096）与长连接 / 传输流上限。 |
| `max_body_bytes` / `max_json_body_bytes` | 预算 1/8 与 1/2048 | 请求体在内存里的上限；分片清单也走 JSON 上限。 |
| `max_complete_body_bytes` / `stream_buffer_bytes` | edge 64 KiB..2 MiB；pc/server 72/64 KiB、8/16 KiB | 每连接常驻请求体与输出缓冲水位。 |
| `bind` | 127.0.0.1:8787 | 监听地址；非回环时必须先设密码。 |
| `http_idle_timeout_secs` / `transfer_timeout_secs` | 60 / 120 秒 | 空闲连接与单次传输的超时。 |
| `flow_*` | 见编排章 | journal、保留、求值上限与根 run 并发。 |
| `log_*` / `stats_interval_secs` | 64 KiB / 3 份 / 300 秒 | 日志轮转与调用统计。 |
| `file_roots` / `script_allow` | 空 | 内置 file / script 能力允许的目录与程序。 |
| `allow_insecure_install` | false | 允许安装未签名/未信任 key 的 `.spk`（插件与 core 域都适用，只放松验签）。 |

改完都要重启 daemon；例外是 `auth_passwd`，用 `svc lan passwd` 写它并立即生效。

## 性能

同一份二进制支持两种模式，按 `profile` 自动选（见「资源与预算」）：受限资源设备走形状表，保证每个形状都有可预测的上界；资源充足设备走容量模式，在固定预算下拿最高并发与吞吐。下面是这台机器（i7-1260P / 16 GB）上 [tools/perf/http_concurrency.mjs](tools/perf/http_concurrency.mjs) 的测试结果。

同一份 512 MiB 预算、同一个脚本，两种模式（固定预算只为横向比；受限设备实际预算更小）：

| 模式（适用） | 最大连接 | 最大流 | 峰值 RSS | 每连接预留 | 目标 |
| --- | ---: | ---: | ---: | ---: | --- |
| 形状表（受限设备，`interactive`） | 421 | 421 | 10.0 MiB | 1.07 MiB（body 1 MiB + stream 32 KiB） | 上界可算、行为可预测 |
| 容量模式（资源充足设备） | **4094** | **4094** | 18.2 MiB | 88 KiB（body 72 KiB + stream 8 KiB） | 固定预算下并发最大 |

容量模式在 512 MiB 就触到 4096 天花板（每连接约 88 KiB），再加预算只增加每连接预留的余量，不再增加并发；4096 条时新请求 p99 是 15 ms（421 条时约 1 ms），瓶颈从内存变成 server loop 的调度。

吞吐与插件规模（五面同时压 + 只开 WebSocket 两种场景；这组与模式无关，容量模式改的是并发名额，不是单请求成本）：

| 场景 | 测试结果 |
| --- | --- |
| 50 MB 预算 / 40 插件 / 五面混合 | 1425 ops/s，p50 / p99 = 15.4 / 36.9 ms，daemon RSS 7.4 MB |
| 40 插件 / 每插件 12 并发（50 MB） | 1305 ops/s，480 个客户端全部成功 |
| 只开 WebSocket，每插件 1 条常驻连接（50 MB） | 405 / 405 插件成功，daemon RSS 34.3 MB |

口径提醒：压测客户端是 Python 线程（一个 GIL），高并发点的 p50 / p99 含客户端排队；daemon 自己单次服务时间在 1.4 ms p50。插件数最终由插件运行时决定，不是 daemon——这台 5.8 GiB 的机器上 1400 个 bash 插件已吃掉 4.7 GB 整树内存。原始数据在 [docs/perf/](docs/perf/)。

## 体积

CI 有体积门禁：嵌入式 **≤ 2,455,560 B**，桌面归档 **≤ 30,000,000 B**，基线 +2% 只 warning。当前基线（[ci/size-baseline.json](ci/size-baseline.json)）：

| 构建 | 目标 | 体积（stripped） |
| --- | --- | ---: |
| 全功能（默认 features） | `x86_64-unknown-linux-musl` | 1,364,944 B ≈ 1.3 MiB |
| 全功能 + 桌面壳（`--features gui`） | `x86_64-pc-windows-msvc` | 4,327,424 B ≈ 4.1 MiB |

`svcd version` 把构建带上的特性打在版本行里，`GET /api/v1/version` 以 `features` 数组返回同一份列表，控制台据此隐藏未编译特性的分组。

## 架构

分层总图与一次调用的完整路径在 [docs/architecture.md](docs/architecture.md)。

| 层 | 写什么 | 不知道什么（更重要） |
| --- | --- | --- |
| L0 平台 | `platform/`：路径、配置、日志、探测与内存预算、进程 / socket / 文件 / 时钟 | 「服务」这个词 |
| L1 线格式 | `wire/`：HTTP / WS / SSE / MCP 的字节层，契约帧编解码 | 这条消息是什么意思 |
| L2 内核 | `kernel/`：服务契约、能力、一次调用、失败类别、预算 | 进程、socket、HTTP、文件 |
| L3 领域 | `manage/` `supervise/` `flow/`：包、监督、编排 | HTTP 头、JSON 字节 |
| L4 服务器 | `server/`：连接、握手、鉴权、流式 | 插件是什么 |
| L5 对外面 | `face/` `cli/`：HTTP 面、插件 UI、命令行、桌面壳 | 不拥有连接、不持有资源（桌面例外） |

依赖方向只能自上而下（`dep-lint` 检查）。连接是 **wait set 条目**，不是线程：监督循环与 server loop 两条线程跑所有连接，Windows 与 Unix 跑同一个 poll loop（[ADR-0027](docs/adr/0027-windows-runs-the-same-poll-loop.md)），所以两端同预算派生同一组名额。

## 协议一致性

没有依赖三方库，协议栈也是（没有 hyper / tokio / tungstenite），每条线都要和标准逐项对。✅ 有 raw socket 或独立客户端的线格式测试；🟡 已实现但只有仓内测试或实现偏宽松；❌ 未实现或不符合规范；— 明确不在范围。

| 面 | 项 | 状态 |
| --- | --- | --- |
| HTTP | keep-alive、HEAD、chunked、`Expect: 100-continue`、413、431、Range / ETag / 304 / 416 | ✅ |
| HTTP | 请求行与 header 解析偏宽松、多段 Range 按整段 200 返回 | 🟡 |
| HTTP | 414、pipelining、HTTP/2、TLS | ❌ / ❌ / — / —（TLS 交给前置代理） |
| WS | 握手、文本 JSON-RPC / 二进制 raw、分片与控制帧、Origin 403 | ✅ |
| WS | Autobahn 二进制子集 63 OK / 19 FAILED（全是文本用例）/ 3 INFORMATIONAL | 🟡 |
| SSE | `event` / `id` / `data` + chunked、Last-Event-ID 回放、心跳 | ✅ |
| SSE | retry、多行 `data` | 🟡 |
| MCP | modern 2026-07-28：discover / list / call、头体镜像、进度与 SSE 流式回复 | ✅ |
| MCP | 多版本协商（只实现 2026-07-28） | 🟡 |

审计依据：[#106](https://github.com/webxxxxx/plugin-manager/issues/106#issuecomment-7055759922)。

## 路线图

manage / supervise / flow 三件已经跑通，cluster 仍是方向。下面这些不是承诺。

| 方向 | 要做成什么 | 现在的地基 |
| --- | --- | --- |
| **集群** | 决定服务在哪台机器上跑，对编排透明（编排只认契约） | 契约的 `ImplRef` 只差一个远程 adapter；远程注册、健康、调度、跨机调用都还没有 |
| **AI agent** | ① 运维 agent：查状态、启停、读日志、按预算调整；② 按需求生成插件并签名安装 | ① `/mcp` 已暴露管理工具与编排工具；② `plugin verify` + `plugin bundle` + 安装校验链 |
| **插件商城** | 按 `platform` 过滤、签名分发、更新与审核 | 初版商店已跑通「列表 → 下载 → 安装」，缺远端目录服务与审核协议 |
| **OpenWrt ipk → spk** | `depends` → `dependencies`、init 脚本 → `lifecycle`、架构 → 平台三元组 | `.spk` 就是 ustar tar + manifest，`plugin verify` 能独立做结构校验 |

## 写插件

从模板仓库开始：[webxxxxx/plugins](https://github.com/webxxxxx/plugins)——四种语言模板（Rust / C / POSIX sh / PowerShell，各带协议壳 SDK）、无构建步骤的浏览器侧 toolkit、单二进制的 `plugin-tools`（template / build / dev / devkey / sync / check）、四份「五能力 + 配置 + 通知 + UI」样例。

```sh
cd tools/cli && cargo build --release        # 一次性；产物 plugin-tools 放进 PATH
plugin-tools template wireguard              # 选语言与平台
cd plugins/wireguard && plugin-tools build   # 构建 + 打包；不带 --key 就是未签名包
```

模板是唯一真源，样例由模板生成；`plugin-tools check <file.spk>` 走的就是 `plugin verify`。

## 测试

```sh
cargo test --bins                    # 单元与契约测试
cargo test --test http               # HTTP / WS / SSE / MCP 面
cargo test --test cli                # 命令行
node tools/check.mjs linux           # 在 WSL 里真跑 Linux 测试（Windows 主机）
python3 tools/spk_smoke.py --binary target/debug/svcd   # 安装真实 .spk 并跑六组检查
```

## License

[LICENSE](LICENSE)
