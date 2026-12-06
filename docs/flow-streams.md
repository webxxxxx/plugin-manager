# 流步骤的事件与 `stream` 配置

流 step 默认只把目标的**最终回复**当作 `/reply`。如果目标在调用期间投递 data 事件
（`Wire::call` 的 `events` sink），step 可以声明 `stream`，在调用结束时把事件折成一个值。
事件通道本身不改变完成语义——结果仍然只有一个值（#523）；`stream` 是 step 自己的输入
处理策略（#524）。

## 何时可用

`flow.targets` 的每一行带 `stream` 字段，声明该能力是否会在调用期间投递
`EventKind::Data`。首个真实生产者是 builtin `url.sse` / `url.ws`（#521）；**管线目前不
强制“目标必须声明 stream: true”**，这条交叉校验留到 #521 之后。在它落地之前，
`stream` 定义能过 schema 与加载期第 1 段校验，但 `flow.validate` / `flow.upsert` 的第 2 段
会因目标不存在被拒，所以下面的 `url.sse` 示例在那之前只是示意。把 `target` 换成你实际
安装的、声明了 `stream: true` 的能力即可。

`flow.targets` 的每一行还可能带 `outputSchema`（#607）：内置能力都已声明，插件在
manifest 的 capability 上声明即透出；复合流的入口可以声明可选的
`flow.capability.outputSchema`（#625），声明后按它投影，没有声明就按整块输出对待。
编辑器用它画输出端口，但**运行时不据此校验返回**——`$from` 指向不存在的字段仍然是
运行期才暴露的事。

`outputSchema` 描述的是投影后的**能力值**，不是 MCP 信封；对象值建议插件用
`structuredContent` 返回，标量/兼容走 text。MCP 面把同一份 schema 投影到
`tools/list`；那里它描述 `structuredContent`，纯 text 回复不会带该字段。投影规则与
`isError` 的失败口径见 [ADR-0051](adr/0051-plugin-reply-projection.md)。

这两个目标的 URL 接受明文与 TLS：`url.sse` 收 `http` / `https`，`url.ws` 收
`ws` / `wss`，不再按 host 区分（#547）。明文意味着事件内容在网络上是可读的，需要
TLS 就写 `https` / `wss`。loopback 上可以直接消费 svcd 自己的插件 UI 通道
（`/plugin-ui/{id}/{token}/events|ws`，token 由
`POST /api/v1/plugins/{id}/ui-token` 现签；见 `samples/spk-tests/stream-panel`）。

MCP 的 `notifications/progress` 是 `EventKind::Progress`，只进 run 记录，不会被
collect/fold 当数据；二进制仍走 `$blob`，不会变成事件。

## 配置

| 字段 | 缺省 | 作用 |
| --- | --- | --- |
| `mode` | `collect` | `collect` 收集成数组；`fold` 用两个表达式归约 |
| `max_events` | 4096 | collect 的事件条数上限，`1..=65536` |
| `max_bytes` | 1 MiB | collect 的**数组序列化**字节上限，`1..=1048576` |
| `fold.acc` | — | `acc = eval(acc, {/acc, /chunk})`；`/acc` 在首个事件前缺席 |
| `fold.chunk` | — | `chunk = eval(chunk, {/acc, /chunk: 原始事件})`；`acc` 里的 `/chunk` 是映射后的块 |

规则：

- **省略 `stream`**：行为与今天完全一致——data 事件只进 run 记录，step 输出仍是目标的回复。
- **声明了 `stream` 但没给 `mode`**：按 `collect`。
- **`fold` 必须给 `acc` 和 `chunk`**，并且不接受 `max_events` / `max_bytes`。fold 不按事件
  条数设限，长度由 step 的 `timeout` 或取消来约束。
- **`collect` 不接受 `fold`**。
- **`stream` 不能与 `loop` / `repeat` 同用**：逐 item / 逐轮的输出与 step 级数组的语义没有定义，加载期直接拒绝。
- fold 表达式只读 `/acc` 和 `/chunk`；`/input`、`/steps`、`/const`、`/reply`、`/run`、`/item`
  在加载期就报 `Map` 错误。
- collect 溢出（条数或**含括号/逗号的数组字节**）、fold 表达式出错、fold 的 acc 序列化超过
  1 MiB：step 以 `ImplementationError` + `Never` 失败，不静默截断。
- **每次 attempt 重新开始**：重试会重置数组 / acc；超时或取消丢弃累加值。
- 调用失败时，如果累加器已经记录了确定性的 stream 失败（溢出或表达式错误），以 stream 失败
  为准，不再用可重试的调用失败把它盖掉。
- stream 值先成为 `/reply`，再走 step 的 `output` 映射；下游用 `/steps/<id>/output` 读它。

## 示例

### collect：把事件收成数组

下面的定义把一次 SSE 订阅的 data 事件收成数组，再交给下游插件能力：

```json
{
  "schema": 1,
  "id": "feed-digest",
  "version": "1.0.0",
  "desc": "把 SSE 事件收成数组，交给一个插件处理",
  "flow": {
    "steps": [
      {
        "id": "events",
        "target": "url.sse",
        "input": {"url": "https://example.com/feed"},
        "timeout": 60,
        "stream": {"mode": "collect", "max_events": 1000, "max_bytes": 262144}
      },
      {
        "id": "digest",
        "target": "demo.digest",
        "needs": ["events"],
        "input": {"items": {"$from": "/steps/events/output"}}
      }
    ],
    "capability": {
      "name": "digest",
      "desc": "汇总收到的事件",
      "output": "digest",
      "effect": "write",
      "idempotent": false
    }
  }
}
```

- `/steps/events/output` 是 collect 出来的数组；`/steps/events/output/0` 是第一项。
- `demo.digest` 是占位目标，换成你安装的插件能力；入参见 `flow targets` 的 `inputSchema`。
- 没有事件时数组是 `[]`，step 仍然成功。

### fold：求和（以及“只留最后值”）

假设每个 data 事件形如 `{"value": 2}`：

```json
{
  "id": "events",
  "target": "url.sse",
  "input": {"url": "https://example.com/metrics"},
  "stream": {
    "mode": "fold",
    "fold": {
      "chunk": {"$from": "/chunk/value"},
      "acc": {"$add": [{"$default": [{"$from": "/acc"}, 0]}, {"$from": "/chunk"}]}
    }
  }
}
```

- `/acc` 在第一个事件前**缺席**，所以用 `$default` 给初值 0；如果直接 `{"$from": "/acc"}`，
  第一个事件就会以 `ImplementationError` 失败。
- `chunk` 里 `/chunk` 是原始事件；`acc` 里 `/chunk` 是 `chunk` 表达式算出的值。上例把
  `/chunk/value` 映射成数字，再累加。
- “只留最后值”不需要独立模式，写成 `"acc": {"$from": "/chunk"}` 即可。
- 空流输出 `null`（fold 的初值）。

### 超限、失败与 run 记录

```json
"stream": {"mode": "collect", "max_events": 2}
```

第三个 data 事件会让该 step 在 settle 时以 `implementation_error` / `never` 失败，run 的
`flow.runs` / `flow show` 里能看到 step 的 `class`。run 记录的 `events[]`（`<data>/flow-runs/<run-id>.json` 的 `steps[].events`）仍按自己的
上限（每条 8 KiB 预览、每 step 256 条 / 64 KiB、每 run 256 KiB）保存，**与 collect 的上限互相
独立**：记录可以丢弃条目（`events_truncated` / `events_dropped`），collect 不会因为记录
被截断而少数据。反过来，collect 溢出也不会把已经记录的事件抹掉。

## 从命令行验证与触发

```sh
flow validate feed-digest.json     # 不写盘，跑加载器两段校验
flow upsert   feed-digest.json     # 写 <data>/flows/<id>.json 并 reload
flow migrate                    # 把旧 services.d flow 搬到 <data>/flows（默认 dry-run）
flow migrate --apply
flow trigger  feed-digest --input '{"topic":"news"}'
flow runs     --flow feed-digest
flow stats    --flow feed-digest --since 7d   # 按 flow / target 聚合耗时与调用
flow validate feed-digest.json --estimate    # dry-run 预检：扇出、target、预算
flow show     r-<boot>-<pid>-<seq>
flow targets  url                  # 看能力是否声明 stream 与入参 schema
```

`flow.validate` / `flow.upsert` 的 `detail` 会指出是 schema（字段形状）、`Limit`（数值越界）
还是 `Map`（fold 读到了不许读的根）问题。`flow.validate` 的每条 issue 除 `code`、`detail`
外，能定位时还带 `flow`、`step` 与 `path`（如 `/flow/steps/2/target`），并且只报候选自己
引起的问题——registry 里别的流原有毛病不会混进结果（#607）。运行时失败看 `flow show` 的
step `class` 与 `flows.log`。`flows.log` 与其它日志共用 [ADR-0022](adr/0022-log-lines-carry-time-level-and-source.md)
的行契约：`<RFC3339 毫秒> <LEVEL> <source> <message>`，source 为 `flows`。因此
`svc logs --all` 的合并排序、控制台日志弹框的级别筛选都同样适用；老的无级别行仍按原样
透出，不参与过滤。

可加载的完整定义见 [samples/flows](../samples/flows/README.md)；其中
`sample-stream-two-ways` 同时用了 `url.sse` 的 fold 与 collect、以及 `url.ws` 的 collect。

## 常见错误

| 现象 | 位置 | 原因 |
| --- | --- | --- |
| `Schema`：`unknown stream field` | 加载期 | `stream` 只认 `mode` / `max_events` / `max_bytes` / `fold` |
| `Schema`：`stream.mode ...` | 加载期 | `mode` 不是 `collect` / `fold` |
| `Schema`：`fold ... needs stream.fold` | 加载期 | `mode: "fold"` 没给 `acc`/`chunk` |
| `Schema`：`fold is only valid ...` | 加载期 | `collect` 带了 `fold` |
| `Schema`：`fold has no event or byte cap` | 加载期 | fold 不接受 `max_events` / `max_bytes` |
| `Schema`：`stream is not supported on a looped step` | 加载期 | `stream` 与 `loop` 同用 |
| `flow.loop`：`repeat cannot be combined with loop or stream` | 加载期 | `repeat` 与 `loop` / `stream` 同用 |
| `Map`：`/input is not in scope in a fold expression` 等 | 加载期 | fold 只读 `/acc` / `/chunk` |
| `Limit`：`max_events` / `max_bytes` 越界 | 加载期 | 见上面的范围 |
| step `implementation_error` / `never` | 运行期 | collect 超限、fold 表达式错误、fold acc 超 1 MiB |
