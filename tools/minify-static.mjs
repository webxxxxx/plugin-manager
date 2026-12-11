#!/usr/bin/env node
// 拼装并压缩控制台源码到 `src/assets/static/`。这是手动步骤：改
// `src/assets/console/` 下的模块树，运行本脚本，两边一起提交；`build.rs`
// 嵌入生成的文件。
//
// 产出是 `legacy.html`，不是 `index.html`：`/` 现在由手写的跳转壳
// `src/assets/static/index.html` 负责（它把人送到新版控制台），这份可读控制台
// 留在 `/legacy`。跳转壳不参与拼装，改它就是改那一份文件。
//
//   node tools/minify-static.mjs           重写静态文件
//   node tools/minify-static.mjs --check   过期就失败
//   node tools/minify-static.mjs --self-test  证明过期/缺失判定会红、最新会绿
//
// 页面由 `src/assets/console/index.html` 加上 `console.manifest.json` 里
// 按顺序列出的模块拼成；见 tools/assemble-console.mjs。
//
// 压缩器刻意不依赖第三方库。CSS 压紧；JavaScript 去掉注释、缩进和可省的
// 空格（字符串原样保留），不改标识符。
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { assembleConsole } from "./assemble-console.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, "..");

const FILES = [
  { kind: "console", input: "src/assets/console/index.html", output: "src/assets/static/legacy.html" },
  { kind: "svg", input: "src/assets/console/favicon.svg", output: "src/assets/static/favicon.svg" },
  { kind: "svg", input: "src/assets/console/default.svg", output: "src/assets/static/default.svg" },
  { kind: "svg", input: "src/assets/console/default-headless.svg", output: "src/assets/static/default-headless.svg" },
];

function sourceOf(entry) {
  return entry.kind === "console"
    ? assembleConsole()
    : readFileSync(join(ROOT, entry.input), "utf8");
}

function minifyCss(css) {
  return css
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/\s+/g, " ")
    .replace(/\s*([{}:;,])\s*/g, "$1")
    .replace(/;}/g, "}")
    .trim();
}

const WORD = /[A-Za-z0-9_$]/;

// A space is load-bearing only between two word characters (two identifiers,
// a keyword and a name) or between two characters that would otherwise form a
// different token (`++`, `--`, a comment start).
function needsSpace(previous, next) {
  if (!previous || !next) return false;
  if (WORD.test(previous) && WORD.test(next)) return true;
  if ((previous === "+" && next === "+") || (previous === "-" && next === "-")) return true;
  return previous === "/" && next === "/";
}

// JavaScript is whitespace-insensitive except inside strings. This scanner
// keeps single quotes, double quotes and template literals verbatim; the page
// has no block comments or inline line comments, so comment removal is
// line-oriented and safe.
function minifyJs(js) {
  const kept = [];
  for (const line of js.replace(/\r\n?/g, "\n").split("\n")) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("//")) continue;
    kept.push(trimmed);
  }

  const code = kept.join("\n");
  let out = "";
  let quote = null;
  let escaped = false;
  let regex = false;
  let inClass = false;
  for (let index = 0; index < code.length; index += 1) {
    const char = code[index];
    if (regex) {
      out += char;
      if (escaped) escaped = false;
      else if (char === "\\") escaped = true;
      else if (char === "[") inClass = true;
      else if (char === "]") inClass = false;
      else if (char === "/" && !inClass) regex = false;
      continue;
    }
    if (quote) {
      out += char;
      if (escaped) escaped = false;
      else if (char === "\\") escaped = true;
      else if (char === quote) quote = null;
      continue;
    }
    if (char === "'" || char === '"' || char === "`") {
      quote = char;
      out += char;
      continue;
    }
    if (char === "/") {
      // A slash is a regex opener after an operator, a delimiter or `(`; after
      // a value it is division. This page only has the former.
      const previous = out.replace(/\s+$/, "").slice(-1);
      if (!previous || "([{:;,=!&|?+-*%^~<>".includes(previous)) {
        regex = true;
        inClass = false;
        out += char;
        continue;
      }
    }
    if (/\s/.test(char)) {
      let next = index + 1;
      while (next < code.length && /\s/.test(code[next])) next += 1;
      if (needsSpace(out[out.length - 1] || "", code[next] || "")) out += " ";
      index = next - 1;
      continue;
    }
    out += char;
  }
  // Comment removal is line-oriented, so a `/* ... */` leaves the scanner
  // inside the comment: the "minified" script then keeps every newline and the
  // page ships unminified. Fail loudly instead, and point at the fix.
  if (out.includes("\n")) {
    throw new Error("the inline script has a block comment or an unclosed quote; use // comments");
  }
  return out;
}

function minifyHtml(source) {
  let html = source.replace(/\r\n?/g, "\n");
  // Every block, not just the first: the page has a small head script (the
  // desktop marker) ahead of the main one, and minifying only the first block
  // would leave the whole page unminified without failing anywhere. A tag the
  // patterns below do not cover would ship unminified the same way, so refuse
  // anything but a plain `<script>`/`<style>`.
  for (const tag of ["script", "style"]) {
    const any = (html.match(new RegExp("<" + tag + "\\b[^>]*>", "g")) || []).length;
    const plain = (html.match(new RegExp("<" + tag + ">", "g")) || []).length;
    if (any !== plain) {
      throw new Error(`index.html has a <${tag}> with attributes; teach the minifier to handle it`);
    }
    if (plain === 0) throw new Error(`index.html has no <${tag}> block`);
  }
  html = html
    .replace(/<style>([\s\S]*?)<\/style>/g, (_, css) => "<style>" + minifyCss(css) + "</style>")
    .replace(/<script>([\s\S]*?)<\/script>/g, (_, js) => "<script>" + minifyJs(js) + "</script>");
  html = html
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/>\s+</g, "><")
    .replace(/[ \t]+\n/g, "\n")
    .replace(/\n{2,}/g, "\n")
    .trim();
  return html + "\n";
}

function minifySvg(source) {
  return (
    source
      .replace(/<\?xml[^>]*\?>/g, "")
      .replace(/<!--[\s\S]*?-->/g, "")
      .replace(/>\s+</g, "><")
      .replace(/\s{2,}/g, " ")
      .trim() + "\n"
  );
}

function build(entry, source) {
  return entry.kind === "svg" ? minifySvg(source) : minifyHtml(source);
}

// 已生成产物与刚压缩结果的比较。`--check` 和 `--self-test` 共用这一处判定，
// 自测注入的「过期/缺失」走的就是真实检查路径（#666）。
function isCurrent(current, minified) {
  return current.replace(/\r\n/g, "\n") === minified;
}

// 注入自测：三种产物输入各走一遍真实比较，证明 --check 会红也会绿。
if (process.argv.includes("--self-test")) {
  const page = FILES[0];
  const minified = build(page, sourceOf(page));
  if (!isCurrent(minified, minified)) {
    throw new Error("an up-to-date output was reported stale");
  }
  if (isCurrent(minified + " ", minified)) {
    throw new Error("a changed output was not reported stale");
  }
  if (isCurrent("", minified)) {
    throw new Error("a missing output was not reported stale");
  }
  console.log("minify-static: selftest ok (up-to-date, stale and missing outputs)");
  process.exit(0);
}

const check = process.argv.includes("--check");
let stale = 0;
for (const entry of FILES) {
  const source = sourceOf(entry);
  const minified = build(entry, source);
  const before = source.length;
  const target = join(ROOT, entry.output);
  if (check) {
    const current = existsSync(target) ? readFileSync(target, "utf8") : "";
    if (!isCurrent(current, minified)) {
      console.error(`minify-static: ${entry.output} is stale; run node tools/minify-static.mjs`);
      stale += 1;
    } else {
      console.log(`minify-static: ${entry.output} is current`);
    }
  } else {
    writeFileSync(target, minified);
    const after = minified.length;
    const percent = ((1 - after / before) * 100).toFixed(1);
    console.log(`minify-static: ${entry.input} -> ${entry.output} ${before} -> ${after} chars (-${percent}%)`);
  }
}
if (stale > 0) process.exit(1);
