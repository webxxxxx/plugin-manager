#!/usr/bin/env node
// 把可读控制台页面从薄壳和按模块拆分的源码拼起来。
//
// 运行时仍然是单页（`build.rs` 只嵌入压缩后的
// `src/assets/static/index.html`），但源码按功能拆开：
//
//   src/assets/console/index.html             薄壳：head、构建标记
//   src/assets/console/console.manifest.json  显式拼装顺序
//   src/assets/console/modules/<feature>/     该功能自己的 HTML / CSS / JS
//
// manifest 决定拼装顺序，目录名只用来归类。`styles` 是去掉外壳缩进的 CSS
// （拼装时补回两格）；`body` 是静态标记片段；`scripts` 是普通 JavaScript。
// 文件按列出的顺序拼接，再注入薄壳的对应标记。
//
//   node tools/assemble-console.mjs              打印可读整页
//   node tools/assemble-console.mjs --preview    生成本地预览页 preview.html
//   node tools/assemble-console.mjs --self-test  证明各道校验会拒绝坏树
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, "..");
const CONSOLE_DIR = "src/assets/console";
const SHELL = "index.html";
const MANIFEST = "console.manifest.json";
const MODULES = "modules";

const PARTS = {
  styles: { marker: "/* @console:styles */", extension: ".css" },
  body: { marker: "<!-- @console:body -->", extension: ".html" },
  scripts: { marker: "// @console:scripts", extension: ".js" },
};
const PART_NAMES = Object.keys(PARTS);

function fail(message) {
  throw new Error("assemble-console: " + message);
}

function normalize(text) {
  return text.replace(/\r\n?/g, "\n");
}

/// 去掉文件末尾的一个换行，让片段之间只拼一个 `\n`：故意以空行结尾的片段
/// 会保留那个空行。
function withoutFinalNewline(text) {
  return text.endsWith("\n") ? text.slice(0, -1) : text;
}

function readManifest(dir) {
  const path = join(dir, MANIFEST);
  if (!existsSync(path)) fail(`missing manifest: ${CONSOLE_DIR}/${MANIFEST}`);
  let manifest;
  try {
    manifest = JSON.parse(readFileSync(path, "utf8"));
  } catch (error) {
    fail(`cannot parse ${CONSOLE_DIR}/${MANIFEST}: ${error.message}`);
  }
  if (!manifest || typeof manifest !== "object" || Array.isArray(manifest)) {
    fail(`${CONSOLE_DIR}/${MANIFEST} must be an object`);
  }
  for (const key of Object.keys(manifest)) {
    if (!PART_NAMES.includes(key)) {
      fail(`${CONSOLE_DIR}/${MANIFEST} has unknown section "${key}" (expected ${PART_NAMES.join(", ")})`);
    }
  }
  for (const part of PART_NAMES) {
    const list = manifest[part];
    if (!Array.isArray(list) || list.length === 0) {
      fail(`${CONSOLE_DIR}/${MANIFEST} must list at least one "${part}" file`);
    }
    for (const entry of list) {
      if (typeof entry !== "string" || entry.trim() === "") {
        fail(`${CONSOLE_DIR}/${MANIFEST} has a non-string "${part}" entry`);
      }
      if (entry.startsWith("/") || entry.split(/[\\/]/).includes("..")) {
        fail(`${CONSOLE_DIR}/${MANIFEST} entry "${entry}" must stay inside the console directory`);
      }
      if (!entry.endsWith(PARTS[part].extension)) {
        fail(`${CONSOLE_DIR}/${MANIFEST} "${entry}" is not a ${PARTS[part].extension} file, so it does not belong in "${part}"`);
      }
    }
  }
  return manifest;
}

function walkModuleFiles(dir, base) {
  const found = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) found.push(...walkModuleFiles(full, base));
    else if (entry.isFile()) found.push(relative(base, full).split(sep).join("/"));
  }
  return found;
}

/// 每个模块源文件必须恰好出现在一个区段：拼装器悄悄没读到的文件，正是这道
/// 校验要拦的失败。
function validateManifestTree(dir, manifest) {
  const listed = new Map();
  for (const part of PART_NAMES) {
    for (const entry of manifest[part]) {
      if (listed.has(entry)) {
        fail(`${CONSOLE_DIR}/${MANIFEST} lists "${entry}" twice (in "${listed.get(entry)}" and "${part}")`);
      }
      listed.set(entry, part);
      if (!existsSync(join(dir, entry))) {
        fail(`${CONSOLE_DIR}/${MANIFEST} lists missing file "${entry}" (section "${part}")`);
      }
    }
  }
  const modulesDir = join(dir, MODULES);
  if (!existsSync(modulesDir)) fail(`missing module directory: ${CONSOLE_DIR}/${MODULES}`);
  const known = new Set(Object.values(PARTS).map((part) => part.extension));
  for (const file of walkModuleFiles(modulesDir, dir)) {
    if (!known.has(file.slice(file.lastIndexOf(".")))) continue;
    if (!listed.has(file)) {
      fail(`${CONSOLE_DIR}/${file} is not listed in ${CONSOLE_DIR}/${MANIFEST}, so it would never reach the page`);
    }
  }
}

function inject(shell, part, content) {
  return shell.replace(PARTS[part].marker, () => content);
}

function indentedCss(css) {
  return css
    .split("\n")
    .map((line) => (line === "" ? "" : "  " + line))
    .join("\n");
}

/// 读薄壳、manifest 和各模块片段；生产页与本地预览共用这一份来源。
function readSources(root) {
  const dir = join(root, CONSOLE_DIR);
  const shellPath = join(dir, SHELL);
  if (!existsSync(shellPath)) fail(`missing shell: ${CONSOLE_DIR}/${SHELL}`);
  const shell = normalize(readFileSync(shellPath, "utf8"));
  const manifest = readManifest(dir);
  validateManifestTree(dir, manifest);
  const fragments = {};
  for (const part of PART_NAMES) {
    fragments[part] = manifest[part].map((entry) => {
      const text = normalize(readFileSync(join(dir, entry), "utf8"));
      return withoutFinalNewline(text);
    });
  }
  return { shell, manifest, fragments };
}

function ensureScriptCompiles(scripts) {
  try {
    new vm.Script(scripts, { filename: "console.js" });
  } catch (error) {
    fail("the assembled script does not compile: " + error.message);
  }
}

/// 纯拼装步骤：薄壳加上已经读好、排好序的片段。
export function assemble({ shell, fragments }) {
  let css = fragments.styles.join("\n");
  const body = fragments.body.join("\n");
  const scripts = fragments.scripts.join("\n");
  if (css.trim() === "") fail("the assembled stylesheet is empty");
  if (body.trim() === "") fail("the assembled body is empty");
  if (scripts.trim() === "") fail("the assembled script is empty");
  ensureScriptCompiles(scripts);
  css = indentedCss(css);
  for (const part of PART_NAMES) {
    const marker = PARTS[part].marker;
    const count = shell.split(marker).length - 1;
    if (count !== 1) {
      fail(`${CONSOLE_DIR}/${SHELL} must contain ${marker} exactly once (found ${count})`);
    }
  }
  const order = PART_NAMES.map((part) => shell.indexOf(PARTS[part].marker));
  if (order.join() !== [...order].sort((a, b) => a - b).join()) {
    fail(`${CONSOLE_DIR}/${SHELL} markers must appear in the order ${PART_NAMES.join(" -> ")}`);
  }
  let page = inject(shell, "styles", css);
  page = inject(page, "body", body);
  page = inject(page, "scripts", scripts);
  return page;
}

export function assembleConsole({ root = ROOT } = {}) {
  const { shell, fragments } = readSources(root);
  return normalize(assemble({ shell, fragments }));
}

/// 本地预览页：CSS/JS 用相对路径直接引用模块文件，body 由片段拼成。
/// 生产页不使用它；它只是让人用 file:// 打开就能看布局，数据由
/// `preview/mock.js` 在本地补齐。
export function assemblePreview({ root = ROOT } = {}) {
  const { shell, manifest, fragments } = readSources(root);
  ensureScriptCompiles(fragments.scripts.join("\n"));
  const styleAt = shell.indexOf("<style>");
  if (styleAt < 0) fail(`${CONSOLE_DIR}/${SHELL} has no <style> block to preview`);
  const head = shell
    .slice(0, styleAt)
    .trimEnd()
    .replace('href="/assets/favicon.svg"', 'href="favicon.svg"');
  const links = manifest.styles
    .map((entry) => `<link rel="stylesheet" href="${entry}">`)
    .join("\n");
  const scripts = manifest.scripts
    .map((entry) => `<script src="${entry}"></script>`)
    .join("\n");
  const body = fragments.body.join("\n").replace(/src="\/assets\//g, 'src="');
  return [
    head,
    "<!-- 本地预览：由 node tools/assemble-console.mjs --preview 生成，勿直接改；CSS/JS 走相对路径，数据由 preview/mock.js 提供。 -->",
    links,
    "</head>",
    "<body>",
    body,
    '<script src="preview/mock.js"></script>',
    scripts,
    "</body>",
    "</html>",
    "",
  ].join("\n");
}

function writeTree(root, files) {
  const dir = join(root, CONSOLE_DIR);
  for (const [relativePath, content] of Object.entries(files)) {
    const full = join(dir, relativePath);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, content, { encoding: "utf8", flag: "w" });
  }
}

function fixture({ shellMarker = true, duplicateMarker = false } = {}) {
  const lines = [
    "<!DOCTYPE html>",
    "<html><head><style>",
    "/* @console:styles */",
    "</style></head><body>",
    "<!-- @console:body -->",
  ];
  if (duplicateMarker) lines.push("<!-- @console:body -->");
  lines.push("<script>", shellMarker ? "// @console:scripts" : "", "</script></body></html>", "");
  const shell = lines.join("\n");
  return {
    "index.html": shell,
    "console.manifest.json": JSON.stringify({
      styles: ["modules/base/base.css"],
      body: ["modules/base/base.html"],
      scripts: ["modules/base/base.js"],
    }),
    "modules/base/base.css": "body { color:red; }\n",
    "modules/base/base.html": "<p>hi</p>\n",
    "modules/base/base.js": "let ready = true;\n",
  };
}

function expectFailure(label, files, pattern) {
  const root = mkdtempSync(join(tmpdir(), "assemble-console-"));
  try {
    writeTree(root, files);
    assembleConsole({ root });
    throw new Error(label + ": expected a failure, got a page");
  } catch (error) {
    if (!pattern.test(error.message)) {
      throw new Error(label + ": wrong failure: " + error.message);
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

export function selfTest() {
  const root = mkdtempSync(join(tmpdir(), "assemble-console-"));
  const cases = [];
  try {
    const files = fixture();
    writeTree(root, files);
    const page = assembleConsole({ root });
    for (const wanted of [
      "<style>\n  body { color:red; }\n</style>",
      "<body>\n<p>hi</p>\n<script>",
      "<script>\nlet ready = true;\n</script>",
    ]) {
      if (!page.includes(wanted)) throw new Error("selftest: happy path is missing " + JSON.stringify(wanted));
    }
    cases.push("happy path");
    const preview = assemblePreview({ root });
    for (const wanted of [
      '<link rel="stylesheet" href="modules/base/base.css">',
      '<script src="preview/mock.js"></script>',
      '<script src="modules/base/base.js"></script>',
      "<body>\n<p>hi</p>\n<script src=\"preview/mock.js\"></script>",
    ]) {
      if (!preview.includes(wanted)) throw new Error("selftest: preview is missing " + JSON.stringify(wanted));
    }
    if (preview.includes("/assets/")) throw new Error("selftest: preview still points at absolute /assets/");
    cases.push("preview");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }

  expectFailure("missing scripts marker", fixture({ shellMarker: false }), /must contain \/\/ @console:scripts exactly once/);
  cases.push("missing marker");
  expectFailure("duplicate body marker", fixture({ duplicateMarker: true }), /must contain <!-- @console:body --> exactly once/);
  cases.push("duplicate marker");
  {
    const files = fixture();
    delete files["modules/base/base.js"];
    expectFailure("missing listed file", files, /lists missing file "modules\/base\/base\.js"/);
    cases.push("missing file");
  }
  {
    const files = fixture();
    files["modules/base/orphan.js"] = "let orphan = true;\n";
    expectFailure("unlisted module file", files, /modules\/base\/orphan\.js is not listed/);
    cases.push("unlisted file");
  }
  {
    const files = fixture();
    files["console.manifest.json"] = JSON.stringify({
      styles: ["modules/base/base.css", "modules/base/base.css"],
      body: ["modules/base/base.html"],
      scripts: ["modules/base/base.js"],
    });
    expectFailure("duplicate manifest entry", files, /lists "modules\/base\/base\.css" twice/);
    cases.push("duplicate entry");
  }
  {
    const files = fixture();
    files["console.manifest.json"] = JSON.stringify({
      styles: ["modules/base/base.html"],
      body: ["modules/base/base.html"],
      scripts: ["modules/base/base.js"],
    });
    expectFailure("wrong extension", files, /is not a \.css file/);
    cases.push("wrong extension");
  }
  {
    const files = fixture();
    files["console.manifest.json"] = JSON.stringify({
      styles: ["modules/base/base.css"],
      body: ["modules/base/base.html"],
    });
    expectFailure("missing section", files, /must list at least one "scripts" file/);
    cases.push("missing section");
  }
  {
    const files = fixture();
    files["console.manifest.json"] = JSON.stringify({
      styles: ["../escape.css"],
      body: ["modules/base/base.html"],
      scripts: ["modules/base/base.js"],
    });
    expectFailure("escaping path", files, /must stay inside the console directory/);
    cases.push("path escape");
  }
  {
    const files = fixture();
    files["modules/base/dup.js"] = "let ready = false;\n";
    files["console.manifest.json"] = JSON.stringify({
      styles: ["modules/base/base.css"],
      body: ["modules/base/base.html"],
      scripts: ["modules/base/base.js", "modules/base/dup.js"],
    });
    expectFailure("duplicate top-level declaration", files, /the assembled script does not compile/);
    cases.push("script compile");
  }
  return cases;
}

function isEntryPoint() {
  return process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url);
}

if (isEntryPoint()) {
  const args = process.argv.slice(2);
  if (args.includes("--preview")) {
    const rest = args.filter((arg) => arg !== "--preview");
    if (rest.length > 0) {
      console.error("assemble-console: --preview takes no other arguments");
      process.exit(2);
    }
    try {
      const target = join(ROOT, CONSOLE_DIR, "preview.html");
      writeFileSync(target, assemblePreview());
      console.log(`assemble-console: 已生成 ${CONSOLE_DIR}/preview.html`);
    } catch (error) {
      console.error(error.message);
      process.exit(1);
    }
  } else if (args.includes("--self-test")) {
    try {
      const cases = selfTest();
      console.log(`assemble-console: selftest ok (${cases.length} guard cases)`);
    } catch (error) {
      console.error("assemble-console: selftest FAILED: " + error.message);
      process.exit(1);
    }
  } else {
    if (args.length > 0) {
      console.error("assemble-console: unknown arguments: " + args.join(" "));
      process.exit(2);
    }
    try {
      process.stdout.write(assembleConsole());
    } catch (error) {
      console.error(error.message);
      process.exit(1);
    }
  }
}
