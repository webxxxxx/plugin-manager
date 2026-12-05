# 分类是作者声明的展示元数据

## Decision

- 分类（`category`）只用于商城与编辑器的分组/筛选，**不参与任何调用判定**。所以宿主不维护词表，只校验形态：`^[a-z][a-z0-9-]{0,31}$`（小写 ascii、连字符分隔、≤32 字符）。
- 声明位置跟产物走：插件清单顶层 `category`（与 `desc` 同级），flow/服务定义顶层 `category`（同样与 `desc` 同级）。capability contract 不承载分类——一个插件不该按能力拆进多个分类。
- 投影永远不返回 null，按「声明值 → `builtin` → `other`」三档：
  - 作者声明了什么就用什么；
  - 内置能力（`file` / `script` / `url` / `svc`）由宿主声明为 `builtin`，按载体标签 `impl_ref.tag == "builtin"` 判定，不靠 id 列表；
  - 其余没声明的一律是 `other`。
- 三个出口同一口径：`flow.targets[].category`（**替换**原来的 file/script/url/plugin/flow/core 六个派生值）、`/api/v1/services` 摘要、插件详情视图。摘要投影被多处复用，所以 `svc status --json`、`svc list` 的 JSON 与控制台快照也会带这个键——同一份 `Status`，不是第四、第五套口径。
- 不 bump 清单 schema、不加 `minSvcd`：清单与服务定义顶层都不启用 `deny_unknown_fields`，旧宿主会安静忽略 `category`，旧包在新宿主落到 `other`。分类是展示元数据，旧宿主少一个分组不是兼容事故。
- `builtin` 是宿主保留值：插件或流声明它按校验失败报错，否则分组会撒谎。
- 跨仓（`webxxxxx/plugins`，本仓只定契约、不排期）：目录行 `docs/plugins.json` 带 `category`（生成器从包清单抄，缺省 `other`），`search(kind:"plugin")` 增加可选 `category` 做**服务端**过滤——客户端在分页之后筛会漏掉后续页的同类。

## Consequences

- 分类语义从「载体类型」变成「作者声明的领域」：原先按 file/script/url 分组的地方要改口径。#517 的编辑器仍是原型，没有生产消费者，改动可承受。
- 内置能力全部落 `builtin`，编辑器第一屏会把 file/script/url 放进同一组。想细分时由宿主给自己声明更细的值即可，不需要改协议。
- 新增分类不需要发版；代价是词表靠目录数据与文档收敛（例如 `network` 与 `networking` 可能并存），宿主不做这门编辑裁判。
- 形态错误在加载期报：清单走 `Problem::Invalid`（错误点名 `category` 与值），定义报 `flow.category: …`；`flow.validate` 与控制面拿到同一个 code。exec core 定义与 flow 定义共用这条解析路径，所以前者的错误码也是 `flow.category`——它表示「flow 模块的校验」，不是「只有 flow 能用这个字段」。
- 分类不占 run 预算、不进 `flow_max_steps_per_run`：它只在加载时读写一次。
