# Flow 样例

这里是一组可直接 `flow validate` / `flow upsert` 的流定义（`<data>/flows/<id>.json` 的
`flow` 文件；`services.d` 里的旧 flow 仍可读，`flow migrate` 搬到新目录）。每个文件对应一个**常见场景**，同时覆盖一类流能力；文件名就是流 id。
场景里的 `example.com` 是占位地址，换成你自己的地址即可。

## 常用场景速查

| 你想做什么 | 从哪个样例开始 |
| --- | --- |
| 看 svcd 自身是否正常 | `sample-svc-probe` |
| 检查一个网址能不能打开 | `sample-url-fetch` |
| 同时检查多个站点，按严格度判定 | `sample-fanout-quorum` |
| 跑一个外部脚本并看退出码 | `sample-script-report` |
| 生成一份文件再读回来校验 | `sample-file-roundtrip` |
| 批量处理目录里的文本文件 | `sample-loop-files` |
| 接实时 SSE / WebSocket 并汇总 | `sample-stream-two-ways` |
| 每天定时出一份报告 | `sample-nightly-pipeline` |
| 查表达式怎么写 | `sample-operators` |

## 样例一览

| 文件 | 场景 | 覆盖点 |
| --- | --- | --- |
| `sample-svc-probe.json` | 服务自检 | `svc.version` / `svc.health` 并行、`join`、`when`、`$default` / `$exists` / `$len` |
| `sample-url-fetch.json` | 网站可用性检查 | `url.head` → 条件 `url.get`、`/input` 带缺省值、入口能力、值节点收口的 `best_effort` |
| `sample-script-report.json` | 运行外部脚本 | `script.run` 链式调用、按退出码 `when` 门控、`$in` / `$starts_with` |
| `sample-file-roundtrip.json` | 生成并校验文件 | `file.write` → `file.read` → `file.list`、`$map`、`$contains` |
| `sample-fanout-quorum.json` | 多站点巡检 | 三路并行、`all_success` / `quorum` / `any_success` 三种汇合并存、`best_effort` 报告、无 target 的值节点收口、`$filter` / `$add` / `$if` |
| `sample-loop-files.json` | 批量处理目录 | `loop` + `filter`、`/item` 与 `/index`、逐项输出映射、`$mul` / `$mod` |
| `sample-stream-two-ways.json` | 实时事件流 | `url.sse` 的 `fold` 与 `collect`、`url.ws` 的 `collect`、`/acc` 的 `$default` 初值 |
| `sample-nightly-pipeline.json` | 每日报告流水线 | `triggers`（interval + cron）、`checkpoint`、`limits`、循环读文件后写报告并校验 |
| `sample-operators.json` | 表达式速查（参考） | 一个输出映射里跑一遍 v1 的全部表达式算子 |

`flow validate` 只做**静态**校验（schema、图、映射、目标能力是否存在），不检查目标
运行时是否可用；目标服务的运行期限制（默认根、文件是否存在、网络）要真正跑一次才知道。

## 前置配置

四个内置服务由 daemon 提供：`svc` 始终可用，`url` 不限制主机，`file` / `script` 默认按
调用方数据目录与 `<data>/temp` 授权，配置项只做追加（改完重启 daemon）：

| 目标 | 需要的配置 | 说明 |
| --- | --- | --- |
| `svc.version` / `svc.health` | 无 | 始终可用 |
| `url.*` | 无 | 不限制主机；非 loopback 要求 https/wss，loopback 允许明文 http/ws |
| `script.run` | 默认：调用方数据目录 + `<data>/temp`；`script_allow` 追加 | 程序必须在允许根之下（或等于某个配置项）；目录条目允许其下所有程序 |
| `file.*` | 默认：调用方数据目录 + `<data>/temp`；`file_roots` 追加 | 流用 `<data>/flows/<flowId>/data`，外部调用用 `<data>/temp` 加配置项 |

`sample-url-fetch` 的 `https://example.com/`、`sample-fanout-quorum` 的三个 example.com
路径、`sample-stream-two-ways` 的 SSE/WS 地址都是**占位地址**：换成你自己的地址即可，
url 能力不再有主机白名单。装好后可以用 `flow targets` 核对目标能力是否存在、入参
schema 是什么。

只想在本地跑通 `sample-stream-two-ways`，可以装 `samples/spk-tests/stream-panel`
（同时提供 SSE 与 WS）。插件 UI 地址带 1 小时有效的 token，不能写进仓库样例，用工具现生成：

```sh
node tools/flow_stream_local.mjs            # 生成 <data>/flows/stream-panel-flow.json
node tools/flow_stream_local.mjs --upsert   # 再交给 flow upsert 热加载
```

它从运行中的 svcd 读 `run/http.port`、`POST /api/v1/plugins/stream-panel/ui-token`，把
`sse_url` / `ws_url` 填成 `/plugin-ui/stream-panel/<token>/events|ws`。daemon 不在默认位置时
用 `--address host:port`（或 `--data-dir`）；LAN 开启时加 `--password`。token 过期后重跑
即可；仓库里的 `sample-stream-two-ways.json` 始终保持占位地址。

`sample-script-report` 用 `/bin/sh -c` 演示；默认允许根是调用方数据目录与 `<data>/temp`，
`/bin` 不在其中，需要在 `script_allow` 里追加 `/bin` 或具体程序。生产环境应指向
一个专用程序或脚本目录，而不是通用 shell。Windows 上没有 `/bin/sh`，请把
`program` / `args` 换成允许根里的可执行文件。

`sample-file-roundtrip` 会在文件根下创建 `sample-roundtrip.txt`；
`sample-nightly-pipeline` 会创建 `nightly-report.txt`。两者都会改动文件根，别指向正在
使用的重要目录。

## 校验、装入与运行

`flow` 和 `svc` / `plugin` / `mcp` 一样是入口名（安装时创建的链接），所以命令直接写
`flow ...`。先让 daemon 起来，然后：

```sh
# 静态校验，不落盘
flow validate samples/flows/sample-fanout-quorum.json

# 校验通过后写入 <data>/flows/<id>.json 并热重载
flow upsert samples/flows/sample-svc-probe.json

# 把旧 services.d 里的 flow 搬到新目录（默认 dry-run）
flow migrate
flow migrate --apply

# 有入口的流可以直接调用；输入会成为映射里的 /input
flow trigger sample-url-fetch --input '{"url":"https://example.com/"}'

# 看这次运行落到哪一步、每步输出和事件计数
flow runs --flow sample-url-fetch
flow show <run-id>

# 卸掉
flow delete sample-svc-probe
```

`flow upsert` 失败会回滚到原文件并重新加载，不会留下一条装不上的定义。

## 按场景读

1. 先看 `sample-svc-probe`：最小闭环——两个无依赖步骤并行，第三个步骤等两者都成功。
2. 要写表达式，先翻 `sample-operators`，再回来看其它样例里的映射。
3. 网站检查、跑脚本、生成文件：`sample-url-fetch` / `sample-script-report` /
   `sample-file-roundtrip`，每个都带条件门控和失败收口。
4. 多路并行与“严格/过半/任意”判定看 `sample-fanout-quorum`；批量目录看
   `sample-loop-files`。
5. 实时流看 `sample-stream-two-ways`；把触发器、checkpoint、循环和读写串成一条
   每日流水线看 `sample-nightly-pipeline`。

## 语义要点

这些样例刻意展示了几个容易误解的规则：

- **`needs` 才是并发边界**：没有 `needs` 的步骤互不等待，会同时调度；上限是
  `flow_parallel_steps` 或定义里的 `limits.max_parallel_steps`。
- **汇合只看 `succeeded`（`no_failure` 例外）**：`quorum` / `any_success` 不把 skipped 或
  failed 当成功；`best_effort` 等所有前驱落定后无条件放行；`no_failure` 放行
  `succeeded` 或 `skipped`，但拒绝 `failed`。放行条件不满足时，该步是 **skipped** 而不
  是失败。
- **`on_error` 决定 run 的成败，入口只决定返回值**：任何 `on_error: "fail"`（默认）的步骤
  失败都会让 run 失败，声明没声明 `capability` 都一样；要让某个分支的失败被容忍，就在
  那一步写 `on_error: "continue"`，run 会 succeeded + `partial`。`capability.output` 只
  说明返回值取哪个步骤的输出。
- **汇合/收口可以没有 target**：省略 `target` 的步骤是值节点，只求值 `output`，不派发
  调用、不占并发名额、不计调用预算。`sample-fanout-quorum` 的三种判定与最终报告、
  `sample-url-fetch` 的 `summary` 都是值节点。
- **`/steps/<id>` 只能读祖先**：能读的是 `needs` 的传递闭包，不是"已经跑过的任意步骤"。
  想读一个分支的输出，就必须把那个分支写进 `needs`（或它的下游链）。
- **skipped 的步骤没有输出**：读它会产生 missing path。要么用 `$default` 给兜底，要么
  用 `$exists` 先探测；只在某个分支成功时才读它，就把该分支放进 `join` 条件里。
- **loop 是串行 for-each**：逐项输出组成数组，首项失败即整步失败（fail-fast）；
  `loop.over` 的项数在调用前按 `loop.max` 检查，`filter` 不占名额但同样要过 `max`。
- **`stream` 与 `loop` 互斥**：逐项输出和"整步一个数组"没有定义，加载期直接拒绝。
  `collect` 收事件数组（受 `max_events` / `max_bytes` 限制），`fold` 用 `/acc` + `/chunk`
  归约；`/acc` 在首个事件前缺席，所以用 `$default` 给初值。
- **通知只能指向插件**：`on_complete` / `on_error` 的 target 必须是已安装插件的能力，
  内置服务和其它流都不行。样例因此没有带通知钩子；需要时把 target 换成你装好的插件。
- **`retry` 是保留字段**：v1 的步骤不接受 `retry`，重试由目标契约决定。

## 测试

`cargo test` 里有一条 `every_sample_flow_loads_and_resolves`（默认 `flow` 特性下运行）：
它把本目录的每个 JSON 按文件读入、走生产加载路径解析进同一个注册表，再跑第二段解析，
断言没有 issue。改样例、加样例后跑一次即可，不需要先起 daemon：

```sh
cargo test --bin svcd every_sample_flow_loads_and_resolves
```
