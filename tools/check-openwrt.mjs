#!/usr/bin/env node
// OpenWrt 嵌入式发行的 guardrail：打包脚本、targets.toml 与文档引用。
//
// 用法：
//   node tools/check-openwrt.mjs --self-test
//
// 这一档是注入测试，不是“跑一遍打包脚本”：坏 targets（缺 arch、全 EOL、
// 坏包管理器、坏 TOML）必须红，恢复后的好输入必须绿；打包脚本自己的
// `--selftest` 再证明缺 procd 脚本 / 缺空间检查的包会被 `--check` 拒绝。
// 最后把 docs/openwrt.md 钉在 `hooks_allowed` 的默认拒绝测试上，防止文档
// 与代码各说各话。
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { join, resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO = resolve(HERE, "..");
const TOOL = join(HERE, "openwrt_package.py");
const TARGETS = join(REPO, "targets.toml");
const DOCS = join(REPO, "docs", "openwrt.md");
const HOOKS_TEST = "hooks_are_allowed_by_default_only_with_the_hooks_feature";

/// CI 用 python3；Windows 开发机可能只有 python（商店版 python3 是 9009 桩）。
function findPython() {
  const candidates = process.env.SVCD_PYTHON ? [process.env.SVCD_PYTHON] : ["python3", "python"];
  for (const candidate of candidates) {
    const probe = spawnSync(candidate, ["-c", "print(1)"], { encoding: "utf8" });
    if (probe.status === 0) return candidate;
  }
  return null;
}

function run(python, args) {
  return spawnSync(python, [TOOL, ...args], {
    cwd: REPO,
    encoding: "utf8",
    env: process.env,
    timeout: 120 * 1000,
  });
}

function selfTest() {
  const failures = [];
  let cases = 0;
  const expect = (name, ok) => {
    cases += 1;
    console.log((ok ? "ok   " : "FAIL ") + name);
    if (!ok) failures.push(name);
  };

  const python = findPython();
  if (!python) {
    console.error("self-test FAILED: 找不到可用的 python3/python（用 SVCD_PYTHON 指定）");
    return 2;
  }
  console.log("python: " + python);

  // 1. 打包脚本自己的注入测试：确定性、缺 procd、缺空间检查、坏 targets。
  const selftest = run(python, ["--selftest"]);
  expect("openwrt_package.py --selftest", selftest.status === 0);
  if (selftest.status !== 0) console.error(selftest.stderr.trim());

  // 2. 仓库里的 targets.toml 必须过约束。
  const targets = run(python, ["--check-targets"]);
  expect("targets.toml 通过约束", targets.status === 0);
  if (targets.status !== 0) console.error(targets.stderr.trim());

  // 3. 未 EOL 的线至少两条、每条覆盖三架构；matrix 是 CI 真正消费的形状。
  const matrixRun = run(python, ["--matrix"]);
  let matrix = null;
  try {
    matrix = JSON.parse(matrixRun.stdout);
  } catch {
    matrix = null;
  }
  expect("--matrix 输出合法 JSON", matrixRun.status === 0 && matrix !== null);
  if (matrix && Array.isArray(matrix.include)) {
    const byLine = new Map();
    for (const job of matrix.include) {
      if (!byLine.has(job.line)) byLine.set(job.line, new Set());
      byLine.get(job.line).add(job.arch);
      if (!job.rust_target || !job.artifact) {
        byLine.get(job.line).delete(job.arch);
        failures.push("matrix 条目缺 rust_target/artifact: " + JSON.stringify(job));
      }
    }
    expect("matrix 至少覆盖两条未 EOL 的线", byLine.size >= 2);
    for (const [line, arches] of byLine) {
      const wanted = ["x86_64", "aarch64", "armv7"];
      expect(
        line + " 覆盖三架构",
        wanted.every((arch) => arches.has(arch)),
      );
    }
  } else {
    expect("matrix 至少覆盖两条未 EOL 的线", false);
  }

  // 4. 坏 targets 必须红，好 targets 必须绿（mjs 这一层的注入）。
  const scratch = join(REPO, ".scratch");
  mkdirSync(scratch, { recursive: true });
  const temp = mkdtempSync(join(scratch, "check-openwrt-"));
  try {
    const good = join(temp, "good.toml");
    writeFileSync(
      good,
      '[openwrt]\n[openwrt."25.12"]\narch = ["x86_64", "aarch64", "armv7"]\n' +
        'kernel = ">=5.15"\npackage_manager = "apk"\neol = false\n',
    );
    const noArch = join(temp, "no-arch.toml");
    writeFileSync(
      noArch,
      '[openwrt]\n[openwrt."25.12"]\narch = []\nkernel = ">=5.15"\n' +
        'package_manager = "apk"\neol = false\n',
    );
    const allEol = join(temp, "all-eol.toml");
    writeFileSync(
      allEol,
      '[openwrt]\n[openwrt."23.05"]\narch = ["x86_64"]\nkernel = ">=5.15"\n' +
        'package_manager = "opkg"\neol = true\n',
    );
    const broken = join(temp, "broken.toml");
    writeFileSync(broken, "[openwrt\n");

    expect("好 targets 通过", run(python, ["--check-targets", "--targets-file", good]).status === 0);
    expect("缺 arch 的 targets 被拒", run(python, ["--check-targets", "--targets-file", noArch]).status === 1);
    expect("全 EOL 的 targets 被拒", run(python, ["--check-targets", "--targets-file", allEol]).status === 1);
    expect("坏 TOML 是输入错误", run(python, ["--check-targets", "--targets-file", broken]).status === 2);

    // 5. --check 的接线：不是包的文件必须被拒绝（缺 procd/空间检查由 python
    //    自检覆盖，这里只证明 CLI 真的在调它）。
    const garbage = join(temp, "garbage.ipk");
    writeFileSync(garbage, "not an ar archive");
    expect("不是包的 .ipk 被 --check 拒绝", run(python, ["--check", garbage]).status === 2);
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }

  // 6. 文档引用必须指向真实的默认拒绝测试（票面验收：--allow-hooks 才放行）。
  const source = readFileSync(join(REPO, "src", "manage", "check", "plugin.rs"), "utf8");
  expect("默认拒绝测试仍在 src/manage/check/plugin.rs", source.includes("fn " + HOOKS_TEST));
  const docs = readFileSync(DOCS, "utf8");
  expect("docs/openwrt.md 引用默认拒绝测试", docs.includes(HOOKS_TEST));
  expect("docs/openwrt.md 说明 --allow-hooks", docs.includes("--allow-hooks"));
  expect("docs/openwrt.md 说明 overlay 持久目录", docs.includes("/overlay/svcd"));
  expect("docs/openwrt.md 说明 8 MiB 门槛", docs.includes("8 MiB"));
  // 门禁必须挂在独立的 hooks feature 上：挂在 http 上会让发售的 OpenWrt 包
  // 默认放行 hooks（#43 的验收项）。
  const cargo = readFileSync(join(REPO, "Cargo.toml"), "utf8");
  expect("Cargo.toml 有独立的 hooks feature", /^hooks = \[\]$/m.test(cargo));
  expect("hooks 在 default 里", /^default = \[.*"hooks".*\]/m.test(cargo));
  expect("http 不隐含 hooks", /^http = \[\]$/m.test(cargo));
  const gate = source.slice(source.indexOf("pub(crate) fn hooks_allowed"));
  expect(
    "hooks 门禁认 hooks feature 不认 http",
    gate.indexOf('cfg!(feature = "hooks")') >= 0 && gate.slice(0, 400).indexOf('cfg!(feature = "http")') < 0
  );

  if (failures.length) {
    console.error("self-test FAILED: " + failures.length + " case(s)");
    for (const failure of failures) console.error("  - " + failure);
    return 1;
  }
  console.log("self-test: ok (" + cases + " cases)");
  return 0;
}

if (!process.argv.includes("--self-test")) {
  console.error("usage: node tools/check-openwrt.mjs --self-test");
  process.exit(2);
}
process.exit(selfTest());
