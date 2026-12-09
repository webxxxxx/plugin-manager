# flow 样例

两份可执行的 `flow/2.0` 样例，同时是集成测试的固定输入（`tests/http/flow_samples.rs`
用 `include_str!` 读这里的文件）：

| 文件 | 用途 |
|---|---|
| `aggregate.flow.json` + `aggregate-part.flow.json` | 读一行一个数字的 1 MiB 文本并按行聚合；`numbers` 按 200000 字节分块循环读、每块后 wait 1s；覆盖 task / value / region（并发与串行）/ recursion / subflow / human / wait，并演示循环读与暂停点的崩溃恢复 |
| `fib.flow.json` | 用 `recursion`（`recurse` 模式）的尾递归状态 `{a,b,k}` 计算 `fib(n)` |

## 导入

两份定义都是普通 v4 文档，放进 `<data>/flows/` 即可（文件名 `<id>.json`）。
**先放子流 `aggregate-part.json`，再放主 flow**：控制面写入时会按当前目录里的
定义校验 `subflow` 引用，顺序反过来会被判成「子流无法解析」。

```sh
mkdir -p <data>/flows
cp samples/flows/aggregate-part.flow.json <data>/flows/aggregate-part.json
cp samples/flows/aggregate.flow.json   <data>/flows/aggregate.json
cp samples/flows/fib.flow.json         <data>/flows/fib.json
```

也可以在控制台编排页或 `flow.def.put` 里粘贴同一份 JSON。

## 运行 aggregate

`aggregate` 只调用内置 `file` 服务的两个能力，绑定 `file.read@0` 与 `file.list@0`
到 provider `file`：

```json
{
  "file.read@0": {"provider": "file"},
  "file.list@0": {"provider": "file"}
}
```

`file.read` 的根目录是调用方自己的数据目录 `<data>/flows/aggregate/data/`
（内置 file 总是把调用方数据目录排在根列表最前面），默认读 `numbers.txt`；
`file.list` 列同一个目录。**先建目录并生成数字文件**，一行一个数字：

```sh
mkdir -p <data>/flows/aggregate/data
# 131072 行、每行 7 位数字 + 换行，恰好 1,048,576 字节（1 MiB）。
# 文件大小不是 file.read 的上限（#843 起不设 1 MiB 上限）；样例固定 1 MiB
# 是为了让 6 块的字节数（5×200000 + 48576）可复现。
awk 'BEGIN { for (i = 0; i < 131072; i++) printf "%07d\n", (i * 7919) % 1000000 }' \
  > <data>/flows/aggregate/data/numbers.txt
```

任何「一行一个数字」的文本都可以；测试里的期望和由同一份生成内容在
`tests/http/flow_samples.rs` 里独立算出。

运行前把样例用的档位与求值上限调高（默认集合 1000 项挡不住顶层 `sum` 的
13 万行；档位会夹取这些上限。`server` 有更大余量；`pc` 档在 #826 之后也够用，
上限是 200k 项 / 5M 步。见 `svcd.conf.example`）：

```ini
bind = 127.0.0.1:8787
# 节点输出以输出 blob（默认流式内联上限 8 KiB）+ preview 出现在 run 视图里
# （#839 起 preview 截断到 500 字符），journal 单事件上限保持默认 64 KiB 即可；
# 这里只为顶层 sum 的 13 万项留出求值预算。档位必须够大，否则写超的值会被
# profile 夹取。
profile = server
mem_budget_bytes = 2147483648
flow_eval_max_ops = 5000000
flow_eval_max_collection_items = 200000
# flow_eval_max_reduce_bytes 保持默认 1 MiB 即可
# 完整节点输出按需从 GET /api/v1/runs/{id}/blobs/{digest} 读取
```

输入可以省略（默认 `numbers.txt`）或写成 `{"path": "numbers.txt"}`。

节点顺序：

1. `io` parallel region：`numbers`（recursion 循环读）与 `list`（file.list）没有
   连线，同时就绪。`numbers` 从 `offset=0` 开始，每轮：
   - `read`：`file.read` 带 `offset` + `limit=200000`（字节）；
   - `nap`：`wait` 1 秒（`duration_ms: 1000`）；
   - `append`：把窗口 `text` 拼到状态 `text` 后，`offset` 前进到
     `read.next_offset`，`eof` 为真时结束。
   1 MiB 文件正好 6 块（5×200000 + 48576）；`numbers` 最终输出是拼回的完整
   文本（`{path, text, offset, eof}`），下游 `sum` 的引用不变。
2. `sum`：`$split` 按 `\n` 切行、`$filter` 去掉最后一行留下的空串、`$map` 用
   `$number` 转数字、`$reduce` 用 `$add` 求和；
3. `serial` sequence region：`carry` → `bump` 两个 value 链式执行，输出 `sum + 1`，
   证明串行 region 的边顺序；
4. `loop` recursion（iterate）：状态 `{n,sum}` 从 0 开始，每轮累加到 100，输出 `5050`；
5. `part` subflow → `aggregate-part`，子流返回 `{"bonus": 10}`；
6. `gate` human：表单要求 `approved: boolean`，批准后 `gate` 计 1000；
7. `pause` wait：等信号 `go`，信号值就是节点输出（样例里 payload 为 `{"amount": 7}`）；
8. `total` value 汇总。

整条 aggregate 到 `gate` 约 6 秒（每块读后 sleep 1s）。定时等待在 journal 里
仍是 `paused(wait)`，但控制台/接口把它投影成 `running` + `deadline_ms`（#861），
所以列表不会一秒一跳；这 6 个 1s 窗口是样例故意留的崩溃窗口。每轮 sleep 会让
recursion 包装节点 `numbers` 重新进入一次，所以它的 `attempts` 可能大于 1；
判断有没有重读要看 `numbers#N/read` 的 `attempts`。

默认 `flow_retention_loop_items = failed`：循环成功结算后，每轮 `read`/`append`
的输出 blob 被释放，run 视图保留 preview 与 `pruned` 标记；`numbers` 包装节点的
最终输出（完整文本）是普通 step 输出，不受影响。要在视图里看每块完整输出，配置
`flow_retention_loop_items = all`。

最终输出：

```json
{
  "sum": <数字文件求和>,
  "serial": <sum + 1>,
  "loop": 5050,
  "bonus": 10,
  "gate": 1000,
  "signal": 7,
  "total": <2*sum + 6068>
}
```

驱动顺序：起 run → 等 `paused/wait_input`（`gate`）→ `flow.runs.submit` 带
`{"wait_id": ..., "values": {"approved": true}}` → 等 `paused/wait`（信号 `go`）
→ `flow.runs.signal` 带 `{"wait_id": ..., "payload": {"amount": 7}}` → 等
`succeeded`。信号 payload 可以省略（控制台里直接点发送）：缺省时示例把
`signal` 记 0，带 `{"amount": 7}` 才得到 7。

## 运行 fib

不需要任何绑定，输入 `{"n": 15}`：

- `in` 固定尾递归状态 `{a: 0, b: 1, k: n}`；
- `base` 是 `k <= 0`，`base_out` 返回 `/frame/input/a`；
- `next` 把状态推进为 `{a: b, b: a+b, k: k-1}`；
- `combine` 返回 `/child/out`，`measure` 读 `/frame/input/k`（必须严格递减），
  `max_depth` 40。

`fib(15) = 610`，`fib(20) = 6765`。

## 崩溃恢复的测试口径

`tests/http/flow_samples.rs` 覆盖三条崩溃路径：
1. **循环读的 duration wait 里硬杀**（`a_killed_daemon_resumes_the_chunked_read_loop`）：
   第 2 块 `read` 结算、进入 1s `wait` 时 `sandbox.daemon.kill()`；重启后
   `numbers#1..6/read` 的 attempts 都是 1（不重读），循环从 journal 重放到第 3
   块继续，submit / signal 后输出与不崩溃时一致。
2. **gate 暂停时硬杀**：aggregate 停在 `gate` 的 `paused/wait_input` 后
   `sandbox.daemon.kill()`（不给优雅退出机会）；重启 daemon 后 GET run 仍为
   `paused` 且 `wait_id` 不变，再 submit / signal，最终输出仍正确。
3. **in-flight 调用时硬杀**：另一条用测试插件慢能力（5 秒）的 flow 在
   `node.started` 落盘后硬杀；重启后引擎把未知在飞节点收口成
   `paused/interrupted`，测试用 `flow.runs.recover` 裁决后 run 正常结束。
   `file.read` 这类只读调用在真实崩溃后会被自动重派发，不走人工裁决。

等待点都用 journal 投影出来的可观察状态（`status`、`pause_reason`、`pause_node`、
`wait_id`、节点 `state` / `attempts`）驱动，不用固定 sleep 撞时序；循环读的 1s
暂停窗口只是把可击杀区间放大。

## 校验

两份样例本身由 `src/flow/loader/tests.rs` 的单测用 `include_str!` 锁住：
`validate::parse` + `compile` + `loader::validate_with_catalog` 必须全部通过，
节点类型与绑定需求也要与这里列的一致。
