# 控制台模块

`../index.html` 是薄壳：文档 head、首屏 desktop marker，以及三个构建标记。其余内容都在这里，按功能分组。

`../console.manifest.json` 是拼装顺序，也是唯一的顺序来源；目录名只用来按功能归类。没有列进 manifest 的文件永远不会进入页面，拼装器遇到这种文件会直接失败。

| 模块 | 负责 |
| --- | --- |
| `base/` | 变量、外壳布局、共享列表框架、页脚/菜单/表单、弹框、toast、日志框、断点样式；共享 JS（API/登录/图标）、桌面窗口与启动遮罩、启动接线 |
| `plugins/` | 已安装插件页、列表与行操作、上传/安装、配置表单、日志、导出/快捷方式 |
| `catalog/` | 可安装/待更新视图的渲染、store RPC、详情弹框、README/changelog Markdown |
| `flows/` | 编排页、流行、定义/触发器编辑器、运行记录与运行详情 |
| `settings/` | 设置面板、插件根目录、关于/信任、检查更新 |

静态标记放在模块的 `.html` 片段里；只在运行时生成的标记留在对应的 `.js` 里。CSS 文件不写外壳的那两层缩进，拼装时会统一补回。

拆分以「组装结果与拆分前逐字节一致」为准，因此有几处按原文件顺序落位，而不是按功能重新归堆：

- 三个隐藏的 `<input type="file">`（安装、信任、编排上传）留在 `plugins/plugins.html` 末尾，监听器在 `base/boot.js`。
- 两个页面共用的工具栏标记在各自的页面片段里，`catalog/` 只负责视图渲染与详情。
- 手机断点集中在 `base/responsive.css`，保持原文件中所有断点规则的先后顺序。
- 脚本按原文件顺序拼装：`base/core.js` 最先，`base/boot.js` 最后；`base/ui.js` 只有函数声明，靠提升在任意位置可用。

改完任一模块后：

```sh
node tools/assemble-console.mjs            # 打印拼装后的可读整页
node tools/minify-static.mjs               # 重新生成 src/assets/static/
node tools/check-console.mjs --self-test   # 在拼装后的页面上跑契约检查
```

新增文件时，把它加到 `console.manifest.json` 对应区段的正确位置（决定 CSS/JS 的执行顺序）。拼装器会在以下情况明确失败：标记缺失、manifest 列出的文件缺失、模块目录里有未列出的文件、重复条目、扩展名放错区段、拼出的脚本无法编译。
