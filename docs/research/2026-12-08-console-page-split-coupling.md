# 控制台拆页包：既有假设的耦合点审计

> 调研日期：2026-12-08（Asia/Shanghai）。状态：**只读审计稿。本文不设计拆分方案，加载形态、包边界与产物形状都留给后续 ADR。**
>
> 关联：issue [#741](https://github.com/webxxxxx/plugin-manager/issues/741)。
> 范围：`tools/{assemble-console,minify-static,check-console,check-flow-editor-v4,check-flow-editor-v4-ui,check}.mjs`、
> `build.rs`、`src/face/{console,routes,api/dispatch}.rs`、`src/server/http/media.rs`、
> `src/desktop/{base,shell,shell/support,shell/open,shell/close}.rs`、`src/assets/console/{index.html,console.manifest.json,modules/README.md}`、
> `docs/`、`GLOSSARY.md`、`README.md`。
>
> 取证方式：一手来源是本仓库源码与本地可执行检查。行号取自基于 main（`bc1e375e`）的只读分支
> `research/console-page-split-coupling`，未修改任何控制台源码与既有工具。文中「今天」指 main 的现状；
> 「拆后必须」只写约束，不写选型。

---

## 0. 摘要（结论先行）

1. **拆页包会碰 22 个耦合点，另有 6 处文档措辞。** 22 个点分布在四条链上：构建/拼装（8）、
   投递/运行时（5）、检查/测试（6）、桌面壳（3）。6 处文档是 README、GLOSSARY、ADR-0037、
   `docs/architecture.md`、控制台模块 README、`docs/testing.md`。
2. **硬阻塞 4 个：C1、C3、C4、C21。**
   - **C1**：manifest 只认 `styles`/`body`/`scripts` 三段，并要求模块树里每个文件「恰好列一次」——
     页包成员关系无处表达，新增包文件要么被拒、要么失去包边界。
   - **C3**：21 段脚本拼成**一个**经典脚本、共享一个全局作用域，`boot.js` 在启动时直接调用
     plugins/flows 包里的函数（靠脚本顺序与函数提升）。按需加载后这些调用在启动时不存在。
   - **C4**：`minify-static.mjs` 的输入输出表只有 4 行，多产物没有生成入口与过期判定；
     少一行**不会红**，只会让某个包在运行时 404。
   - **C21**：桌面壳在页面 `load` 完成时立刻调用 `window.svcdOpenPlugin(...)`、
     `window.svcdToast(...)`、`window.svcdShortcutResult(...)`，而这些入口定义在 `plugins` 包里
     （`modules/plugins/export.js`）。plugins 按需加载后，页面刚加载完这些函数还不存在。
3. **比「会红」更危险的是三处「不会红」**：C4 的缺行、C7 的缺包（`build.rs` 只断言 `index.html` 存在）、
   C21 的运行时 `undefined`。现有 CI 不跑控制台检查，这三类只会以线上/本机 404 或「点了没反应」的形式出现。
4. **主守卫 `check-console.mjs` 的输入契约是「一整页包含所有模块文本」**：177 条检查里 125 条
   依赖非 base 模块的函数；这些检查大多会按名字从整页文本里抽函数体（共 295 处 `functionBody` 调用、163 个不同函数名），41 条读整页 CSS，
   49 条直接做整页字符串匹配。拆成多资源后，要么给检查器保留一份「全模块拼接视图」，
   要么把检查改成按包输入；否则 `check-console` 与它的 177 条注入自测会大面积红或失去覆盖。
5. **单页假设是一条链，不是一处开关**：manifest 归属 → 拼装成「一 style 一 script」→ 压缩器只认
   4 个产物与无属性标签 → `build.rs` 递归嵌入但只断言 `index.html` → `/` 与 `/assets/*` 的唯一 URL 模型
   → 检查器按整页文本取证 → 桌面壳按页面 `load` 时机调用页面全局入口。ADR 至少要拍板：
   **加载形态、包边界表达、产物生成与过期判定、检查器输入契约、包 URL 空间、桌面就绪信号。**

---

## 1. 取证方法与基线

本文的所有「会红」结论都对应到具体命令或测试；基线在 main 上全绿：

| 命令 | 结果 |
| --- | --- |
| `node tools/check-console.mjs` | `console: ok (177 checks)` |
| `node tools/check-console.mjs --self-test` | `console: selftest ok (177 checks, every mutation caught)` |
| `node tools/assemble-console.mjs --self-test` | `assemble-console: selftest ok (11 guard cases)` |
| `node tools/minify-static.mjs --check` | 4 个产物 `is current` |

页面现状（本地量测，脚本未提交）：

| 事实 | 值 | 证据 |
| --- | --- | --- |
| manifest 三段 | `styles` 14、`body` 6、`scripts` 21 | `src/assets/console/console.manifest.json:1-49` |
| 模块文件总数 | 41（14+6+21，全部被 manifest 列出） | `src/assets/console/modules/**` |
| 生成页原始/压缩 | 544,191 B / 129,361 B（本地 zlib level 9 复测，非内嵌 .gz 字节） | `src/assets/static/index.html` |
| 生成页标签 | 1 个 `<style>`、2 个 `<script>`（head 桌面标记 + 主体应用），0 个带属性标签 | 同上 |

「检查对模块的依赖分布」由一个一次性脚本统计（不随仓库提交）：按 `check-console.mjs` 里
`    id: "..."` 切出 177 个检查块，收集每块 `functionBody(page, "名字")` 引用的函数名，
再到 `src/assets/console/modules/**/*.js` 里找 `function 名字(` 的声明所在目录。结果：

| 模块目录 | 引用它的检查数（一个检查可能跨多个目录） |
| --- | --- |
| `catalog` | 32 |
| `editor`（旧编辑器） | 27 |
| `settings` | 25 |
| `plugins` | 25 |
| `flows` | 25 |
| `base` | 10 |

- 177 条检查中 **125 条**至少引用一个非 `base` 模块里的函数；**7 条**只引用 `base` 函数；
  其余 45 条没有可静态归属的字面量函数引用（含用变量名动态取函数体的检查）。
- 41 条用 `cssRule`/`lastRule`/`mediaBlock` 读整页 CSS；49 条直接对整页文本做 `indexOf`/`slice`/`includes`。
- `editor-v4` 是例外：`check-console.mjs` 对 `FlowV4`/`fv4` 的引用数为 **0**，它完全由
  `check-flow-editor-v4*.mjs` 覆盖（见 C18）。

---

## 2. 构建与拼装链（C1–C8）

### C1. manifest 三段 schema 与「全树恰好列一次」

- **今天依赖什么**：manifest 只有 `styles`/`body`/`scripts` 三个合法区段，未知区段直接失败
  （`tools/assemble-console.mjs:64-68`）；每段必须非空（`:69-73`）；条目不许越出控制台目录（`:78-80`）；
  扩展名必须匹配区段（`:81-83`）；`validateManifestTree` 还要求 `modules/` 下每个 `.js`/`.css`/`.html`
  **恰好出现一次**，重复、缺失、未列出都失败（`:101-123`，未列出报错在 `:119-121`）。
  区段名同时是拼装顺序与所有权声明，没有第三个维度可以表达「这个文件属于哪个包」。
- **拆后必须**：manifest（或另一份与它同等权威的清单）要能表达页包边界、包内顺序和包之间的依赖方向；
  「拼装器没读到的文件」仍必须失败。不能靠目录名约定，因为目录名今天只用于归类
  （`tools/assemble-console.mjs:11-13`）。
- **不改会怎么红**：把包文件放进 `modules/` 而不列进三段 → `is not listed ... so it would never reach the page`
  （`:119-121`）；新增第四个区段 → `has unknown section`（`:66`）。两种错误都会让 `assembleConsole()` 抛异常，
  `check-console.mjs` 在加载页面时以退出码 2 结束（`tools/check-console.mjs:5137-5147`），
  `minify-static.mjs` 也随之失败。**这是硬阻塞。**

### C2. 页面输出契约：一个 `<style>`、一个 `<script>`、固定顺序

- **今天依赖什么**：薄壳里三个构建标记各出现一次且顺序固定为 styles → body → scripts
  （`tools/assemble-console.mjs:172-182`），拼装时各注入一次（`:183-185`）；薄壳本身只有一个
  `<style>` 和一个承载全部脚本的 `<script>`（`src/assets/console/index.html:13-21`，
  head 里另有一个桌面标记 `<script>`：`:12`）。压缩器进一步要求**所有** `<script>`/`<style>`
  无属性且每类至少一个（`tools/minify-static.mjs:134-141`）。
- **拆后必须**：页面输出契约要重新定义。若 base 页仍保持「一个内联脚本 + 一个 style」，这条假设可以原样成立，
  包由该脚本在运行时取；一旦页面里出现 `<script src=...>` 或第二段内联脚本，拼装与压缩的契约都要跟着改。
- **不改会怎么红**：标记缺失/重复 → `must contain ... exactly once`（`tools/assemble-console.mjs:174-177`），
  自测 `missing marker`/`duplicate marker` 两例覆盖（`:306-309`）；带属性的脚本 →
  `index.html has a <script> with attributes; teach the minifier to handle it`
  （`tools/minify-static.mjs:138`），生成与 `--check` 都失败。

### C3. 拼接后整体编译与跨包共享全局作用域

- **今天依赖什么**：21 段脚本先按 manifest 顺序拼接，再用 `new vm.Script(...)` 整体编译
  （`tools/assemble-console.mjs:154-160`，调用点 `:169-170`；预览也编译一次 `:199`）。
  这一步同时守住两件事：脚本是经典脚本（出现顶层 `import`/`export` 会编译失败），以及跨模块没有
  重复的顶层 `let`/`const` 声明（自测 `duplicate top-level declaration`：`:361-371`）。
  运行时靠同一个全局作用域和函数提升跨模块调用：`base/boot.js:1-37` 直接调用
  `install`（`modules/plugins/actions.js:31`）、`addTrust`（`modules/plugins/actions.js:361`）、
  `uploadFlowFile`（`modules/flows/flows.js:355`）、`refreshFlows`（`modules/flows/flows.js:233`）、
  `applyPageLocation`（`modules/flows/flows.js:204`）。模块 README 也写明「脚本按原文件顺序拼装 …
  靠提升在任意位置可用」（`src/assets/console/modules/README.md:24`）。
- **拆后必须**：跨包引用要有明确的解析时点。按需加载意味着这些函数在 base 启动时可能还不存在，
  要么把入口调用移到包内/延后到包就绪，要么在 base 提供稳定入口；同时要为「每个包各自编译」定义替代门，
  否则「重复声明」与「语法错误」的守卫随单脚本一起消失。
- **不改会怎么红**：拼接文本出现语法错误或重复声明 → `the assembled script does not compile`
  （`tools/assemble-console.mjs:158`），自测 `script compile` 覆盖（`:361-371`）；`check-console` 的 `script-compiles` 只编译第一个脚本（见 C14）。
  更隐蔽的是运行时：`boot.js:8` 在页面加载时调用 `install`，plugins 包尚未加载时抛 `ReferenceError`，
  **没有任何检查会红**。**这是硬阻塞。**

### C4. `minify-static.mjs` 的输入输出表与多产物过期判定

- **今天依赖什么**：`FILES` 只有 4 行——控制台页 + 3 个 SVG
  （`tools/minify-static.mjs:23-28`）；控制台行的 `input` 路径其实不参与读取，`sourceOf` 对
  `kind === "console"` 直接调 `assembleConsole()`（`:30-34`）。`--check` 逐行比较「重新生成的结果」
  与磁盘内容（`:169-173`、`:192-206`），`--self-test` 只拿 `FILES[0]` 做「最新/过期/缺失」三例注入
  （`:175-190`）。`check.mjs` 的 guardrail 档只跑这一个 `--check`（`tools/check.mjs:591-613`）。
- **拆后必须**：每个页包产物都要有生成入口、落盘路径和同一套「过期/缺失即失败」判定；
  `--self-test` 要能对每个产物注入坏改动。否则「源码改了、产物没更新」这条 #666 的守卫对包文件不成立。
- **不改会怎么红**：**少一行不会红**。`--check` 只遍历 `FILES`，缺行等于该产物既不生成也不校验；
  `--self-test` 仍会绿。最坏结果是包文件不存在或过期，直到用户点到那个页签才 404。**这是硬阻塞**
  （不是「会红」的阻塞，而是「必须补上生成与检查」的阻塞）。

### C5. 压缩器只接受无属性 `<script>`/`<style>`

- **今天依赖什么**：`minifyHtml` 先统计「任意属性的标签数」与「裸标签数」，不相等就抛错
  （`tools/minify-static.mjs:134-141`）；随后逐块压缩所有 `<style>`/`<script>`（`:142-144`），
  并删掉 HTML 注释、压紧标签间空白（`:145-150`）。
- **拆后必须**：如果页面用带属性的标签引用包（例如 `src`、`type`、`defer`），压缩器必须学会处理；
  或者页面不出现这类标签，由内联脚本负责取包。两种都行，但约束必须写进 ADR。
- **不改会怎么红**：生成阶段直接抛 `index.html has a <script> with attributes; teach the minifier to handle it`
  （`:138`）；guardrail 档的 `minify-static --check` 红（`tools/check.mjs:591-613`）。

### C6. 压缩器对 JS 文本形状的假设

- **今天依赖什么**：`minifyJs` 按行删注释（`tools/minify-static.mjs:63-67`），保留字符串/模板字面量原样
  （`:86-97`），用「斜杠前一个字符」区分正则与除法（`:98-108`），最后用「输出里还有换行」判定
  存在块注释或未闭合引号（`:118-123`）。它不改标识符（`:13-14`）。
- **拆后必须**：每个包（无论最终是独立文件还是拼接文本）都要满足同一套文本约束；如果引入块注释或
  新的语法形态，压缩器要扩展并补注入测试。
- **不改会怎么红**：`the inline script has a block comment or an unclosed quote; use // comments`
  （`:121-123`）在生成阶段抛错；`--check` 无从通过。

### C7. `build.rs` 递归嵌入、只断言 `index.html`、gzip 确定性

- **今天依赖什么**：`build.rs` 遍历 `src/assets/static/`（`build.rs:55-57`），**只断言 `index.html` 存在**
  （`:58-61`），按 `media::for_path` 的 `compressible` 决定 gzip 还是原样（`:71-99`），
  用固定 `mtime(0)` + OS 字节 255 + `Compression::best` 保证跨机器确定性（`:83-92`），
  生成 `console_manifest.rs`（`:67-102`）。`src/face/console.rs` 的测试只校验「static 树里的每个文件都被嵌入」
  （`src/face/console.rs:165-182`），不校验「控制台源码应当产出哪些包」。
- **拆后必须**：构建期要知道「这个版本应当有哪几个包产物」，缺失时失败；包产物必须和页面一起落在
  `src/assets/static/`（或被明确声明为构建期生成），否则 `find` 查不到、运行时 404（`src/face/api/dispatch.rs:20-23`）。
  gzip 的确定性机制本身不用改。
- **不改会怎么红**：**不会红**。少一个包时 `index.html` 仍在，`every_file_in_the_static_tree_is_embedded`
  只比较「static 有什么」和「嵌入表有什么」，两边都不含缺失文件，测试照样过；只有用户打开对应页签时
  才会 404。

### C8. `assemblePreview` 产出的预览页形态

- **今天依赖什么**：预览页用相对路径逐文件引用模块——每条 CSS 一个 `<link rel="stylesheet">`、
  每条脚本一个 `<script src>`，再加 `preview/mock.js`（`tools/assemble-console.mjs:206-221`），
  并改写 favicon 与 `src="/assets/…"`（`:202-212`）；写到 `src/assets/console/preview.html`（`:388-390`）。
  自测断言这些标签存在且预览里不出现 `/assets/`（`:291-301`）。
- **拆后必须**：预览要么演示按需加载（mock 覆盖包加载），要么明确降级为「全量 eager 预览」并在文档里写清。
  否则预览展示的加载顺序与生产不一致，改包边界时预览仍绿。
- **不改会怎么红**：如果为拆包改掉预览的标签形态却没同步自测，`assemble-console.mjs --self-test` 的
  preview 两例会红（`:291-301`）；如果保持原样，检查不会红，但预览与生产分叉，`modules/README.md:45-49`
  的描述也不再成立。

---

## 3. 投递与运行时（C9–C13）

### C9. `/` + `/assets/*` 的唯一 URL 模型

- **今天依赖什么**：`find` 只接受两种 URL：`/` 精确映射 `index.html`（`src/face/console.rs:79-81`），
  其余必须以 `/assets/` 开头（`:82`），百分号解码后做精确表查找（`:83-93`）；
  `/assets/index.html` 被显式拒绝（`:90-92`），`/index.html` 也查不到；`console/default.svg` 有一个
  历史别名（`:84-89`）。测试把「页面只有一个 URL」写死（`src/face/console.rs:184-210`，
  其中 `/index.html`、`/assets/index.html`、转义写法三条断言在 `:198-209`）。
- **拆后必须**：每个页包 URL 都要落在这张表里。留在 `/assets/` 下则路由与查找不用改；
  换前缀则要加路由行、改 `find` 分支、补测试，同时保留「页面没有第二个入口 URL」的语义。
- **不改会怎么红**：URL 形状变化而测试未更新 → `find_decodes_escapes_ignores_the_query_and_keeps_one_page_url`
  红（`src/face/console.rs:184-210`）；URL 不在表中 → `find` 返回 `None`，`console_response` 返回 404
  （`src/face/api/dispatch.rs:20-23`）。

### C10. 扩展名 → MIME / 压缩 / 缓存表

- **今天依赖什么**：`media::for_extension` 给 24 个扩展名定位 MIME、是否 gzip、`Cache-Control`
  （`src/server/http/media.rs:36-64`）：`html` 是 `no-store`（`:38`），`css`/`js`/`mjs` 是 `no-cache`（`:39-40`），
  `json`/`map` 是 `application/json`（`:41`），未知扩展名回落到 `application/octet-stream` 且不压缩（`:57`）。
  `build.rs` 用 `compressible` 决定 gzip（`build.rs:71`），运行时用其余两列（`src/face/console.rs:50-68`、`:96-112`）。
  响应还带 `X-Content-Type-Options: nosniff`（`src/face/console.rs:107`）——扩展名没登记时，脚本/样式请求会被浏览器按 MIME 拒绝。
- **拆后必须**：页包用的扩展名必须登记在表里；如果包是 HTML 片段，注意 `no-store` 意味着每次加载都重新取。
- **不改会怎么红**：扩展名没登记 → 既不打 gzip，又可能被 `nosniff` 拒绝；单元测试
  `extension_picks_mime_compression_and_cache`（`src/server/http/media.rs:70-109`）只在改表时才有意义，
  不会替新扩展名报警。

### C11. 路由表只有两条 console 行

- **今天依赖什么**：`Endpoint::Console` 与 `Endpoint::ConsoleAsset` 两个端点（`src/face/routes.rs:30-33`），
  手写路由只有 `/` 精确行（`:650-659`）与 `/assets/{Rest}` 行（`:680-689`），都是 `GET`/`HEAD`，
  405 统一走内联空 body（`:190-199`）。测试只覆盖 `POST /` 应得 405（`:1106-1114`）。
- **拆后必须**：任何新 URL 空间都要加一行路由并补测试；留在 `/assets/` 则不用动。
- **不改会怎么红**：未声明的路径在 `routes::resolve` 阶段就是 `NotFound`，不会进 `console_response`，
  直接 404；现有测试不会覆盖新路径。

### C12. 公开 / 同源边界

- **今天依赖什么**：`/` 与 `/assets/*` 在路由行里标为 public（`src/face/routes.rs:650-659`、`:680-689`），
  登录前也要能拿到页面和图标；集成测试在启用 LAN 密码后断言 `/` 返回 200、`/assets/favicon.svg` 返回 200
  且 `content-type: image/svg+xml`（`tests/http/auth.rs:80-88`），同时 `/api/v1/*` 返回 401（`:90-92`）。
- **拆后必须**：登录页需要的包必须在登录前可取；如果某个包只允许已登录用户取，鉴权门要单独设计。
  URL 留在 `/assets/` 时，公开性自动继承。
- **不改会怎么红**：集成测试只覆盖 `/` 与 favicon，不会替新包路径报警；若把包放到需要鉴权的路径，
  登录页会在登录前拿不到包，表现为白屏或 `fetch` 401。

### C13. 逐资产 ETag/304 与缓存语义（观察项）

- **今天依赖什么**：每个资产按 gzip 字节算 sha256 作 ETag，支持 `If-None-Match` 304
  （`src/face/console.rs:96-112`）；`js` 是 `no-cache`、`html` 是 `no-store`（`src/server/http/media.rs:38-40`）。
- **拆后必须**：包数量增加意味着首屏多出若干请求与条件请求；`no-store` 的 HTML 片段每次都重取。
  这是行为成本，不是正确性阻塞。
- **不改会怎么红**：没有检查；只会在慢网/首屏指标上体现。

---

## 4. 检查与测试（C14–C19）

### C14. `check-console.mjs` 的输入是「一整页」

- **今天依赖什么**：检查器默认调用 `assembleConsole()` 拿整页字符串，或读 `SVCD_CONSOLE_PAGE`
  指定的文件（`tools/check-console.mjs:5135-5147`）；拿不到页面直接以退出码 2 结束（`:5139-5147`）。
  `scriptOf` 用**第一个** `<script[^>]*>` 正则取脚本（`:29-33`）。注意：今天页面第一个脚本是
  head 里的桌面标记（`src/assets/console/index.html:12`），所以 `script-compiles`（`:90-97`）
  实际只编译这一行；应用整体的编译门在 `assemble-console`（C3）。这是既有弱点，拆页包会让它更突出。
- **拆后必须**：明确检查器的输入契约。要么保留一份「包含所有包文本的拼接视图」供检查器使用，
  要么把检查改成按包输入、并让编译检查覆盖每个包的脚本。
- **不改会怎么红**：如果页面只剩 base + 加载器，大量检查会因为找不到函数而红（见 C15）；
  如果页面用 `<script src>` 且没有内联脚本，`scriptOf` 可能取到带 `src` 的标签并返回空串，
  `script-compiles` 变成永远绿的摆设。

### C15. 跨模块文本抽取（`functionBody` / CSS 规则 / 整页匹配）

- **今天依赖什么**：`functionBody(page, name)` 在整页文本里找 `function name(` 再按花括号配对
  （`tools/check-console.mjs:35-50`）；`cssRule`/`lastRule`/`mediaBlock` 直接扫描整页样式文本
  （`:52-81`）。共 295 处调用、163 个不同函数名；125/177 条检查至少依赖一个非 base 模块的函数，
  41 条依赖 CSS 片段，49 条直接读整页文本（统计口径见 §1）。
  例：`pages-built-once`（`:193-211`）抽出 `showTab`（`modules/settings/settings.js:782`）并检查其中
  没有重建 DOM 的调用；`pages-registered`（`:214-227`）抽出 `showSettingsModal`（`settings.js:634`）；
  `desktop-shell-fills-the-window`（`:3320-3345`）同时读 head 标记与 `html.desktop .wrap` 规则
  （`modules/base/layout.css:12`）；`console-assets-exist`（`:756-781`）扫描整页里的 `/assets/` 字面量。
- **拆后必须**：让检查器仍能拿到「所有相关模块文本」——或按检查所属包分发输入，并重新定义跨包检查
  （例如启动顺序、共享函数存在性）在新结构下的等价断言。
- **不改会怎么红**：`functionBody` 找不到函数时直接 `throw new Error("the page has no function " + name)`
  （`:38`），`runAll` 把它记成失败（`:5105-5115`），`check-console` 以 1 退出（`:5158-5163`），
  guardrail 档红（`tools/check.mjs:566-588`）。125 条检查会成片失败。

### C16. `--self-test` 的注入契约

- **今天依赖什么**：每条检查自带 `mutate(page)`，把页面副本改坏；自测要求改动确实改变了页面文本
  （`tools/check-console.mjs:5120-5125`），再跑**全部**检查，确认恰好是这条检查报错
  （`:5126-5130`）；177 条检查 = 177 个注入。注入方式是对源码文本做字符串替换，例如
  `pages-built-once` 替换 `hideSettingsTip();
  }

  // A dot on every tab`（`:206-210`）。
- **拆后必须**：每个注入的目标文本必须仍出现在检查器输入里；新增的包级检查必须自带注入。
  如果检查器改成按包输入，`mutate` 的入参也要跟着变。
- **不改会怎么红**：目标文本随包搬走 → `selftest: <id> has no mutation that changes the page`（`:5122-5124`）；
  检查在坏页上不再唯一命中 → `selftest: <id> stays green on a broken page`（`:5126-5130`）；
  自测以 1 退出（`:5151-5155`），guardrail 红。

### C17. `/assets/` 字面量扫描

- **今天依赖什么**：`console-assets-exist`（`tools/check-console.mjs:756-781`）用正则收集页面上所有
  引号包住的 `/assets/...` 字面量，逐个断言 `src/assets/static/<相对路径>` 存在，并额外要求
  `DEFAULT_HEADLESS_ICON` 的字面量存在（`:771-773`）；注入把该字面量改成 `nope.svg`（`:773-779`）。
- **拆后必须**：包 URL 必须仍能被这条检查枚举——要么在页面里以字面量列出，要么让检查读取包清单。
  否则「页面引用了一个没嵌入的包」这条最贴近运行时 404 的守卫会失效。
- **不改会怎么红**：如果加载器用模板串拼 URL（如 `/assets/` + 名字 + `.js`），扫描不到，检查保持绿；
  缺包 404 变成无守卫的运行时故障。

### C18. `check-flow-editor-v4*.mjs` 的「按文件 + vm 经典脚本」加载

- **今天依赖什么**：两个工具都不读整页：`check-flow-editor-v4.mjs` 按固定顺序把
  `util/schema/mapping/model/validate` 逐个 `vm.runInContext` 进同一个上下文（`tools/check-flow-editor-v4.mjs:20-36`），
  再从上下文取 `FlowV4Schema` 等全局（`:33-36`）；`check-flow-editor-v4-ui.mjs` 同样加载 7 个文件，
  另在假 DOM 上下文里加载 `editor.js`（`:533-554`）。自测注入方式是写坏副本、用环境变量
  `FLOW_V4_*_PATH` 让子进程加载（v4：`:445-463`；ui：`:573-592`）。
  两个工具都**不读** `console.manifest.json`（grep 计数 0），顺序是手工抄的；ADR-0059 写「用 vm
  按 manifest 顺序跑五个模块」（`docs/adr/0059-editor-model-and-mapping-layer.md:104`），
  ADR-0060 写这两条检查挂进 guardrail（`docs/adr/0060-editor-canvas-and-interaction.md:91`），
  与实际工具的手工清单都靠人同步。
- **拆后必须**：如果 editor-v4 保持「分文件、经典脚本、挂 `globalThis`」（现状：`modules/editor-v4/util.js:29`、
  `schema.js:258`、`mapping.js:509`、`model.js:302`、`validate.js:688`、`view.js:917`、
  `interaction.js:715`、`editor.js:513-515`），这两条检查不用改；如果改成 ES module、打包成 bundle
  或移动路径，检查必须改成加载包产物，且全局入口仍要可注入。
- **不改会怎么红**：顶层 `import`/`export` 让 `vm.runInContext` 抛 `SyntaxError`；
  若模块化/打包后不再往 `globalThis` 挂入口，`context.FlowV4Schema` 会变成 `undefined`，后续 `new Model.FlowV4Doc()` 抛 `TypeError`；
  guardrail 档红（`tools/check.mjs:566-588`）。另外，若只改 manifest 顺序而没同步这两处手工清单，
  检查会继续绿，但测的不是生产顺序——静默覆盖缺口。

### C19. `check.mjs` 的 guardrail 档与 CI 接线

- **今天依赖什么**：`guardrail` 档依次跑 7 个工具的 `--self-test`（`tools/check.mjs:566-588`），
  再跑 `minify-static.mjs --check`（`:589-613`）；`full` 档只跑 `check_spk.mjs --self-test`
  （`:693-708`），**不跑**控制台检查；`--help` 的 usage 也没列 guardrail（`:460-463`）。
  GitHub Actions 里没有任何 workflow 调 `check.mjs guardrail`：`test.yml` 的测试 job 跑
  lint/integration/features（`.github/workflows/test.yml:39-52`），guardrails job 跑
  dep-lint/rustfmt/size/workflow 解析/closed-tickets（`:78-115`）；`build.yml` 也没有 minify。
  `docs/testing.md` 的命令清单没有 guardrail（`docs/testing.md:159-169`），CI 对照表也没有（`:363`）。
- **拆后必须**：新增的包级检查要挂进 guardrail 列表；如果希望拆包破坏在合并前被发现，还要把
  guardrail（至少控制台部分）接进 CI；文档补上这个档。
- **不改会怎么红**：**CI 不会红**。今天所有控制台检查只有本机手动跑 `node tools/check.mjs guardrail`
  时才会执行；拆包把检查改坏，合并门也发现不了。

---

## 5. 桌面壳（C20–C22）

### C20. 桌面与浏览器同一 URL，且「load 完成即就绪」

- **今天依赖什么**：桌面窗口加载的就是浏览器同一个 URL：`Base::page_url()` = `http://<addr>/`
  （`src/desktop/base.rs:91-100`）。`page_loaded` 只要 URL 以 `http://<addr>/` 开头就置 `page_ready`
  （`src/desktop/shell/support.rs:17-22`、`src/desktop/shell.rs:398-413`），随后立刻处理待开插件。
- **拆后必须**：如果包通过 `fetch`/XHR 取，不会产生 `PageLoadEvent`，这条不用改；如果包用
  iframe、独立文档导航或 `location` 切换，任何一个同源加载完成都会被误判成「控制台就绪」。
  就绪信号需要按加载形态重新定义。
- **不改会怎么红**：没有测试覆盖这类误判；表现为插件窗口在页面还没初始化完时被打开（见 C21）。

### C21. 页面加载即调用的 shell 入口定义在 `plugins` 包

- **今天依赖什么**：`page_ready` 一置位，桌面壳后续的打开插件、快捷方式结果、toast 都会直接在页面里执行
  `window.svcdOpenPlugin(id)`（`src/desktop/shell/open.rs:23-29`）、
  `window.svcdShortcutResult(...)`（`src/desktop/shell.rs:562-566`）、
  `window.svcdToast(...)`（`src/desktop/shell/close.rs:454-457`）。这些入口全部定义在
  `src/assets/console/modules/plugins/export.js`：`svcdOpenPlugin`（`:31`）、`svcdOpenResult`（`:61`）、
  `svcdShortcutResult`（`:80`）、`svcdToast`（`:84`）。今天它们能存在，是因为 21 段脚本在页面
  `load` 之前已同步执行完。`shell.rs:398-403` 的注释记录了 #505：页面没有 `window.svcdOpenPlugin` 时
  插件会被打开在错误时机。
- **拆后必须**：无论 `plugins` 是否按需加载，这几个 shell 入口必须在页面加载完成时就已存在
  （放在 base、或以稳定分发器先占位），或者把「就绪」改成由页面主动上报。
- **不改会怎么红**：**没有自动检查会红**。页面抛 `TypeError: window.svcdOpenPlugin is not a function`，
  桌面壳的 `evaluate_script` 只打印错误（`src/desktop/shell.rs:568-574`），用户看到「点了没反应」，
  #505 以新形式回归。**这是硬阻塞。**

### C22. head 里的桌面首屏标记必须留在 base

- **今天依赖什么**：薄壳 head 里的内联脚本在首屏前给 `<html>` 加 `desktop` 类
  （`src/assets/console/index.html:9-12`），配合 `html.desktop .wrap` 规则（`modules/base/layout.css:12`）
  避免 #476 的闪框；`check-console` 的 `desktop-shell-fills-the-window` 断言标记位于 `<style>` 之前
  且 CSS 规则存在（`tools/check-console.mjs:3320-3345`）。
- **拆后必须**：这段标记和 desktop 布局规则必须属于 base/首屏资源，不能进按需包。
- **不改会怎么红**：标记或规则搬出 base 后，`desktop-shell-fills-the-window` 红
  （`tools/check-console.mjs:3320-3345`）；即使检查没红，桌面窗口首屏也会闪出浏览器内边距。

---

## 6. 文档措辞（D1–D6）

| 编号 | 位置 | 今天的说法 | 拆页包后必须处理 |
| --- | --- | --- | --- |
| D1 | `README.md:12` | 「控制台是 daemon 自己托管的**单页**」并描述 manifest 拼装、`--preview`、`minify-static` 写 `src/assets/static/` | 改成 base + 按需页包的口径；构建/预览/产物描述同步 |
| D2 | `GLOSSARY.md:91` | 控制台词条＝「daemon 自托管的**单页** `/`」 | 词条定义要能描述多资源页面；是否新增「页包」词条由 domain 决策 |
| D3 | `docs/adr/0037-console-store-seam.md:11` | 「控制台是 daemon 自托管的**单页**（`/`，`src/assets/console/index.html`）」 | ADR 是历史记录：按 `docs/agents/domain.md` 的约定，与 ADR 冲突要显式提出；回填还是追加新 ADR 需要拍板 |
| D4 | `docs/architecture.md:253`、`:503` | `console.rs`＝「控制台内嵌资产表（构建期递归清单；`/` 与 `/assets/*`）」；ADR 表写「复用 `assets/console/index.html` 控制台」 | 资产表与 URL 仍成立，但「递归清单」与「复用单页」需补页包维度 |
| D5 | `src/assets/console/modules/README.md:3,5,19,24,45,49` | 「生产页仍由 `minify-static` 生成**单资产**」（`:49`）、「拆分以**组装结果与拆分前逐字节一致**为准」（`:19`）、「脚本按原文件顺序拼装」（`:24`）、预览逐文件引用（`:45`） | 这些句子在拆包后直接失效；其中 `:49` 与新形态矛盾，`:19` 的逐字节约束不可能继续成立 |
| D6 | `docs/testing.md:159-169`、`:363` | 命令清单与 CI 对照表都没有 `check.mjs guardrail` | 补 guardrail 档与其中的控制台检查；拆包新增检查后同步 |

文档没有自动检查，改动不会红；它们决定后来的人是否知道「页面不再是一个文件」。

---

## 7. 汇总表

分类规则：**「必须改」= 无论加载形态怎么选，这个点的契约都要重新确认或补齐**；
**「可能不用改」= 只有在列出的先决条件成立时才能原样保留**；**「需要 ADR 拍」= 决定条件项是否触发的选型问题**。

### 7.1 必须改

| 编号 | 对象 | 为什么无条件要改 | 不改的红/后果 |
| --- | --- | --- | --- |
| C1 | manifest 三段 + 全树归属校验 | 页包成员关系无处表达；包文件要么「未列出」要么塞进错误区段 | `assemble-console` 抛错 → `check-console` 退出 2、`minify-static` 失败 |
| C3 | 跨包共享作用域与启动调用 | 按需加载后 `boot.js` 调用的 plugins/flows 函数在启动时不存在；单脚本编译门也要拆 | 拼接失败会红（`does not compile`）；运行时 `ReferenceError` 不会红 |
| C4 | 多产物的生成入口与过期判定 | 每个包都要生成、落盘、被 `--check` 覆盖 | 缺行不会红；包缺失/过期只在运行时 404 |
| C7 | 期望包集合的构建/测试断言 | `build.rs` 只断言 `index.html`，测试只比较 static 与嵌入表 | 缺包不会红；运行时 404 |
| C14 | `check-console` 的输入契约 | 检查器必须说明自己检查的是哪个产物；`script-compiles` 只取第一个脚本 | 页面不完整 → C15/C16 成片失败；只剩加载器 → 编译检查变摆设 |
| C19 | guardrail 档与 CI 接线 | 新增检查要挂进列表；目前 CI 根本不跑控制台检查 | 合并门不会红 |
| C21 | 桌面 shell 页面入口 | `plugins` 按需加载后 `window.svcdOpenPlugin/svcdToast/svcdShortcutResult` 在 load 时不存在 | 运行时 `TypeError`，#505 回归，无测试 |

### 7.2 可能不用改（附条件）

| 编号 | 对象 | 在什么条件下可以不动 |
| --- | --- | --- |
| C2 | 一 style 一 script 的标记契约 | base 页仍是一个内联脚本（加载器）+ 一个 style，包由该脚本运行时取；页面不出现带属性标签 |
| C5 | 压缩器的无属性标签限制 | 同上：页面里不出现 `<script src>`/`type=` 等带属性标签 |
| C6 | JS 压缩的文本假设 | 所有包文本仍只用 `//` 注释、无块注释、可被同一套压缩器处理 |
| C8 | `assemblePreview` 形态 | 接受预览继续「全量 eager」，且文档明确它不代表按需加载；自测保持绿 |
| C9 | `console.rs` 的 URL 模型与测试 | 所有包 URL 都留在 `/assets/` 下，且不新增 `index.html` 别名 |
| C10 | `media.rs` 扩展名表 | 包只用 `.js`/`.mjs`/`.css`/`.html`/`.json`（都已在表内） |
| C11 | `routes.rs` 路由行 | 不新增 URL 空间（包仍走 `/assets/{Rest}`） |
| C12 | 公开/同源边界 | 登录页需要的包在登录前可取；包不引入新的鉴权要求 |
| C13 | ETag/304 与缓存 | 接受每包一次条件请求的成本；`no-store` 的 HTML 片段可接受 |
| C15 | 跨模块文本抽取 | C14 选择「保留一份包含全部模块文本的拼接视图」给检查器，且 `functionBody`/CSS 规则仍能命中 |
| C16 | 自测注入契约 | 同上：177 个 `mutate` 的目标文本仍在检查器输入里 |
| C17 | `/assets/` 字面量扫描 | 包 URL 仍以字面量出现在页面或 base 脚本里（例如清单数组），现有正则能枚举到 |
| C18 | `check-flow-editor-v4*.mjs` | editor-v4 仍是分文件经典脚本、挂 `globalThis`、路径不变；否则必须改（见 ADR-A6） |
| C20 | 桌面 `page_ready` 判定 | 包用 `fetch`/XHR 加载，不产生 `PageLoadEvent` |
| C22 | head 桌面标记与 desktop CSS | 它们仍属于 base/首屏资源 |

### 7.3 需要 ADR 拍

| 编号 | 要拍的事 | 决定哪些耦合点的形状 | 不拍会怎样 |
| --- | --- | --- | --- |
| A1 | 加载形态（内联加载器动态注入 / 带标签外部资源 / ES module / 文档或 iframe 加载） | 是否触发 C2、C5、C6、C18、C20、C21，以及 C3 的替代编译门怎么做 | 各耦合点的「必须改」清单无法收敛 |
| A2 | 包边界写在哪（manifest 新维度 / 独立包清单 / 目录约定） | C1 的改法、C4 的产物表、C7 的期望集合 | 拼装器与校验器会各说各话 |
| A3 | 包产物落在哪、何时生成（提交进 `src/assets/static/` / 构建期生成） | C4、C7；是否还要保留「手动 minify + `--check`」 | 会出现「static 有旧包、源码有新包」的静默漂移 |
| A4 | `check-console` 的输入契约（保留全模块拼接视图 / 改成按包输入 / 两者并存） | C14、C15、C16、C17 | 主守卫无法继续工作或失去覆盖 |
| A5 | 包 URL 空间（继续 `/assets/*` / 新前缀） | C9、C10、C11、C12 | 路由、缓存、鉴权三张表要重复改 |
| A6 | editor-v4 的文件形态（保持分文件经典脚本 / 模块化或打包） | C18，以及 ADR-0059/0060 的检查描述是否要改 | 两条 vm 检查可能直接红，或静默测错顺序 |
| A7 | 桌面就绪信号（页面 load / 页面主动上报） | C20、C21 的解法 | #505 类回归没有防线 |
| A8 | 文档口径（ADR-0037 回填还是追加新 ADR；GLOSSARY 是否新增「页包」） | D2、D3 | 术语与历史记录互相矛盾 |

---

## 8. 未确认与未覆盖

1. **没有浏览器/WebView 实跑**：桌面壳的 #505 回归（C21）与首屏闪框（C22）没有端到端测试，
   本文只能从调用时机与全局定义位置推断。
2. **没有测拆包后的性能**：C13 只指出「每包一次 ETag/304」的成本，未量化首屏请求数与慢网表现。
3. **`SVCD_CONSOLE_PAGE` 没有使用者**：全仓 grep 只有 `check-console.mjs` 自己读它
   （`tools/check-console.mjs:5135`），看起来是预留 hook；拆包时它可以成为「检查器输入」的现成入口之一，
   但本文不把它当方案。
4. **`docs/specs/` 未发现「单页」措辞**：除 README、GLOSSARY、ADR-0037 与模块 README 外，
   产品/规格文档里没有把控制台描述成单文件的段落（已 grep `单页`/`单文件`/`单资产`/`自托管`）。
5. **manifest 之外是否还有顺序来源**：`check-flow-editor-v4*.mjs` 的手工文件顺序与 manifest
   不一致时没有检查能发现；这属于既有缺口，不是拆包引入的，但拆包时更容易踩到。

---

## 附录：审计口径

- 行号均来自本文分支上 main 的只读源码；`.mjs` 文件在工作区是 CRLF，统计脚本先归一化为 LF。
- 「177 条检查」= `check-console.mjs` 里 `    id: "..."` 的块数；`CHECKS` 的实际运行结果也是 177。
- 「295 处 `functionBody` 调用」= 282 处字面量名字 + 13 处动态名字（不含函数定义本身）。
- 「163 个不同函数名」= 字面量 `functionBody(page, "名字")` 去重后的数量；
  其中 8 个名字是嵌套函数（`showTab`、`mark`、`markTabs`、`field`、`waitForRestart`、`buildRow`、
  `failedNote`、`closeDetail`），无法归属到顶层模块，统计时未计入目录分布。
- 模块归属按 `function 名字(` 的**首次**声明所在目录计算；一个函数若在多个模块里重名，只记第一次。
