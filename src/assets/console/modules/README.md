# 控制台模块

`../index.html` 是薄壳：文档 head、首屏 desktop marker，以及三个构建标记。其余内容都在这里，按功能分组。

`../console.manifest.json` 是拼装顺序，也是唯一的顺序来源；目录名只用来按功能归类。没有列进 manifest 的文件永远不会进入页面，拼装器遇到这种文件会直接失败。

| 模块 | 负责 |
| --- | --- |
| `base/` | 变量、外壳布局、共享列表框架、页脚/菜单/表单、弹框、toast、日志框、断点样式；共享 JS（带超时的请求、登录、图标）、桌面窗口与启动遮罩、启动接线 |
| `plugins/` | 已安装插件页、列表与行操作、上传/安装、配置表单、日志、导出/快捷方式 |
| `catalog/` | 可安装/待更新视图的渲染、store RPC、详情弹框、README/changelog Markdown |
| `flows/` | 编排页、流行、定义/触发器编辑器、运行记录与运行详情 |
| `editor/` | 节点编辑器全屏层：按服务分组的能力目录、start/step/end 画布与手动起止连线、子流红框展开、schema 表单检查器、连接校验与保存 |
| `editor-v4/` | flow/2.0 编辑器：P2-A 的 schema/model/mapping/validate 数据层，P2-B 的画布、检查器、映射编辑与运行面板（transport 归 P4）；画布/检查器 view 为纯字符串，编辑器状态在 interaction 里 |
| `settings/` | 设置面板、插件根目录、关于/信任、检查更新 |

静态标记放在模块的 `.html` 片段里；只在运行时生成的标记留在对应的 `.js` 里。CSS 文件不写外壳的那两层缩进，拼装时会统一补回。

拆分以「组装结果与拆分前逐字节一致」为准，因此有几处按原文件顺序落位，而不是按功能重新归堆：

- 三个隐藏的 `<input type="file">`（安装、信任、编排上传）留在 `plugins/plugins.html` 末尾，监听器在 `base/boot.js`。
- 两个页面共用的工具栏标记在各自的页面片段里，`catalog/` 只负责视图渲染与详情。
- 手机断点集中在 `base/responsive.css`，保持原文件中所有断点规则的先后顺序。
- 脚本按原文件顺序拼装：`base/core.js` 最先，`base/boot.js` 最后；`base/ui.js` 只有函数声明，靠提升在任意位置可用。

## 请求超时

控制台的每个请求都要有客户端截止时间：daemon 不响应时（升级中、被慢步骤占住、网络卡住），不能把发起请求的按钮永远留在 `disabled`。

- `base/core.js` 的 `boundedFetch` 用 `AbortController` 给请求加 `API_TIMEOUT_MS`（15 s），响应体的读取也算在同一条截止里；控制台的 store 调用走 `storeCall`（`POST /api/v1/call`），用 `api` 的同一条截止；目录请求默认 5 s。
- 少数路由本来就跑得久：安装包上传、升级检查与应用用 `API_LONG_TIMEOUT_MS`（120 s），免得把一次正常的上传/升级判成失败。
- 超时 reject 一个 `error.timeout = true` 的错误，消息里带请求路径与秒数；它不算「需要登录」，会话内只有 401 会弹登录框。启动探针超时只 toast、不弹登录框；连不上（非超时）仍按旧行为回落到登录页。
- 会禁用按钮的操作必须在失败/超时后把按钮恢复（触发对话框用的是 `finally`）。

`check-console.mjs` 的 `management-requests-are-bounded` / `timeouts-are-not-a-dead-session` / `trigger-buttons-recover` 守住这几条；新增直接 `fetch` 会变红。

## 本地预览

想直接用浏览器打开看布局，运行：

```sh
node tools/assemble-console.mjs --preview
```

然后打开 `../preview.html`。它用相对路径 `<link>` / `<script src>` 引用这里的模块文件，不经过拼装；`../preview/mock.js` 在 `file://`（或带 `?preview=1`）下把 `/api/v1/services`、`/api/v1/flows`、`/api/v1/runs` 等接口换成示例数据。没有 mock 时 `boot()` 会因 `fetch` 失败停在登录页。

- 改 CSS/JS 后刷新即可；改 body 片段或 `console.manifest.json` 顺序后要重跑 `--preview`。
- mock 只覆盖首屏列表、编排列表/运行记录和流定义；配置/安装/删除等写操作会提示“未 mock”。
- 生产页仍由 `minify-static` 生成单资产，不会加载 `preview/mock.js`。

改完任一模块后：

```sh
node tools/assemble-console.mjs            # 打印拼装后的可读整页
node tools/minify-static.mjs               # 重新生成 src/assets/static/
node tools/check-console.mjs --self-test   # 在拼装后的页面上跑契约检查
```

新增文件时，把它加到 `console.manifest.json` 对应区段的正确位置（决定 CSS/JS 的执行顺序）。拼装器会在以下情况明确失败：标记缺失、manifest 列出的文件缺失、模块目录里有未列出的文件、重复条目、扩展名放错区段、拼出的脚本无法编译。
