# 插件 / flow 的表单生成、自动动作、流式运行与 `.spk` 发布：现状与缺口

> 调研日期：2026-12-15（Asia/Shanghai）。
>
> 范围：`plugin-manager`（本仓，Rust `svcd`）的插件能力、flow/2.0、run 流式与人工暂停、HTTP/控制通道/MCP/插件 UI 接入面，以及 `.spk` 打包、安装与插件 UI 托管；对照 `webxui` 仓的 refine 规格与 AOT/runtime 文档。
>
> 方法：只读代码与仓内文档，不修改任何文件、不做设计拍板。事实优先引用实现；规范文档与调研提案单独标注。未在代码中实现的提案不当作现状。

## 0. 结论摘要

1. **本仓没有名为 `action` 的插件声明**。插件"动作"在数据模型里是 `manifest.capabilities[]`：每项有 `name` / `desc` / `inputSchema` / 可选 `outputSchema` / 可选 `hook`（`src/manage/model/manifest.rs:211-232`）。flow 里对应的是 `task` 节点的 `uses`，以及 `interface.capability` 的入口/输出节点声明（`src/flow/doc.rs:192-208, 292-303`）。
2. **能力 schema 目前是 JSON Schema 的值，但形态与校验强度不统一**：插件能力 `inputSchema` 没有安装期 JSON Schema 结构校验，运行时也不按它校验参数（契约 `prepare` 只查能力存在、超时与内联大小，`src/kernel/contract.rs:211-250`）；`human.form.schema` 是严格 fail-closed 的 JSON Schema 子集（`src/flow/form.rs:1-58`）；`contract.input/output` 是 JSON Schema，但 run 起点不校验 `input`；`config.schema.json` 是完全自有的字段树方言（`schema:2`，见 ADR-0035）。
3. **能力描述出口不齐**：`GET /api/v1/services` 只有状态摘要，不含能力；`GET /api/v1/plugins/{id}/manifest` 含 `capabilities[].inputSchema` 但故意省掉 `outputSchema`；`GET /api/v1/flows/targets` 是最完整的步骤目标目录（含管理工具、effect/idempotent/stream/schema）；MCP `tools/list` 与 daemon 控制面 `tools/list`/`registry.tools` 是另一份投影（`src/daemon/flow_targets.rs:81-164`、`src/manage/model/layout.rs:125-169`、`src/face/mcp_tools.rs:42-105`）。
4. **flow 不是注册表里的服务，也不存在"flow 能力"条目**。`flow.targets` 只列 management tools + registry 服务；flow 只能先读定义（`GET /api/v1/flows` / `GET /api/v1/flows/{id}/definition`），再用 `POST /api/v1/runs` 显式带 `bindings` 启动（`src/face/api/flow.rs:15-50, 318-350`；`flow.targets` 见 `src/daemon/flow_targets.rs:114-159`）。
5. **运行流能拿到人工暂停的表单，拿不到"任意节点的表单"**：SSE 新订户先收 `event: snapshot`（整个 `RunView`），随后每条 journal 事件一帧；`run.paused` 的 payload 和 `RunView` 都带 `form` / `signal_schema` / `wait_id` / `deadline_ms` / `signal` / 子 run 引用。但 `node.started` 只有节点 id、attempt、输入和 frame，没有节点 kind/uses/定义；run 的冻结文档快照也没有对外 HTTP 端点（`src/flow/event.rs:196-227, 257-315`；`src/flow/run.rs:159-249`；`src/face/run_sse.rs:100-150`）。
6. **submit/approve/signal 是异步 202**。HTTP 层只按"当前暂停且 `wait_id` 相等"做快照预检；引擎内的表单校验失败（`invalid_input`）、`not_paused`、`stale_wait` 被 worker 当成"控制动作被拒"吞掉，run 保持原状，不写事件也不回传 HTTP 错误（`src/daemon/flow_runtime/mod.rs:1144-1153`；`src/flow/engine/mod.rs:485`；`src/daemon/flow_runtime/worker.rs:165-260`）。因此**表单值非法时客户端可能拿到 202，只能从"run 仍停在同一暂停"推断**。
7. **幂等语义在引擎与 HTTP 层不一致**：引擎用 `closed_waits` 对同一 `wait_id` 的重复提交直接返回当前视图（ADR-0061 §3），但 HTTP 控制层 `awaiting()` 要求 `wait_id` 等于**当前**暂停令牌；第一次成功之后 run 已恢复/进入下一次暂停，重复提交旧令牌会得到 409（`StaleWait`/`Finished`）。跨 HTTP 的"重复提交幂等返回"不成立。
8. **流式能力只在 builtin 等宿主能力上真正开放**：插件 manifest 无法声明 `effect` / `idempotent` / `stream`，loader 一律投影成 `Write`、非幂等、`stream=false`（`src/manage/ops/scan.rs:250-270`；`src/kernel/registry.rs:300-306`）。`policy.stream` 只对声明 `stream` 的 provider 生效，且只在调用结束后折叠成值，data 块不写 journal（`src/flow/stream.rs:1-15`）。
9. **`.spk` 是严格 ustar**：`manifest.json` 必须第一个条目、`signature.json` 第二个（若签名）；Ed25519 只签 manifest 字节，manifest 的 `files[]` 以 sha256+size+mode 锁定全部载荷；trust root 在宿主 `trust.d`、不在包里（`src/manage/check/verify/tar.rs:45-145`；`src/manage/check/verify/signature.rs:54-80`；`src/manage/ops/bundle.rs:135-160`）。
10. **带界面的插件 UI 是纯静态托管**：包内 `payload/web/` 被挂在 `/plugin-ui/{id}/{token}/`，注入 `<base>`，带 ETag/no-cache/nosniff/no-referrer。页面可通过 `/plugin-ui/{id}/{token}/rpc`（只桥当前插件的 `tools/call`）、`/events`、`/ws` 与插件通信（`src/face/plugin_ui.rs:37-125`；`src/face/webui.rs:35-76, 201-280`；`src/manage/model/layout.rs:73-88`）。没有通用 postMessage 桥，也没有 A2UI runtime/Page Host/组件 catalog 服务端。
11. **webxui 与 svcd 的现有接法**：webxui 编辑器跑在 `/plugin-ui/webxui/<token>/` 的插件页面里，`PluginApi.invoke("refine")` 走插件自己的能力 RPC（非流式）；插件再经插件进程的 `svcd.call` 调 core 能力 `openai.chat`（`webxui/docs/specs/2026-12-14-ai-refine.md:54-58`；`docs/plugin-bridge.md:1-87`）。这不是 `/api/v1` 直连。
12. **缺口集中在四处**：统一且可校验的 schema 方言；一次可取全的"插件/flow 可拖拽描述符"；run 事件里补当前节点定义/表单与可回传的校验错误；`.spk` 生成与安装/授权/开发调试链路。详见 §5–§7。

## 1. 现有接口与契约地图

### 1.1 插件能力 / 动作

**manifest 声明。** `Manifest` 的必填/常用字段（`src/manage/model/manifest.rs:23-135`）：

| 字段 | 含义 / 约束 |
|---|---|
| `schema` | 只接受 `1`（`src/kernel/schema.rs:13`；`src/manage/check/verify/manifest.rs:274-282`） |
| `id` | `[a-z0-9][a-z0-9_-]{0,63}`，保留 `svc`/`svcd` 等；目录名、日志名、`/plugin-ui` 段、`<id>.<cap>` 工具前缀都用它（`manifest.rs:145-160`；`verify/manifest.rs:189-205`） |
| `name` / `version` / `desc` | 展示名（≤128 字符、无控制字符）；版本为 `x.y.z`；`desc` 在打包时要求非空（`bundle/manifest.rs:106-125`） |
| `kind` | 缺省 plugin；`core` 只能经打包/安装调用显式指定（`bundle/manifest.rs:340-348`） |
| `platform` / `protocol` | 目标三元组；协议 `1..=3`（`verify/manifest.rs:32-34`） |
| `exec` | **必填**：`path`（须在 `files[]`）、`args`、`env`、`ready`（`exec`/`port`/`notify`）、`port`/`probe_addr`（`manifest.rs:162-176`） |
| `modes` | 默认 `["service"]`；可含 `tool`（一次性 hook 模式），未知值拒绝（`manifest.rs:78-91`；`verify/capability.rs:13-32`） |
| `capabilities[]` | `name`/`desc`/`inputSchema`/可选 `outputSchema`/可选 `hook`；能力名不能为空、不能 `svc.` 前缀、不能叫 `start`、不能重复（`manifest.rs:211-232`；`verify/capability.rs:34-71`） |
| `ui` | 可选 `{type, entry?}`；`type` 为 `web`/`gui` 时提供 `payload/web/`，`entry` 默认 `index.html`；`web` 的 entry 必须在 `files[]`（`manifest.rs:378-383`；`verify/manifest.rs:260-268`；`layout.rs:73-88`） |
| `icons` | `png`/`ico`/`icns`/`svg`，路径必须在 `files[]`，总大小受限（`verify/manifest.rs:288-322`） |
| `files[]` | 每项 `{path, size, sha256, mode}`；打包器按目录重新计算，不信任手写值（`manifest.rs:385-391`；`bundle.rs:1-13`） |
| `config` / `configSchema` | 配置模板路径 + 可选 schema 路径；声明 schema 必须有配置模板、schema 必须在 `files[]`、不能与模板同文件（`verify/manifest.rs:590-608`） |
| `hooks` / `lifecycle` / `dependencies` / `compat` / `tray` / `author` / `homepage` / `detailUrl` / `license` | 可选；`detailUrl` 只允许 https（`verify/manifest.rs:119-187` 等） |

**`inputSchema` 的形态。** 类型是 `serde_json::Value`，安装/bundle 只要求存在，没有对 JSON Schema 关键字做结构校验（`manifest.rs:212-221`；`verify/capability.rs:36-71` 只做命名/投递规则；`verify/manifest.rs:376-399` 只查 hook 路径与超时）。列表投影与调用：
- `GET /api/v1/services` → `{services, cores, packages}`，每行是服务状态摘要 + `hasConfig/hasUI/hostManaged/size/icon`，不含能力（`src/face/api.rs:322-349, 543-549`；`src/face/reply.rs:107-160`）。
- `GET /api/v1/services/{id}` → `svc.status` 的 `{summary, details}`；`svcd.describe` 也是同一 `svc.status`（`src/face/api.rs:351-356`；`src/wire/control/management.rs:69-88`）。
- `GET /api/v1/plugins/{id}/manifest` → 展示字段 + `capabilities[{name,desc,inputSchema}]`；`outputSchema` 有意不投影给详情对话框（`src/manage/model/layout.rs:125-169`；`src/face/api.rs:590-602`）。
- `GET /api/v1/flows/targets[?service=]` → `{targets:[{service, capability, version, major, desc, effect, idempotent, stream, state, kind, category, hostManaged, inputSchema?, outputSchema?}]}`；`svcd.*` 也在这里（`src/daemon/flow_targets.rs:81-164`；`src/face/api/flow.rs:175-184`）。
- MCP `tools/list` / daemon `registry.tools`：每个插件的 `<id>.start`、每个能力的 `<id>.<cap>`（带 `inputSchema`、可选 `outputSchema`），另加固定管理工具 `svcd.*`（`src/face/mcp_tools.rs:42-135`；`src/daemon/tools.rs:18-25`）。MCP 的 `inputSchema` 对缺失的插件 schema 写成 `null`。
- `POST /api/v1/call`：body `{name:"<service>.<capability>", arguments:{...}}`；成功返回能力值（或 raw 结果），失败映射 400/404/502（`src/face/api/call.rs:16-80`）。它走阻塞控制调用，**不提供事件流**。
- 控制通道 `registry.call` / `tools/call` 与非 MCP 的 CLI 走同一 daemon 分发；MCP 调用结果按 MCP envelope 投影（`src/face/mcp_tools.rs:169-240`；`src/daemon/tools.rs:80-225`）。
- 插件进程调宿主 core 能力走自己的 stdio：`svcd.call`，带 `SVCD_PLUGIN_TOKEN`；只能调 core 能力，不能调管理工具、不能插件间互调（`docs/plugin-bridge.md:1-87`；`src/face/webui.rs:35-76` 是页面侧 RPC，不同层）。

**调用与错误形态。** HTTP 管理面统一错误信封 `{error:{code,message}}`，部分挂 `X-Request-Id` 调用号（`src/face/reply.rs:43-58`）。能力调用的参数/结果大对象用 `$blob`（参数）与 `$blobPath`（结果），超过 1 MiB 控制帧的内容走 blob store；HTTP 上传 `POST /api/v1/blobs`，下载 `GET /api/v1/blobs/{id}`（`docs/plugin-blob.md:13-17, 38-61, 333-360`）。插件能力的 `effect/idempotent/stream` 在 manifest 不能声明，loader 投影为 `Write/false/false`（`src/manage/ops/scan.rs:262-270`）。

**配置表单（与能力 schema 不同）。** 配置 schema 是自有方言：`schema:2` + `format`（json/ini/yaml/toml/text）+ `fields` 树 + `definitions/ref` + 数组节点 + `secret`/`titleKey` 等 UI 关键字（`src/manage/model/config_schema/v2.rs:20-60`；ADR-0035 §Decision）。服务端 `GET/PUT /api/v1/config/{id}/form` 负责字段值/校验/写回，无 schema 时回退原文（`src/face/api.rs:167-171`；ADR-0034）。

### 1.2 flow/2.0 定义、校验与读写

**顶层文档。** `ir/id/version/meta/contract/interface/const/graph/extensions/requires/layout`，未知字段拒绝；只认精确 `flow/2.0`（`src/flow/doc.rs:15-42`）。
- `contract`：`input` / `output`（JSON Schema 值）、`params`（`{schema, default}`）、`secrets`、`effect`、`idempotent`、`limits`、`requirements`、`recursion`（`src/flow/doc.rs:55-76`）。`contract.input` 是 run 的**入口输入** schema；没有 `interface.input` 字段。`params` 在起跑由 `form::check` 按同一人工表单子集解析/校验（`src/flow/params.rs:1-63`）；`contract.input` 在 mapping 校验里作为 `/input` 的根 schema 被引用，但 **run 起点不按它校验 `input`**（`src/flow/validate/mapping.rs:160`；`src/daemon/flow_runtime/mod.rs:271-344` 只解析把 params/bindings，不校验 input）。
- `interface`：可选 `capability{name, entry, output?}` + `triggers[]`（`schedule`/`interval`）；loader 校验 `entry`/`output` 节点存在、触发器形状与 cron/interval 范围（`src/flow/doc.rs:192-222`；`src/flow/validate.rs:127-207`）。flow **不会**因 `interface.capability` 进入 registry、MCP tools 或 `flow.targets`；`interface.capability.output` 用于选择 run 最终输出节点，否则取 body sink（`src/flow/engine/execute.rs:104-119`）。
- `graph`：节点 kind 为 `task`/`value`/`region`/`subflow`/`recursion`/`human`/`wait`/`opaque`；边 `{from,to,on,when,port}`，条件在边上（`src/flow/doc.rs:224-243, 517-538`）。`task.uses` 为 `<service>.<cap>@<major>`，`in`/`out` 是映射/表达式，`policy` 含 timeout/retry/cache/stream/gate（`src/flow/doc.rs:292-303, 480-509`）。
- `human`：`form.schema`（JSON Schema 对象）+ `timeout_secs` + `on_timeout: fail|cancel` + 可选 `out`（`src/flow/doc.rs:422-446`）。`wait`：`for: {duration_ms}` 或 `{signal}`，无表单、无 `out`（`src/flow/doc.rs:448-461`）。
- 校验分三步：schema 形状 → 部署档限制 → 编译 Plan；`flow validate` 与 `POST /api/v1/flows/validate` 同一套（`README.md:148-153`；`src/flow/loader.rs`）。但 `validate_human` 只检查 `form.schema` 是对象，**不检查它是否落在引擎支持的 JSON Schema 子集内**（`src/flow/validate.rs:803-815`）；子集检查在 `engine::prepare` 才做（`src/flow/engine/mod.rs:1031-1038`），这时 run 已经 `run.queued` 并被接受，失败会写成 `run.failed`。

**管理面 HTTP 路由**（`src/face/api/flow.rs:15-82`）：

| 路由 | 行为 |
|---|---|
| `GET /api/v1/flows` | roster 数组：`id/version/valid/issues/triggers/revision/updated_at/armed`（`src/daemon/flow_api.rs:27-52`） |
| `GET /api/v1/flows/{id}/definition` | `{id, definition, revision, updated_at, valid, issues}`（`src/daemon/flow_api.rs:53-75`） |
| `PUT /api/v1/flows/{id}/definition` | 校验后原子写；`definition.id` 必须等于路径；替换已有定义必须带 `If-Match`（revision），新建可省略（`src/face/api/flow.rs:207-229`；`src/flow/store.rs:114-187`） |
| `POST /api/v1/flows/{id}/rename` | `{to, definition?, revision?}`，也接受 `If-Match`；先写新文件再删旧文件（`src/face/api/flow.rs:231-276`） |
| `POST /api/v1/flows/validate` | 只校验不落盘，body 是定义；返回 `{issues, plan}`，有 issue 仍是 200（`src/daemon/flow_api.rs:183-207`） |
| `PUT /api/v1/flows/{id}/armed` | 触发器旁路开关（`src/face/api/flow.rs:289-304`） |
| `DELETE /api/v1/flows/{id}` | 有未结束 run 时 409；否则删定义+终态 run 数据（`src/flow/store.rs:246-259`；`src/daemon/flow_api.rs:152-182`） |
| `GET /api/v1/flows/targets` | 可命中 `uses` 的目标目录（见 §1.1） |
| `POST /api/v1/runs` | 起 run：`{flow, version?, input?, params?, bindings, trigger?}`，`bindings` 必填（可为 `{}`，仅在文档没有外部调用时成立）；返回 202 `{run_id}`（`src/face/api/flow.rs:318-350`；`src/daemon/flow_api.rs:209-229`） |

对应控制方法为 `flow.defs` / `flow.def` / `flow.def.put` / `flow.def.rename` / `flow.def.delete` / `flow.def.validate` / `flow.def.arm` / `flow.targets` 等（`src/face/flow_control.rs:138-280`；`docs/flow-semantics.md` §9）。

### 1.3 run 生命周期、事件与人工提交

**run 的读接口**（`src/face/api/flow.rs:50-81, 370-467, 480-632`）：
- `GET /api/v1/runs?flow=&limit=`：roster 数组，`RunView.trim_for_list()` 后不带节点表、输入、输出、form（`src/flow/run.rs:335-343`）。
- `GET /api/v1/runs/{id}`：`RunView::wire()`；节点表、输出 500 字符预览 + `truncated` 标记（`src/flow/run.rs:378-439`）。
- `GET /api/v1/runs/{id}/input`：起跑时的 input/params/绑定/trigger（`src/daemon/flow_runtime/mod.rs:620-634`）。
- `GET /api/v1/runs/{id}/content?node=`：按需取完整输出，返回 `{kind:"json",value}` 或 `{kind:"blob",digest,bytes}` / `{kind:"empty"}`（`src/face/api/flow.rs:391-426`）。
- `GET /api/v1/runs/{id}/blobs/{digest}`：直接读 run 的 blob 目录，流式发送并支持单段 Range（`src/face/api/flow.rs:428-462`）。
- `DELETE /api/v1/runs/{id}` / `DELETE /api/v1/runs` / `DELETE /api/v1/flows/{id}/runs`：删除已结束 run；运行中的拒绝/跳过（`src/face/api/flow.rs:464-478`；`src/daemon/flow_runtime/mod.rs:790-880`）。
- 控制动作：`POST /api/v1/runs/{id}/{cancel,pause,continue,compact,submit,approve,signal,recover,retry}`；除 `recover`/`retry` 等细节外均异步接受，成功 202 `{run_id, accepted:true}`（`src/face/api/flow.rs:480-632, 645-652`；`src/daemon/flow_api.rs:332-334`）。

**`RunView` 的暂停视图字段**（`src/flow/run.rs:159-249`）：`status`、`pause_reason`（`gate|wait_input|wait|interrupted|manual|journal_limit`）、`pause_node`、`wait_id`、`form`、`signal_schema`、`deadline_ms`、`signal`、`child_run`、`child_wait_id`、`journal_limit`、`children`、`approved`、`closed_waits`、`input`、`params`、`requested_bindings`、`bindings`、`nodes`（每节点 `NodeView{state,attempts,started_at,finished_at,input,...,frame,...,output/blob/preview,truncated,pruned,error}`）、`output/blob/preview/truncated/pruned/error/partial`、`last_seq` 等。`wait` 暂停时 `signal_schema` 由引擎扫描下游 `/nodes/<node>/out[...]` 引用推导成 `{type:"object",properties:...}`，字段不带类型约束（`src/flow/engine/schema.rs:1-80`）。**定时 `wait`** 在 `RunView::wire()` 与 list 投影中被改写为 `running` 并清掉 `pause_reason/pause_node/wait_id`，但 journal 里仍写 `run.paused(wait)` 以支持重启重新武装（`src/flow/run.rs:345-364`；ADR-0065 / docs/flow-semantics §4 #861）。带 `signal` 的 wait 仍报 `paused`。

**事件源与投影。** journal 是唯一权威：事件带 `v/seq/at/run_id` + `type` + `payload`，事件类型为 `run.queued` / `run.bound` / `run.started` / `run.paused` / `run.resumed` / `run.retried` / `run.succeeded` / `run.failed` / `run.cancelled` / `node.started` / `node.attempt_failed` / `node.succeeded` / `node.failed` / `node.skipped` / `node.recovered` / `output.pruned` / `journal.truncated`（`src/flow/event.rs:72-157`）。`RunView` 由事件序列物化（`src/flow/run/apply.rs`；`src/flow/run.rs:1-5`）。`node.started` 含 `node/attempt/admission/input/input_blob/frame/frame_blob`，没有节点定义、kind、uses 或表单（`src/flow/event.rs:257-315`）。`run.paused` 含 `reason/node/wait_id/form/deadline_ms/signal/signal_schema/child_run/child_wait_id/journal_limit`（`src/flow/event.rs:196-227`）。大输出超过 `flow_output_inline_bytes` 写 blob，事件只留 `blob + preview`；视图还有 256 KiB preview / 512 KiB inline 预算（`src/flow/event.rs:37-47`；`src/flow/run.rs:143-155`）。

**SSE 端点和流形态**（`src/face/run_sse.rs`；`src/flow/feed.rs`）：
- `GET /api/v1/runs/{id}/events`：`text/event-stream`，`Last-Event-ID` 是 journal `seq`。新订户（无 `Last-Event-ID`）先收到 `event: snapshot`（`data` 是 `RunView::wire()` JSON，无 `id`），随后 replay 之后的 journal 事件，再增量读进程内事件环；续传点被 compact 掉时退回全量重放+快照。每个事件帧 `event: <type>`、`data: <Event JSON>`、`id: <seq>`；`journal.truncated` 不发给客户端；15s ping（`src/face/run_sse.rs:100-150, 294-319`；`src/flow/feed.rs:15-66`）。
- `GET /api/v1/flows/events`：编排页的 SSE，数据来自 `ConsoleHub` 的 `{services, packages, flows: [], runs: [roster]}` 快照，不是 per-run journal 流（`src/face/console_sse.rs:1-6, 102-110`；`src/daemon/console_events.rs:1-30`）。
- `GET /api/v1/ws`：控制台唯一实时 WebSocket，同样是 `ConsoleHub` 快照；有 `Origin` 同源检查，cookie 认证必须带 `Origin`（`src/face/api.rs:251-291`）。
- 控制台 `flows.js` 用 `fetch` 读 SSE 并手带 `Last-Event-ID`，另有 1–2s 轮询兜底（`src/assets/console/modules/flows/flows.js:3974-4050`）。

**提交/审批/信号与子流**（对应 `/submit`、`/approve`、`/signal`）：
- HTTP 层：submit 收 `{wait_id, values}`（values 必须是对象）、approve 收 `{wait_id}`、signal 收 `{wait_id, payload?}`；先做快照校验再投递，返回 202（`src/face/api/flow.rs:526-586`；`src/daemon/flow_runtime/mod.rs:673-708, 928-936`）。快照校验见 `awaiting()`：必须 `Paused` 且 `wait_id == 当前 wait_id`，否则 `StaleWait`/`Finished`/`NotPaused`，映射成 409（`src/daemon/flow_runtime/mod.rs:1144-1153`；`src/daemon/flow_api.rs:365-411`）。
- 引擎：`submit` 先看 `closed_waits`，再 `require_wait(WaitInput, wait_id)`；按 `form.schema` `form::check` 校验，失败为 `EngineError::Rejected(invalid_input)`，不写任何事件；通过则写 `node.succeeded`、再驱动 run（`src/flow/engine/mod.rs:439-510`）。`approve` 写 `run.resumed` 并驱动（`src/flow/engine/mod.rs:512-545`）；`signal` 检查等待类型与信号名后把 payload 原样作为节点输出（**不按 `signal_schema` 做类型/必填校验**，`src/flow/engine/mod.rs:547-610`）。worker 将 `EngineError::Rejected` 视为"动作被拒"，run 保持当前视图，不落事件、不回传（`src/daemon/flow_runtime/worker.rs:165-245`）。
- 暂停/恢复语义：gate 批准按逻辑节点记入 `approved`；每次 `run.resumed` 把当前 `wait_id` 放入 `closed_waits`；提交/信号/超时在暂停节点写 `node.succeeded`/`node.failed`，再由引擎继续；崩溃窗口通过"暂停节点已结算但缺 `run.resumed`"补写恢复（ADR-0061 §1–§3；`src/flow/run/apply.rs:60-115`）。
- human 超时：`on_timeout: fail` 结算节点失败、`cancel` 落 `run.cancelled`（`src/flow/engine/mod.rs:342-385`）；`wait.for.duration_ms` 到点由 worker 自己结算，`wait.for.signal` 等 `/signal`（`src/flow/engine/mod.rs:387-435`）。
- 子流：父 `run.paused` 的 `pause_node` 是父 subflow 节点，`child_run`/`child_wait_id` 指向子 run；非 interrupted 时父 `wait_id = "<child_run>#<child_wait_id>"`，`form`/`deadline_ms`/`signal` 从子暂停复制；在父 run 入口提交/批准/信号/恢复会按 `child_run` 逐层路由到子 run（ADR-0062 §4；`src/flow/engine/mod.rs:439-610`；`docs/flow-subflows.md` §暂停）。子 run 由父引擎驱动，daemon 重启只恢复根 run；父 run 取消级联子 run（ADR-0062 §6；ADR-0065 §3）。
- 取消/恢复/续跑：`flow.runs.cancel` 清暂停令牌并落取消；`pause`/`continue` 只对 running / `paused(manual)`；`recover` 只对 `paused(interrupted)` 的节点 `retry|fail|success`；`retry` 只接受 failed 的顶层节点、下游重跑；`compact` 只对 `paused(journal_limit)`；`journal_limit` 默认 `pause`（ADR-0065 §8, §13；docs/flow-semantics §4）。
- journal 与恢复：每条 run 一个或多个 append-only 段 + snapshot；起跑先冻结 `<run>.flow.json` 再写 journal；子 run 写 `<run>.parent`；重启重放 `queued` 重排、`paused` 恢复等待、`running` 未知在飞写 `paused(interrupted)`（docs/flow-semantics §6；ADR-0065 §3）。

### 1.4 鉴权、同源与本地访问方式

- **HTTP 管理面**（`/api/v1`、`/mcp`、`/static`、`/plugin-ui` 外层）由 bind 推导：回环监听无需凭据；非回环需要 `auth_passwd` 的 Bearer 或登录 cookie。`GET /api/v1/auth` 报 `authRequired/passwordSet`（ADR-0010；`src/server/auth/admission.rs:35-64`；`src/face/api.rs:508-529`）。
- **cookie 写**：`POST/PUT/PATCH/DELETE` 必须带同源 `Origin` 且 `X-Svcd-Csrf: 1`；非回环的 `/api/v1`、`/mcp`、`/plugin-ui` 都走同源检查（`src/face/api/dispatch.rs:131-141`；`src/server/http/model.rs:502-527`；`src/face/install/upload.rs:79-118`）。`/mcp` 与 `/plugin-ui` 的 WebSocket/SSE 也有同源或 Origin 校验（`src/server/mcp/transport.rs:42-45, 111-118`；`src/face/plugin_streams/mod.rs:57-75, 87-160`）。
- **本地控制通道**：User/Admin 两个端点按方法分派，但 ADR-0043 之后**本地用户均可连**；本机 HTTP 回环、`/mcp`、控制通道给出同一份管理权限。`svc`/桌面托盘走控制通道（ADR-0043；`docs/user-mode.md:43`）。
- **插件 UI token**：`POST /api/v1/plugins/{id}/ui-token` 现签 1 小时、绑定 plugin id 的随机 token，返回 `{token,url,expiresIn}`，URL 为 `/plugin-ui/{id}/{token}/`；静态资源、`/rpc`、`/events`、`/ws`、`/raw` 都检查 token+id；token 不写 cookie；HTML 响应带 `Referrer-Policy: no-referrer`（`src/face/api.rs:383-405`；`src/server/auth/lan.rs:175-209`；`src/face/plugin_ui.rs:110-125`；`src/face/webui.rs:269-280`）。
- **CORS**：本次检索源码未发现 `Access-Control-*` 响应头，相关端点以 `same_origin` 拒绝跨源（`src/server/http/model.rs:511-527` 等）。浏览器里第三方编辑器不能直接跨源 `fetch` 管理 API，必须与 svcd 同源，或经同源反代/插件 UI 承载。**没有通用 postMessage 桥**：浏览器控制台用同源 iframe 打开插件 UI（无 `sandbox` 属性），只特判 `svcd:close-plugin-window` 消息；桌面壳用独立 WebView 窗口打开同一 URL（`src/assets/console/modules/base/core.js:487-519`；`docs/adr/0037-console-store-seam.md:23-28`）。

### 1.5 与自动表单 / 自动动作直接相关的现状

- 控制台 v4 编辑器已能把左侧能力行拖到画布，生成 `task` 节点并填 `uses`：`addFromRow` 把 `{service,capability,major}` 规范成 `<service>.<capability>@<major>`；它也支持 MCP 工具行与 flow 行（`src/assets/console/modules/editor-v4/interaction.js:208-235, 580-590`；`editor.js:1236-1280`）。但 `task.in` 仍是空对象 `{}`，没有根据 `inputSchema` 自动生成映射/表单（`interaction.js:211-213`；`schema.js:232`）。
- 控制台人工节点属性编辑器只支持 `string/number/integer/boolean/object/array` 字段名、类型、标题、必填与 `additionalProperties` 开关（`src/assets/console/modules/editor-v4/view.js:1548-1620`），与引擎接受的子集（还支持 enum/const/min/max/items 等）不完全一致；本地校验对 `human.form.schema` 只查是否对象（`src/assets/console/modules/editor-v4/validate.js:592-601`）。
- 控制台运行面板已有"从 `form.schema` 生成字段"的渲染：读取 `properties`/`required`/`enum`/`type`/`title`/`description`（`src/assets/console/modules/flows/flows.js:3100-3165`）；`run.paused(wait_input)` 用 `run.form`，`wait` 若 `signal_schema` 有字段则同样生成字段并提交 `/signal`，否则裸 JSON（`flows.js:3030-3065, 3314-3345`）。它只覆盖**暂停时**的表单，不覆盖任意 task 节点。
- 仓库中关于通用 UI 的 `docs/research/2026-12-08-general-ui-framework.md`（PageManifest、Page Host、`/s/{slug}/session|events|actions`、human 表单即 `run.paused` 自带 `form`，不必额外拉接口）是**调研提案**，代码里没有 `PageManifest`/`/s/`/A2UI Page Host 实现（全仓检索只有 docs 命中）。该文也已指出本仓无 `jsonschema`/`schemars` 依赖，校验器需自写子集或评估引入新依赖（`docs/research/2026-12-08-general-ui-framework.md:120-126, 986-1004, 1090-1105`）。

## 2. 关键数据形态（速查）

| 对象 | 权威定义 | 关键事实 |
|---|---|---|
| 插件能力 | `manifest.rs:211-232`；`kernel/contract.rs:58-75` | `inputSchema` 原样 `Value`；无 effect/idempotent/stream 声明；`outputSchema` 仅声明投影，不校验结果 |
| 管理工具 schema | `wire/control/management.rs:43-62` | 静态 JSON Schema 字符串；投影到 MCP 与 `flow.targets`；带 `tier/effect/idempotent` |
| flow `contract.input` | `flow/doc.rs:57-76` | JSON Schema；映射校验的 `/input` 根；起跑不校验运行输入 |
| flow `contract.params` | `flow/doc.rs:78-84`；`flow/params.rs` | `{schema, default}`；按 `form::check` 子集在起跑校验 |
| `human.form.schema` | `flow/doc.rs:422-438`；`flow/form.rs:1-58` | 只允许 `type/enum/const/properties/required/additionalProperties/items/minLength/maxLength/minimum/maximum/minItems/maxItems`；注解关键字忽略；其他断言（`$ref/oneOf/anyOf/allOf/not/pattern`）在 run 起点拒绝 |
| `wait` 输出 schema | `flow/engine/schema.rs:1-80` | 从下游引用推导的字段树，无类型/必填；只用于展示，不参与 signal 校验 |
| 配置 schema | `manage/model/config_schema.rs:224-310`；`v2.rs` | `schema:1|2`、`format`、`fields/definitions/ref`；不是 JSON Schema |
| run 事件 | `flow/event.rs:72-340` | `v:1`、`seq`、`at`、`run_id`、`type`、`payload`；barrier 事件列表见 `is_barrier()` |
| `RunView` | `flow/run.rs:159-249` | run 事件投影；列表经 `trim_for_list`；HTTP/SSE 经 `wire()` 裁 preview 500 字符 |
| `.spk` manifest | `manifest.rs:23-135` | `schema=1`；`id/name/version/desc/platform/protocol/exec/files` 必填；`ui/capabilities/...` 可选 |

## 3. 流式与人工提交时序

以一次人工暂停为例（根 run，无子流）：

1. **启动**：`POST /api/v1/runs` 带 `flow/input/params/bindings` → daemon 校验文档（结构+部署档+递归组）、解析 bindings、预检每条 `uses` 的 provider、解析 params、编译 Plan、做 `flow_max_runs` 准入 → 冻结 `<run>.flow.json` → 写 `run.queued` → 起 worker 线程 → HTTP 202 `{run_id}`（`src/daemon/flow_runtime/mod.rs:271-344`；`src/daemon/flow_runtime/worker.rs:82-120`）。**此时不校验 `contract.input`**。
2. **执行**：worker 从 journal 恢复视图，engine `drive` 解析/准备节点并 `run.started`，逐节点写 `node.started`（含输入与 frame）→ 调 provider → 写 `node.succeeded`/`node.failed`；事件经 `RunLog::watch` 同步更新内存视图并发布到事件环（`src/daemon/flow_runtime/worker.rs:82-120`；`src/flow/engine/mod.rs:308-340`）。
3. **暂停**：遇到 `human`：写 `node.started`，再写 `run.paused(reason="wait_input", node, wait_id, form, deadline_ms, ...)`（ADR-0061 §2；`src/flow/engine/mod.rs:1663` 附近）。遇到 `wait`：写 `node.started` 后写 `run.paused(wait)`，duration 给 `deadline_ms`、signal 给 `signal` 与推导的 `signal_schema`（`src/flow/engine/mod.rs:1708` 附近；ADR-0061 §4）。gate 只写 `run.paused(gate)`，不写 `node.started`（ADR-0061 §2）。
4. **流**：客户端可提前或之后订阅 `GET /api/v1/runs/{id}/events`。晚加入无 `Last-Event-ID` 先收 `snapshot`（含 `pause_reason/form/wait_id/signal_schema/...` 与节点表），随后补 replay；事件帧 `event: run.paused` 里同样带 `payload.form` 等字段（`src/face/run_sse.rs:100-150`；`src/flow/feed.rs:25-66`）。
5. **提交**：`POST /api/v1/runs/{id}/submit` `{wait_id, values}` → 202 前只做快照校验 → worker 执行 `engine::submit`：`form::check` → 若通过写 `node.succeeded`，再 `drive` 继续（可能停在下一次暂停或到终态）。若值非法，`EngineError::Rejected(invalid_input)` 被 worker 忽略，run 原样暂停（`src/daemon/flow_runtime/worker.rs:165-245`；`src/flow/engine/mod.rs:439-510`）。
6. **后续**：后续 run 事件照常从同一 SSE 发出（`run.resumed`、`node.started`、下一 `run.paused`...）；`snapshot` 只在非续传连接初始给一次，之后以事件/轮询补齐视图。子流暂停时父 run 的 `run.paused` 携带 `child_run`/`child_wait_id` 与从子 run 复制的 `form`，提交地址仍是父 run 的 `/submit`，daemon 会路由到子 run（ADR-0062 §4）。
7. **取消/超时/恢复**：`cancel` 级联；human 超时按 `on_timeout`；wait duration 到点自动继续；`interrupted` 走 `/recover`；`failed` 顶层节点走 `/retry`；journal 超限走 `/compact`（ADR-0061、ADR-0065；docs/flow-semantics §4）。

## 4. `.spk` 发布与插件 UI

### 4.1 包格式与打包流程

- **格式**：严格 ustar，`manifest.json` 第一项、`signature.json` 第二项（签名包），其余条目均为 `files[]` 声明的普通文件；每个条目的 size、mode、sha256 与 manifest 完全一致，额外/缺失条目拒绝；路径不得绝对、含 `..`、反斜杠等（`src/manage/check/verify/tar.rs:45-145`；`src/manage/model/ustar.rs:44-101`）。上限：512 MiB / 4096 文件（`manifest.rs:437-438`）。
- **谁生成**：
  - 宿主 CLI：`plugin bundle <dir> --key <pem> [--key-id] [--id/--name/--version/--desc] [--exec] [--interpreter...] [--compat] [--platform] [--kind core] [--unsigned] [-o]`（`src/manage/ops/bundle.rs:1-160`；`bundle/manifest.rs:25-55`）；`--key` 必须在打包目录外；`--unsigned` 不能与 key 同用。产物名 `<id>-<version>-<platform>[-<device>].spk`（`bundle.rs:99-117`）。
  - 宿主控制/MCP：`plugin.bundle` → `svcd.bundle`（Admin 档，绝对路径；`src/wire/control/management.rs:223-231`；ADR-0039 修订）。
  - 仓内样例：`tools/build_spk.mjs` 是原型打包器（严格 ustar + 规范化 manifest + Ed25519），`tools/check_spk.mjs` 是独立检查器；样例用 `plugin bundle` 由 `tools/spk_smoke.py` 驱动（`samples/spk/README.md`；`samples/spk-tests/README.md`）。真正的发布/商店 CI 在外部插件仓与发布流水线，本仓只提供签名/校验与商店安装 job。
- **manifest 生成细节**：`plugin bundle` 读取源目录的 `manifest.json` 作为作者骨架，**重写** `schema=1`、`id/name/version/desc/platform/exec.path/files[]`；若骨架没有 `ui` 且有 `payload/web/`，自动写 `{"type":"web"}`；若没有 `config` 且有 `config/config`，自动写 `config`；`kind=core` 才写 `kind`；`files[]` 永远按目录内容重算（`bundle/manifest.rs:329-404`；`bundle.rs:1-13`）。它不会生成能力（`capabilities` 必须手写）、不会生成 `outputSchema`、不会从 A2UI/页面代码推导能力。
- **签名与信任**：私钥为 Ed25519 PKCS#8 PEM；`signature.json = {alg:"ed25519", keyId, sig}`，`sig` 是 manifest 字节的签名；`files[]` 的 sha256 把载荷与 manifest 绑定（`bundle/signing.rs:25-75`；`bundle.rs:135-160`；`verify/signature.rs:54-80`）。安装时公钥必须在宿主 `trust.d/<keyId>.pub`；信任根不进包；样例用 `samples/keys/sample-2026.*` + `svc trust add`（`samples/spk/README.md:38-48`）。
- **未签名/开发路径**：`--unsigned` 只用于本地；宿主默认拒绝无签名包，需在 `svcd.conf` 设 `allow_insecure_install = true` 并重启（`svcd.conf.example:26-30`；`src/manage/check/verify.rs:140-160`）。该开关覆盖插件与 core 域（2026-12-19 修订）；开启后安装时仍先走严格验签，失败再进入"跳过验签"的宽松模式（`src/manage/check/verify.rs:140-160`；`src/manage/check/verify/signature.rs:29-43`）。`plugin verify` 可在不信任的情况下用 `--pubkey` 独立校验签名/结构（`src/daemon/plugins.rs:438-460` 的 `verify_package`；`src/cli/plugin/commands.rs:165-215`）。
- **带 UI 的最小插件样例**：`samples/spk-tests/ws-panel/` 只有 `manifest.json` + `payload/bin/agent.py` + `payload/web/{index.html,icon.png}`；manifest 含 `schema:1`, `id`, `name`, `version`, `platform`, `desc`, `exec.path`, `interpreter`, `capabilities`（`status`/`emit`，各带 `inputSchema` 与 `outputSchema`）, `ui:{type:"web",entry:"index.html"}`, `icons:{png}`（`samples/spk-tests/ws-panel/manifest.json`）。**注意：即使只想要页面，也必须提供 `exec` 与协议/解释器**，当前没有"纯 UI 无进程"的插件形态。

### 4.2 插件 UI 的托管与访问

- **页面托管**：`manifest.ui.type` 为 `web`/`gui` 时，`web_assets()` 把当前版本目录的 `payload/web/` 作为静态根，entry 默认 `index.html`（`src/manage/model/layout.rs:71-88`）。`/plugin-ui/{id}/{token}/...` GET 资源，缺文件的 HTML 导航回退到 entry（SPA fallback），静态脚本/样式缺文件仍 404；不注入/重写 JS 内容；HTML 在 doctype 后注入 `<base href="/plugin-ui/{id}/{token}/">`，因此页面内资源必须用相对路径或基于该 base 解析（`src/face/webui.rs:201-236`；`src/face/plugin_ui.rs:235-255`）。
- **认证与窗口**：打开前需 `POST /api/v1/plugins/{id}/ui-token`（管理鉴权；插件必须有 web UI）；返回 1 小时 token URL。浏览器控制台打开同源 iframe；桌面壳为独立 WebView 窗口（`src/face/api.rs:383-405`；`src/assets/console/modules/base/core.js:159-176, 487-519`；`src/desktop/plugin_open.rs:57-100`）。LAN 开启时插件页面还要求登录会话；回环监听下 token 即可。
- **页面 → 插件**：`POST /plugin-ui/{id}/{token}/rpc` 只接受 JSON-RPC `tools/call`，把 `params.name` 补上 `<id>.` 前缀后转成宿主 `registry.call`；只桥当前插件自己的能力，返回同一个 JSON-RPC envelope；`/rpc` 检查同源 Origin，cookie 调用要求有 Origin，但不要求 `X-Svcd-Csrf`（`src/face/webui.rs:15-76`；`src/face/fallback.rs:175-208`）。
- **实时流**：`/plugin-ui/{id}/{token}/events` 是 SSE（插件 `notifications/*` → `event: message`，`id: seq`，15s 心跳，支持 `Last-Event-ID` replay，缺口发 `event: reset`）；`/ws` 是 RFC6455 JSON-RPC/通知；`/raw` 是 protocol-3 二进制通道。它们镜像的是**插件自己的通知总线**，不是 flow run 的事件，也不允许页面用 `/rpc` 调管理工具（`src/face/uichannel.rs:1-10, 353-357`；`src/face/plugin_streams/mod.rs:137-215`；`docs/plugin-bridge.md:83-86`）。
- **页面 → 宿主 core 能力**：需要插件进程用自身的 `SVCD_PLUGIN_TOKEN` 发 `svcd.call`（JSON-RPC on plugin stdio），宿主只允许目标为 core 域能力；插件页面不能借此拿管理工具或起 flow（`docs/plugin-bridge.md:1-87`）。大对象可走 `$blob`/HTTP blob 上传下载（`docs/plugin-blob.md`）。
- **能否直接装 A2UI/Svelte 产物**：可以按静态文件装——`payload/web/` 接受任何前端构建产物（HTML/JS/CSS/图片/字体等），只要 entry 在 `files[]`、资源用相对路径或 `<base>` 兼容。WebXUI 的 AOT 产物本来就是静态 HTML + JS/CSS/assets（可 MPA/SPA，交互导出为经典脚本 + `media/`，`webxui/README.md:105-139`；`webxui/docs/specs/2026-12-14-aot-compiler.md` §3–§4）；AI runtime 页需要打包后的 `svelte-a2ui` 运行时与 catalog 资源。**本仓不提供 A2UI runtime、component catalog、Page Host 或服务端渲染**，只提供静态托管和插件页面/进程通道；`webxui` 页面要作为插件 UI，需要外部打包把运行时资产与页面一起放进 `payload/web/`，且 `plugin-ui` 注入的 base 与技术栈的相对路径需匹配。`webxui` 插件工程本身在 `webxxxxx/plugins`（外部仓），本仓只负责安装后的托管。

### 4.3 外部编辑器到 svcd 的安装/发布链路

- **本地 CLI 安装**：`plugin install <file.spk> [--strategy replace|keep-old] [--root] [--core] [--allow-hooks]` → 控制方法 `plugin.install`，传的是**本地文件路径**；daemon 侧做验签/结构/平台/解释器检查、暂存、替换、写 `current`、注册服务、bump catalog（`src/cli/plugin/commands.rs:128-160`；`src/daemon/plugins.rs:160-360`；`src/manage/ops/install_plugin.rs`）。
- **HTTP 本地上传**：`POST /api/v1/plugins`，`Content-Type: application/octet-stream`，query 可带 `strategy`（默认 replace）、`enable`（默认 true）、`allow_hooks`、`root`；流式 staging，边收边验 manifest/签名/files[]，返回 `{id, version, state, kind}`（`src/face/prebody.rs:28-38`；`src/face/install/upload.rs:50-170`；`src/face/install/install_flow.rs:80-115`）。`POST /api/v1/import` 还支持 `.spk` / `.spkb` 备份恢复；`GET /api/v1/export/{id}/spk` 导出已安装签名包，`/api/v1/export/{id}` 导出 `.spkb`（`src/face/export.rs:1-10`）。`POST /api/v1/installs` 是**商店目录安装 job**（source=catalog，宿主代下、浏览器不见 blob），不是上传本地 `.spk` 的入口（`src/face/api/installs.rs:15-95`；ADR-0037）。
- **安装后注册与发现**：安装会 `host.install(service)` 并 `bump_catalog`；新插件默认停止（`enabled=false`），需要 `svc start` / `POST /api/v1/services/{id}/start`（core 新装会自动启动；已有运行中的插件替换安装会尝试重启）。`/api/v1/services` 行会出现，`project_service` 根据当前版本的 `manifest.ui` 给 `hasUI=true`（`src/daemon/plugins.rs:86-138`；`src/face/reply.rs:107-160`）。能力 schema 要读 `/api/v1/plugins/{id}/manifest` 或 `/api/v1/flows/targets`；后者还支持拖入 flow 的 `uses` 拼装。
- **开发调试**：本仓没有 daemon 侧的插件源目录 watcher、热替换或开发服务器；`rescan_interval_ms`/`svc reload` 针对 `services.d` 定义，不是插件源码监听（ADR-0005；`src/platform/settings.rs` 配置键）。可行路径是外部 `plugin-tools build` 打包 + 本地 `allow_insecure_install` 安装（需要重启 daemon 使配置生效），或对已安装版本目录做静态文件修改后刷新（请求每次从磁盘按 `current` 版本解析，带 ETag/no-cache；但没有官方约定和一致性保证）。**发布/安装后，当前 `current` 指针对应版本目录**；升级替换时旧进程停止后换文件并尽量重启。

## 5. 缺口（只列事实）

1. **schema 方言碎片化**：插件能力 `inputSchema`（任意 JSON Schema 值，不校验）、`human.form.schema`（严格子集，run 准备期才检查）、`contract.input/output`（JSON Schema，输入不运行时校验）、`wait.signal_schema`（仅从下游引用推导、无类型、signal 不校验）、`config.schema.json`（自有树模型）。同一套“自动生成表单”需要先确定能渲染、能校验、双方一致的关键字集合。
2. **流 schema 与暂停期 schema 校验时机错位**：`validate_human` 只查对象、引擎 prepare 才查子集；不支持的 schema 能保存/通过 `flow validate`，起 run 后异步失败成 `run.failed(invalid_schema)`，对编辑器/第三方客户端不是可提前定位的校验错误。
3. **没有统一的插件/flow 可拖拽描述符**：`flow.targets` 只有能力行（含管理工具）没有 flow 行；flow 定义要另读 `/api/v1/flows` + `/definition`；插件详情接口又省了 `outputSchema`；缺少把“节点类型 + 输入表单 schema + 输出 schema + 动作绑定（uses/bindings）+ 展示元数据”一次取全的契约。flow 的 `interface.capability` 也不能被当成能力在目录里发现。
4. **task/human 节点表单在执行流里缺失**：run 事件只在暂停时带 `form`；`node.started` 没有 kind/uses/表单；run 的冻结定义快照不暴露 HTTP 读取，定义变化后靠当前 `/api/v1/flows/{id}/definition` 会与历史 run 漂移。要“推进到哪个节点显示哪个节点的表单”，当前需要把定义再取一遍或改事件/视图。
5. **提交校验失败不可见**：异步 202 + worker 吞掉 `invalid_input`/`stale_wait`/`not_paused`，没有错误事件、没有同步错误响应；对自动表单而言提交后只能轮询 run 视图判断是否仍停在同一 `wait_id`。
6. **HTTP 幂等语义与文档不一致**：`wait_id` 的设计是幂等键（ADR-0061），但外部 HTTP 在 run 已恢复后重复提交旧 `wait_id` 得到 409（`awaiting()` 只认当前暂停）；需要明确对外承诺并统一（返回当前视图 vs 409）。子流父 `wait_id` 是拼接的 `<child_run>#<child_wait_id>`，跨层提交/恢复的幂等键也需定义。
7. **插件能力能声明的运行时事实太少**：manifest 无法声明 `effect`/`idempotent`/`stream`；插件能力统一投影为写/非幂等/非流式。`policy.stream` 只在 builtin 等 host 能力上可用，且 data 块不进入 run 事件/journal（只用于折叠结果），不能在 UI 侧做“调用期间实时显示数据块”。
8. **run 事件不是通用 UI 事件总线**：`/api/v1/runs/{id}/events` 是 journal 投影，事件只有节点状态、输入、输出、暂停等；没有边状态、没有节点定义、没有 capability 调用的 data 流；`/api/v1/flows/events` 与 `/api/v1/ws` 是控制台内部快照。第三方编辑器使用这些接口需自行做定义 + run 投影合并。
9. **插件 UI 接入面受限**：`/plugin-ui/{id}/{token}/rpc` 只允许当前插件的 `tools/call`，没有管理 API 代理、没有 `/api/v1` 直通、没有 CORS；plugin token 不被 `/api/v1` 准入接受；页面若要以用户身份起 flow/提交 wait，需依赖同源会话 cookie（LAN 下要登录）或让插件进程另做代理。浏览器控制台 iframe 同源无 sandbox；桌面是独立窗口。
10. **`.spk` 发布链对 webxui 是缺位的**：本仓有 `plugin bundle`/`verify`/安装/UI 托管，但没有从 webxui 项目/A2UI snapshot 生成 `manifest.json`、`capabilities`、图标、配置表单或 `.spk` 的集成；`manifest.ui` 自动推断只识别 `payload/web/` 目录存在，不能把一个外部项目构建结果自动装配成包。包模型要求 `exec`，没有纯 UI 插件路径；没有开发态热重载/打包守护。
11. **webxui 与本仓的桥是“插件内 RPC”，不是宿主 UI 协议**：refine 是非流式 plugin capability（`PluginApi.invoke("refine")` → 插件 `refine` capability → `openai.chat` core），插件页面不走 `/api/v1`；A2UI 的 actions/stream 若要驱动 flow/run 或读取 wait 表单，目前没有现成适配层。

## 6. 候选改动点（只列，不拍板）

- **统一 schema 方言/校验器**：明确 capability `inputSchema`、flow `contract.input`、`human.form.schema`、`wait` payload schema 的共同子集（是否纳入 `oneOf/anyOf/format/...`）；在安装/bundle 与 flow validate 阶段拒绝不支持的关键字，避免起跑后才发现；同时明确运行期是否校验（capability 入参/flow input/signal payload）。
- **统一 descriptor 目录**：为插件能力和 flow 提供一次性可读的“可拖拽描述符”（kind=capability|flow|management|mcp_tool，display 名/描述/图标/分类、inputSchema/form schema、outputSchema、action/uses 绑定需求、effect/idempotent/stream、版本/revision、provider/binding 约束）。现有 `/api/v1/flows/targets` 可作为起点，但需决定是否加入 flow 条目、是否统一为第三方稳定 schema。
- **自动生成表单/动作的编译层**：定义从 schema 到表单字段、从目标能力到 `task.in`/`uses`/`bindings` 的映射规则；明确 flow 入口 `contract.input` 表单、human/wait 表单、以及节点运行时“当前节点”表单的数据来源；区分数据 schema 与 UI 布局 schema（可参考未实现的 PageManifest/A2UI 提案，但先决定是否引入）。
- **run 事件/视图增强**：在 `node.started` 或快照中携带节点 kind/uses/所需表单 schema，或暴露 run 冻结文档快照（只读、带版本/hash），避免定义漂移；若需要“执行时每节点表单”，要定义表单是输入表单（读 `input`）、人工表单（暂停）还是能力调用参数编辑（是否允许运行中改参？）以及支持的节点类型。
- **提交一致性与可观测性**：为 `/submit`/`/signal` 增加同步校验结果（或明确异步错误事件/状态字段），把 `invalid_input`、`stale_wait`、`not_paused` 对客户端可见；统一 `wait_id` 幂等语义（跨 HTTP 与引擎、跨子流父令牌），并定义重复提交的稳定返回状态；若保留 202，明确客户端以事件/投影为准的协议。
- **流式能力补全**：评估让插件 manifest 声明 `effect/idempotent/stream`（或由宿主/适配器提供），以及是否把 provider data 块（经有界/可配置策略）投影到 run SSE 或单独的调用流接口；当前 `/api/v1/call` 与 plugin UI `/rpc` 都是请求-响应，没有流式调用端点。
- **第三方编辑器接入面**：决定是否开放 CORS 或要求同源反代/插件 UI 承载；提供面向第三方的稳定只读目录与 run 流 API（或版本化别名），区分控制台内部 `/api/v1/ws`、`/api/v1/flows/events` 与外部契约；处理插件 token、会话 cookie、CSRF 与 UI token 的边界（是否需要专门给 flow/run 的 UI token 或 capability 授权）。
- **webxui 发布流水线**：在 webxui 侧或独立工具中把项目导出为 `payload/web/` + 生成的 `manifest.json`（id/version/name/platform/icon/config schema/capabilities/actions），调用 `plugin bundle`/上传安装；若要“编辑器内一键发布”，需要 PM 提供上传/安装 job/状态与本地认证约定，以及 webxui 插件与 PM 之间的 capability/HTTP 边界。评估纯 UI 插件的 manifest 形态（当前强制 `exec`）与运行时依赖（A2UI runtime 资产随包/随宿主）。
- **开发模式**：是否提供本地 unsigned 包快速安装、固定开发 token、文件监听/热重装（目前只有 `allow_insecure_install` + 重启/重装路径，且无 PM 侧 watcher）。

## 7. 开放问题（供后续 /grill-with-docs）

1. “action”在目标产品里指什么：flow 的 `task`（调用能力）、flow `interface.capability` 的启动入口、A2UI 的 action（`run.start`/`wait.submit`/`capability.invoke`），还是插件 UI 的动作？它应由 flow 定义声明，还是由画布/页面配置声明？
2. 自动表单的 schema 真源是哪一个：插件 manifest 的 `inputSchema`、flow 的 `contract.input`，还是独立 UI Schema？是否接受 JSON Schema 的 `oneOf/anyOf/format/pattern`，还是坚持当前 `human.form` 子集并把不支持的能力 schema 在安装期拒绝？
3. 运行中输入校验的边界：`contract.input` 是否需要在 `POST /api/v1/runs` 同步校验？`signal` payload 是否要按 `signal_schema` 补齐类型/必填（现在无类型）？capability 入参是否应由宿主按 `inputSchema` 复验（现在不验）？
4. run 事件流要携带多少定义信息：暴露冻结文档快照，还是只补节点 kind/uses/表单 schema？历史 run 的定义不可变性与“编辑器当前定义”冲突时，UI 显示哪一份？节点表单是只在暂停时出现，还是每个 task 节点进入执行时都显示“参数/输入表单”（参数能否修改）？
5. `wait_id` 对外幂等承诺：重复提交应返回 200 当前视图还是 409？是否要区分“已消费”与“未知”？子流父令牌的格式是否公开？非法输入的错误应同步返回还是以事件/投影告知？
6. flow 是否需要成为可发现/可调用能力（`interface.capability` 进 `flow.targets`/MCP？），还是外部一律 `POST /api/v1/runs`？flow 的 bindings 由谁在拖入时决定（编辑器选 provider、run 起点显式给、还是允许默认唯一 provider）？
7. 第三方编辑器（webxui）与 svcd 的信任/同源模型：是否坚持同源页面承载，還是开放 CORS/代理/独立 token？插件页面调用管理 API（起 flow、提交 wait）是否允许，若允许需要什么令牌范围与 CSRF 规则？
8. `.spk` 是否允许“纯静态 UI 插件”免 `exec`？webxui 项目发布是“每项目一个插件包”还是“一个 webxui 运行时插件 + 项目数据”？应用能力/动作如何进入 manifest `capabilities`，由谁签名、信任根如何分发，开发态是否需要热重载？
9. 是否要落地 PageManifest/Page Host/A2UI 渲染协议（现有研究提案），还是让 webxui 直接消费 PM 的 flow/run/能力 API 并自行渲染？若走后者，最小稳定 API 集合和版本化边界是什么？

## 8. 来源清单

本仓（均为当前工作树一手来源）：
- `src/manage/model/manifest.rs` — manifest 字段与能力/UI/file 类型。
- `src/manage/model/config_schema.rs`、`src/manage/model/config_schema/v2.rs` — 配置 schema 方言与 v2 树模型。
- `src/manage/ops/scan.rs`、`src/manage/ops/bundle.rs`、`src/manage/ops/bundle/manifest.rs`、`src/manage/ops/bundle/signing.rs` — 插件装载与 `.spk` 打包/签名。
- `src/manage/check/verify/manifest.rs`、`tar.rs`、`signature.rs`、`capability.rs` — manifest 校验、tar/签名校验、能力投递规则。
- `src/manage/ops/install.rs`、`install_plugin.rs`、`export.rs`、`export_plugin.rs`、`src/daemon/plugins.rs` — 安装事务、导出与 daemon 安装编排。
- `src/manage/model/layout.rs`、`src/face/plugin_ui.rs`、`webui.rs`、`fallback.rs`、`plugin_streams/mod.rs`、`uichannel.rs` — 插件 Web UI 解析、静态托管、rpc/SSE/WS/raw 桥。
- `src/face/api.rs`、`src/face/api/{flow,call,installs,dispatch}.rs`、`src/face/install/{upload,install_flow}.rs`、`src/face/prebody.rs` — HTTP 路由、鉴权/CSRF、上传安装、flow/run/call API。
- `src/face/flow_control.rs`、`src/daemon/flow_api.rs`、`src/daemon/flow_runtime/{mod,worker,host}.rs` — flow 控制面/运行时/工作线程/宿主桥。
- `src/daemon/flow_targets.rs`、`src/daemon/tools.rs`、`src/face/mcp_tools.rs`、`src/wire/control/management.rs`、`src/wire/control/channel.rs` — 能力/工具目录、MCP/控制面投影与端点分档。
- `src/flow/doc.rs`、`validate.rs`、`loader.rs`、`params.rs`、`form.rs`、`store.rs`、`stream.rs`、`event.rs`、`run.rs`、`run/apply.rs`、`engine/{mod,schema,execute}.rs`、`feed.rs`、`feed/live.rs` — flow/2.0 文档、校验、表单、事件、投影、暂停恢复与流策略。
- `src/face/run_sse.rs`、`src/face/console_sse.rs`、`src/face/api/flow.rs` — run SSE、控制台 SSE、flow/run HTTP 投影。
- `src/server/auth/{admission,lan}.rs`、`src/server/http/{dispatch,model}.rs`、`src/face/api/dispatch.rs`、`src/server/mcp/transport.rs` — 准入、同源/CSRF、token、认证规则。
- `src/assets/console/modules/base/core.js`、`src/assets/console/modules/editor-v4/{interaction,view,validate,schema}.js`、`src/assets/console/modules/flows/flows.js` — 控制台插件窗口、编辑器拖入能力、表单渲染与 run 客户端。
- `src/desktop/plugin_open.rs`、`src/desktop/page.rs` — 桌面插件窗口解析。
- `tools/build_spk.mjs`、`tools/check_spk.mjs`、`samples/spk-tests/ws-panel/*`、`samples/spk/README.md`、`samples/spk-tests/README.md` — 样例包与打包检查器。

规范/文档/ADR（本仓）：
- `README.md`、`docs/flow-semantics.md`、`docs/flow-subflows.md`、`docs/flow-streams.md`、`docs/plugin-bridge.md`、`docs/plugin-blob.md`、`docs/mcp.md`、`docs/user-mode.md`。
- `docs/adr/0005-daemon-restart-and-adoption.md`、`0010-bind-and-plugin-ui-token.md`、`0034-plugin-config-schema.md`、`0035-config-schema-v2.md`、`0037-console-store-seam.md`、`0038-management-tools-are-the-control-surface.md`、`0041-control-channel-user-endpoint-is-local-user-visible.md`、`0043-local-authority-is-not-split-by-endpoint.md`、`0049-mcp-outbound-is-flow-scoped.md`、`0050-core-capabilities-are-host-managed-packages.md`、`0052-flow-is-a-composite-service.md`、`0056-flow-is-a-workflow-ir.md`、`0057-flow-v4-is-a-clean-rewrite.md`、`0059-editor-model-and-mapping-layer.md`、`0060-editor-canvas-and-interaction.md`、`0061-human-wait-and-recovery.md`、`0062-frame-coordinates-and-child-pause.md`、`0065-flow-control-plane-runtime.md`。
- `docs/specs/2026-12-07-flow-ir-and-runtime.md`、`docs/specs/2026-12-07-product-requirements.md`、`docs/research/2026-12-08-general-ui-framework.md`、`docs/research/2026-12-10-run-view-as-readonly-graph.md`、`docs/research/2026-12-11-flowgram-editor-feasibility.md`、`docs/research/2026-12-14-flow-generation-contract.md`。

对照仓库（webxui）：
- `webxui/README.md`、`webxui/docs/specs/2026-12-14-ai-refine.md`、`webxui/docs/specs/2026-12-14-aot-compiler.md`、`webxui/docs/specs/2026-12-14-ai-runtime.md`、`webxui/spikes/editor-prototype/src/plugin-host.ts`。
