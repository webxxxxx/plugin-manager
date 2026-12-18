# 编辑器拖入描述符与共享表单 schema 契约

> 实施票：[#951](https://github.com/webxxxxx/plugin-manager/issues/951)。规格见
> [webxui#135](https://github.com/webxxxxx/webxui/issues/135)。
> 本文是 webxui（以及其它编辑器）消费的稳定只读契约；契约字段、共享表单子集与
> 共享夹具位置以本文为准。

## 1. 只读描述符接口

`GET /api/v1/editor/descriptors`（无请求体，和 `/api/v1` 其余管理路由同一准入）。
背后的只读控制方法是 User 档的 `flow.descriptors`（MCP 工具 `svcd.flow_descriptors`）。
一次返回当前 daemon 可拖入的插件能力与 flow：

- **插件能力**：来自 registry 里的 `Kind::Plugin` 服务，每项能力一行（不含
  `svcd.*` 管理工具、内置 `svc`/`file`/`script`/`url` 服务；它们可作为 flow 的
  依赖出现在 `flows[].dependencies` 里）。复合应用包（`impl_ref.tag=component`）的
  聚合能力不在此列表显示，仍可被内部 flow 使用。
- **flow**：来自 flows 目录里**通过当前校验**的定义（结构 + 部署档 + 跨 flow
  递归组 + 能力目录）；无效 flow 不出现在描述符里，仍留在 `GET /api/v1/flows`
  的 roster 中带 `valid=false` 与 `issues`。
- 只读：不写定义、不起 run、不改任何运行状态。
- 无 `flow` feature 的构建里该路由与其它 flow 路由一样回 404；描述符接口需要
  flow 领域才能列出 flow。

### 1.1 顶层响应

```json
{
  "version": 1,
  "platform": "<当前宿主 target triple>",
  "capabilities": [],
  "flows": []
}
```

| 字段 | 含义 |
| --- | --- |
| `version` | 描述符契约版本，当前为 `1` |
| `platform` | 生成这份描述符的 daemon 宿主平台（`x86_64-pc-windows-msvc` 等） |
| `capabilities` | 插件能力描述符数组，按 `plugin`、`name` 排序 |
| `flows` | flow 描述符数组，按 flow id 排序 |

### 1.2 能力描述符（`capabilities[]`）

```json
{
  "kind": "capability",
  "plugin": "fixture",
  "pluginName": "夹具插件",
  "name": "echo",
  "desc": "回显输入",
  "version": "1.0.0",
  "uses": "fixture.echo@1",
  "address": "fixture.echo",
  "inputSchema": { "type": "object", "properties": {} },
  "outputSchema": { "type": "object", "properties": {} },
  "action": {
    "function": "capability.invoke",
    "method": "POST",
    "path": "/api/v1/call",
    "address": "fixture.echo"
  },
  "platforms": ["x86_64-unknown-linux-musl"]
}
```

| 字段 | 含义 |
| --- | --- |
| `plugin` | 插件 id（服务 id） |
| `pluginName` | 插件展示名（缺省回落到插件 id） |
| `name` | 能力名 |
| `desc` | 能力描述 |
| `version` | 插件版本 |
| `uses` | flow 里的目标地址 `<plugin>.<capability>@<major>` |
| `address` | 调用名 `<plugin>.<capability>`（`POST /api/v1/call` 的 `name`） |
| `inputSchema` / `outputSchema` | 能力的入参 / 出参 JSON Schema（缺省为 `null`；不做子集裁剪，编辑器对子集外关键字降级为 JSON 文本域） |
| `action.function` | 固定宿主函数 `capability.invoke` |
| `action.method` / `action.path` | 动作桥实际调用的 HTTP 方法 / 路径 |
| `action.address` | 与顶层 `address` 相同，供动作桥直接取用 |
| `platforms` | 该插件声明的目标平台（取自已安装 manifest 的 `platform`；读不到 manifest 时回落当前宿主平台） |

### 1.3 flow 描述符（`flows[]`）

```json
{
  "kind": "flow",
  "id": "fixture-flow",
  "version": "1.0.0",
  "name": "夹具流程",
  "desc": "……",
  "entry": {
    "input": { "type": "object", "properties": { "topic": { "type": "string" } } }
  },
  "forms": {
    "human": [
      { "node": "ask", "schema": { "type": "object", "properties": {} } }
    ],
    "wait": [
      {
        "node": "confirm",
        "signal": "confirmed",
        "schema": { "type": "object", "properties": {} },
        "derived": false
      },
      {
        "node": "derived",
        "signal": "derived",
        "schema": { "type": "object", "properties": { "note": {} } },
        "derived": true
      }
    ]
  },
  "action": {
    "function": "flow.start",
    "method": "POST",
    "path": "/api/v1/runs",
    "address": "fixture-flow",
    "version": "1.0.0"
  },
  "bindings": [
    {
      "uses": "fixture.echo@1",
      "providers": ["fixture"],
      "default": { "provider": "fixture" }
    }
  ],
  "dependencies": [
    {
      "kind": "capability",
      "uses": "fixture.echo@1",
      "service": "fixture",
      "serviceKind": "plugin",
      "capability": "echo",
      "version": "1.0.0",
      "platforms": ["x86_64-unknown-linux-musl"]
    }
  ],
  "platforms": ["x86_64-unknown-linux-musl"]
}
```

| 字段 | 含义 |
| --- | --- |
| `id` / `version` | flow 文档的 id 与版本 |
| `name` | `meta.title`；为空时用 flow id |
| `desc` | `meta.desc`，缺省为空串 |
| `entry.input` | 入口 `contract.input`（原样 JSON Schema；入口表单只取共享表单子集，子集外字段由编辑器降级；编辑器表单的类型映射见 §2.2） |
| `forms.human[]` | 所有 `human` 节点：`{node, schema}`，`schema` 为 `form.schema` 原样 |
| `forms.wait[]` | 所有 `for.signal` 的 `wait` 节点：`{node, signal, schema, derived}`；声明了显式 `form.schema` 时 `schema` 为显式 schema 且 `derived=false`，未声明时 `schema` 为下游引用推导的 `signal_schema`（无下游引用为 `null`）且 `derived=true`。`for.duration_ms` 的 wait 没有表单，不列入 |
| `action.address` | 起 run 用的 flow id；`action.version` 是同版本 pin |
| `bindings[]` | 普通 flow：文档里每条 `uses`（含 region / recursion 的 body）的绑定需求：`uses`、当前可用 provider id 列表 `providers`、唯一 provider 时的默认 `default: {"provider": id}`（多个或没有时为 `null`）。`POST /api/v1/runs` 的 `bindings` 形如 `{"<uses>": {"provider": "<id>"}}`。固定 bindings 的 flow（见 `fixedBindings`）返回空数组，客户端起 run 时省略 `bindings` 或传 `{}` |
| `fixedBindings` | 可选；只出现在定义自带固定 bindings 的应用 flow 上，值就是文档里的 `bindings`（`{"<uses>": {"provider": "<id>"}}`）。它也计入 flow 内容（revision 随它变化）；客户端不要把它回填成起 run 的 `bindings` |
| `dependencies[]` | 依赖闭包（见下） |
| `platforms` | 平台支持（见下） |

`dependencies[]` 的每项带 `kind`：

- `kind: "capability"`：flow 里某条 `uses` 的候选 provider；
  字段 `uses`、`service`、`serviceKind`（`plugin` / `core` / `builtin` / `management`）、
  `capability`、`version`、`platforms`。
- `kind: "plugin"`：provider 插件 manifest 的 `dependencies` 传递闭包；
  字段 `id`、`serviceKind`（存在时）、`version`（未注册为 `null`）、`platforms`、
  `available`。
- `kind: "flow"`：`subflow` 节点递归展开引用的子 flow；
  字段 `id`、`version`、`platforms`。同一依赖只出现一次，子 flow 自身的依赖也展开。

`platforms` 的算法：宿主提供的 `core` / `builtin` / `management` 能力不限制平台；
`plugin` 能力与插件依赖取已安装 manifest 的平台，flow 的平台支持是这些平台与
子 flow 平台支持的交集。闭包内没有任何插件依赖时，取当前宿主平台
（描述符由当前 daemon 生成）。交集为空表示当前依赖组合没有公共平台。

## 2. 共享表单 schema 子集

服务端与编辑器共用同一份子集（真源：`src/flow/form.rs`），用于
`human.form.schema` 与 `wait` 显式 `form.schema`（以及 `contract.params` 的运行时
校验）。能力 `inputSchema` 与 flow `contract.input` 是普通 JSON Schema，不做子集
裁剪；编辑器遇到子集外关键字把该字段降级为 JSON 文本域并提示。

支持的断言关键字：

- `type`：`string` / `number` / `integer` / `boolean` / `object` / `array` / `null`，
  或它们的数组（联合类型，如 `["string", "null"]`）；
- `properties` / `required` / `additionalProperties`（只支持布尔）；
- `items`（单个 schema）/ `minItems` / `maxItems`；
- `enum` / `const`；
- `minLength` / `maxLength`；
- `minimum` / `maximum`。

支持的注解关键字（允许出现、不参与校验）：`title`、`description`、`default`；
既有实现一直放行的其它 JSON Schema 注解 `examples`、`$comment`、`deprecated`、
`readOnly`、`writeOnly`、`format` 也保持允许。

不支持的断言关键字（`oneOf` / `anyOf` / `allOf` / `not` / `$ref` / `pattern` 等）
在服务端 fail-closed：`flow validate`、保存定义与 run 起点都会拒绝，并给出定位
到关键字的 path（如 `/graph/nodes/ask/form/schema/oneOf`）与 issue code
（human 为 `flow.human.form`，wait 为 `flow.wait.form`）；`supported` /
`check_schema` 的单元测试覆盖接受与拒绝两类。

### 2.1 wait 显式表单

`for.signal` 的 `wait` 节点支持可选显式 `form.schema`（结构同
`{"form": {"schema": {...}}}`，复用上面的子集；`for.duration_ms` 声明 `form`
在加载期拒绝，code `flow.wait.form`）。语义：

- 声明后：加载期校验 schema 子集；引擎在 signal 投递时按它校验 payload（不合法
  返回 `invalid_input`，run 保持原暂停）；run 暂停视图 / `run.paused` 事件的
  `form` 字段携带该显式 schema，`signal_schema` 不再推导；
- 未声明：行为保持原样，暂停视图 / 事件的 `signal_schema` 由下游
  `/nodes/<node>/out` 引用推导，signal payload 不做额外类型校验。

### 2.2 编辑器输入参数表单（`contract.input`）

控制台 v4 编辑器把对象形态的 `contract.input` 渲染成字段表单，常用字段类型仍写回
普通 JSON Schema（落在上面的共享表单子集内）：

| 表单字段类型 | 写回的 schema |
| --- | --- |
| 文本 | `{"type":"string"}` |
| 文件 | `{"type":"string","format":"path"｜"uri"｜"binary"}`（路径 / URL / 二进制） |
| 数字 | `{"type":"number"}` |
| 多选 | `{"type":"array","items":{"type":"string","enum":[...]}}` |
| 单选 | `{"type":"string","enum":[...]}` |
| 布尔 | `{"type":"boolean"}` |

`format` 在共享表单子集里是允许的注解关键字，运行时校验不依赖它；编辑器只把它
当作文件来源的 UI 语义。单选/多选字段行下面有「选项」输入框，用逗号或换行分隔多个
选项（例如 `A, B`），保存为 `enum` 字符串数组。子集外或无法用常用类型表达的字段
（联合类型、对象、数组元素非字符串等）在表单里以「自定义」行保留原 schema，不静默
丢弃；根 schema 不是对象时退回 JSON 文本域，整份文档仍可用「查看代码」模式编辑。
`required`、`additionalProperties` 与字段的 `title`/`description`/`default` 在表单
编辑中保留。

## 3. 共享夹具

跨仓共享夹具固定在 `tests/fixtures/editor/`，webxui 直接复制或引用同一份文件：

| 文件 | 用途 |
| --- | --- |
| [`tests/fixtures/editor/form-schema.json`](../tests/fixtures/editor/form-schema.json) | 共享表单 schema 子集夹具：覆盖全部支持的断言关键字与 `title`/`description`/`default` 注解 |
| [`tests/fixtures/editor/plugin.json`](../tests/fixtures/editor/plugin.json) | 夹具插件元数据：能力 `echo` 的 `inputSchema` 就是上面这份表单夹具，带 `outputSchema` |
| [`tests/fixtures/editor/flow.json`](../tests/fixtures/editor/flow.json) | 含入口 `contract.input`、human 表单（同一份表单夹具）、wait 显式表单与未声明 wait 的 flow/2.0 样例 |
| [`tests/fixtures/editor/descriptors.json`](../tests/fixtures/editor/descriptors.json) | 上面夹具插件与 flow 对应的描述符响应样例 |

`descriptors.json` 里的 `platform` / `platforms` / 插件 `version` 是样例值
（样例用 `x86_64-unknown-linux-musl`）；实际响应取当前宿主平台与已安装版本。
其余字段、schema 与 flow 表单内容应与上面几份夹具逐字段一致；PM 的
`tests/http/editor_contract.rs` 用同一组夹具驱动 HTTP 契约测试。
