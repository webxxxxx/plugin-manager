//! 拼装后的控制台页面契约检查。
//!
//! 可读源码是薄壳（`src/assets/console/index.html`）加上
//! `src/assets/console/console.manifest.json` 里按顺序列出的模块；检查跑在
//! 这些模块拼成的页面上，所以规则或函数放在哪个模块都能被检查到。
//!
//! 仓库里没有浏览器或 DOM 库，设置面板的结构在源码层检查：标签条必须存在，
//! 每个分组各自成为一页，切换标签只能切 class（#297）。切换时重建会丢未保存
//! 的修改，这正是最后两条检查守的失败。
//!
//! `--self-test` 对页面副本逐条注入坏改动，证明检查会变红，再跑真实页面证明
//! 恢复绿色。新增检查必须同时补自己的注入。
import { existsSync, readFileSync } from "node:fs";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import { assembleConsole } from "./assemble-console.mjs";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");

function readPage(path) {
  // The checkout is CRLF on Windows; every check here is a substring match, so
  // one line ending keeps the multi-line ones working on both hosts.
  return readFileSync(path, "utf8").replace(/\r\n/g, "\n");
}

function scriptOf(page) {
  const match = /<script[^>]*>([\s\S]*?)<\/script>/.exec(page);
  if (!match) throw new Error("the page has no inline script");
  return match[1];
}

/** The source of `function name(...) { ... }` including its body braces. */
function functionBody(page, name) {
  const start = page.indexOf("function " + name + "(");
  if (start < 0) throw new Error("the page has no function " + name);
  const open = page.indexOf("{", start);
  let depth = 0;
  for (let index = open; index < page.length; index += 1) {
    const char = page[index];
    if (char === "{") depth += 1;
    else if (char === "}") {
      depth -= 1;
      if (depth === 0) return page.slice(open + 1, index);
    }
  }
  throw new Error("function " + name + " is not closed");
}

function cssRule(page, selector) {
  const start = page.indexOf(selector + " {");
  if (start < 0) return null;
  const end = page.indexOf("}", start);
  return page.slice(start + selector.length + 1, end);
}

/** The last `selector { ... }` rule, for selectors a breakpoint redefines. */
function lastRule(page, selector) {
  const start = page.lastIndexOf(selector + " {");
  if (start < 0) return null;
  const end = page.indexOf("}", start);
  return page.slice(start + selector.length + 1, end);
}

/** The body of `@media (<query>) { ... }`; braces matched so nested rules stay. */
function mediaBlock(page, query) {
  const start = page.indexOf("@media (" + query + ") {");
  if (start < 0) return null;
  const open = page.indexOf("{", start);
  let depth = 0;
  for (let index = open; index < page.length; index += 1) {
    if (page[index] === "{") depth += 1;
    else if (page[index] === "}") {
      depth -= 1;
      if (depth === 0) return page.slice(open + 1, index);
    }
  }
  return null;
}

// #643: both first-screen calls must run after the footer exists; the check and
// its injection share the literals so a reindent cannot break only one side.
const SETTINGS_INITIAL_TAB = "if (initialGroup && pages[initialGroup]) showTab(initialGroup);";
const SETTINGS_FALLBACK_TAB = "else if (groups.length) showTab(groups[0]);";

const CHECKS = [
  {
    id: "script-compiles",
    run(page) {
      new vm.Script(scriptOf(page));
      return "the inline script compiles";
    },
    mutate(page) {
      return page.replace("<script>", "<script>\nfunction (");
    },
  },
  {
    id: "tab-page-hidden",
    run(page) {
      const hidden = cssRule(page, ".settings-tab");
      const shown = cssRule(page, ".settings-tab.active");
      if (!hidden || !/display:\s*none/.test(hidden)) {
        throw new Error("a settings page must be hidden until it is active");
      }
      if (!shown || !/display:\s*block/.test(shown)) {
        throw new Error("the active settings page must be shown");
      }
      return "only the active page is displayed";
    },
    mutate(page) {
      return page.replace(".settings-tab { display:none; }", ".settings-tab { display:block; }");
    },
  },
  {
    id: "tab-strip-wraps",
    run(page) {
      const strip = cssRule(page, ".sheet-tabs");
      if (!strip || !/flex-wrap:\s*wrap/.test(strip)) {
        throw new Error("the tab strip must wrap instead of scrolling sideways");
      }
      if (/overflow-x:\s*(auto|scroll)/.test(strip)) {
        throw new Error("a sideways scrollbar hides tabs with no hint that they exist");
      }
      return "the tab strip wraps instead of scrolling sideways";
    },
    mutate(page) {
      return page.replace(/(\.sheet-tabs \{[^}]*?)flex-wrap:wrap;/s, "$1overflow-x:auto;");
    },
  },
  {
    id: "sheet-fixed-height",
    run(page) {
      const sheet = cssRule(page, ".modal .panel.sheet");
      if (!sheet || !/height:\s*min\(/.test(sheet)) {
        throw new Error("the settings sheet needs a fixed height: tabs hold different row counts");
      }
      const body = cssRule(page, ".sheet .sheet-body");
      if (!body || !/overflow:\s*auto/.test(body)) {
        throw new Error("only the body may scroll inside a fixed-height sheet");
      }
      return "the sheet keeps one height while the body scrolls";
    },
    mutate(page) {
      return page.replace(
        /\.modal \.panel\.sheet \{[^}]*?height:min\(720px,90vh\);/s,
        ".modal .panel.sheet { display:flex; flex-direction:column; height:auto;",
      );
    },
  },
  {
    id: "no-readonly-badge",
    run(page) {
      if (page.includes("'只读'") || page.includes('"只读"')) {
        throw new Error("a read-only value is already styled; the badge is noise");
      }
      if (page.includes("setting-source")) {
        throw new Error("the read-only badge class must be gone");
      }
      return "read-only values carry no badge";
    },
    mutate(page) {
      return page.replace(
        "      control.appendChild(value);",
        "      control.appendChild(value);\n      control.appendChild(document.createTextNode('只读'));",
      );
    },
  },
  {
    id: "panel-order",
    run(page) {
      const sheet = functionBody(page, "showSettingsModal");
      const order = ["head", "tabs", "body", "actions"].map((part) => {
        const at = sheet.indexOf("panel.appendChild(" + part + ");");
        if (at < 0) throw new Error("the sheet never appends " + part);
        return at;
      });
      const sorted = [...order].sort((left, right) => left - right);
      if (order.join() !== sorted.join()) {
        throw new Error("the sheet must append head, tabs, body, actions in that order");
      }
      return "the tab strip sits between the head and the body";
    },
    mutate(page) {
      return page.replace(
        "panel.appendChild(tabs);\n  panel.appendChild(body);",
        "panel.appendChild(body);\n  panel.appendChild(tabs);",
      );
    },
  },
  {
    id: "pages-built-once",
    run(page) {
      const body = functionBody(page, "showTab");
      for (const rebuild of ["field(", "passwordField(", "innerHTML", "replaceChildren", "appendChild("]) {
        if (body.includes(rebuild)) {
          throw new Error("showTab rebuilds the form (" + rebuild + "): switching would drop edits");
        }
      }
      if (!body.includes("classList.toggle(")) {
        throw new Error("showTab must only toggle the active class");
      }
      return "switching a tab only toggles classes";
    },
    mutate(page) {
      return page.replace(
        "hideSettingsTip();\n  }\n\n  // A dot on every tab",
        "hideSettingsTip();\n    body.appendChild(document.createElement('div'));\n  }\n\n  // A dot on every tab",
      );
    },
  },
  {
    id: "pages-registered",
    run(page) {
      const loop = functionBody(page, "showSettingsModal");
      for (const binding of ["tabButtons[group] = tab;", "pages[group] = page;"]) {
        if (!loop.includes(binding)) throw new Error("a group is not registered: " + binding);
      }
      if (!loop.includes("showTab(groups[0])")) {
        throw new Error("the sheet must open on the first group");
      }
      return "every group gets a tab and a page";
    },
    mutate(page) {
      return page.replace("    pages[group] = page;\n", "");
    },
  },
  {
    id: "pending-edits-marked",
    run(page) {
      if (!functionBody(page, "mark").includes("markTabs()")) {
        throw new Error("mark() must flag the tab that owns the edit");
      }
      const tabs = functionBody(page, "markTabs");
      if (!tabs.includes("hasOwnProperty.call(changes")) {
        throw new Error("markTabs must look at the pending changes");
      }
      return "a tab with an unsaved edit is marked";
    },
    mutate(page) {
      return page.replace("changes[key] = value;\n    markTabs();", "changes[key] = value;");
    },
  },
  {
    id: "roots-not-editable",
    run(page) {
      const body = functionBody(page, "pluginRootsField");
      if (/input\.readOnly/.test(body) || /item\.input/.test(body)) {
        throw new Error("a root must not be editable in place: re-typing an occupied path is a refused move");
      }
      if (!body.includes("root-row-path")) {
        throw new Error("a root row must show its path as text");
      }
      if (!body.includes("root.default") || !body.includes("plugins > 0")) {
        throw new Error("the default root and roots with plugins must not be removable");
      }
      if (!body.includes("remove.disabled = locked")) {
        throw new Error("a root that cannot be removed must disable its button");
      }
      return "roots are paths: added or removed, never rewritten";
    },
    mutate(page) {
      return page.replace(
        "const text = document.createElement('span');",
        "const input = document.createElement('input');\n    input.readOnly = false;\n    const text = input;",
      );
    },
  },
  {
    id: "roots-added-from-a-field",
    run(page) {
      const body = functionBody(page, "pluginRootsField");
      if (!body.includes("'+ 新增根'") || !body.includes("root-add")) {
        throw new Error("a new root must come from the add field, not from editing a row");
      }
      if (!body.includes("addRow(path, 0, false)")) {
        throw new Error("the add button must turn the typed path into a row");
      }
      return "a typed path becomes a row only when it is added";
    },
    mutate(page) {
      return page.replace("addRow(path, 0, false);", "");
    },
  },
  {
    id: "roots-save-one-line",
    run(page) {
      const body = functionBody(page, "pluginRootsField");
      if (!body.includes("const joined = rows.map(function (item) { return item.path; }).join(',')")) {
        throw new Error("the roots must save as one comma-separated line built from the rows");
      }
      if (!body.includes("mark(entry.key, joined)")) {
        throw new Error("a changed list must mark the key");
      }
      return "the roots save as one comma-separated line";
    },
    mutate(page) {
      return page.replace(
        "const joined = rows.map(function (item) { return item.path; }).join(',')",
        "const joined = rows.map(function (item) { return item.path; }).join(';')",
      );
    },
  },
  {
    id: "roots-revert-unmarks",
    run(page) {
      const body = functionBody(page, "pluginRootsField");
      if (!body.includes("if (joined === initial) unmark(entry.key);")) {
        throw new Error("a list that ends where it started must not be saved");
      }
      return "returning to the starting list drops the pending change";
    },
    mutate(page) {
      return page.replace(
        "if (joined === initial) unmark(entry.key);\n    else mark(entry.key, joined);",
        "mark(entry.key, joined);",
      );
    },
  },
  {
    id: "roots-editor-wired",
    run(page) {
      if (!page.includes("entry.key === 'plugins_dir'")) {
        throw new Error("the plugins_dir row is not bound to the list editor");
      }
      return "plugins_dir renders the list editor";
    },
    mutate(page) {
      return page.replace("entry.key === 'plugins_dir'", "entry.key === 'plugins_dir_old'");
    },
  },
  {
    id: "install-root-asked-when-enabled",
    run(page) {
      const body = functionBody(page, "install");
      if (!body.includes("disk.manualInstallRoot") || !body.includes("roots.length < 2")) {
        throw new Error("the picker must depend on the switch and on more than one root");
      }
      if (!body.includes("chooseInstallRoot(roots, { name: file.name, size: file.size },")) {
        throw new Error("install must ask for a root when the switch is on");
      }
      return "the picker only appears when the switch is on and roots > 1";
    },
    mutate(page) {
      return page.replace(
        "if (!disk.manualInstallRoot || roots.length < 2) {",
        "if (roots.length < 2) {",
      );
    },
  },
  {
    id: "install-root-picker-shape",
    run(page) {
      // #662：选根弹框是卡片式单选（一行一个根、路径与容量分层、选中态用
      // brand 色），不是浏览器默认单选按钮加一行灰字。
      const body = functionBody(page, "chooseInstallRoot");
      for (const needle of [
        "list.className = 'roots root-picker'",
        "root-picker-main",
        "root-picker-badge",
        "root-picker-blocked",
        "root-picker-foot",
        "radio.type = 'radio'",
      ]) {
        if (!body.includes(needle)) {
          throw new Error("the install-root picker lost its shape: " + needle);
        }
      }
      const row = cssRule(page, ".root-picker .root-row");
      if (!row || !row.includes("border-radius:11px") || !row.includes("cursor:pointer")) {
        throw new Error("a root must read as one selectable card");
      }
      const radio = cssRule(page, ".root-picker input[type=radio]");
      if (!radio || !radio.includes("appearance:none")) {
        throw new Error("the picker must draw its own radio, not the browser default");
      }
      if (!page.includes(".root-picker .root-row:has(input:checked)")) {
        throw new Error("the chosen root must show a selected state");
      }
      // The settings roots editor keeps its denser rows: the new rules are
      // scoped to the picker.
      if (!cssRule(page, ".root-editor .root-row")) {
        throw new Error("the settings root editor must keep its own row style");
      }
      return "the install-root picker is a card per root with its own radio";
    },
    mutate(page) {
      return page.replace("list.className = 'roots root-picker';", "list.className = 'roots';");
    },
  },
  {
    id: "install-root-passed-explicitly",
    run(page) {
      const body = functionBody(page, "uploadInstall");
      if (!body.includes("'?root=' + encodeURIComponent(root)")) {
        throw new Error("an explicit root must reach the install endpoint");
      }
      return "the chosen root travels as ?root=";
    },
    mutate(page) {
      return page.replace(
        "'/api/v1/plugins' + (root ? '?root=' + encodeURIComponent(root) : '')",
        "'/api/v1/plugins'",
      );
    },
  },
  {
    id: "catalog-install-asks-for-the-root",
    run(page) {
      // #299 的选根只挂在上传上，商店安装直接开跑（#661）。两条入口共用同一个
      // 弹框；升级不问，因为已装插件的根记录在案，换根会被宿主拒绝。
      const ask = functionBody(page, "requestCatalogInstall");
      for (const needle of [
        "disk.manualInstallRoot",
        "roots.length < 2",
        "chooseInstallRoot(roots, {",
        "installCatalog(row, variant, root)",
      ]) {
        if (!ask.includes(needle)) {
          throw new Error("a store install must ask for a root like an upload does: " + needle);
        }
      }
      if (!ask.includes("plugin.id === facts.id")) {
        throw new Error("an installed plugin is an upgrade: it keeps its recorded root");
      }
      const start = functionBody(page, "installCatalog");
      if (!start.includes("if (root) body.root = root;")) {
        throw new Error("the chosen root must reach the install job body");
      }
      if (!start.includes("installCatalog(row, variant, root); });")) {
        throw new Error("the uninstall-and-retry offer must reuse the chosen root");
      }
      if (!page.includes("button('安装', '', function () { requestCatalogInstall(row, variant); })")) {
        throw new Error("the catalog row's install button must go through the root question");
      }
      const detail = functionBody(page, "openCatalogDetail");
      if (!detail.includes("requestCatalogInstall(row, variant);")) {
        throw new Error("the detail dialog's install button must ask too");
      }
      if (!detail.includes("installCatalog(update.row, update.variant);")) {
        throw new Error("an upgrade from the detail must not ask: it stays on its root");
      }
      return "store installs ask for a root; upgrades keep the recorded one";
    },
    mutate(page) {
      return page.replace(
        "installCatalog(row, variant, root);\n    });",
        "installCatalog(row, variant);\n    });",
      );
    },
  },
  {
    id: "plugin-list-shows-root-index",
    run(page) {
      const body = functionBody(page, "renderInstalled");
      if (!body.includes("where.textContent = plugin.id;")) {
        throw new Error("the line under a plugin name is its id plus its root number");
      }
      if (!body.includes("badge.textContent = plugin.installRootIndex")) {
        throw new Error("the number must be the plugin root index");
      }
      if (!body.includes("where.title = '安装位置：' + plugin.installDir")) {
        throw new Error("the full install path belongs in the tip, not in the row");
      }
      // The path itself must never be printed: it is what made the row too wide.
      if (/textContent = [^;]*plugin\.installDir/.test(body)) {
        throw new Error("the install path must not be printed in the row");
      }
      return "the line under a plugin name is its id and its root number";
    },
    mutate(page) {
      return page.replace(
        "badge.textContent = plugin.installRootIndex ? String(plugin.installRootIndex) : '';",
        "badge.textContent = plugin.installDir;",
      );
    },
  },
  {
    id: "no-flat-list",
    run(page) {
      if (page.includes("heading.className = 'setting-group'")) {
        throw new Error("the sheet still renders one flat list of groups");
      }
      return "the flat group list is gone";
    },
    mutate(page) {
      return page.replace(
        "<script>",
        "<script>\n// heading.className = 'setting-group'",
      );
    },
  },
  {
    id: "login-submits-on-enter",
    run(page) {
      // The login card has one field and one button; a phone keyboard covers
      // the button, so the field itself has to submit on Enter.
      const handler =
        /\$\('pass'\)\.addEventListener\('keydown', function \(event\) \{([\s\S]*?)\n\}\);/.exec(page);
      if (!handler) {
        throw new Error("the password field only submits through the button");
      }
      if (!/event\.key [!=]== 'Enter'/.test(handler[1])) {
        throw new Error("the keydown handler must look at the Enter key");
      }
      if (!/preventDefault\(\)/.test(handler[1])) {
        throw new Error("Enter must not fall through to the default action");
      }
      if (!/login\(\);/.test(handler[1])) {
        throw new Error("Enter must call login(), the path the button takes");
      }
      return "the password field submits on Enter";
    },
    mutate(page) {
      return page.replace(
        "$('pass').addEventListener('keydown'",
        "$('pass').addEventListener('keyup'",
      );
    },
  },
  {
    id: "space-recovery-is-conservative",
    run(page) {
      const recover = new Function("data", functionBody(page, "spaceRecovery"));
      // Uninstalling returns `installed` to the volume; covering the whole
      // `need` with it is the test that holds whether or not the host counts
      // the old copy inside `need`.
      const fits = recover({ id: "demo", need: 100, installed: 40, roots: [{ root: "/r", free: 70 }] });
      if (!fits.canUninstall) {
        throw new Error("a refusal that uninstalling resolves must offer it");
      }
      const short = recover({ id: "demo", need: 100, installed: 10, roots: [{ root: "/r", free: 70 }] });
      if (short.canUninstall) {
        throw new Error("offering an uninstall that cannot help is a dead end");
      }
      const fresh = recover({ id: "demo", need: 100, installed: 0, roots: [{ root: "/r", free: 70 }] });
      if (fresh.canUninstall) {
        throw new Error("a fresh install has nothing to uninstall");
      }
      const unknown = recover(null);
      if (unknown.canUninstall || unknown.free !== null) {
        throw new Error("no data means no offer");
      }
      return "the recovery offer follows the host's numbers";
    },
    mutate(page) {
      return page.replace("free + installed >= need", "free >= need");
    },
  },
  {
    id: "space-refusal-asks-and-keeps-config",
    run(page) {
      const upload = functionBody(page, "uploadInstall");
      if (!upload.includes("refusal.status === 507")) {
        throw new Error("a 507 must be recognised by status, not by its message");
      }
      if (!upload.includes("askToUninstall(refusal, file, root, backup)")) {
        throw new Error("a 507 must open the recovery dialog");
      }
      if (upload.includes("errorText(response)")) {
        throw new Error("the 507 body must be read as data, not flattened to a sentence");
      }
      const dialog = functionBody(page, "askToUninstall");
      if (!dialog.includes("'DELETE'")) {
        throw new Error("the recovery must uninstall the old version");
      }
      if (/purge=true/.test(dialog)) {
        throw new Error("the uninstall must keep config/ and data/: no purge");
      }
      const catalogDialog = functionBody(page, "askToUninstallCatalog");
      if (!catalogDialog.includes("'DELETE'")) {
        throw new Error("the catalog recovery must uninstall the old version");
      }
      if (/purge=true/.test(catalogDialog)) {
        throw new Error("the catalog uninstall must keep config/ and data/: no purge");
      }
      return "a 507 opens a dialog whose uninstall keeps the plugin's config";
    },
    mutate(page) {
      return page.replace(
        "'/api/v1/plugins/' + encodeURIComponent(plan.id)",
        "'/api/v1/plugins/' + encodeURIComponent(plan.id) + '?purge=true'",
      );
    },
  },
  {
    id: "space-recovery-retries-the-same-install",
    run(page) {
      const upload = functionBody(page, "uploadInstall");
      // A backup import runs the same room check, so it gets the same offer;
      // `&& !backup` would hand it a toast while the dialog could have fixed it.
      if (/!\s*backup/.test(upload)) {
        throw new Error("a space refusal must offer recovery for a backup import too");
      }
      const dialog = functionBody(page, "askToUninstall");
      if (!dialog.includes("uploadInstall(file, backup, root)")) {
        throw new Error("the dialog must re-send the same file after the uninstall");
      }
      if (!dialog.includes("if (!response.ok) throw")) {
        throw new Error("a failed uninstall must stop before the retry");
      }
      return "a 507 retries the install that just failed, backups included";
    },
    mutate(page) {
      return page.replace("        uploadInstall(file, backup, root);\n", "");
    },
  },
  {
    id: "space-recovery-counts-the-checked-root",
    run(page) {
      const recover = new Function("data", functionBody(page, "spaceRecovery"));
      // The uninstall returns the old copy's bytes to the root the check ran
      // on; a roomier volume elsewhere must not turn a dead end into an offer.
      const elsewhere = recover({
        id: "demo",
        need: 100,
        installed: 20,
        root: "/full",
        roots: [{ root: "/full", free: 70 }, { root: "/roomy", free: 900 }],
      });
      if (elsewhere.free !== 70) {
        throw new Error("the checked root's free bytes are the ones an uninstall refills");
      }
      if (elsewhere.canUninstall) {
        throw new Error("another root's room cannot make the uninstall worth offering");
      }
      const same = recover({
        id: "demo",
        need: 100,
        installed: 40,
        root: "/full",
        roots: [{ root: "/full", free: 70 }, { root: "/roomy", free: 900 }],
      });
      if (!same.canUninstall) {
        throw new Error("the checked root's own numbers can still justify the offer");
      }
      return "the offer adds the uninstall to the root the check ran on";
    },
    mutate(page) {
      return page.replace("row.root !== checked", "false");
    },
  },
  {
    id: "list-fills-the-page",
    run(page) {
      const wrap = cssRule(page, ".wrap");
      if (!wrap || !/min-height:\s*100vh/.test(wrap) || !/display:\s*flex/.test(wrap)) {
        throw new Error("the page column must fill the viewport");
      }
      const card = cssRule(page, ".list-card");
      if (!card || !/flex:\s*1/.test(card)) {
        throw new Error("the plugin list card must take the leftover height");
      }
      if (!page.includes('class="app-foot"')) {
        throw new Error("the source link belongs in the card footer");
      }
      return "the list card fills the page down to a footer with the same gap";
    },
    mutate(page) {
      return page.replace("  .app-shell .list-card { flex:1 1 auto;", "  .app-shell .list-card {");
    },
  },
  {
    id: "plugin-icons-fall-back",
    run(page) {
      const body = functionBody(page, "renderInstalled");
      if (!body.includes("icon.src = plugin.icon || defaultPluginIcon(plugin)")) {
        throw new Error("a row must use the package icon or the store's default icon");
      }
      if (!body.includes("icon.onerror") || !body.includes("icon.replaceWith(mark)")) {
        throw new Error("a missing icon must fall back to the letter tile");
      }
      return "plugin rows use the package/default icon and keep the letter fallback";
    },
    mutate(page) {
      return page.replace(
        "    icon.onerror = function () { icon.replaceWith(mark); };\n",
        "",
      );
    },
  },
  {
    id: "plugin-icon-defaults-match-store",
    run(page) {
      const pick = makeDefaultIcon(page);
      const cases = [
        [{ has_ui: true }, "/assets/default.svg"],
        [{ has_ui: false }, "/assets/default-headless.svg"],
        [{}, "/assets/default-headless.svg"],
        [{ hasUI: true }, "/assets/default.svg"],
      ];
      for (const [entry, want] of cases) {
        const got = pick(entry);
        if (got !== want) {
          throw new Error(
            "default icon for " + JSON.stringify(entry) + " is " + got + ", want " + want,
          );
        }
      }
      const mark = functionBody(page, "markNode");
      if (!mark.includes("iconUrl || defaultPluginIcon(entry)")) {
        throw new Error("a catalog row must fall back to the UI/headless default, not the letter");
      }
      if (mark.includes("if (!iconUrl) return mark")) {
        throw new Error("a catalog row without icon_url still paints the letter first");
      }
      const css = cssRule(page, ".plugin-icon");
      for (const needle of ["border-radius:9px", "padding:0", "background:var(--bg)"]) {
        if (!css || !css.includes(needle)) {
          throw new Error("the icon tile does not match the store's box: " + needle);
        }
      }
      return "console icons pick the same UI/headless default and box as the store";
    },
    mutate(page) {
      return page.replace(
        "return hasUI ? DEFAULT_UI_ICON : DEFAULT_HEADLESS_ICON;",
        "return DEFAULT_UI_ICON;",
      );
    },
  },
  {
    id: "catalog-icons-use-store-default",
    run(page) {
      const document = fakeDocument();
      const markNode = makeMarkNode(page, document);
      const headless = markNode("sshfs", "SSHFS 挂载", null, { has_ui: false });
      if (headless.tag !== "img" || headless.src !== "/assets/default-headless.svg") {
        throw new Error("a headless row without an icon must paint the terminal default");
      }
      const withUI = markNode("demo", "Demo", null, { has_ui: true });
      if (withUI.src !== "/assets/default.svg") {
        throw new Error("a UI row without an icon must paint the window default");
      }
      const own = markNode("demo", "Demo", "https://example.com/icon.svg", { has_ui: false });
      if (own.src !== "https://example.com/icon.svg") {
        throw new Error("the catalog's own icon_url must win over the default");
      }
      if (own.referrerPolicy !== "no-referrer") {
        throw new Error("a catalog icon must not leak the console URL as a referrer");
      }
      const broken = markNode("demo", "Demo", "https://example.com/gone.svg", {});
      broken.onerror();
      if (!broken.replacedWith || broken.replacedWith.className !== "plugin-mark") {
        throw new Error("a broken icon must still fall back to the letter tile");
      }
      return "catalog rows use icon_url, then the store default, then the letter";
    },
    mutate(page) {
      return page.replace(
        "  image.src = iconUrl || defaultPluginIcon(entry);",
        "  image.src = iconUrl;",
      );
    },
  },
  {
    id: "console-assets-exist",
    run(page) {
      const referenced = new Set();
      for (const match of page.matchAll(/['"](\/assets\/[^'"]+)['"]/g)) {
        referenced.add(match[1]);
      }
      for (const url of referenced) {
        const relative = url.slice("/assets/".length).split("?")[0];
        const path = join(ROOT, "src/assets/static", relative);
        if (!existsSync(path)) {
          throw new Error("the page references a missing embedded asset: " + url);
        }
      }
      if (!referenced.has("/assets/default-headless.svg")) {
        throw new Error("the headless default is not part of the icon rule");
      }
      return "every /assets/ URL in the page is embedded under src/assets/static";
    },
    mutate(page) {
      return page.replace(
        "const DEFAULT_HEADLESS_ICON = '/assets/default-headless.svg';",
        "const DEFAULT_HEADLESS_ICON = '/assets/nope.svg';",
      );
    },
  },
  {
    id: "plugin-entry-opens-ui-or-config",
    async run(page) {
      const entry = new Function("plugin", functionBody(page, "pluginEntry"));
      const describe = new Function("pluginEntry", "plugin", functionBody(page, "pluginTarget"));
      // `openPluginEntry` awaits the start question, so it is compiled as an
      // async function.
      const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
      const open = new AsyncFunction(
        "openPluginUI",
        "openConfig",
        "ensureStarted",
        "pluginEntry",
        "plugin",
        functionBody(page, "openPluginEntry"),
      );
      const calls = [];
      const openPluginUI = (plugin) => calls.push("ui:" + plugin.id);
      const openConfig = (id) => calls.push("config:" + id);
      // The start step is its own entry: record that it ran, and let one plugin
      // fail so the UI stays closed.
      const ensureStarted = async (plugin) => {
        calls.push("start:" + plugin.id);
        return plugin.id !== "veto";
      };
      const tile = (plugin) => open(openPluginUI, openConfig, ensureStarted, entry, plugin);
      await tile({ id: "both", hasUI: true, hasConfig: true });
      await tile({ id: "veto", hasUI: true, hasConfig: true });
      await tile({ id: "config", hasUI: false, hasConfig: true });
      await tile({ id: "none", hasUI: false, hasConfig: false });
      await tile({ id: "truthy", hasUI: "true", hasConfig: true });
      // UI wins when both exist; only strict true counts; a failed start opens
      // nothing.
      if (calls.join(",") !== "start:both,ui:both,start:veto,config:config,config:truthy") {
        throw new Error("the tile must open the UI, then fall back to config: " + calls.join(","));
      }
      const ui = describe(entry, { id: "demo", hasUI: true, hasConfig: true });
      if (ui.entry !== "ui" || ui.title !== "打开插件 UI" || ui.label !== "打开 demo 的插件界面") {
        throw new Error("the UI target label is wrong: " + JSON.stringify(ui));
      }
      const config = describe(entry, { id: "demo", hasUI: false, hasConfig: true });
      if (config.entry !== "config" || config.title !== "打开配置" || config.label !== "打开 demo 的配置") {
        throw new Error("the config target label is wrong: " + JSON.stringify(config));
      }
      const none = describe(entry, { id: "demo", displayName: "Demo" });
      if (none.entry !== "" || none.label !== "Demo 没有可打开的界面或配置") {
        throw new Error("the empty target must be a no-op: " + JSON.stringify(none));
      }
      const render = functionBody(page, "renderInstalled");
      for (const needle of [
        "plugin-mark-button",
        "const target = pluginTarget(plugin)",
        "tile.disabled = !target.entry",
        "tile.onclick = function () { openPluginEntry(plugin); }",
        "plugin-name-link",
        "const strong = document.createElement(target.entry ? 'button' : 'div')",
        "strong.onclick = function () { openPluginEntry(plugin); }",
      ]) {
        if (!render.includes(needle)) {
          throw new Error("the row entry is not wired: " + needle);
        }
      }
      return "the tile and name open the UI, then the config, and stay inert with neither";
    },
    mutate(page) {
      return page.replace("strong.onclick = function () { openPluginEntry(plugin); };\n", "");
    },
  },
  {
    id: "app-accordion-only-with-components",
    run(page) {
      const render = functionBody(page, "renderInstalled");
      if (!render.includes("const componentCount = Array.isArray(plugin.components) ? plugin.components.length : 0;")) {
        throw new Error("the installed list must count the app's dependency components");
      }
      if (!render.includes("if (plugin.isComposite === true && componentCount > 0) {")) {
        throw new Error("a flow-only app without components must not show the accordion toggle");
      }
      for (const needle of [
        "const nameLine = document.createElement('div')",
        "nameLine.className = 'plugin-name-line'",
        "nameLine.appendChild(strong)",
        "nameLine.appendChild(toggle)",
        "PLUGIN_ACCORDION_EXPAND_ICON",
        "PLUGIN_ACCORDION_COLLAPSE_ICON",
      ]) {
        if (!render.includes(needle)) {
          throw new Error("the accordion toggle must sit after the name: " + needle);
        }
      }
      const toggleCss = cssRule(page, ".accordion-toggle");
      if (!toggleCss || !/width:\s*18px/.test(toggleCss)) {
        throw new Error("the accordion toggle must be the small inline chevron");
      }
      return "the accordion appears only with dependency components and is a small toggle after the name";
    },
    mutate(page) {
      return page.replace(
        "if (plugin.isComposite === true && componentCount > 0) {",
        "if (plugin.isComposite === true) {",
      );
    },
  },
  {
    id: "stopped-ui-starts-before-opening",
    run(page) {
      const ensure = functionBody(page, "ensureStarted");
      for (const needle of [
        "serviceById(plugin.id)",
        "current.state === 'starting'",
        "current.state === 'stopping'",
        "current.state === 'running'",
        "/start",
        "waitForPlugin(plugin.id, 60000)",
        "if (isProcesslessApp(current)) return true;",
      ]) {
        if (!ensure.includes(needle)) {
          throw new Error("opening a stopped plugin must start it and wait: " + needle);
        }
      }
      if (ensure.includes("confirmAction")) {
        throw new Error("opening a stopped plugin starts it without asking first");
      }
      const open = functionBody(page, "openPluginEntry");
      for (const needle of [
        "if (!(await ensureStarted(plugin))) return;",
        "openPluginUI(plugin)",
      ]) {
        if (!open.includes(needle)) {
          throw new Error("the row entry must start the plugin first: " + needle);
        }
      }
      const processless = functionBody(page, "isProcesslessApp");
      if (!processless.includes("service.isComposite === true") || !processless.includes("service.components.length === 0")) {
        throw new Error("an app with no components must be recognized as processless");
      }
      const desktop = functionBody(page, "ensurePluginRunning");
      if (!desktop.includes("if (isProcesslessApp(current)) return current;")) {
        throw new Error("the desktop shell must skip start for a processless app");
      }
      return "opening a stopped plugin starts it and goes straight in; processless apps open directly";
    },
    mutate(page) {
      return page.replace("    if (!(await ensureStarted(plugin))) return;\n", "");
    },
  },
  {
    id: "tool-only-package-opens-without-start",
    run(page) {
      // tool-only 包（`modes: ["tool"]`，含带页面的那种）在 `/api/v1/services` 的
      // `packages` 里，常驻件在 `services` 里：按 id 找得两堆都找；而且它没有进程可
      // 拉起，不许去 /start（#1156）。
      const lookup = functionBody(page, "serviceById");
      if (!lookup.includes("(data.services || []).concat(data.packages || [])")) {
        throw new Error("serviceById must look in services and packages alike");
      }
      const gate = functionBody(page, "isToolOnly");
      if (!gate.includes("service.toolOnly === true")) {
        throw new Error("a tool-only package is the one with toolOnly === true");
      }
      const ensure = functionBody(page, "ensureStarted");
      if (!ensure.includes("if (isToolOnly(current)) return true;")) {
        throw new Error("opening a tool-only package must not try to start it");
      }
      const desktop = functionBody(page, "ensurePluginRunning");
      if (!desktop.includes("if (isToolOnly(current)) return current;")) {
        throw new Error("the desktop shell must skip start for a tool-only package");
      }
      return "tool-only packages are found in packages and open without a start";
    },
    mutate(page) {
      return page.replace("(data.services || []).concat(data.packages || [])", "(data.services || [])");
    },
  },
  {
    id: "settings-booleans-are-switches",
    run(page) {
      if (!page.includes("function settingsSwitch")) {
        throw new Error("boolean rows need a switch, not a two-option form control");
      }
      const field = functionBody(page, "field");
      if (!field.includes("settingsSwitch(entry, mark, unmark)")) {
        throw new Error("the bool row must render the switch");
      }
      const body = functionBody(page, "settingsSwitch");
      for (const needle of ["input.type = 'checkbox'", "mark(entry.key", "unmark(entry.key"]) {
        if (!body.includes(needle)) throw new Error("the switch is not wired: " + needle);
      }
      return "boolean settings render as switches";
    },
    mutate(page) {
      return page.replace(
        "control.appendChild(settingsSwitch(entry, mark, unmark));",
        "control.appendChild(document.createElement('select'));",
      );
    },
  },
  {
    id: "state-column-not-runtime",
    run(page) {
      if (!page.includes('<th scope="col">状态</th>')) {
        throw new Error("the status column is still labelled 运行");
      }
      if (!page.includes("content:'状态'")) {
        throw new Error("the mobile row label must follow the table header");
      }
      return "the column is named 状态 on desktop and mobile";
    },
    mutate(page) {
      return page.replaceAll("状态", "运行");
    },
  },
  {
    id: "empty-state-hides-with-rows",
    run(page) {
      const rule = cssRule(page, ".empty.hidden");
      if (!rule || !/display:\s*none/.test(rule)) {
        throw new Error("the empty state must lose to the hidden class when rows exist");
      }
      return "the empty state is hidden as soon as the list has rows";
    },
    mutate(page) {
      return page.replace("  .empty.hidden { display:none; }\n", "");
    },
  },
  {
    id: "empty-art-uploads",
    run(page) {
      // The footer is shared by the 插件 and 编排 pages, so it sits outside the
      // plugin section; the empty state ends at the section boundary (#538).
      const start = page.indexOf('<div id="empty"');
      const empty = page.slice(start, page.indexOf("</section>", start));
      for (const needle of [
        'class="empty-art empty-art-button"',
        'onclick="pickInstall()"',
        'aria-label="上传安装插件"',
        "点 + 或右上角的「上传安装」",
      ]) {
        if (!empty.includes(needle)) throw new Error("the empty + is not an upload button: " + needle);
      }
      if (empty.includes('aria-hidden="true"')) {
        throw new Error("the upload + must expose its button label to screen readers");
      }
      const style = cssRule(page, ".empty-art-button");
      if (!style || !/padding:0/.test(style) || !/background:transparent/.test(style) || !/cursor:pointer/.test(style)) {
        throw new Error("the empty + does not look like the old tile");
      }
      const hover = cssRule(page, ".empty-art-button:hover:not(:disabled)");
      if (!hover || !/border-color:var\(--brand\)/.test(hover) || !/color:var\(--brand\)/.test(hover)) {
        throw new Error("the empty + has no hover feedback");
      }
      return "the empty + is a keyboard-focusable upload button with hover feedback";
    },
    mutate(page) {
      return page.replace('class="empty-art empty-art-button"', 'class="empty-art"');
    },
  },
  {
    id: "settings-head-is-bare",
    run(page) {
      for (const removed of ["svcd · 配置", "悬停参数旁的 ?", "sheet-kicker"]) {
        if (page.includes(removed)) {
          throw new Error("the settings head still carries " + removed);
        }
      }
      const wait = functionBody(page, "waitForRestart");
      if (!wait.includes("status.textContent")) {
        throw new Error("the restart status must move into the sheet footer");
      }
      return "the settings head has only its title";
    },
    mutate(page) {
      return page.replace(
        "  head.className = 'sheet-head';",
        "  head.className = 'sheet-head';\n  const kicker = 'svcd · 配置';",
      );
    },
  },
  {
    id: "trusted-keys-live-in-security",
    run(page) {
      if (page.includes('role="menuitem" onclick="pickTrust()"')) {
        throw new Error("adding a public key must not stay in the overflow menu");
      }
      if (!page.includes("function trustCard")) {
        throw new Error("the Security page must render the trusted-key card");
      }
      if (!page.includes("if (group === '安全') page.appendChild(trustCard());")) {
        throw new Error("the trusted-key card must be attached to the Security group");
      }
      if (!page.includes("/api/v1/trust") || !page.includes("function removeTrust")) {
        throw new Error("the list and its delete action must use the trust API");
      }
      const remove = functionBody(page, "removeTrust");
      for (const needle of ["method: 'DELETE'", "confirmAction(", "refresh();"]) {
        if (!remove.includes(needle)) {
          throw new Error("deleting a key is not wired: " + needle);
        }
      }
      return "trusted keys are listed and removable from Security";
    },
    mutate(page) {
      return page.replace(
        "if (group === '安全') page.appendChild(trustCard());",
        "",
      );
    },
  },
  {
    id: "dialogs-share-one-shell",
    run(page) {
      const shell = functionBody(page, "openDialog");
      for (const needle of [
        "className = 'modal'",
        "className = 'dialog-actions'",
        "'Escape'",
        "event.target === modal",
        "options.onClose",
      ]) {
        if (!shell.includes(needle)) throw new Error("the dialog shell lost " + needle);
      }
      for (const name of ["askToUninstallCatalog", "chooseInstallRoot", "showUpgradeModal"]) {
        const body = functionBody(page, name);
        if (!body.includes("openDialog({")) {
          throw new Error(name + " still rebuilds the modal frame by hand");
        }
        if (/modal\.className = 'modal'/.test(body)) {
          throw new Error(name + " still creates its own modal element");
        }
        if (!body.includes("dialog.close()")) {
          throw new Error(name + " must close through the shared shell");
        }
      }
      return "small dialogs reuse the openDialog shell instead of rebuilding it";
    },
    mutate(page) {
      return page.replace("function openDialog(options) {", "function openDialogFrame(options) {");
    },
  },
  {
    id: "destructive-actions-use-a-dialog",
    run(page) {
      if (!page.includes("function confirmAction")) {
        throw new Error("destructive actions need the console dialog");
      }
      for (const name of ["removePlugin", "removeTrust"]) {
        const body = functionBody(page, name);
        if (!body.includes("confirmAction(")) {
          throw new Error(name + " still asks through the browser");
        }
        if (/\bconfirm\(/.test(body)) {
          throw new Error(name + " still calls the native confirm");
        }
      }
      const dialog = functionBody(page, "confirmAction");
      if (!dialog.includes("alertdialog") || !dialog.includes("Escape")) {
        throw new Error("the confirm dialog needs a role and an escape path");
      }
      return "deletes ask in the console dialog, not the browser";
    },
    mutate(page) {
      return page.replaceAll("confirmAction({", "confirm({");
    },
  },
  {
    id: "close-action-options",
    run(page) {
      if (!page.includes("entry.key === 'close_action'")) {
        throw new Error("close_action needs its own enum options");
      }
      for (const label of [
        "'只关窗口（托盘保留）'",
        "'关窗口并移除托盘'",
        "'连同进程退出'",
      ]) {
        if (!page.includes(label)) {
          throw new Error("close_action is missing its labelled option: " + label);
        }
      }
      if (!page.includes("'1': 'tray', '2': 'hide', '3': 'quit'")) {
        throw new Error("close_action options must map to tray/hide/quit");
      }
      if (/\btray: '\d/.test(page)) {
        throw new Error("close_action labels must not repeat the legacy 1/2/3 prefixes");
      }
      return "close_action shows its three labelled choices without numbers";
    },
    mutate(page) {
      return page.replace(
        "{ tray: '只关窗口（托盘保留）'",
        "{ tray: '1 只关窗口（托盘保留）'",
      );
    },
  },
  {
    id: "select-arrow-is-drawn",
    run(page) {
      for (const needle of [
        "select { appearance:none;",
        "padding-right:34px",
        "background-position:right 12px center",
        "background-image:url(\"data:image/svg+xml",
        "d='M2 2.5 6 6.5l4-4'",
      ]) {
        if (!page.includes(needle)) {
          throw new Error("the select must draw its own chevron: " + needle);
        }
      }
      return "selects draw a chevron with a fixed gap from the border";
    },
    mutate(page) {
      return page.replace("select { appearance:none;", "select {");
    },
  },
  {
    id: "enum-placeholder-aligns",
    run(page) {
      if (page.includes("empty.textContent = '（未设置）'")) {
        throw new Error("the enum placeholder starts with a full-width paren, which indents it past every option");
      }
      if (!page.includes("empty.textContent = '未设置';")) {
        throw new Error("the enum select needs its placeholder option");
      }
      return "the enum placeholder lines up with the real options";
    },
    mutate(page) {
      return page.replace(
        "empty.textContent = '未设置';",
        "empty.textContent = '（未设置）';",
      );
    },
  },
  {
    id: "plugin-opens-in-a-window",
    run(page) {
      if (page.includes("window.open(")) {
        throw new Error("the plugin UI must not open a new tab");
      }
      const open = functionBody(page, "openPluginUI");
      if (!open.includes("showPluginWindow(plugin,") || !open.includes("body.url")) {
        throw new Error("打开 must hand the plugin URL to the console window");
      }
      const view = functionBody(page, "showPluginWindow") + functionBody(page, "openAppWindow");
      for (const needle of [
        "plugin-window-close",
        "plugin-window-full",
        "classList.toggle('full'",
        "createElement('iframe')",
        "closeWindow",
      ]) {
        if (!view.includes(needle)) {
          throw new Error("the plugin window is not wired: " + needle);
        }
      }
      return "plugin UIs open in a closable, full-screen window";
    },
    mutate(page) {
      return page.replace(
        "    showPluginWindow(plugin, query ? body.url + '?' + query : body.url);",
        "    window.open(body.url, '_blank', 'noopener');",
      );
    },
  },
  {
    id: "plugin-view-no-backdrop-blur",
    run(page) {
      const view = cssRule(page, ".plugin-view") || "";
      if (!view.includes("background:rgba(17,24,39,.46)")) {
        throw new Error("the plugin window overlay lost its translucent scrim");
      }
      if (view.includes("backdrop-filter")) {
        throw new Error("backdrop-filter on the plugin overlay makes scrolling inside the plugin iframe janky in PC browsers");
      }
      return "the plugin window overlay uses a plain scrim without backdrop-filter";
    },
    mutate(page) {
      return page.replace(
        ".plugin-view { position:fixed; inset:0; z-index:1120; display:flex; align-items:center; justify-content:center; padding:24px; background:rgba(17,24,39,.46); }",
        ".plugin-view { position:fixed; inset:0; z-index:1120; display:flex; align-items:center; justify-content:center; padding:24px; background:rgba(17,24,39,.46); backdrop-filter:blur(2px); }",
      );
    },
  },
  {
    id: "plugin-fullscreen-float",
    run(page) {
      const css = cssRule(page, ".plugin-window-float") || "";
      const button = cssRule(page, ".plugin-window-float-btn") || "";
      const icon = cssRule(page, ".plugin-window-float-btn svg") || "";
      if (!css.includes("position:fixed") || !css.includes("top:10px") || !css.includes("backdrop-filter")) {
        throw new Error("the full-screen float is not pinned to the top-right");
      }
      if (!css.includes("cursor:grab") || !css.includes("touch-action:none")) {
        throw new Error("the full-screen float cannot be dragged");
      }
      if (!button.includes("height:20px") || !button.includes("padding:0 4px")) {
        throw new Error("the full-screen float is not vertically tight");
      }
      if (!icon.includes("width:12px") || !icon.includes("height:12px")) {
        throw new Error("the full-screen float icon is not small enough");
      }
      if (!page.includes(".plugin-window.full .plugin-window-float { display:flex; }")) {
        throw new Error("the full-screen float is not shown in full screen");
      }
      if (!page.includes(".plugin-window.full .plugin-window-head { display:none; }")) {
        throw new Error("full screen still leaves the white window head");
      }
      const open = functionBody(page, "openAppWindow");
      if (open.includes("plugin-window-float-label")) {
        throw new Error("the full-screen float still carries a text label");
      }
      for (const needle of [
        "plugin-window-float",
        "plugin-window-float-grip",
        "PLUGIN_DRAG_ICON",
        "float.appendChild(floatGrip)",
        "float.appendChild(floatFull)",
        "float.appendChild(floatClose)",
        "pointerdown",
        "setPointerCapture",
        "float.style.left",
        "float.style.top",
      ]) {
        if (!open.includes(needle)) {
          throw new Error("the full-screen float is not wired: " + needle);
        }
      }
      const key = functionBody(page, "onKey");
      if (!key.includes("setFull(false)")) {
        throw new Error("Escape does not leave full screen before closing");
      }
      return "full-screen controls float over the plugin in a translucent top-right pill";
    },
    mutate(page) {
      return page.replace("  float.appendChild(floatFull);\n", "");
    },
  },
  {
    id: "plugin-window-mobile-full",
    run(page) {
      const open = functionBody(page, "openAppWindow");
      for (const needle of [
        "window.matchMedia('(max-width: 760px)')",
        "if (mobileWindow.matches) setFull(true);",
        "mobileWindow.addEventListener('change', onMobileWindowChange)",
        "mobileWindow.removeEventListener('change', onMobileWindowChange)",
        "if (panel.classList.contains('full')) floatClose.focus();",
      ]) {
        if (!open.includes(needle)) {
          throw new Error("the plugin window is not full-screen on mobile: " + needle);
        }
      }
      return "narrow screens default the plugin window to full-screen with the floating controls";
    },
    mutate(page) {
      return page.replace(
        "  if (mobileWindow.matches) setFull(true);\n",
        "",
      );
    },
  },
  {
    id: "plugin-window-header-compact",
    run(page) {
      
      const icon = cssRule(page, ".plugin-window-icon") || "";
      const title = cssRule(page, ".plugin-window-title h2") || "";
      const actions = cssRule(page, ".plugin-window-actions .icon-btn") || "";
      if (!/\.plugin-window-head \{[^}]*padding:6px 8px 6px 12px/.test(page)) {
        throw new Error("the plugin window head is not the compact height");
      }
      if (!icon.includes("width:24px") || !icon.includes("height:24px")) {
        throw new Error("the plugin window icon was not shrunk");
      }
      if (!title.includes("font-size:13px")) {
        throw new Error("the plugin window title was not shrunk");
      }
      if (!actions.includes("width:28px")) {
        throw new Error("the plugin window action buttons were not shrunk");
      }
      return "plugin window header is compact: 24px icon, 13px title, 28px actions";
    },
    mutate(page) {
      return page.replace(
        ".plugin-window-head { flex:none; display:flex; align-items:center; gap:8px; min-width:0; padding:6px 8px 6px 12px;",
        ".plugin-window-head { flex:none; display:flex; align-items:center; gap:8px; min-width:0; padding:10px 10px 10px 16px;",
      );
    },
  },
  {
    id: "initial-tab-waits-for-footer",
    run(page) {
      const sheet = functionBody(page, "showSettingsModal");
      const saveAt = sheet.indexOf("save = button('保存'");
      if (saveAt < 0) throw new Error("the settings footer has no save button");
      const initialAt = sheet.indexOf(SETTINGS_INITIAL_TAB);
      if (initialAt < 0) throw new Error("the sheet must open on the requested group");
      const fallbackAt = sheet.indexOf(SETTINGS_FALLBACK_TAB);
      if (fallbackAt < 0) throw new Error("the sheet must fall back to the first group");
      if (initialAt < saveAt || fallbackAt < saveAt) {
        throw new Error("the first tab is chosen before the footer exists, so a read-only page keeps a visible 保存");
      }
      return "the first tab is chosen after the footer, so read-only pages hide 保存";
    },
    mutate(page) {
      const sheet = functionBody(page, "showSettingsModal");
      const initialAt = sheet.indexOf(SETTINGS_INITIAL_TAB);
      if (initialAt < 0) throw new Error("cannot move the first-tab choice: initial branch not found");
      const start = sheet.lastIndexOf("\n", initialAt) + 1;
      const fallbackAt = sheet.indexOf(SETTINGS_FALLBACK_TAB, initialAt);
      if (fallbackAt < 0) throw new Error("cannot move the first-tab choice: fallback branch not found");
      const end = fallbackAt + SETTINGS_FALLBACK_TAB.length;
      const block = sheet.slice(start, end);
      const without = sheet.slice(0, start) + sheet.slice(end);
      const actions = "  const actions = document.createElement('div');";
      const at = without.indexOf(actions);
      if (at < 0) throw new Error("cannot move the first-tab choice: footer anchor not found");
      const broken = without.slice(0, at) + block + "\n" + without.slice(at);
      return page.replace(sheet, broken);
    },
  },
  {
    id: "about-tab-does-not-save",
    run(page) {
      const body = functionBody(page, "showTab");
      if (!body.includes("save.hidden = readOnly && Object.keys(changes).length === 0")) {
        throw new Error("the About page must not offer a save button");
      }
      if (!body.includes("group === '关于'")) {
        throw new Error("the read-only rule must name the About page");
      }
      return "the About page has no save action";
    },
    mutate(page) {
      return page.replace(
        "      const readOnly = group === '关于' || group === '系统组件';\n",
        "      const readOnly = false;\n",
      );
    },
  },
  {
    id: "about-page-carries-the-source",
    run(page) {
      if (!page.includes("const aboutGroup = '关于';")) {
        throw new Error("the settings sheet needs an About page");
      }
      for (const url of [
        "https://github.com/webxxxxx/plugin-manager",
        "https://github.com/webxxxxx/plugins",
      ]) {
        if (!page.includes(url)) throw new Error("the About page is missing " + url);
      }
      if (!page.includes("about-link")) {
        throw new Error("the About links must use the shared link style");
      }
      return "the About page carries the project and plugin source addresses";
    },
    mutate(page) {
      return page.replaceAll("https://github.com/webxxxxx/plugin-manager", "https://example.com/project");
    },
  },
  {
    id: "phone-rows-are-cards",
    run(page) {
      const block = mediaBlock(page, "max-width:760px");
      if (!block) throw new Error("the phone layout lost its breakpoint");
      const shell = lastRule(block, ".list-card");
      if (!shell || !/background:\s*transparent/.test(shell)) {
        throw new Error("the list shell must drop its frame so the rows carry it");
      }
      const list = cssRule(block, ".tablewrap tbody");
      if (!list || !/gap:\s*10px/.test(list)) {
        throw new Error("phone cards need a gap or they touch");
      }
      const row = cssRule(block, ".tablewrap tbody tr");
      for (const [part, pattern] of [
        ["its own surface", /background:\s*var\(--surface\)/],
        ["a border", /border:\s*1px solid var\(--line\)/],
        ["rounded corners", /border-radius:\s*var\(--radius\)/],
        ["a shadow", /box-shadow:\s*var\(--shadow-card\)/],
      ]) {
        if (!row || !pattern.test(row)) throw new Error("a phone row needs " + part);
      }
      const table = cssRule(page, ".tablewrap table");
      if (!table || !/min-width:\s*720px/.test(table)) {
        throw new Error("the desktop list must stay a five-column table");
      }
      return "on a phone every plugin is its own card";
    },
    mutate(page) {
      return page.replace(
        "padding:14px 16px; background:var(--surface); border:1px solid var(--line);",
        "padding:14px 16px;",
      );
    },
  },
  {
    id: "catalog-two-exclusive-views",
    run(page) {
      const tabs = functionBody(page, "renderTabs");
      for (const needle of [
        "$('availableTab').hidden = !hasStore",
        "$('updatesBtn').hidden = !hasStore",
        "$('installedTab').classList.toggle('active', VIEW === 'installed')",
      ]) {
        if (!tabs.includes(needle)) throw new Error("the catalog tabs are not wired: " + needle);
      }
      const setView = functionBody(page, "setView");
      if (!setView.includes("UPDATE_ONLY = false")) {
        throw new Error("switching views must clear the update filter");
      }
      const toggle = functionBody(page, "toggleUpdates");
      if (!toggle.includes("VIEW = 'installed'")) {
        throw new Error("the update filter must stay on the installed view");
      }
      return "installed and available are exclusive; updates is a filter";
    },
    mutate(page) {
      return page.replace("$('availableTab').hidden = !hasStore;", "$('availableTab').hidden = false;");
    },
  },
  {
    id: "catalog-install-uses-host-job",
    run(page) {
      const body = functionBody(page, "installCatalog");
      for (const needle of ["followInstallJob(", "installJobHandlers(", "askToUninstallCatalog"]) {
        if (!body.includes(needle)) throw new Error("catalog install is not the host job: " + needle);
      }
      const driver = functionBody(page, "followInstallJob");
      for (const needle of [
        "'/api/v1/installs'",
        "pollInstallJob(result.created.job.job, handlers)",
        "result.refusal.status === 507",
      ]) {
        if (!driver.includes(needle)) throw new Error("the install driver is not the host job: " + needle);
      }
      const poll = functionBody(page, "pollInstallJob");
      for (const needle of [
        "'/api/v1/installs/' + encodeURIComponent(id)",
        "job.phase === 'done'",
        "job.phase === 'failed'",
      ]) {
        if (!poll.includes(needle)) throw new Error("the install poll lost a terminal phase: " + needle);
      }
      return "catalog installs start the host install job and follow it to a terminal phase";
    },
    mutate(page) {
      return page.replace(
        "pollInstallJob(result.created.job.job, handlers);",
        "pollInstallJob(result.created.job.job);",
      );
    },
  },
  {
    id: "catalog-search-call",
    run(page) {
      const call = functionBody(page, "storeCall");
      for (const needle of ["api('/api/v1/call'", "name: name", "arguments: args || {}"]) {
        if (!call.includes(needle)) throw new Error("the store seam is not POST /api/v1/call: " + needle);
      }
      const search = functionBody(page, "storeSearch");
      for (const needle of [
        "kind: kind",
        "scope: 'device'",
        "Math.min(Number((first && first.pages) || 1), 10)",
        "storeCall('store.search'",
      ]) {
        if (!search.includes(needle)) throw new Error("the store search pager drifted: " + needle);
      }
      for (const name of ["refreshCatalog", "systemCoreCatalog"]) {
        if (!functionBody(page, name).includes("storeSearch(")) {
          throw new Error(name + " must use the shared pager");
        }
      }
      for (const retired of ["storeRpc", "storeToken", "STORE_TOKEN"]) {
        if (page.includes(retired)) {
          throw new Error("the console must not carry the old plugin UI token path: " + retired);
        }
      }
      return "the store seam is POST /api/v1/call and both views page through one helper";
    },
    mutate(page) {
      return page.replace("storeSearch('core')", "storeCall('store.search', { kind: 'core' })");
    },
  },
  {
    id: "catalog-refresh-forces-a-sync",
    run(page) {
      // The circled refresh on 可安装 / 待更新 must ask the store to sync the
      // remote catalog (#59/#656); without `cache: false` it just re-reads the
      // same cached rows and looks like a no-op.
      const refresh = functionBody(page, "refreshCatalog");
      if (!refresh.includes("storeSearch('plugin', true)")) {
        throw new Error("the catalog refresh must ask the store for a fresh listing");
      }
      const search = functionBody(page, "storeSearch");
      if (!search.includes("cache: fresh ? false : undefined")) {
        throw new Error("storeSearch must pass `cache: false` only for an explicit refresh");
      }
      // 设置 → 系统组件 is a background read: it must not sync on every open.
      if (functionBody(page, "systemCoreCatalog").includes("cache:")) {
        throw new Error("the system components page must read the cache, not sync");
      }
      return "the catalog refresh forces a store sync and the core list stays cached";
    },
    mutate(page) {
      return page.replace("storeSearch('plugin', true)", "storeSearch('plugin')");
    },
  },
  {
    id: "console-has-no-store-token-path",
    run(page) {
      for (const retired of ["storeRpc", "storeToken", "STORE_TOKEN"]) {
        if (page.includes(retired)) {
          throw new Error("the console must not carry the old store UI token path: " + retired);
        }
      }
      const call = functionBody(page, "storeCall");
      if (!call.includes("api('/api/v1/call'")) {
        throw new Error("store calls must use the host registry seam");
      }
      return "the console reaches the store through /api/v1/call only";
    },
    mutate(page) {
      return page.replace(
        "async function storeCall(name, args, timeoutMs) {",
        "async function storeCall(name, args, timeoutMs) { var storeRpc = 1;",
      );
    },
  },
  {
    id: "store-page-is-just-a-plugin-row",
    run(page) {
      // The store UI is the ordinary `store-ui` plugin row. The toolbar used to
      // carry a second entry to it, which only duplicated the row (#654).
      for (const banned of ["openStoreUI", 'id="openStore"', "catalog-store"]) {
        if (page.includes(banned)) throw new Error("the toolbar has a second store entry: " + banned);
      }
      // A missing core store is no longer a console state (#649): the manifest
      // dependency refuses the start, so the page must not grow a hint or start
      // the core itself again.
      for (const banned of ["storeMissing", "store-missing", "ensureStarted(STORE)"]) {
        if (page.includes(banned)) throw new Error("the console still hints at a missing store: " + banned);
      }
      return "the store page is the store-ui plugin row and never hints at a missing store";
    },
    mutate(page) {
      // Inject the shape the rule is about — a second toolbar entry — not a
      // dead function that only proves the identifier ban (#655).
      return page.replace(
        '<button type="button" class="catalog-upload"',
        '<button type="button" class="ghost catalog-store" id="openStore" onclick="openStoreUI()">商店</button>\n          <button type="button" class="catalog-upload"',
      );
    },
  },
  {
    id: "system-core-list-is-host-managed",
    run(page) {
      const body = functionBody(page, "systemComponentsPage");
      const cores = body.indexOf("const cores = Array.isArray(body.cores)");
      if (
        cores < 0 ||
        !body.slice(cores, cores + 260).includes("body.cores.filter") ||
        !body.slice(cores, cores + 260).includes("service.hostManaged === true")
      ) {
        throw new Error("the system components page must prefer the core inventory and keep only host-managed entries");
      }
      for (const banned of ["/stop", "/start", "/uninstall", "卸载"]) {
        if (body.includes(banned)) {
          throw new Error("a system component may be upgraded, never stopped or uninstalled: " + banned);
        }
      }
      return "the system components page lists host-managed cores from the API inventory, with no stop/uninstall";
    },
    mutate(page) {
      return page.replace(
        "const cores = Array.isArray(body.cores)",
        "const cores = Array.isArray(body.services)",
      );
    },
  },
  {
    id: "system-components-tab-follows-security",
    run(page) {
      const body = functionBody(page, "showSettingsModal");
      for (const needle of [
        "const securityAt = groups.indexOf('安全');",
        "const afterSecurity = securityAt >= 0 ? (groups[securityAt + 1] || null) : null;",
        "const tabAnchor = afterSecurity ? tabButtons[afterSecurity] : aboutTab;",
        "tabs.insertBefore(systemsTab, tabAnchor);",
        "body.insertBefore(systemsPage, afterSecurity ? pages[afterSecurity] : aboutPage);",
      ]) {
        if (!body.includes(needle)) {
          throw new Error("the system-components tab must sit right after 安全: " + needle);
        }
      }
      return "系统组件 sits right after 安全 and before 关于";
    },
    mutate(page) {
      return page.replace(
        "const tabAnchor = afterSecurity ? tabButtons[afterSecurity] : aboutTab;",
        "const tabAnchor = aboutTab;",
      );
    },
  },
  {
    id: "system-core-empty-state-explains-the-store",
    run(page) {
      const body = functionBody(page, "systemComponentsPage");
      for (const needle of [
        "art.className = 'empty-art system-core-empty-art';",
        "art.innerHTML = CORE_PACKAGE_ICON;",
        "emptyTitle.textContent = '没有可用的系统组件';",
        "emptyHint.textContent = '商店里有系统组件时它们会出现在这里；已安装的只能升级。';",
      ]) {
        if (!body.includes(needle)) {
          throw new Error("the empty state must pair a mark with the store guidance: " + needle);
        }
      }
      return "the empty state pairs a package mark with the store guidance";
    },
    mutate(page) {
      return page.replace("art.innerHTML = CORE_PACKAGE_ICON;", "art.textContent = '?';");
    },
  },
  {
    id: "system-core-upgrade-is-a-core-install-job",
    run(page) {
      const body = functionBody(page, "systemCoreUpgrade");
      for (const needle of [
        "followInstallJob(body, {",
        "source: 'catalog'",
        "strategy: 'replace'",
        "domain: 'core'",
        "id: facts.id",
        "name: facts.name",
        "version: facts.version",
        "platform: facts.platform",
        "size: facts.size",
      ]) {
        if (!body.includes(needle)) {
          throw new Error("a system component upgrade must be the host's core install job: " + needle);
        }
      }
      return "system components upgrade through the host install job with domain=core";
    },
    mutate(page) {
      return page.replace("    domain: 'core'\n", "    domain: 'plugin'\n");
    },
  },
  {
    id: "system-core-upgrade-follows-the-host-job",
    run(page) {
      const body = functionBody(page, "systemCoreUpgrade");
      for (const needle of [
        "followInstallJob(body, {",
        "done: function (job)",
        "failed: function (job)",
        "toast('系统组件 ' + service.id",
      ]) {
        if (!body.includes(needle)) {
          throw new Error("the upgrade must follow the shared host-job driver: " + needle);
        }
      }
      return "the upgrade follows the shared host-job driver to done/failed";
    },
    mutate(page) {
      return page.replace(
        "toast('系统组件 ' + service.id",
        "toast('组件 ' + service.id",
      );
    },
  },
  {
    id: "system-core-upgrade-waits-for-a-newer-version",
    run(page) {
      const body = functionBody(page, "systemComponentsPage");
      if (!body.includes("compareVersions(available.facts.version, service.version) > 0")) {
        throw new Error("the upgrade button must require a strictly newer catalog version");
      }
      if (!/if \(newer\) \{\s*actions\.push\(\{\s*label: '升级'/.test(body)) {
        throw new Error("the upgrade action must only be built for a strictly newer version");
      }
      return "an upgrade action exists only for a strictly newer catalog version";
    },
    mutate(page) {
      return page.replace(
        "compareVersions(available.facts.version, service.version) > 0",
        "compareVersions(available.facts.version, service.version) >= 0",
      );
    },
  },
  {
    id: "system-core-upgrade-is-hidden-not-disabled",
    run(page) {
      const body = functionBody(page, "systemComponentsPage");
      if (body.includes("disabled: !newer")) {
        throw new Error("the upgrade action must be hidden, not disabled, when the build is current");
      }
      return "a current system component has no upgrade button";
    },
    mutate(page) {
      return page.replace(
        "          label: '升级',\n          kind: 'primary',",
        "          label: '升级',\n          kind: 'primary',\n          disabled: !newer,",
      );
    },
  },
  {
    id: "system-core-rows-name-the-id-and-show-size",
    run(page) {
      const body = functionBody(page, "systemComponentsPage");
      for (const needle of ["name: service.id", "name: facts.id"]) {
        if (!body.includes(needle)) {
          throw new Error("a system component row must be named by its id: " + needle);
        }
      }
      // Both row shapes carry a size, from their own source; deleting either
      // meta line is the regression this guards.
      const installed = /name: service\.id,[\s\S]{0,700}?meta: metaParts\.join/;
      const catalog = /name: facts\.id,[\s\S]{0,700}?meta: sizeText/;
      if (!installed.test(body) || !catalog.test(body)) {
        throw new Error("installed and catalog-only rows must each pass their size to the row");
      }
      if ((body.match(/settingsBytesText\(size\)/g) || []).length < 2) {
        throw new Error("both row shapes must format the size they pass to the row");
      }
      return "system component rows show the id and the installed/package size";
    },
    mutate(page) {
      return page.replace("meta: metaParts.join(' · '),", "meta: '',");
    },
  },
  {
    id: "system-core-size-is-rendered",
    run(page) {
      const row = functionBody(page, "buildRow");
      if (!row.includes("if (spec.meta)") || !row.includes("meta.textContent = spec.meta")) {
        throw new Error("buildRow must render the row's size/meta line");
      }
      return "the system component row renders the size/meta line";
    },
    mutate(page) {
      return page.replace("    if (spec.meta) {", "    if (false) {");
    },
  },
  {
    id: "opening-a-plugin-does-not-announce-starting",
    run(page) {
      if (functionBody(page, "ensureStarted").includes("正在启动")) {
        throw new Error("opening a plugin must not show a starting toast");
      }
      return "opening a plugin does not announce a start";
    },
    mutate(page) {
      return page.replace(
        "  lock(true);\n  try {\n    // 点插件就是直接进界面",
        "  lock(true);\n  try {\n    toast('正在启动 ' + name + '…');\n    // 点插件就是直接进界面",
      );
    },
  },
  {
    id: "desktop-open-does-not-announce-starting",
    run(page) {
      if (functionBody(page, "ensurePluginRunning").includes("正在启动")) {
        throw new Error("the desktop open overlay must not say the plugin is starting");
      }
      return "the desktop open overlay does not announce a start";
    },
    mutate(page) {
      return page.replace(
        "    await api('/api/v1/services/' + encodeURIComponent(id) + '/start', { method: 'POST' });\n    setDesktopBoot('等待插件就绪…');",
        "    await api('/api/v1/services/' + encodeURIComponent(id) + '/start', { method: 'POST' });\n    setDesktopBoot('正在启动插件…');",
      );
    },
  },
  {
    id: "system-core-catalog-rows-without-an-install-are-installable",
    run(page) {
      const body = functionBody(page, "systemComponentsPage");
      for (const needle of [
        "const pending = Object.keys(available)",
        "systemCoreInstall(facts, identity, install, load)",
        "stateText: '未安装',",
      ]) {
        if (!body.includes(needle)) {
          throw new Error("a catalog-only system component must appear as an installable row: " + needle);
        }
      }
      return "the one system-components list shows catalog-only rows with an install action";
    },
    mutate(page) {
      return page.replace(
        "systemCoreInstall(facts, identity, install, load)",
        "systemCoreUpgrade(facts, null, identity, install, load)",
      );
    },
  },
  {
    id: "system-core-install-uses-the-host-install-job",
    run(page) {
      const install = functionBody(page, "systemCoreInstall");
      if (!install.includes("systemCoreUpgrade(")) {
        throw new Error("an install must reuse the same core install job as an upgrade");
      }
      if (!install.includes("'install'")) {
        throw new Error("an install must tell the row which action it is");
      }
      const upgrade = functionBody(page, "systemCoreUpgrade");
      for (const needle of ["source: 'catalog'", "strategy: 'replace'", "domain: 'core'", "followInstallJob(body, {"]) {
        if (!upgrade.includes(needle)) {
          throw new Error("the install/upgrade job must be the host's core install job: " + needle);
        }
      }
      return "installing and upgrading share the host's core install job";
    },
    mutate(page) {
      return page.replace("reload, 'install');", "reload);");
    },
  },
  {
    id: "catalog-update-join",
    run(page) {
      const updates = functionBody(page, "computeUpdates");
      for (const needle of [
        "catalogIndex(CATALOG && CATALOG.items)",
        "compareVersions(latest, plugin.version)",
        "pickVariant(entry.row, device)",
      ]) {
        if (!updates.includes(needle)) throw new Error("the update join is not wired: " + needle);
      }
      const installed = functionBody(page, "renderInstalled");
      for (const needle of ["updates[plugin.id]", "installCatalog(update.row, update.variant)"]) {
        if (!installed.includes(needle)) throw new Error("the update badge is not wired: " + needle);
      }
      return "updates join installed versions with catalog variants and install through the job";
    },
    mutate(page) {
      return page.replace(
        "catalogIndex(CATALOG && CATALOG.items)",
        "catalogIndex([])",
      );
    },
  },
  {
    id: "catalog-entries-are-shared",
    run(page) {
      const index = functionBody(page, "catalogIndex");
      for (const needle of ["compareVersions(facts.version, current.facts.version) <= 0", "installFacts(row, variant)"]) {
        if (!index.includes(needle)) throw new Error("the shared catalog index drifted: " + needle);
      }
      const facts = functionBody(page, "installFacts");
      for (const needle of ["size: Number(variant.size_bytes || variant.size || 0)", "device: variant.device || ''"]) {
        if (!facts.includes(needle)) throw new Error("the shared install facts drifted: " + needle);
      }
      if (!functionBody(page, "computeUpdates").includes("catalogIndex(CATALOG && CATALOG.items)")) {
        throw new Error("the update join must use the shared catalog index");
      }
      if (!functionBody(page, "systemCoreCatalog").includes("catalogIndex(body.items)")) {
        throw new Error("the settings page must use the shared catalog index");
      }
      if (!functionBody(page, "systemCoreUpgrade").includes("available.facts")) {
        throw new Error("the upgrade body must read the index's projected facts");
      }
      return "both views derive the newest entry and its install facts from one index";
    },
    mutate(page) {
      return page.replace("catalogIndex(body.items)", "catalogIndex([])");
    },
  },
  {
    id: "catalog-entries-newest-wins",
    run(page) {
      const factory = new Function(
        "HOST",
        "pickVariant",
        "compareVersions",
        "function installFacts(row, variant) {" + functionBody(page, "installFacts") + "}\n" +
          "function catalogIndex(rows) {" + functionBody(page, "catalogIndex") + "}\n" +
          "return catalogIndex;",
      );
      const compare = new Function(
        "function versionParts(value) {" + functionBody(page, "versionParts") + "}\n" +
          "function compareVersions(left, right) {" + functionBody(page, "compareVersions") + "}\n" +
          "return compareVersions;",
      )();
      const index = factory(
        { device: "" },
        function (row) { return row.variant || null; },
        compare,
      )([
        { name: "demo", version: "1.0.0", variant: { id: "demo", version: "1.0.0", size_bytes: 10 } },
        { name: "demo", version: "2.0.0", variant: { id: "demo", version: "2.0.0", size_bytes: 20 } },
      ]);
      if (!index.demo) throw new Error("the index lost the row");
      if (index.demo.facts.version !== "2.0.0") {
        throw new Error("the index must keep the newest row, got " + index.demo.facts.version);
      }
      if (index.demo.facts.size !== 20) {
        throw new Error("the projected install facts must be the newest row's");
      }
      return "the shared catalog index keeps the newest row and its install facts";
    },
    mutate(page) {
      return page.replace(
        "if (current && compareVersions(facts.version, current.facts.version) <= 0) return;",
        "if (current) return;",
      );
    },
  },
  {
    id: "install-job-driver-is-shared",
    run(page) {
      const handlers = functionBody(page, "installJobHandlers");
      for (const needle of ["update: function (job)", "showJob(job)", "refreshCatalog()", "安装状态读取失败"]) {
        if (!handlers.includes(needle)) throw new Error("the plugin job view drifted: " + needle);
      }
      if (!functionBody(page, "installCatalog").includes("followInstallJob(body, installJobHandlers({")) {
        throw new Error("catalog installs must use the shared job driver");
      }
      if (!functionBody(page, "systemCoreUpgrade").includes("followInstallJob(body, {")) {
        throw new Error("core upgrades must use the shared job driver");
      }
      return "both install paths drive one host-job driver";
    },
    mutate(page) {
      return page.replace(
        "followInstallJob(body, installJobHandlers({",
        "followInstallJob(body, {",
      );
    },
  },
  {
    id: "install-job-session-expiry-releases-the-button",
    run(page) {
      for (const name of ["followInstallJob", "pollInstallJob"]) {
        if (!functionBody(page, name).includes("handlers.error(new Error('需要登录'), 'login')")) {
          throw new Error(name + " must hand a dead session to the caller's error hook");
        }
      }
      if (!functionBody(page, "installJobHandlers").includes("if (phase === 'login') return;")) {
        throw new Error("the plugin page must release its job state without a second toast on login");
      }
      return "a dead session releases the install state instead of stranding the button";
    },
    mutate(page) {
      return page.replace(
        "handlers.error(new Error('需要登录'), 'login');",
        "return;",
      );
    },
  },
  {
    id: "catalog-no-embed",
    run(page) {
      if (page.includes("embed=1") || page.includes("svcd:installed")) {
        throw new Error("the console must not fall back to embedding the store page");
      }
      if (!page.includes("function renderAvailable")) {
        throw new Error("the catalog view is missing");
      }
      return "the catalog is native; no embedded store page and no cross-window handoff";
    },
    mutate(page) {
      return page.replace("<body>", "<body data-embed=\"embed=1\">");
    },
  },
  {
    id: "catalog-job-resume",
    run(page) {
      const resume = functionBody(page, "resumeInstallJob");
      for (const needle of ["/api/v1/installs", "job.phase !== 'done'", "pollInstallJob(active.job, installJobHandlers())"]) {
        if (!resume.includes(needle)) throw new Error("the active job is not resumed: " + needle);
      }
      const main = functionBody(page, "showMain");
      if (!main.includes("resumeInstallJob();")) {
        throw new Error("showMain must pick the active install job back up");
      }
      return "a page reload resumes the daemon's active install job";
    },
    mutate(page) {
      return page.replace("    resumeInstallJob();\n", "");
    },
  },
  {
    id: "catalog-detail-markdown-and-facts",
    run(page) {
      const detail = functionBody(page, "openCatalogDetail");
      for (const needle of [
        "catalogDetailMore(row, variant)",
        "catalog-detail-meta",
        "catalogIssuesUrl",
        "问题反馈 ↗",
        "发布者",
        "许可",
      ]) {
        if (!detail.includes(needle)) {
          throw new Error("the catalog detail is missing " + needle);
        }
      }

      const more = functionBody(page, "catalogDetailMore");
      if (!more.includes("catalogRenderMarkdown")) {
        throw new Error("the README row does not render markdown");
      }

      const source = page.slice(
        page.indexOf("const CATALOG_MAX_LINES"),
        page.indexOf("function openCatalogDetail"),
      );
      const document = fakeDocument();
      const api = new Function(
        "document",
        source + "\nreturn { catalogRenderMarkdown, catalogIssuesUrl, catalogSafeHref };",
      )(document);
      const root = document.createElement("div");
      api.catalogRenderMarkdown(
        root,
        "# Title\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n`code` **bold** [link](https://example.com)",
        "https://example.com/readme",
      );
      const text = textOf(root);
      for (const expected of ["Title", "A", "B", "1", "2", "code", "bold", "link"]) {
        if (!text.includes(expected)) throw new Error("markdown lost " + expected);
      }
      const headings = findTag(root, "h2");
      const tables = findTag(root, "table");
      const strongs = findTag(root, "strong");
      if (!headings.length || !tables.length || !strongs.length) {
        throw new Error("markdown headings/table/inline are not rendered");
      }
      const links = findTag(root, "a")[0];
      if (!links || links.href !== "https://example.com/") {
        throw new Error("safe markdown link was not rendered");
      }
      if (api.catalogIssuesUrl("https://github.com/webxxxxx/plugins/tree/main/x") !==
          "https://github.com/webxxxxx/plugins/issues") {
        throw new Error("the GitHub issues link is not derived");
      }
      if (api.catalogSafeHref("javascript:alert(1)") !== null) {
        throw new Error("a javascript: link survived");
      }
      return "the detail renders facts at once and markdown from the closed README row";
    },
    mutate(page) {
      return page.replace("if (block.type === 'table') {", "if (false) {");
    },
  },
  {
    id: "catalog-counts-load-on-boot",
    run(page) {
      const load = functionBody(page, "load");
      for (const needle of [
        "refreshCatalog()",
        "!CATALOG",
        "!CATALOG_LOADING",
        "!CATALOG_ERROR",
      ]) {
        if (!load.includes(needle)) {
          throw new Error("boot does not load catalog counts: " + needle);
        }
      }
      const tabs = functionBody(page, "renderTabs");
      if (!tabs.includes("CATALOG ? rows.length : '—'") ||
          !tabs.includes("CATALOG ? String(Object.keys(updates).length) : '—'")) {
        throw new Error("the tab counts do not distinguish loaded from loading");
      }
      return "a refresh loads the catalog counts once, without a click";
    },
    mutate(page) {
      return page.replace(
        "if (STORE && !CATALOG && !CATALOG_LOADING && !CATALOG_ERROR) refreshCatalog();",
        "",
      );
    },
  },
  {
    id: "catalog-detail-close",
    run(page) {
      const detail = functionBody(page, "openCatalogDetail");
      for (const needle of [
        "catalog-detail-close",
        "close.innerHTML",
        "<svg viewBox=\"0 0 24 24\"",
        "aria-label', '关闭'",
        "close.onclick = function () { closeDetail(); };",
      ]) {
        if (!detail.includes(needle)) {
          throw new Error("the detail close X is not wired: " + needle);
        }
      }
      const css = page.slice(page.indexOf("  .catalog-detail-close {"), page.indexOf("  .catalog-markdown {"));
      for (const needle of ["width:36px", "height:36px", "border-radius:8px", "color:var(--muted)"]) {
        if (!css.includes(needle)) throw new Error("the close X style drifted: " + needle);
      }
      if (!css.includes("width:16px") || !css.includes("height:16px")) {
        throw new Error("the close X SVG is not 16px");
      }
      return "the catalog detail has a centered 36px SVG X that closes the dialog";
    },
    mutate(page) {
      return page.replace("close.onclick = function () { closeDetail(); };", "");
    },
  },
  {
    id: "catalog-detail-unavailable",
    run(page) {
      const detail = functionBody(page, "openCatalogDetail");
      const summary = detail.indexOf("catalog-detail-summary");
      const row = detail.indexOf("catalogDetailMore(row, variant)");
      if (summary < 0 || row < 0 || summary > row) {
        throw new Error("the summary must render above the collapsed README row");
      }
      const lazy = functionBody(page, "catalogDetailMore");
      for (const needle of [
        "detail.warning",
        "!detail.markdown",
        "catalog-more-note",
        "catalog-more-error",
        "console.warn",
      ]) {
        if (!lazy.includes(needle)) {
          throw new Error("a failed README still renders or hides the wrong thing: " + needle);
        }
      }
      if (detail.includes("warning.className") || detail.includes("panel.insertBefore(warning")) {
        throw new Error("a README failure still inserts a warning paragraph in the panel");
      }
      return "a failed README leaves a note or retry in its row; the summary sits above it";
    },
    mutate(page) {
      return page.replaceAll("catalog-more-note", "catalog-unknown-note");
    },
  },
  {
    id: "catalog-refresh-button",
    run(page) {
      const button = page.indexOf('id="catalogRefresh"');
      if (button < 0 || !page.slice(button, button + 400).includes('onclick="refreshCurrentView()"')) {
        throw new Error("the circled refresh icon is not wired to the current view");
      }
      if (button < page.indexOf('id="summary"') || button > page.indexOf('class="catalog-controls"')) {
        throw new Error("the refresh icon must sit between the catalog summary and the search/tabs");
      }
      const head = page.slice(page.indexOf('class="head-actions"'), page.indexOf('<section class="card list-card"'));
      if (head.includes('onclick="load()"')) {
        throw new Error("the header refresh next to logout is still there");
      }
      const tabs = functionBody(page, "renderTabs");
      for (const needle of [
        "const catalogView = VIEW === 'available' || UPDATE_ONLY",
        "$('catalogRefresh').disabled = busy",
        "classList.toggle('busy', busy)",
        "'刷新已安装插件'",
        "'刷新可安装目录'",
        "'刷新待更新目录'",
      ]) {
        if (!tabs.includes(needle)) throw new Error("the refresh icon state is not wired: " + needle);
      }
      const refresh = functionBody(page, "refreshCurrentView");
      for (const needle of [
        "VIEW === 'installed' && !UPDATE_ONLY",
        "load()",
        "refreshCatalog()",
      ]) {
        if (!refresh.includes(needle)) throw new Error("the refresh does not follow the current view: " + needle);
      }
      return "the circled refresh reloads the installed list or the store catalog for the active tab";
    },
    mutate(page) {
      return page.replace('onclick="refreshCurrentView()"', 'onclick="refreshCatalog()"');
    },
  },
  {
    id: "catalog-refresh-current-view",
    async run(page) {
      const api = new Function(
        "VIEW",
        "UPDATE_ONLY",
        "load",
        "refreshCatalog",
        "renderTabs",
        "LAST_PLUGINS",
        "$",
        "function refreshCurrentView() {" +
          functionBody(page, "refreshCurrentView") +
          "}\nreturn refreshCurrentView;",
      );
      const button = { disabled: false, classList: { add() {}, remove() {} } };
      const calls = [];
      const load = function () { calls.push("load"); return Promise.resolve(); };
      const catalog = function () { calls.push("catalog"); };
      const tabs = function () {};
      const document = function () { return button; };
      const run = async function (view, updates) {
        calls.length = 0;
        api(view, updates, load, catalog, tabs, [], document)();
        await new Promise((resolve) => setTimeout(resolve, 0));
        return calls.join(",");
      };
      if (await run("installed", false) !== "load") {
        throw new Error("refreshing 已安装 must reload the installed list, not the catalog");
      }
      if (await run("available", false) !== "catalog") {
        throw new Error("refreshing 可用 must reload the store catalog");
      }
      if (await run("installed", true) !== "catalog") {
        throw new Error("refreshing 待更新 must reload the store catalog");
      }
      return "the circled refresh calls load() for 已安装 and refreshCatalog() for 可用/待更新";
    },
    mutate(page) {
      return page.replace("VIEW === 'installed' && !UPDATE_ONLY", "false");
    },
  },
  {
    id: "install-job-progress-cancel",
    run(page) {
      const panel = page.indexOf('id="installJob"');
      const bar = page.indexOf('class="catalog-bar"');
      const table = page.indexOf('<div class="tablewrap"');
      if (panel < 0 || panel < bar || panel > table) {
        throw new Error("the install progress card must sit between the catalog bar and the table");
      }
      if (page.slice(bar, table).includes('id="jobStatus"')) {
        throw new Error("the old toolbar status line is still in the catalog controls");
      }
      for (const id of [
        "installJobName",
        "installJobPhase",
        "installJobSize",
        "installJobTrack",
        "installJobFill",
        "installJobCancel",
      ]) {
        if (!page.includes('id="' + id + '"')) throw new Error("the progress card is missing " + id);
      }
      const show = functionBody(page, "showJob");
      for (const needle of [
        "installJobFill",
        "aria-valuenow",
        "installing",
        "INSTALL_CANCELLING",
        "settingsBytesText",
      ]) {
        if (!show.includes(needle)) throw new Error("the progress card does not render " + needle);
      }
      const cancel = functionBody(page, "cancelInstallJob");
      for (const needle of [
        "method: 'DELETE'",
        "/api/v1/installs/",
        "INSTALL_CANCELLING = true",
        "hideJob()",
      ]) {
        if (!cancel.includes(needle)) throw new Error("cancel is not wired: " + needle);
      }
      const card = cssRule(page, ".install-job");
      if (!card || !/display:flex/.test(card) || !/margin:12px 24px 0/.test(card)) {
        throw new Error("the progress card is not a full-width row under the toolbar");
      }
      const track = cssRule(page, ".install-job-track");
      if (!track || !/height:6px/.test(track) || !/border-radius:999px/.test(track)) {
        throw new Error("the progress track is not a slim rounded bar");
      }
      const moving = cssRule(page, ".install-job.indeterminate .install-job-fill");
      if (!moving || !/animation:install-slide/.test(moving)) {
        throw new Error("queued/installing progress has no indeterminate animation");
      }
      const mobile = mediaBlock(page, "max-width:720px");
      if (!mobile || !/\.install-job \{ margin:10px 0 0; \}/.test(mobile)) {
        throw new Error("the progress card does not align with phone cards");
      }
      return "install/update shows a progress card with a host-job cancel";
    },
    mutate(page) {
      return page.replace("method: 'DELETE'", "method: 'GET'");
    },
  },
  {
    id: "mobile-catalog-card",
    run(page) {
      const mobile = mediaBlock(page, "max-width:760px");
      if (!mobile) throw new Error("no phone breakpoint");
      for (const line of [
        ".tablewrap.catalog td:nth-child(3)::before { content:'大小'; }",
        ".tablewrap.catalog td:nth-child(4)::before { content:'平台'; }",
      ]) {
        if (!mobile.includes(line)) {
          throw new Error("a catalog card still borrows the installed labels: " + line);
        }
      }
      const full = /\.tablewrap\.catalog td:nth-child\(3\),\s*\.tablewrap\.catalog td:nth-child\(4\) \{ grid-column:1 \/ -1; \}/;
      if (!full.test(mobile)) {
        throw new Error("大小/平台 do not get a full row on a phone card");
      }
      const wrap = /\.tablewrap\.catalog td\.catalog-meta \{ white-space:normal; overflow-wrap:anywhere; \}/;
      if (!wrap.test(mobile)) {
        throw new Error("a platform triple can still widen the card");
      }
      if (!page.includes("$('tablewrap').classList.toggle('catalog', VIEW === 'available');")) {
        throw new Error("renderTabs does not tell the cards which columns they show");
      }
      return "catalog cards label 大小/平台 and wrap the platform triple";
    },
    mutate(page) {
      return page.replace(".tablewrap.catalog td:nth-child(3)::before { content:'大小'; }", "");
    },
  },
  {
    id: "catalog-detail-more-is-lazy",
    async run(page) {
      const source = functionBody(page, "catalogDetailMore");
      const calls = [];
      const document = fakeDocument();
      const make = makeMoreFactory(source, document, (name, args) => {
        calls.push(args);
        return Promise.resolve({ markdown: "# 已加载", url: "https://example.com/readme" });
      });
      const section = make(
        { name: "demo", version: "1.0.0", platform: "windows" },
        { detail_url: "https://example.com/readme.md", device: "", homepage: "" },
      );
      if (calls.length !== 0) throw new Error("opening the detail already fetched the README");
      const toggle = section.children[0];
      const body = section.children[1];
      if (toggle.getAttribute("aria-expanded") !== "false" || toggle.getAttribute("aria-controls") !== body.id) {
        throw new Error("the README toggle is not a collapsed, described button");
      }
      if (body.hidden !== true) throw new Error("the README body starts visible");
      toggle.onclick();
      if (calls.length !== 1) throw new Error("opening the row did not fetch exactly once");
      await new Promise((resolve) => setTimeout(resolve, 0));
      const content = body.children[1];
      if (!String(content.textContent).includes("已加载")) {
        throw new Error("the fetched README did not paint");
      }
      toggle.onclick();
      toggle.onclick();
      if (calls.length !== 1) throw new Error("reopening the same README fetched it again");
      return "the README is fetched on the first open only, then cached";
    },
    mutate(page) {
      return page.replace("  return section;\n}", "  load();\n  return section;\n}");
    },
  },
  {
    id: "catalog-detail-more-retries",
    async run(page) {
      const source = functionBody(page, "catalogDetailMore");
      const calls = [];
      const document = fakeDocument();
      let attempt = 0;
      const make = makeMoreFactory(source, document, (name, args) => {
        calls.push(args);
        attempt += 1;
        if (attempt === 1) return Promise.reject(new Error("网络断了"));
        return Promise.resolve({ markdown: "# 已加载", url: "https://example.com/readme" });
      });
      const section = make(
        { name: "demo", version: "1.0.0", platform: "windows" },
        { detail_url: "https://example.com/readme.md", device: "", homepage: "" },
      );
      section.children[0].onclick();
      await new Promise((resolve) => setTimeout(resolve, 0));
      const content = section.children[1].children[1];
      const error = content.children[0];
      if (!error || error.className !== "catalog-more-error") {
        throw new Error("a failed README did not leave an inline error row");
      }
      const retry = error.children[1];
      if (!retry || retry.textContent !== "重试") {
        throw new Error("the failed README row has no retry button");
      }
      retry.onclick();
      await new Promise((resolve) => setTimeout(resolve, 0));
      if (calls.length !== 2) throw new Error("重试 did not ask the store again");
      if (!String(content.textContent).includes("已加载")) {
        throw new Error("the retried README did not paint");
      }
      return "a failed README stays inline and its retry refetches";
    },
    mutate(page) {
      return page.replace("      state = 'idle';\n      load();", "      state = 'idle';");
    },
  },
  {
    id: "catalog-detail-fits",
    run(page) {
      const body = functionBody(page, "openCatalogDetail");
      if (!body.includes("panel.style.width = 'min(680px, 100%)';")) {
        throw new Error("the detail panel is not capped by the modal content box");
      }
      if (body.includes("panel.style.maxWidth = '92vw';")) {
        throw new Error("92vw ignores the modal padding and clips the right edge");
      }
      if (!body.includes("facts.style.overflowWrap = 'anywhere';")) {
        throw new Error("the platform triple cannot break inside the panel");
      }
      return "the detail panel fits the viewport and its facts wrap";
    },
    mutate(page) {
      return page.replace(
        "panel.style.width = 'min(680px, 100%)';",
        "panel.style.width = '680px';\n  panel.style.maxWidth = '92vw';",
      );
    },
  },
  {
    id: "mobile-header-actions-right",
    run(page) {
      const mobile = mediaBlock(page, "max-width:900px");
      if (!mobile) throw new Error("no tablet breakpoint");
      if (!/\.page-head \{ flex-wrap:nowrap; \}/.test(mobile)) {
        throw new Error("the header still sends the actions to their own row");
      }
      if (!/\.head-actions \{ margin-left:auto; \}/.test(mobile)) {
        throw new Error("the header actions are not pinned to the right edge");
      }
      if (/\.head-actions \{ width:100%; \}/.test(mobile)) {
        throw new Error("a full-width actions row reads as a left-aligned block");
      }
      const css = cssRule(page, ".head-actions");
      if (!css || !css.includes("flex:none")) {
        throw new Error("the actions can be squeezed under the title");
      }
      return "on narrow screens 退出 and 更多 stay on the title row, pinned right";
    },
    mutate(page) {
      return page.replace(
        "    .head-actions { margin-left:auto; }",
        "    .head-actions { width:100%; }",
      );
    },
  },
  {
    id: "single-panel-shell",
    run(page) {
      const shell = cssRule(page, ".app-shell");
      if (!shell || !/background:var\(--surface\)/.test(shell) || !/border-radius/.test(shell)) {
        throw new Error("the header and the list no longer share one panel");
      }
      const head = page.indexOf('class="page-head"');
      const list = page.indexOf('<section class="card list-card"');
      if (head < 0 || list < 0 || head > list || !page.slice(0, head).includes('<div class="app-shell">')) {
        throw new Error("the page head must sit inside the app shell, above the list");
      }
      const inner = cssRule(page, ".app-shell .list-card");
      if (!inner || !/border:0/.test(inner) || !/box-shadow:none/.test(inner)) {
        throw new Error("the list card still draws its own frame inside the shell");
      }
      return "one rounded panel holds the header, the toolbar and the list";
    },
    mutate(page) {
      return page.replace('    <div class="app-shell">\n', "");
    },
  },
  {
    id: "autostart-is-a-switch",
    run(page) {
      const body = functionBody(page, "renderInstalled");
      for (const needle of [
        "autoSwitch.className = 'autostart-switch'",
        "setAttribute('role', 'switch')",
        "setAttribute('aria-checked'",
        "act(plugin.enabled ? 'disable' : 'enable', plugin.id)",
      ]) {
        if (!body.includes(needle)) throw new Error("the autostart switch is not wired: " + needle);
      }
      if (body.includes("tag click auto")) {
        throw new Error("the text autostart tag is still in the row");
      }
      const css = cssRule(page, ".autostart-switch");
      if (!css || !/border-radius:999px/.test(css)) {
        throw new Error("the switch needs a pill track");
      }
      return "autostart is a switch that keeps calling enable/disable";
    },
    mutate(page) {
      return page.replace("    autoSwitch.setAttribute('role', 'switch');\n", "");
    },
  },
  {
    id: "row-actions-are-icons",
    run(page) {
      const body = functionBody(page, "rowActionButton");
      for (const needle of [
        "el.className = 'action-icon'",
        "ROW_ACTION_ICONS[item.icon]",
        "el.setAttribute('aria-label', item.label)",
      ]) {
        if (!body.includes(needle)) throw new Error("a row action lost its icon/label: " + needle);
      }
      const render = functionBody(page, "renderInstalled");
      for (const icon of ["config", "export", "logs", "remove"]) {
        if (!render.includes("icon: '" + icon + "'")) {
          throw new Error("the " + icon + " action is missing its icon");
        }
      }
      return "row actions are icons with the same labels kept for screen readers";
    },
    mutate(page) {
      return page.replace("  el.innerHTML = ROW_ACTION_ICONS[item.icon] || '';", "  el.innerHTML = item.label;");
    },
  },
  {
    id: "available-hides-plugin-id",
    run(page) {
      const available = functionBody(page, "renderAvailable");
      if (available.includes("install-root")) {
        throw new Error("a catalog row still prints the plugin id under its name");
      }
      if (!functionBody(page, "renderInstalled").includes("install-root")) {
        throw new Error("an installed row lost its id/root line");
      }
      return "the catalog hides the id line; the installed list keeps it";
    },
    mutate(page) {
      return page.replace(
        "    if (variant.summary) {",
        "    const where = document.createElement('div');\n    where.className = 'install-root';\n    where.textContent = id;\n    main.appendChild(where);\n    if (variant.summary) {",
      );
    },
  },
  {
    id: "available-tab-says-可安装",
    run(page) {
      if (!functionBody(page, "renderTabs").includes("'可安装 '")) {
        throw new Error("the catalog tab still counts 可用");
      }
      if (page.includes("'可用 '")) {
        throw new Error("the old 可用 label is still rendered");
      }
      if (!page.includes("点「可安装」重试")) {
        throw new Error("the retry hint still says 可用");
      }
      if (!/id="availableTab"[^>]*>可安装</.test(page)) {
        throw new Error("the static tab markup still says 可用");
      }
      return "the catalog view is named 可安装 everywhere it is shown";
    },
    mutate(page) {
      return page.replace(
        "    $('availableTab').textContent = '可安装 ' + (CATALOG ? rows.length : '—');",
        "    $('availableTab').textContent = '可用 ' + (CATALOG ? rows.length : '—');",
      );
    },
  },
  {
    id: "roots-editor-tidy",    run(page) {
      const body = functionBody(page, "pluginRootsField");
      for (const needle of [
        "ROOT_FOLDER_ICON",
        "root-icon",
        "root-remove",
        "root-add-field",
        "row.appendChild(icon);",
      ]) {
        if (!body.includes(needle)) throw new Error("the roots editor lost " + needle);
      }
      if (!body.includes("remove.setAttribute('aria-label', '删除根 ' + path)")) {
        throw new Error("the icon remove button has no accessible name");
      }
      const row = cssRule(page, ".root-editor .root-row");
      if (!row || !/border:1px solid var\(--line\)/.test(row) || !/border-radius/.test(row)) {
        throw new Error("a root row is not a card any more");
      }
      if (!cssRule(page, ".root-editor .root-icon") || !cssRule(page, ".root-editor .root-remove")) {
        throw new Error("the root icon or the remove button lost its style");
      }
      if (!cssRule(page, ".root-editor .root-add-field")) {
        throw new Error("the add field is not aligned with the rows");
      }
      return "each root is a card with a folder icon and an icon remove button; the add field has its own row";
    },
    mutate(page) {
      return page.replace("    row.appendChild(icon);\n", "");
    },
  },
  {
    id: "roots-add-row-stays-last",
    run(page) {
      const body = functionBody(page, "pluginRootsField");
      if (!body.includes("let draft = null;")) {
        throw new Error("the add field needs a handle before the first row is built");
      }
      if (!body.includes("if (draft) wrap.insertBefore(row, draft);")) {
        throw new Error(
          "a row appended after the add field would put the add field in the middle of the list",
        );
      }
      if (/\\n    wrap\\.appendChild\\(row\\);/.test(body)) {
        throw new Error("addRow still appends past the add field");
      }
      const icon = cssRule(page, ".root-editor .root-add-icon") || "";
      if (!/left:17px/.test(icon)) {
        throw new Error("the add field's icon is not on the rows' icon column");
      }
      const input = cssRule(page, ".root-editor .root-add input[type=text]") || "";
      if (!/padding-left:47px/.test(input)) {
        throw new Error(
          "the add field's text must start where the rows' paths start (1px border + 47px)",
        );
      }
      return "the add field is always the last row, with its icon on the rows' icon column";
    },
    mutate(page) {
      return page.replace(
        "    if (draft) wrap.insertBefore(row, draft);\n    else wrap.appendChild(row);",
        "    wrap.appendChild(row);",
      );
    },
  },
  {
    id: "config-sections-are-groups",
    run(page) {
      const body = functionBody(page, "configSection");
      if (!body.includes("? 'config-section config-section-framed'")) {
        throw new Error(
          "a titled section must be framed, or its caption floats between two cards",
        );
      }
      if (!body.includes(": 'config-section';")) {
        throw new Error("an untitled section must stay unframed instead of drawing an empty panel");
      }
      const framed = cssRule(page, ".config-section-framed") || "";
      for (const needle of ["padding:", "border:1px solid", "border-radius", "background:"]) {
        if (!framed.includes(needle)) {
          throw new Error("the framed section lost " + needle);
        }
      }
      if (!/\.config-section-framed \.config-array-item/.test(page)) {
        throw new Error("the array cards inside a panel must lose their own shadow");
      }
      return "a titled config section is one panel holding its caption and cards";
    },
    mutate(page) {
      return page.replace(
        "  section.className = title || description\n    ? 'config-section config-section-framed'\n    : 'config-section';",
        "  section.className = 'config-section';",
      );
    },
  },
  {
    id: "nested-array-keeps-its-title",
    run(page) {
      const body = functionBody(page, "configArrayBlock");
      if (!body.includes("config-array-subhead") || !body.includes("config-array-desc")) {
        throw new Error(
          "a nested object array must render its field title and description above the add button",
        );
      }
      return "nested object arrays keep their field title and description";
    },
    mutate(page) {
      return page.replace(
        "note.className = 'config-array-desc';",
        "note.className = 'config-array-note';",
      );
    },
  },
  {
    id: "config-form-drops-the-runbook",
    run(page) {
      for (const stale of [
        "保存后会跑插件的 configCheck",
        "必填项和类型先在本地校验",
      ]) {
        if (page.includes(stale)) {
          throw new Error("the config dialog still opens with a runbook paragraph: " + stale);
        }
      }
      const body = functionBody(page, "showConfigFormModal");
      if (!body.includes("win.body.appendChild(sections);")) {
        throw new Error("the form lost its field container");
      }
      if (body.includes("config-hint")) {
        throw new Error("the form still spends height on a hint above the fields");
      }
      return "the config form opens straight on the fields";
    },
    mutate(page) {
      return page.replace(
        "  const fields = Array.isArray(schema.fields) ? schema.fields : [];\n  const state = {",
        "  const hint = document.createElement('p');\n  hint.className = 'config-hint';\n  hint.textContent = '保存后会跑插件的 configCheck'; \n  win.body.appendChild(hint);\n  const fields = Array.isArray(schema.fields) ? schema.fields : [];\n  const state = {",
      );
    },
  },
  {
    id: "array-row-keeps-its-buttons-on-the-title-line",
    run(page) {
      const head = lastRule(page, ".config-array-head");
      if (!head || !/flex-wrap:wrap/.test(head)) {
        throw new Error("a phone cannot let a long array title push its buttons to a second line");
      }
      const name = lastRule(page, ".config-array-head .config-field-name");
      if (!name || !/flex:1 1 auto/.test(name)) {
        throw new Error("the array title takes a whole line even when it would fit beside 上移/下移/删除");
      }
      if (/flex:1 1 100%/.test(name)) {
        throw new Error("a 100% basis forces 删除 onto its own line next to a short title");
      }
      return "the array title and its buttons share a row; a long title wraps them first";
    },
    mutate(page) {
      return page.replace(
        "    .config-array-head .config-field-name { flex:1 1 auto; }",
        "    .config-array-head .config-field-name { flex:1 1 100%; }",
      );
    },
  },
  {
    id: "raw-editor-drops-its-notes",
    run(page) {
      for (const stale of [
        "正在直接编辑原文",
        "带走当前配置",
        "安装包”仍使用签名时的模板",
        "保存后需要重启插件才生效",
      ]) {
        if (page.includes(stale)) {
          throw new Error("the raw editor still carries a note nobody asked for: " + stale);
        }
      }
      const body = functionBody(page, "showConfigModal");
      if (!body.includes("win.body.appendChild(area);")) {
        throw new Error("the raw editor lost its textarea");
      }
      if (/exportHint/.test(body) || body.includes("config-hint")) {
        throw new Error("the raw editor still puts a hint around the textarea");
      }
      const area = cssRule(page, ".plugin-window-body.raw .config-raw") || "";
      if (!/flex:1 1 auto/.test(area)) {
        throw new Error("the textarea must take the rest of the window");
      }
      return "the raw editor is one textarea that fills the window";
    },
    mutate(page) {
      return page.replace(
        "  win.body.appendChild(area);",
        "  const hint = document.createElement('p');\n  hint.className = 'config-hint';\n  hint.textContent = '保存后需要重启插件才生效'; \n  win.body.appendChild(hint);\n  win.body.appendChild(area);",
      );
    },
  },
  {
    id: "config-saves-say-restart",
    run(page) {
      if (!page.includes("const CONFIG_SAVED_TOAST = '配置已保存，重启插件后生效';")) {
        throw new Error("a saved config must tell the user it needs a restart");
      }
      const used = (page.match(/toast\(CONFIG_SAVED_TOAST, 'ok'\);/g) || []).length;
      if (used !== 2) {
        throw new Error(
          "both save paths (form and raw) must use the one restart sentence, found " + used,
        );
      }
      if (page.includes("toast('配置已保存'")) {
        throw new Error("a save path still says the old bare sentence");
      }
      return "both config editors save with the same restart sentence";
    },
    mutate(page) {
      return page.replace(
        "      win.close();\n      toast(CONFIG_SAVED_TOAST, 'ok');",
        "      win.close();\n      toast('配置已保存', 'ok');",
      );
    },
  },
  {
    id: "changelog-failure-is-one-sentence",
    run(page) {
      const changelog = functionBody(page, "catalogChangelog");
      if (changelog.includes("'更新日志加载失败：' + error.message")) {
        throw new Error("the dialog must not print the mirror chain");
      }
      if (!changelog.includes("console.warn('更新日志加载失败：' + (error")) {
        throw new Error("the raw failure belongs in the console, not the dialog");
      }
      if (!changelog.includes("body.replaceChildren(failedNote());")) {
        throw new Error("a failed changelog must land on the shared retry row");
      }
      const helper = functionBody(page, "failedNote");
      for (const needle of ["更新日志加载失败，请稍后再试", "button('重试'", "state = 'idle'", "load();"]) {
        if (!helper.includes(needle)) {
          throw new Error("the failed row needs a sentence and a retry: " + needle);
        }
      }
      return "a failed changelog says one sentence and offers a retry";
    },
    mutate(page) {
      return page.replace(
        "      body.replaceChildren(failedNote());",
        "      body.replaceChildren(note('更新日志加载失败：' + error.message));",
      );
    },
  },
  {
    id: "store-calls-are-bounded",
    run(page) {
      if (!/const STORE_CALL_TIMEOUT_MS = 5000;/.test(page)) {
        throw new Error("a store call must give up after five seconds, not keep the click hostage");
      }
      const call = functionBody(page, "storeCall");
      for (const needle of ["api('/api/v1/call'", "timeout: timeoutMs || STORE_CALL_TIMEOUT_MS"]) {
        if (!call.includes(needle)) {
          throw new Error("a store call must go through the bounded api seam: " + needle);
        }
      }
      const changelog = functionBody(page, "catalogChangelog");
      if (!changelog.includes("storeCall('store.changelog'")) {
        throw new Error("the changelog must ask the store core for notes");
      }
      return "store calls take the shared api deadline and ask the core by name";
    },
    mutate(page) {
      return page.replace(
        "timeout: timeoutMs || STORE_CALL_TIMEOUT_MS",
        "timeout: 15000",
      );
    },
  },
  {
    id: "management-requests-are-bounded",
    run(page) {
      if (!/const API_TIMEOUT_MS = 15000;/.test(page)) {
        throw new Error("a management request must give up after fifteen seconds, not keep the click hostage");
      }
      const bounded = functionBody(page, "boundedFetch");
      for (const needle of [
        "AbortController",
        "setTimeout",
        "controller.abort()",
        "clearTimeout",
        "AbortError",
        "apiTimeoutError(path, deadline)",
      ]) {
        if (!bounded.includes(needle)) {
          throw new Error("boundedFetch cannot end a hung request: " + needle);
        }
      }
      // 响应体也在同一条截止里：只守到响应头的话，先回 headers 再卡住的 daemon
      // 一样会把按钮冻住。
      if (!bounded.includes("read ? await read(response) : response")) {
        throw new Error("boundedFetch stops the clock at the headers; a stalled body must time out too");
      }
      if (!functionBody(page, "apiTimeoutError").includes("error.timeout = true")) {
        throw new Error("a timeout must carry its own marker, not just a message another path could match");
      }
      for (const name of ["api", "flowPost"]) {
        const body = functionBody(page, name);
        if (!body.includes("boundedFetch(")) {
          throw new Error(name + " bypasses the deadline, so a silent daemon still freezes the page");
        }
        if (!body.includes("async function (response)")) {
          throw new Error(name + " reads the body after the deadline is gone; a stalled body still freezes the page");
        }
        const guard = body.indexOf("status === 401");
        const login = body.indexOf("showLogin(");
        const all = (body.match(/showLogin\(/g) || []).length;
        if (all !== 1 || guard < 0 || login < guard) {
          throw new Error(name + " raises the login card outside its 401 branch; a timeout must not look like a dead session");
        }
      }
      // 每个请求都要过这条截止；storeCall 也走 api/boundedFetch，没有直接 fetch。
      // 例外是 run 事件流：SSE 是一条长连接，15 秒的响应体截止会把它当超时，
      // 所以它自己用 AbortController 在关闭详情时断开，只允许出在 openRunStream。
      const raw = (page.match(/[^A-Za-z]fetch\(/g) || []).length;
      const inside = function (name) {
        return (functionBody(page, name).match(/[^A-Za-z]fetch\(/g) || []).length;
      };
      const allowed = inside("boundedFetch") + inside("openRunStream");
      if (raw !== allowed) {
        throw new Error(
          "a request still calls fetch directly (" + raw + " raw call(s), " + allowed + " inside boundedFetch/openRunStream): route it through boundedFetch",
        );
      }
      return "每个管理请求都走同一条截止，连响应体也不例外";
    },
    mutate(page) {
      return page.replace(
        "return boundedFetch(path, Object.assign({ credentials: 'same-origin' }, options, {",
        "return fetch(path, Object.assign({ credentials: 'same-origin' }, options, {",
      );
    },
  },
  {
    id: "timeouts-are-not-a-dead-session",
    async run(page) {
      const calls = { login: 0, signal: null };
      const abortError = function () {
        const error = new Error("aborted");
        error.name = "AbortError";
        return error;
      };
      // 1) 连响应头都不回的 daemon：截止一到就 reject 成超时，不是一直挂。
      const hung = function (path, options) {
        calls.signal = options.signal;
        if (options.signal.aborted) return Promise.reject(abortError());
        return new Promise(function (_resolve, reject) {
          options.signal.addEventListener("abort", function () { reject(abortError()); });
        });
      };
      const request = makeBoundedApi(page)(hung, { showLogin: function () { calls.login += 1; } });
      let failure = null;
      try {
        await request("/api/v1/runs");
      } catch (error) {
        failure = error;
      }
      if (!failure || failure.timeout !== true) {
        throw new Error("a request that never gets an answer must reject as a timeout, got: " + (failure && failure.message));
      }
      if (!failure.message.includes("/api/v1/runs") || !failure.message.includes("15 秒")) {
        throw new Error("a timeout must name the request and the deadline: " + failure.message);
      }
      if (calls.login !== 0) {
        throw new Error("a timeout raised the login card; the daemon answered nothing, the session is not the problem");
      }
      if (!calls.signal) throw new Error("the request was never given an abort signal");
      // 2) 先回响应头再卡住 body 的 daemon：同样要在截止内 reject。计时器用真
      // 定时器（晚一拍）来模拟「fetch 已 resolve、body 还挂着」。
      const stalled = makeBoundedApi(page)(
        function (path, options) {
          return Promise.resolve({
            status: 200,
            ok: true,
            json: function () {
              if (options.signal.aborted) return Promise.reject(abortError());
              return new Promise(function (_resolve, reject) {
                options.signal.addEventListener("abort", function () { reject(abortError()); });
              });
            },
          });
        },
        { showLogin: function () { calls.login += 1; } },
        function (callback) { setTimeout(callback, 10); },
      );
      let guard = null;
      const hangGuard = new Promise(function (resolve) {
        guard = setTimeout(function () { resolve(new Error("the stalled body never rejected")); }, 500);
      });
      let bodyFailure = null;
      try {
        bodyFailure = await Promise.race([
          stalled("/api/v1/flows").then(function () { return null; }, function (error) { return error; }),
          hangGuard,
        ]);
      } finally {
        clearTimeout(guard);
      }
      if (!bodyFailure || bodyFailure.timeout !== true) {
        throw new Error("a body that stalls after the headers must time out too, got: " + (bodyFailure && bodyFailure.message));
      }
      if (calls.login !== 0) throw new Error("a stalled body raised the login card");
      // 3) 401 仍然要弹登录框：超时和会话失效必须分得开。
      const denied = makeBoundedApi(page)(
        function () {
          return Promise.resolve({ status: 401, ok: false, json: async function () { return {}; } });
        },
        { showLogin: function () { calls.login += 1; } },
      );
      let refusal = null;
      try {
        await denied("/api/v1/runs");
      } catch (error) {
        refusal = error;
      }
      if (!refusal || refusal.message !== "需要登录" || calls.login !== 1) {
        throw new Error("a 401 must still raise the login card after the other calls became bounded");
      }
      // 4) 启动探针超时也不能弹登录框：那时 daemon 只是没应答。
      const boot = functionBody(page, "boot");
      // 只看 catch 段：then 里的 401 分支本来就会弹登录框。
      const tail = boot.slice(boot.indexOf(".catch("));
      const timeoutAt = tail.indexOf("error.timeout");
      const showAt = tail.indexOf("showLogin()");
      if (timeoutAt < 0 || showAt < 0 || timeoutAt > showAt) {
        throw new Error("boot treats a timeout as a dead session and raises the login card");
      }
      if (!tail.slice(timeoutAt, showAt).includes("toast(")) {
        throw new Error("a boot timeout hides the daemon problem instead of reporting it");
      }
      return "超时 reject 成带标记的错误，不弹登录框；401 才弹，卡住的 body 也一样";
    },
    mutate(page) {
      return page.replace("error.timeout = true;", "error.timeout = false;");
    },
  },
  {
    id: "start-run-buttons-recover",
    run(page) {
      const open = functionBody(page, "submitRun");
      for (const needle of ["ui.submit.disabled = true", "ui.cancel.disabled = true", "flowPost('/api/v1/runs', body)"]) {
        if (!open.includes(needle)) {
          throw new Error("the start dialog no longer binds its buttons to the POST: " + needle);
        }
      }
      // 只认紧跟在 flowPost 之后的那条 finally：后面再加别的 finally 不能让它变空。
      const at = open.indexOf(".finally(", open.indexOf("flowPost("));
      if (at < 0) {
        throw new Error("the start POST has no failure path that always runs");
      }
      const recovery = open.slice(at);
      for (const needle of ["ui.submit.disabled = false", "ui.cancel.disabled = false"]) {
        if (!recovery.includes(needle)) {
          throw new Error("a failed or timed-out start leaves the dialog disabled: " + needle);
        }
      }
      return "a start that fails or times out gives 起 run and 取消 back";
    },
    mutate(page) {
      return page.replace(
        "  }).finally(function () {\n    // 失败时对话框还开着，按钮必须还回来，否则没法重试。",
        "  }).catch(function () {\n    // 失败时对话框还开着，按钮必须还回来，否则没法重试。",
      );
    },
  },
  {
    id: "unchanged-snapshots-do-not-rebuild-the-list",
    run(page) {
      for (const [name, key] of [
        ["applyServicesSnapshot", "SERVICES_SNAPSHOT"],
        ["applyFlowsSnapshot", "FLOWS_SNAPSHOT"],
      ]) {
        const body = functionBody(page, name);
        if (!body.includes("JSON.stringify")) {
          throw new Error(name + " compares nothing, so a repeated snapshot still rebuilds the table");
        }
        const guard = body.indexOf("if (key === " + key + ") return;");
        if (guard < 0) {
          throw new Error(name + " does not return on an unchanged payload");
        }
        if (body.indexOf(key + " = key;") < guard) {
          throw new Error(name + " records the key before it compares it");
        }
      }
      return "a snapshot that repeats the last payload does not rebuild either list";
    },
    mutate(page) {
      return page.replace(
        "if (key === SERVICES_SNAPSHOT) return;",
        "if (false) return;",
      );
    },
  },
  {
    id: "detail-close-actually-removes-the-dialog",
    run(page) {
      const close = functionBody(page, "closeDetail");
      if (!close.includes("modal.remove();")) {
        throw new Error("closeDetail must remove the dialog, not call itself");
      }
      if (close.includes("closeDetail();")) {
        throw new Error("closeDetail recurses: the X would throw and the dialog would stay open");
      }
      return "the detail close button removes the dialog";
    },
    mutate(page) {
      return page.replace(
        "  function closeDetail() {\n    if (DETAIL_MODAL === modal) DETAIL_MODAL = null;\n    modal.remove();",
        "  function closeDetail() {\n    if (DETAIL_MODAL === modal) DETAIL_MODAL = null;\n    closeDetail();",
      );
    },
  },
  {
    id: "one-detail-dialog-at-a-time",
    run(page) {
      const detail = functionBody(page, "openCatalogDetail");
      for (const needle of ["if (DETAIL_MODAL) DETAIL_MODAL.remove();", "DETAIL_MODAL = modal;", "function closeDetail()"]) {
        if (!detail.includes(needle)) {
          throw new Error("a second open must replace the dialog, not stack one: " + needle);
        }
      }
      if (detail.includes("modal.remove();\n  modal.onclick")) {
        throw new Error("the dialog must close through closeDetail()");
      }
      const guard = functionBody(page, "openInstalledDetail");
      if (!guard.includes("if (DETAIL_OPENING) return;")) {
        throw new Error("a click during the open must be ignored");
      }
      return "the detail dialog is single-instance";
    },
    mutate(page) {
      return page.replace("  if (DETAIL_MODAL) DETAIL_MODAL.remove();\n", "");
    },
  },
  {
    id: "detail-waits-for-catalog",
    run(page) {
      const wait = functionBody(page, "waitForCatalog");
      for (const needle of ["CATALOG || CATALOG_ERROR", "refreshCatalog();", "attempt < 8", "setTimeout(resolve, 120)"]) {
        if (!wait.includes(needle)) throw new Error("the catalog wait is not bounded: " + needle);
      }
      const installed = functionBody(page, "openInstalledDetailNow");
      if (!installed.includes("if (STORE && !CATALOG) await waitForCatalog();")) {
        throw new Error("a click that beats the catalog load would fall back to a bare link");
      }
      return "opening an installed detail waits for the in-flight catalog";
    },
    mutate(page) {
      return page.replace("  if (STORE && !CATALOG) await waitForCatalog();\n", "");
    },
  },
  {
    id: "component-hover-beats-the-global-button",
    run(page) {
      // The global `button:hover:not(:disabled)` is (0,2,1); a component rule
      // without :not(:disabled) is (0,2,0) and loses, so the chrome button gets
      // a filled brand background it never asked for (#474).
      const close = cssRule(page, ".catalog-detail-close:hover:not(:disabled)") || "";
      if (!/background:var\(--bg\)/.test(close)) {
        throw new Error("the detail close button must keep its quiet hover");
      }
      if (page.includes(".catalog-detail-close:hover {")) {
        throw new Error("a bare .catalog-detail-close:hover loses to the global button hover");
      }
      if (
        !page.includes(
          ".help:hover:not(:disabled), .help:focus-visible { border-color:var(--brand); color:var(--brand); }",
        )
      ) {
        throw new Error("the help button must keep its outline hover");
      }
      if (!page.includes(".menu button:hover:not(:disabled)")) {
        throw new Error("the menu items must not depend on rule order to beat the global hover");
      }
      return "chrome buttons keep their own hover instead of the global filled button";
    },
    mutate(page) {
      return page.replace(
        ".catalog-detail-close:hover:not(:disabled) { background:var(--bg);",
        ".catalog-detail-close:hover { background:var(--bg);",
      );
    },
  },
  {
    id: "detail-links-share-one-colour",
    run(page) {
      const rule = page.includes(
        ".catalog-detail a, .catalog-detail a:visited { color:var(--brand); text-decoration:none; }",
      );
      if (!rule) {
        throw new Error(
          "every detail link (header, pills, README) must share the header's brand blue",
        );
      }
      // A pill link used to be an unstyled anchor: browser default blue with an
      // underline, next to a blue-without-underline header link (#473).
      if (!page.includes(".catalog-detail a:hover { color:var(--brand-strong); text-decoration:underline; }")) {
        throw new Error("a detail link needs a hover state, or it does not look clickable");
      }
      if (!page.includes("catalogDetailFact(meta, '作者'") || !page.includes("catalog-fact")) {
        throw new Error("the facts pills must stay inside the detail");
      }
      return "detail links share one colour and one hover state";
    },
    mutate(page) {
      return page.replace(
        "  .catalog-detail a, .catalog-detail a:visited { color:var(--brand); text-decoration:none; }",
        "  .catalog-detail-links a { color:var(--brand); text-decoration:none; }",
      );
    },
  },
  {
    id: "catalog-cell-opens-detail",
    run(page) {
      const body = functionBody(page, "renderAvailable");
      for (const needle of [
        "'plugin-mark-button'",
        "tile.onclick = function () { openCatalogDetail(row, variant); };",
        "'plugin-name plugin-name-link'",
        "strong.onclick = function () { openCatalogDetail(row, variant); };",
      ]) {
        if (!body.includes(needle)) {
          throw new Error("the catalog icon and name must open the detail: " + needle);
        }
      }
      const tiles = body.split("openCatalogDetail(row, variant)").length - 1;
      if (tiles < 3) {
        throw new Error("the icon, the name and 详情 must all open the same dialog");
      }
      return "the catalog row's icon and name open the detail dialog";
    },
    mutate(page) {
      return page.replace(
        "    tile.onclick = function () { openCatalogDetail(row, variant); };\n",
        "",
      );
    },
  },
  {
    id: "version-cell-opens-detail",
    run(page) {
      for (const render of ["renderInstalled", "renderAvailable"]) {
        const body = functionBody(page, render);
        if (!body.includes("versionButton(")) {
          throw new Error(render + " must put the version behind the detail dialog");
        }
      }
      const button = functionBody(page, "versionButton");
      for (const needle of ["'version-button'", "aria-label", "node.onclick = onclick"]) {
        if (!button.includes(needle)) throw new Error("the version button is not keyboard/AT ready: " + needle);
      }
      const styles = cssRule(page, "td.version .version-button");
      if (!styles || !/border:0/.test(styles) || !/background:transparent/.test(styles)) {
        throw new Error("the version button must read as text until hovered");
      }
      const guard = functionBody(page, "openInstalledDetail");
      for (const needle of ["if (DETAIL_OPENING) return;", "DETAIL_OPENING = true", "DETAIL_OPENING = false"]) {
        if (!guard.includes(needle)) {
          throw new Error("a double click must not stack dialogs: " + needle);
        }
      }
      const installed = functionBody(page, "openInstalledDetailNow");
      for (const needle of ["/manifest'", "catalogEntryFor(", "openCatalogDetail("]) {
        if (!installed.includes(needle)) {
          throw new Error("an installed row must open the detail from its manifest: " + needle);
        }
      }
      const lookup = functionBody(page, "catalogEntryFor");
      for (const needle of ["catalogIndex(CATALOG.items)[id]", "pickVariant("]) {
        if (!lookup.includes(needle)) {
          throw new Error("the catalog lookup must see installed plugins too: " + needle);
        }
      }
      if (lookup.includes("availableRows(")) {
        throw new Error("availableRows hides installed plugins, so it cannot answer for one");
      }
      return "both lists open the detail dialog from the version cell";
    },
    mutate(page) {
      return page.replace(
        "  const entry = catalogIndex(CATALOG.items)[id];",
        "  const entry = availableRows(LAST_PLUGINS || []).filter(function (row) { return row.row.name === id; })[0] || null;",
      );
    },
  },
  {
    id: "installed-detail-reads-the-manifest",
    run(page) {
      const variant = functionBody(page, "installedVariant");
      for (const needle of ["detail_url: null", "link_url: manifest.detailUrl", "manifest.license", "manifest.author", "manifest.size"]) {
        if (!variant.includes(needle)) {
          throw new Error("the installed detail must build its facts from the manifest: " + needle);
        }
      }
      const detail = functionBody(page, "openCatalogDetail");
      if (!detail.includes("catalogDetailLink(links, variant.link_url, '详细说明 ↗')")) {
        throw new Error("a plugin without the store must show detailUrl as a link");
      }
      if (!detail.includes("if (!plugin || update) {")) {
        throw new Error("the action bar must appear only to install or upgrade, not on an up-to-date plugin");
      }
      if (!detail.includes("'升级到 v'")) {
        throw new Error("an outdated plugin needs an upgrade button");
      }
      if (detail.includes("catalog-detail-installed")) {
        throw new Error("the installed facts line belongs to the list, not the dialog");
      }
      for (const needle of ["'打开'", "openConfig(plugin.id)", "plugin.hasUI"]) {
        if (detail.includes(needle)) {
          throw new Error("the dialog must not repeat the row actions: " + needle);
        }
      }
      if (variant.includes("detail_url: manifest.detailUrl")) {
        throw new Error("without the store the README row cannot fetch anything");
      }
      return "installed details come from the manifest, with detailUrl as a plain link";
    },
    mutate(page) {
      return page.replace("  if (!plugin || update) {", "  if (true) {");
    },
  },
  {
    id: "changelog-uses-the-store-core",
    run(page) {
      const attach = functionBody(page, "attachChangelog");
      for (const needle of ["if (!STORE", "container.isConnected", "catalogChangelog({ name: name })"]) {
        if (!attach.includes(needle)) {
          throw new Error("the changelog section must be tied to the store core: " + needle);
        }
      }
      const detail = functionBody(page, "openCatalogDetail");
      if (!detail.includes("if (STORE) attachChangelog(bodyScroll, variant.id || row.name);")) {
        throw new Error("the changelog is not attached only when the store is installed");
      }
      // `attachChangelog` skips a container that is not in the document, so the
      // call has to come after the dialog is mounted (#660). Before #646 the
      // helper awaited a capability probe, which hid the wrong order; once it
      // went synchronous the section silently disappeared.
      const mounted = detail.indexOf("document.body.appendChild(modal);");
      const attached = detail.indexOf("if (STORE) attachChangelog(bodyScroll");
      if (mounted < 0 || attached < 0 || attached < mounted) {
        throw new Error("the changelog attaches before the dialog is in the document");
      }
      const core = functionBody(page, "attachCoreChangelog");
      for (const needle of ["if (!STORE", "container.isConnected", "kind: 'core'"]) {
        if (!core.includes(needle)) {
          throw new Error("svcd's notes must come from the store core: " + needle);
        }
      }
      return "changelog sections attach from the store core, no capability probe";
    },
    mutate(page) {
      // 把附加点挪回挂载点之前：这正是 #660 的坏输入。
      return page
        .replace("  document.body.appendChild(modal);", "  /* mount moved below */")
        .replace(
          "  if (STORE) attachChangelog(bodyScroll, variant.id || row.name);",
          "  if (STORE) attachChangelog(bodyScroll, variant.id || row.name);\n  document.body.appendChild(modal);",
        );
    },
  },
  {
    id: "upgrade-dialog-has-svcd-changelog",
    run(page) {
      const dialog = functionBody(page, "showUpgradeModal");
      for (const needle of ["attachCoreChangelog(changelog)", "if (data.store) {", "dialog.body.appendChild(changelog);"]) {
        if (!dialog.includes(needle)) {
          throw new Error("the check-update dialog must offer svcd's notes: " + needle);
        }
      }
      const attach = functionBody(page, "attachCoreChangelog");
      for (const needle of ["if (!STORE", "container.isConnected", "kind: 'core'"]) {
        if (!attach.includes(needle)) {
          throw new Error("svcd's notes need the store core: " + needle);
        }
      }
      const changelog = functionBody(page, "catalogChangelog");
      for (const needle of ["kind === 'core'", "{ kind: 'core', limit: 20 }", "{ name: name, limit: 20 }"]) {
        if (!changelog.includes(needle)) {
          throw new Error("the changelog must ask for the right document: " + needle);
        }
      }
      return "the check-update dialog offers svcd's notes through the store";
    },
    mutate(page) {
      return page.replace("    attachCoreChangelog(changelog);", "    void 0;");
    },
  },
  {
    id: "catalog-detail-store-layout",
    run(page) {
      const body = functionBody(page, "openCatalogDetail");
      for (const needle of [
        "catalog-detail-head",
        "catalog-detail-icon",
        "catalog-detail-title",
        "text.appendChild(links);",
        "panel.appendChild(head);",
        "catalog-detail-actions",
      ]) {
        if (!body.includes(needle)) throw new Error("the detail lost its store-style head: " + needle);
      }
      const head = cssRule(page, ".catalog-detail-head");
      if (!head || !/border-bottom:1px solid var\(--line-soft\)/.test(head)) {
        throw new Error("the head has no rule under it");
      }
      const fact = cssRule(page, ".catalog-fact");
      if (!fact || !/border-radius:999px/.test(fact)) {
        throw new Error("author/publisher/license are not pills");
      }
      return "the detail mirrors the store layout: icon head, pill facts, fixed actions";
    },
    mutate(page) {
      return page.replace(
        "  if (links.childElementCount) text.appendChild(links);\n  head.appendChild(text);\n  panel.appendChild(head);",
        "  if (links.childElementCount) text.appendChild(links);\n  head.appendChild(text);",
      );
    },
  },
  {
    id: "catalog-detail-single-scroll",
    run(page) {
      const body = functionBody(page, "openCatalogDetail");
      if (!body.includes("'panel catalog-detail'")) {
        throw new Error("the detail panel lost its layout class");
      }
      for (const needle of [
        "bodyScroll.className = 'catalog-detail-body'",
        "bodyScroll.appendChild(meta);",
        "bodyScroll.appendChild(more);",
        "panel.appendChild(bodyScroll);",
      ]) {
        if (!body.includes(needle)) throw new Error("the detail body is not the one scroll region: " + needle);
      }
      const panel = cssRule(page, ".modal .panel.catalog-detail");
      if (!panel || !/display:flex/.test(panel) || !/overflow:hidden/.test(panel)) {
        throw new Error("the panel itself can still scroll");
      }
      const scroll = cssRule(page, ".catalog-detail-body");
      if (!scroll || !/overflow-y:auto/.test(scroll)) {
        throw new Error("the body does not scroll");
      }
      const markdown = cssRule(page, ".catalog-detail-body .catalog-markdown");
      if (!markdown || !/max-height:none/.test(markdown) || !/overflow:visible/.test(markdown)) {
        throw new Error("the README still opens a second scrollbar");
      }
      return "the detail keeps one scroll region between a fixed head and actions";
    },
    mutate(page) {
      return page.replace("  panel.appendChild(bodyScroll);\n", "");
    },
  },
  {
    id: "toolbar-fits-three-digit-counts",
    run(page) {
      const bar = cssRule(page, ".catalog-bar");
      if (!bar) throw new Error("the catalog bar lost its rule");
      if (/flex-wrap:wrap/.test(bar)) {
        throw new Error(
          "the toolbar wraps, so a third digit in the tab counts pushes the search box onto its own line",
        );
      }
      const search = cssRule(page, ".catalog-search");
      if (!search || !/width:100%/.test(search) || /max-width:36vw/.test(search)) {
        throw new Error("the search input keeps a fixed width of its own instead of the box's");
      }
      const box = cssRule(page, ".search-box");
      for (const needle of ["flex:0 1 340px", "min-width:120px"]) {
        if (!box || !box.includes(needle)) throw new Error("the search box cannot shrink: " + needle);
      }
      for (const [selector, what] of [
        [".segmented", "the tab group"],
        [".catalog-upload", "the upload button"],
      ]) {
        const rule = cssRule(page, selector);
        if (!rule || !/flex:none/.test(rule)) {
          throw new Error(what + " can shrink, so its labels wrap instead of the search box");
        }
      }
      const sum = cssRule(page, ".list-sum");
      if (!sum || !/text-overflow:ellipsis/.test(sum)) {
        throw new Error("a long summary pushes the controls instead of ellipsising");
      }
      const phone = lastRule(page, ".catalog-bar");
      if (!phone || !/flex-wrap:wrap/.test(phone)) {
        throw new Error("the phone layout lost its stacked toolbar");
      }
      const controls = cssRule(page, ".catalog-controls");
      if (!controls || !/flex-wrap:nowrap/.test(controls)) {
        throw new Error("the controls wrap before the search box has given up its width");
      }
      const phoneControls = lastRule(page, ".catalog-controls");
      if (!phoneControls || !/flex-wrap:wrap/.test(phoneControls)) {
        throw new Error(
          "the phone toolbar cannot stack: the search box, tabs and upload button run past the card and widen the page",
        );
      }
      return "the toolbar holds one row: the search box shrinks, the summary ellipsises, tabs and buttons keep their width; a phone stacks the controls";
    },
    mutate(page) {
      return page.replace(
        "    .catalog-controls { flex-wrap:wrap; margin-left:0; width:100%; }",
        "    .catalog-controls { margin-left:0; width:100%; }",
      );
    },
  },
  {
    id: "desktop-shell-fills-the-window",
    run(page) {
      const head = page.slice(0, page.indexOf("<style>"));
      if (!/document\.documentElement\.classList\.add\('desktop'\)/.test(head)) {
        throw new Error("the desktop shell is not marked before the first paint");
      }
      if (!/typeof window\.ipc !== 'undefined'/.test(head)) {
        throw new Error("the desktop marker has to come from the shell's ipc handle, not the user agent");
      }
      const wrap = cssRule(page, "html.desktop .wrap");
      if (!wrap || !/max-width:none/.test(wrap) || !/padding:0/.test(wrap)) {
        throw new Error("the desktop page keeps the browser's inset margin");
      }
      const shell = cssRule(page, "html.desktop .app-shell");
      if (!shell || !/border:0/.test(shell) || !/border-radius:0/.test(shell)) {
        throw new Error("the desktop shell draws a rounded card inside the window instead of on its edge");
      }
      return "the desktop window fills its frame: no page margin, no rounded shell border";
    },
    mutate(page) {
      return page.replace(
        "html.desktop .wrap { max-width:none; padding:0; }",
        "html.desktop .wrap { max-width:none; }",
      );
    },
  },
  {
    id: "orchestration-tab-is-gated",
    run(page) {
      if (!/<nav class="topbar" id="topbar" hidden/.test(page)) {
        throw new Error("the 编排 tab is not hidden until the daemon admits it");
      }
      if (!/<button[^>]*id="pageFlows"[^>]*onclick="setPage\('flows'\)"/.test(page)) {
        throw new Error("the 编排 tab does not open the flows page");
      }
      if (/id="pageRuns"/.test(page)) {
        throw new Error("运行 is a top-level page tab instead of a 编排 sub-tab");
      }
      const probe = functionBody(page, "probeOrchestration");
      const features = functionBody(page, "loadHostFeatures");
      if (!features.includes("'/api/v1/version'")) {
        throw new Error("the console never asks the daemon which build features it has");
      }
      if (/\/api\/v1\/flows/.test(features)) {
        throw new Error("the feature probe itself calls the flow API it is meant to gate");
      }
      if (!probe.includes("loadHostFeatures()")) {
        throw new Error("the orchestration tab probes /api/v1/flows without checking the flow feature first");
      }
      if (!/features\.indexOf\('flow'\)\s*===\s*-1/.test(probe)) {
        throw new Error("a build without the flow feature still probes orchestration");
      }
      if (!probe.includes("'/api/v1/flows'")) {
        throw new Error("the tab is shown without asking the daemon whether it has orchestration");
      }
      if (!/status === 404/.test(probe) || !/FLOW_AVAILABLE = false/.test(probe)) {
        throw new Error("a 404 must hide the tab instead of showing an empty page");
      }
      if (!functionBody(page, "setPage").includes("FLOW_AVAILABLE !== true")) {
        throw new Error("the flows page opens even when the daemon has no orchestration");
      }
      // Actually run the two functions against a no-flow daemon: the static
      // checks above would still pass if the feature branch were inverted.
      const world = new Function(
        "let FLOW_AVAILABLE = null;\n" +
          "let HOST_FEATURES;\n" +
          "let FLOW_ROSTER = [];\n" +
          "const calls = [];\n" +
          "function authHeaders() { return {}; }\n" +
          "function renderTopbar() {}\n" +
          "function flowRosterOf() { return []; }\n" +
          "function boundedFetch(url) {\n" +
          "  calls.push(url);\n" +
          "  if (url === '/api/v1/version') {\n" +
          "    return Promise.resolve({ ok: true, json: function () { return Promise.resolve({ features: ['http', 'gui'] }); } });\n" +
          "  }\n" +
          "  return Promise.resolve({ status: 404, ok: false, json: function () { return Promise.resolve([]); } });\n" +
          "}\n" +
          "function probeOrchestration() {" + functionBody(page, "probeOrchestration") + "}\n" +
          "function loadHostFeatures() {" + features + "}\n" +
          "return probeOrchestration().then(function (first) {\n" +
          "  return probeOrchestration().then(function (again) { return { first: first, again: again, calls: calls }; });\n" +
          "});",
      )();
      return world.then(function (result) {
        if (result.calls.join(",") !== "/api/v1/version") {
          throw new Error("a no-flow build requested " + JSON.stringify(result.calls));
        }
        if (result.first !== false || result.again !== false) {
          throw new Error("a no-flow build did not hide orchestration");
        }
        return "a build without the flow feature never requests /api/v1/flows; feature builds fall back to the 404 probe and the tab stays hidden until it answers";
      });
    },
    mutate(page) {
      return page.replace(
        "return boundedFetch('/api/v1/version', { credentials: 'same-origin'",
        "return boundedFetch('/api/v1/flows', { credentials: 'same-origin'",
      );
    },
  },
  {
    id: "page-tab-survives-reload",
    run(page) {
      if (!page.includes("const FLOW_PAGE_HASH = '#flows';")) {
        throw new Error("the 编排 page has no stable #flows address");
      }
      if (!functionBody(page, "setPage").includes("rememberPage(page)")) {
        throw new Error("switching tabs does not write the page into the address bar");
      }
      if (!functionBody(page, "rememberPage").includes("history.replaceState")) {
        throw new Error("tab switches add history entries instead of replacing the current one");
      }
      if (!functionBody(page, "showMain").includes("probeOrchestration().then(applyPageLocation)")) {
        throw new Error("#flows is restored before the daemon admits orchestration");
      }
      if (!/window\.addEventListener\('hashchange', applyPageLocation\)/.test(page)) {
        throw new Error("editing the address bar does not switch pages");
      }
      // 真跑一遍地址栏逻辑：只查字符串会放过「判断取反、功能全坏」的改动。
      const factory = new Function(
        "location",
        "history",
        "FLOW_AVAILABLE",
        "PAGE",
        "setPage",
        "const FLOW_PAGE_HASH = '#flows';\n" +
          "function pageFromLocation() {" + functionBody(page, "pageFromLocation") + "}\n" +
          "function rememberPage(page) {" + functionBody(page, "rememberPage") + "}\n" +
          "function applyPageLocation() {" + functionBody(page, "applyPageLocation") + "}\n" +
          "return { pageFromLocation, rememberPage, applyPageLocation };",
      );
      function world(hash, available, current) {
        const calls = [];
        const location = { hash, pathname: "/", search: "" };
        const history = {
          replaceState(state, title, url) {
            calls.push(url);
            const at = url.indexOf("#");
            location.hash = at < 0 ? "" : url.slice(at);
          },
        };
        const api = factory(location, history, available, current, function (next) {
          calls.push("setPage:" + next);
        });
        return { api, calls, location };
      }
      if (world("", true, "plugins").api.pageFromLocation() !== "plugins") {
        throw new Error("an empty hash is not the plugin page");
      }
      if (world("#flows", true, "plugins").api.pageFromLocation() !== "flows") {
        throw new Error("#flows is not the 编排 page");
      }
      if (world("#elsewhere", true, "plugins").api.pageFromLocation() !== null) {
        throw new Error("another anchor is stolen as a page");
      }
      const write = world("", true, "plugins");
      write.api.rememberPage("flows");
      write.api.rememberPage("flows");
      if (write.calls.join(",") !== "/#flows" || write.location.hash !== "#flows") {
        throw new Error("rememberPage does not write #flows exactly once");
      }
      const pending = world("#flows", null, "plugins");
      pending.api.applyPageLocation();
      if (pending.calls.length > 0 || pending.location.hash !== "#flows") {
        throw new Error("a hashchange before the probe drops the deep link");
      }
      const unavailable = world("#flows", false, "plugins");
      unavailable.api.applyPageLocation();
      if (unavailable.calls.join(",") !== "/" || unavailable.location.hash !== "") {
        throw new Error("a build without orchestration keeps #flows");
      }
      const restore = world("#flows", true, "plugins");
      restore.api.applyPageLocation();
      if (restore.calls.join(",") !== "setPage:flows") {
        throw new Error("#flows does not open the 编排 page once the probe agrees");
      }
      const leave = world("", true, "flows");
      leave.api.applyPageLocation();
      if (leave.calls.join(",") !== "setPage:plugins") {
        throw new Error("clearing the hash does not return to 插件");
      }
      return "#flows is written once on tab switch, restored after the probe, and a pending probe keeps the deep link";
    },
    mutate(page) {
      return page.replace(
        "if (location.hash === hash) return;",
        "if (location.hash !== hash) return;",
      );
    },
  },
  {
    id: "flow-roster-shows-validity-issues-and-triggers",
    run(page) {
      const row = functionBody(page, "flowRow");
      for (const needle of [
        "flow.valid === false",
        "flowIssueList(flow)",
        "flowTriggerCell(flow)",
        "flow.version || '--'",
        "flowAgo(flow.updated_at)",
        "openFlowDocument(flow.id)",
        "openRunDialog(flow.id)",
        "deleteFlow(flow)",
      ]) {
        if (!row.includes(needle)) throw new Error("the v4 roster row lost " + needle);
      }
      const issues = functionBody(page, "flowIssueList");
      for (const needle of ["issue.detail", "issue.path", "issues.slice(0, 3)"]) {
        if (!issues.includes(needle)) throw new Error("an invalid definition lost its issue summary: " + needle);
      }
      const triggers = functionBody(page, "flowTriggerCell");
      for (const needle of ["flowEl('div', 'flow-triggers')", "triggers.forEach(", "triggerChip(trigger)"]) {
        if (!triggers.includes(needle)) throw new Error("the trigger column lost " + needle);
      }
      const chip = functionBody(page, "triggerChip");
      for (const needle of ["trigger.kind", "trigger.cron", "trigger.tz"]) {
        if (!chip.includes(needle)) throw new Error("a trigger chip lost " + needle);
      }
      if (page.includes("无自动触发器")) {
        throw new Error("a flow without triggers still writes an empty placeholder");
      }
      return "the roster shows id/version/validity, the issue summary, triggers and the updated time";
    },
    mutate(page) {
      return page.replace("nameCell.appendChild(flowIssueList(flow));", "");
    },
  },
  {
    id: "flow-open-and-create-go-through-the-v4-editor",
    run(page) {
      const open = functionBody(page, "openFlowDocument");
      for (const needle of ["/definition", "record.definition", "openV4Editor(definition, options)"]) {
        if (!open.includes(needle)) {
          throw new Error("opening a flow no longer loads its definition into the v4 editor: " + needle);
        }
      }
      const create = functionBody(page, "openFlowCompose");
      for (const needle of ["closeFlowAdd()", "openV4Editor(emptyFlowDoc('', '0.1.0'), {})"]) {
        if (!create.includes(needle)) {
          throw new Error("creating a flow no longer opens the v4 editor with a flow/2.0 document: " + needle);
        }
      }
      if (create.includes("openDialog(")) {
        throw new Error("新建 flow still asks for id/version before opening the editor");
      }
      const empty = functionBody(page, "emptyFlowDoc");
      if (!empty.includes("nodes: [{ id: 'start', kind: 'value', out: {} }]")) {
        throw new Error("a brand-new flow opens on an empty graph, which is an immediate validation error");
      }
      if (!empty.includes("positions: { start: { x: 160, y: 160 } }")) {
        throw new Error("the new flow's starter node has no canvas position");
      }
      const entry = functionBody(page, "openV4Editor");
      // 编辑器全局入口必须带参数转交；页面只走这一个入口，不再有
      // `FlowV4Editor.open` 的兜底分支。
      for (const needle of ["window.openFlowV4Editor(input, options)"]) {
        if (!entry.includes(needle)) {
          throw new Error("the page no longer reaches global.openFlowV4Editor: " + needle);
        }
      }
      if (entry.includes("FlowV4Editor.open(")) {
        throw new Error("the page still carries the wrapper-bug fallback");
      }
      const upload = functionBody(page, "uploadFlowFile");
      for (const needle of ["JSON.parse(", "importFlowDefinition(definition)"]) {
        if (!upload.includes(needle)) throw new Error("importing a JSON definition lost " + needle);
      }
      if (upload.includes("openV4Editor(definition, {})")) {
        throw new Error("importing still opens the editor before validation");
      }
      const imported = functionBody(page, "importFlowDefinition");
      for (const needle of ["'/api/v1/flows/validate'", "saveImportedFlow(definition)", "openImportedEditor(definition)"]) {
        if (!imported.includes(needle)) throw new Error("the import path lost " + needle);
      }
      const saveImported = functionBody(page, "saveImportedFlow");
      for (const needle of ["confirmAction(", "putImportedFlow(definition, null)", "putImportedFlow(definition, row.revision || null)"]) {
        if (!saveImported.includes(needle)) throw new Error("the import save lost " + needle);
      }
      const putImported = functionBody(page, "putImportedFlow");
      for (const needle of ["saveFlowDefinition(definition, revision)", "refreshFlows()"]) {
        if (!putImported.includes(needle)) throw new Error("the import write lost " + needle);
      }
      if (putImported.includes("openV4Editor(")) {
        throw new Error("the valid import path still opens the editor");
      }
      if (page.includes("openFlowEditor(flow.id)")) {
        throw new Error("the page still opens the v1 node editor");
      }
      return "new/open go through the v4 editor; a valid JSON import validates and saves directly";
    },
    mutate(page) {
      return page.replace(
        "nodes: [{ id: 'start', kind: 'value', out: {} }]",
        "nodes: []",
      );
    },
  },
  {
    id: "flow-import-valid-path-never-opens-the-editor",
    run(page) {
      const put = functionBody(page, "putImportedFlow");
      for (const needle of ["saveFlowDefinition(definition, revision)", "refreshFlows()"]) {
        if (!put.includes(needle)) throw new Error("the valid import path lost " + needle);
      }
      if (put.includes("openImportedEditor(") || put.includes("openV4Editor(")) {
        throw new Error("the valid import path can fall back to the editor");
      }
      return "a validated import writes through saveFlowDefinition and refreshes the list";
    },
    mutate(page) {
      return page.replace("saveFlowDefinition(definition, revision)", "openImportedEditor(definition)");
    },
  },
  {
    id: "flow-editor-saves-through-the-control-plane",
    run(page) {
      // 编辑器保存走 PUT /definition（带 If-Match），打开时把 revision 交给编辑器。
      // 试运行已移除（#892）：没有 run transport、停止按钮与运行页签。
      const open = functionBody(page, "openFlowDocument");
      for (const needle of ["record.revision", "openV4Editor(definition, options)"]) {
        if (!open.includes(needle)) {
          throw new Error("opening a flow no longer hands the revision to the editor: " + needle);
        }
      }
      const save = functionBody(page, "saveFlowDefinition");
      for (const needle of ["'/definition'", "'If-Match'", "'PUT'"]) {
        if (!save.includes(needle)) throw new Error("the editor save lost " + needle);
      }
      for (const gone of ["createFlowRunTransport", "FLOW_EDITOR_TRANSPORT", "FlowV4EditorRun", "fv4Run"]) {
        if (page.includes(gone)) throw new Error("the editor still carries the removed trial run: " + gone);
      }
    },
    mutate(page) {
      return page.replace("'If-Match'", "'If-None-Match'");
    },
  },
  {
    id: "map-key-commit-reads-its-own-row",
    run(page) {
      // #880：提交改名必须从被点的那一行取输入框。全局 querySelector 会先命中
      // 背后属性表单里的同名框（`#fv4Inspector` 在 `#fv4MapDialog` 之前），
      // 提交的旧名字会让「点 ✓」看起来没反应。
      const commit = functionBody(page, "commitKeyEdit");
      if (!commit.includes("keyEditInputNear(")) {
        throw new Error("提交改名没有按行取输入框");
      }
      if (commit.includes("document.querySelector('input[data-role=\"map-key-edit\"]')")) {
        throw new Error("提交改名又在全局查输入框");
      }
      const near = functionBody(page, "keyEditInputNear");
      for (const needle of ["closest('.fv4-map-key-edit')", 'data-role="map-key-edit"']) {
        if (!near.includes(needle)) throw new Error("按行取输入框缺了 " + needle);
      }
      const bind = functionBody(page, "bind");
      if (!bind.includes("commitKeyEdit(target)")) {
        throw new Error("点 ✓ 没有把被点的按钮传进去");
      }
      if (!bind.includes("commitKeyEdit(event.target)")) {
        throw new Error("回车提交没有把输入框传进去");
      }
    },
    mutate(page) {
      return page.replace("commitKeyEdit(target);", "commitKeyEdit();");
    },
  },
  {
    id: "mapping-fields-rename-in-place-and-delete-on-purpose",
    run(page) {
      // #879：弹框里点字段名可改名、删除只走删除按钮，断线只清引用不删字段。
      const bind = functionBody(page, "bind");
      for (const needle of [
        'data-role="map-key-edit"',
        "commitKeyEdit(target)",
        "state().editMapKey(",
        "state().cancelKeyEdit()",
      ]) {
        if (!bind.includes(needle)) throw new Error("字段改名没有接线: " + needle);
      }
      const controls = functionBody(page, "mapKeyEditControls");
      for (const needle of ['data-role="map-key-edit"', 'data-action="map-key-commit"', 'data-action="map-key-cancel"']) {
        if (!controls.includes(needle)) throw new Error("改名行缺了 " + needle);
      }
      const target = functionBody(page, "mapTargetRow");
      if (!target.includes('data-action="map-remove"')) throw new Error("弹框字段行没有删除按钮");
      // 断线只清引用：原型方法不是 function 声明，直接查整页那一行。
      if (!page.includes("this.doc.setNodePath(dialog.node, [dialog.section, key], '');")) {
        throw new Error("断开连线还在删字段");
      }
      return "字段可改名（含 out 指针搬移）、可单独删除，断线只清引用";
    },
    mutate(page) {
      return page.replace(
        "this.doc.setNodePath(dialog.node, [dialog.section, key], '');",
        "this.doc.setNodePath(dialog.node, [dialog.section, key], undefined);",
      );
    },
  },
  {
    id: "map-rename-row-is-one-line-with-small-buttons",
    run(page) {
      // #890：弹框改名行原地一行：字段图标 + 名字输入框 + ✓/✕；两个图标跟
      // 字段行的 × 一样是 20px 小按钮，旧的「输入框整行 + 第二行按钮」撑高。
      const controls = functionBody(page, "mapKeyEditControls");
      for (const needle of [
        "mapIcon('field')",
        'data-role="map-key-edit"',
        'data-action="map-key-commit"',
        'data-action="map-key-cancel"',
        "fv4-map-btn ok",
        "fv4-map-btn danger",
      ]) {
        if (!controls.includes(needle)) throw new Error("改名行缺了 " + needle);
      }
      const row = cssRule(page, ".fv4-map-item.fv4-map-key-edit");
      if (!row || !/grid-template-columns:20px minmax\(0,1fr\) 20px 20px/.test(row)) {
        throw new Error("改名行不是一行四列");
      }
      // #895：取消图标用未编辑行那个 ×，不用大号 ✕。
      if (controls.includes("✕")) throw new Error("取消按钮用了大号 ✕");
      if (!controls.includes('data-action="map-key-cancel" title="取消" aria-label="取消">×</button>')) {
        throw new Error("取消按钮没有与字段行的 × 统一");
      }
      const inputRule = cssRule(page, ".fv4-map-item.fv4-map-key-edit .fv4-map-key-input");
      if (inputRule && /grid-column:1 \/ -1/.test(inputRule)) {
        throw new Error("改名行的输入框还占整行");
      }
      if (!inputRule || !/border:1px solid/.test(inputRule)) {
        throw new Error("改名行的输入框没换成弹框的浅边框");
      }
      const btn = cssRule(page, ".fv4-map-btn");
      if (!btn || !/width:20px/.test(btn) || !/height:20px/.test(btn)) {
        throw new Error("小图标不是 20px");
      }
      if (cssRule(page, ".fv4-map-remove")) throw new Error("旧的 .fv4-map-remove 还留着");
      const target = functionBody(page, "mapTargetRow");
      if (!target.includes("fv4-map-btn danger")) throw new Error("字段行的 × 没换到同一套按钮");
    },
    mutate(page) {
      return page.replace(
        "grid-template-columns:20px minmax(0,1fr) 20px 20px;",
        "grid-template-columns:minmax(0,1fr) 26px 26px;",
      );
    },
  },
  {
    id: "map-draft-row-uses-the-rename-styles",
    run(page) {
      // #893：新增字段的草稿行与改名行同一套：一行、字段图标、20px ✓/✕；来源
      // 只在输入框的 title 里，不再独占第二行。
      const draft = functionBody(page, "mapDraftRow");
      for (const needle of [
        "fv4-map-item-target",
        "fv4-map-key-edit",
        "mapIcon('field')",
        'data-role="map-draft"',
        "fv4-map-btn ok",
        "fv4-map-btn danger",
        "draft.pointer ? '引用 '",
        "默认引用 /input",
      ]) {
        if (!draft.includes(needle)) throw new Error("草稿行没有复用改名行: " + needle);
      }
      const row = cssRule(page, ".fv4-map-item.fv4-map-key-edit");
      if (!row || !/grid-template-columns:20px minmax\(0,1fr\) 20px 20px/.test(row)) {
        throw new Error("草稿行没有复用改名行的一行网格");
      }
      // #895：草稿行的取消也用未编辑行那个 ×。
      if (draft.includes("✕")) throw new Error("草稿行的取消按钮用了大号 ✕");
      if (!draft.includes('data-action="map-field-cancel" title="取消" aria-label="取消">×</button>')) {
        throw new Error("草稿行的取消按钮没有与字段行的 × 统一");
      }
      if (cssRule(page, ".fv4-map-draft-src")) throw new Error("来源提示还占第二行");
    },
    mutate(page) {
      // 同时注入坏输入：草稿行不再复用改名行 + 网格退回旧的 26px 两行。
      return page
        .replace(
          "grid-template-columns:20px minmax(0,1fr) 20px 20px;",
          "grid-template-columns:minmax(0,1fr) 26px 26px;",
        )
        .replace("draft.pointer ? '引用 '", "draft.pointer || '引用 '");
    },
  },
  {
    id: "map-edit-row-keeps-its-wire",
    run(page) {
      // #896：编辑态的行保住 data-wire/data-key，连线按「带 data-wire 的行」取目标；
      // 否则点进去改名时这条线就消失，提交后才回来。
      const target = functionBody(page, "mapTargetRow");
      if (!target.includes('fv4-map-item-target fv4-map-key-edit" data-key="')) {
        throw new Error("编辑行没带 data-key");
      }
      if (!/wire \? ' data-wire="/.test(target)) {
        throw new Error("编辑行没带 data-wire");
      }
      const wires = functionBody(page, "drawMapWires");
      if (!wires.includes("querySelectorAll('[data-wire]')")) {
        throw new Error("连线没有按 data-wire 的行绘制");
      }
      if (wires.includes(`querySelectorAll('[data-action="map-target"]')`)) {
        throw new Error("连线还在只认未编辑行");
      }
    },
    mutate(page) {
      return page.replace(
        "querySelectorAll('[data-wire]')",
        `querySelectorAll('[data-action="map-target"]')`,
      );
    },
  },
  {
    id: "map-wires-stay-out-of-the-scrollbars",
    run(page) {
      // 连线画在两列外缘之间：行的右边缘被列的滚动条压住，从行边缘出发的线
      // 会被滚动条盖掉；连线层也必须画在列（含滚动条）之上。
      const wires = cssRule(page, ".fv4-map-wires");
      const side = cssRule(page, ".fv4-map-side");
      const z = (rule) => {
        const match = /z-index:\s*(\d+)/.exec(rule || "");
        return match ? Number(match[1]) : 0;
      };
      if (!wires || !side || z(wires) <= z(side)) {
        throw new Error("the mapping wires paint under the column scrollbars");
      }
      const body = functionBody(page, "drawMapWires");
      for (const needle of ["leftBox.right", "rightBox.left"]) {
        if (!body.includes(needle)) {
          throw new Error("the wire endpoints still sit on the row edge: missing " + needle);
        }
      }
    },
    mutate(page) {
      return page.replace(
        ".fv4-map-wires { position:absolute; inset:0; width:100%; height:100%; pointer-events:none; z-index:3; }",
        ".fv4-map-wires { position:absolute; inset:0; width:100%; height:100%; pointer-events:none; z-index:0; }",
      );
    },
  },
  {
    id: "map-columns-scrollbars-are-quiet",
    run(page) {
      // 默认滚动条又宽又深，会压住连线、抢走视线：映射弹框两列收成细滚动条，
      // 轨道透明、滑块半透明（WebKit 与 Firefox 两套属性都写）。
      const side = cssRule(page, ".fv4-map-side");
      if (!side || !/scrollbar-width:\s*thin/.test(side)) {
        throw new Error("the map columns still use the wide default scrollbar");
      }
      if (!/scrollbar-color:rgba\(16,24,40,\.22\)\s+transparent/.test(side)) {
        throw new Error("the map column scrollbar is not translucent");
      }
      const thumb = cssRule(page, ".fv4-map-side::-webkit-scrollbar-thumb");
      if (!thumb || !/background:rgba\(16,24,40,\.16\)/.test(thumb)) {
        throw new Error("the webkit scrollbar thumb lost its translucent colour");
      }
    },
    mutate(page) {
      return page.replace(
        "scrollbar-width:thin; scrollbar-color:rgba(16,24,40,.22) transparent;",
        "",
      );
    },
  },
  {
    id: "form-mapping-row-is-a-text-box",
    run(page) {
      // #889：属性表单的字段名是常驻文本框（回车/失焦走 renameMapKey），旧的
      // 「点字段名进编辑行」只留给映射弹框；类型下拉文案收窄后仍是中文短标签。
      const formRow = functionBody(page, "mappingRows");
      for (const needle of [
        'data-action="map-key-name"',
        'data-role="map-key-name"',
        "fv4-map-key-input",
        "MAPPING_MODE_LABELS",
      ]) {
        if (!formRow.includes(needle)) throw new Error("表单字段名不是常驻文本框: " + needle);
      }
      if (formRow.includes('data-action="map-key-edit"')) throw new Error("表单还留着点开改名的按钮");
      const bind = functionBody(page, "bind");
      for (const needle of ["commitMapKeyName(target)", 'data-role="map-key-name"']) {
        if (!bind.includes(needle)) throw new Error("表单改名没有接线: " + needle);
      }
      const commit = functionBody(page, "commitMapKeyName");
      if (!commit.includes("state().renameMapKey(")) throw new Error("提交没有走 renameMapKey");
      if (!commit.includes("refresh()")) throw new Error("改名后没有重绘，被拒时输入框还原不了");
    },
    mutate(page) {
      return page.replace('data-action="map-key-name"', 'data-action="map-key-edit"');
    },
  },
  {
    id: "map-dialog-rows-do-not-restyle-the-form-rows",
    run(page) {
      // #878：弹框行与属性表单的字段行各用一套类名；表单行第二行放模式/值/
      // 按钮，字段名整行不换行，弹框里的新增字段输入跟按钮同高。
      const dialogRows = functionBody(page, "mapSourceRow") + functionBody(page, "mapTargetRow");
      for (const needle of ["fv4-map-item fv4-map-item-source", "fv4-map-item fv4-map-item-target"]) {
        if (!dialogRows.includes(needle)) throw new Error("弹框行没有自己的类名: " + needle);
      }
      const key = cssRule(page, ".fv4-map-key");
      if (!key || /grid-column:1 \/ -1/.test(key)) {
        throw new Error("整段表达式标签还占整行");
      }
      if (!/white-space:nowrap/.test(key)) throw new Error("字段名还会换行");
      // #889：属性表单的字段行是一行五列（名字/类型/值/按钮/删除），类型框收窄。
      const row = cssRule(page, ".fv4-map-row");
      if (!row || !/grid-template-columns:minmax\(66px,0\.9fr\) 74px/.test(row)) {
        throw new Error("字段行不是一行五列");
      }
      const mode = cssRule(page, ".fv4-map-mode");
      if (!mode || !/font-size:11px/.test(mode)) throw new Error("类型下拉没有收窄");
      if (!cssRule(page, ".fv4-map-item")) throw new Error("弹框行样式丢了");
    },
    mutate(page) {
      return page.replace(
        "grid-template-columns:minmax(66px,0.9fr) 74px minmax(0,1.6fr) 26px 26px;",
        "grid-template-columns:92px minmax(0,1fr) 26px 26px;",
      );
    },
  },
  {
    id: "map-dialog-drags-a-source-onto-a-field",
    run(page) {
      // #877：参数映射弹框的左列字段可以直接拖到右列字段接线：拖放复用目录里
      // 「可引用字段 → 字段行」的同一条路径（data-map-target + data-node/…）。
      const bind = functionBody(page, "bind");
      for (const needle of [
        '[data-action="map-source"]',
        "JSON.stringify({ pointer: source.getAttribute('data-pointer') })",
        "payload.pointer",
        "state().setMappingField(",
        "commitMapDraft()",
      ]) {
        if (!bind.includes(needle)) throw new Error("映射弹框的拖放/新增接线缺了 " + needle);
      }
      const target = functionBody(page, "mapTargetRow");
      for (const needle of ['data-map-target="1"', 'data-node="', 'data-section="', 'data-key="']) {
        if (!target.includes(needle)) throw new Error("映射弹框的目标行缺了 " + needle);
      }
      const source = functionBody(page, "mapSourceRow");
      for (const needle of ['data-action="map-source"', 'data-action="map-field-from"', "mapIcon(kind)", 'draggable="true"']) {
        if (!source.includes(needle)) throw new Error("映射弹框的来源行缺了 " + needle);
      }
      const icon = functionBody(page, "mapIcon");
      for (const needle of ["fv4-map-icon", "data-kind=", 'title="']) {
        if (!icon.includes(needle)) throw new Error("来源图标缺了 tip 或类型: " + needle);
      }
      const draft = functionBody(page, "mapDraftRow");
      for (const needle of ['data-role="map-draft"', 'data-action="map-field-add"', 'data-action="map-field-commit"']) {
        if (!draft.includes(needle)) throw new Error("映射弹框的新增字段行缺了 " + needle);
      }
      const dialog = functionBody(page, "mapDialogHtml");
      for (const needle of ['data-role="map-columns"', 'data-side="left"', "mapDraftRow(state)"]) {
        if (!dialog.includes(needle)) throw new Error("映射弹框缺了 " + needle);
      }
      // 来源不再用表头分区（#877）。
      if (dialog.includes("上游参数") || dialog.includes(">全局变量<")) {
        throw new Error("映射弹框还在用表头区分来源");
      }
      const commit = functionBody(page, "commitMapDraft");
      for (const needle of ['data-role="map-draft"', "state().commitMapField("]) {
        if (!commit.includes(needle)) throw new Error("新增字段草稿没有接线: " + needle);
      }
      return "映射弹框左列可拖到右列接线，右列可新增字段，来源靠图标区分";
    },
    mutate(page) {
      return page.replace(
        "JSON.stringify({ pointer: source.getAttribute('data-pointer') })",
        "JSON.stringify({})",
      );
    },
  },
  {
    id: "map-dialog-row-keys-do-not-hijack-nested-actions",
    run(page) {
      // #886：map 行的 Enter/Space 只在事件目标就是行本身时转 click；行里
      // 嵌套的「＋」「×」按钮与 input/select/textarea 有自己的键盘语义，
      // 不能被整行点击吃掉。
      const bind = functionBody(page, "bind");
      if (!bind.includes("mapRow === event.target")) {
        throw new Error("map 行仍会劫持嵌套控件的 Enter/Space");
      }
      if (!bind.includes("if (mapRow && mapRow === event.target")) {
        throw new Error("map 行的键盘守卫没有接在 Enter/Space 上");
      }
      return "map 行的 Enter/Space 只对行本身生效";
    },
    mutate(page) {
      return page.replace("mapRow === event.target", "true");
    },
  },
  {
    id: "run-detail-is-the-only-sse-parser",
    run(page) {
      // 运行详情是唯一的 SSE 读者：再写一份 TextDecoder 就是两套续传/事件语义。
      // 编辑器试运行已移除（#892），不允许 transport 把第二份读取器带回来。
      const decoders = page.match(/new TextDecoder\(/g) || [];
      if (decoders.length !== 1) {
        throw new Error("the SSE parser must have exactly one implementation, found " + decoders.length);
      }
      const handlers = page.match(/function handleRunFrame\(/g) || [];
      if (handlers.length !== 1) {
        throw new Error("handleRunFrame must stay the only frame parser, found " + handlers.length);
      }
      const open = functionBody(page, "openRunStream");
      for (const needle of ["'/events'", "new AbortController()", "pumpRunStream(state, response.body.getReader())"]) {
        if (!open.includes(needle)) throw new Error("the run event stream lost " + needle);
      }
      if (page.includes("createFlowRunTransport") || page.includes("state.onEvent(event, parsed)")) {
        throw new Error("the removed editor run transport came back into the shared SSE reader");
      }
      return "运行详情用 handleRunFrame/openRunStream 这一份 SSE 解析，没有第二份 TextDecoder";
    },
    mutate(page) {
      return page.replace(
        "function handleRunFrame(",
        "function handleRunFrameDuplicate(state, frame) { new TextDecoder(); }\nfunction handleRunFrame(",
      );
    },
  },
  {
    id: "flow-trigger-has-a-manual-run-entry",
    run(page) {
      // D3：trigger 按 v4 语义保留，chip 只是展示，旁边必须有「立即触发」。
      const cell = functionBody(page, "flowTriggerCell");
      for (const needle of ["flowEl('div', 'flow-trigger')", "triggerActionButton(flow, trigger)"]) {
        if (!cell.includes(needle)) throw new Error("the trigger chip has no manual run entry: " + needle);
      }
      const action = functionBody(page, "triggerActionButton");
      for (const needle of ["'flow-trigger-run'", "'立即触发'", "triggerFlowNow(flow, trigger"]) {
        if (!action.includes(needle)) throw new Error("the 立即触发 button lost " + needle);
      }
      const trigger = functionBody(page, "triggerFlowNow");
      for (const needle of [
        "flowPost('/api/v1/runs', body)",
        "trigger: { id: trigger.id, kind: trigger.kind }",
        "gatherBindings(definition, result[1])",
        "refreshRuns()",
        "toast(",
      ]) {
        if (!trigger.includes(needle)) throw new Error("立即触发 does not go through the control plane: " + needle);
      }
      return "每个触发器 chip 旁有「立即触发」：POST /runs 带 trigger.id/kind，成功后刷新运行列表";
    },
    mutate(page) {
      return page.replace(
        "trigger: { id: trigger.id, kind: trigger.kind }",
        "trigger: { id: trigger.id }",
      );
    },
  },
  {
    id: "flow-bindings-are-derived-from-the-definition",
    run(page) {
      // 「立即触发」没有表单可选 provider：唯一 provider 预填、多个拒绝、
      // 没有 uses 传 {}。这里真跑一遍 docBindings，而不是只查字符串。
      const factory = new Function(
        "usesList",
        "targetMatchesUses",
        "function docBindings(doc, targets) {" + functionBody(page, "docBindings") + "}\nreturn docBindings;",
      );
      const rows = [
        { service: "svc", capability: "cap", major: 1 },
        { service: "other", capability: "cap", major: 1 },
      ];
      const matches = function (row, key) {
        const major = row.major === undefined || row.major === null ? 1 : row.major;
        return String(row.capability) + "@" + major === key ||
          String(row.service) + "." + String(row.capability) + "@" + major === key;
      };
      const bind = function (uses) {
        return factory(function () { return uses; }, matches);
      };
      if (JSON.stringify(bind([])({}, rows)) !== "{}") {
        throw new Error("a flow without external calls must send bindings {}");
      }
      const single = bind(["svc.cap@1"])({}, [rows[0]]);
      if (JSON.stringify(single) !== '{"svc.cap@1":{"provider":"svc"}}') {
        throw new Error("a single provider is not prefilled into bindings");
      }
      let multiple = "";
      try {
        bind(["cap@1"])({}, rows);
      } catch (error) {
        multiple = error.message;
      }
      if (!multiple.includes("先手动执行一次选 provider")) {
        throw new Error("multiple providers are not refused with a manual-run hint");
      }
      let missing = "";
      try {
        bind(["svc.cap@1"])({}, null);
      } catch (error) {
        missing = error.message;
      }
      if (!missing.includes("先手动执行一次选 provider")) {
        throw new Error("a missing capability catalog is not refused with a manual-run hint");
      }
      const gather = functionBody(page, "gatherBindings");
      if (!gather.includes("arguments.length > 1") || !gather.includes("docBindings(")) {
        throw new Error("gatherBindings(doc, targets) does not route to the definition-derived bindings");
      }
      if (!functionBody(page, "triggerFlowNow").includes("gatherBindings(definition, result[1])")) {
        throw new Error("立即触发 does not derive bindings from the definition");
      }
      return "bindings 从 uses 推导：唯一 provider 预填、多/null 拒绝并提示先手动执行一次，无外部调用传 {}";
    },
    mutate(page) {
      return page.replace(
        "  if (!uses.length) return {};",
        "  if (!uses.length) return { missing: true };",
      );
    },
  },
  {
    id: "flow-start-dialog-closes-before-opening-detail",
    run(page) {
      // 起 run 的成功路径必须先把起 run 对话框关掉，再打开运行详情。
      const submit = functionBody(page, "submitRun");
      const close = submit.indexOf("ui.dialog.close()");
      const detail = submit.indexOf("openRunDetail(runId)");
      if (close < 0 || detail < 0) {
        throw new Error("a successful 起 run no longer opens the run detail");
      }
      if (close > detail) {
        throw new Error("the start dialog is closed after the run detail opens");
      }
      return "起 run 成功后先关起 run 对话框，再打开运行详情";
    },
    mutate(page) {
      return page.replace(
        "    ui.dialog.close();\n    if (runId) openRunDetail(runId);",
        "    if (runId) openRunDetail(runId);\n    ui.dialog.close();",
      );
    },
  },
  {
    id: "one-console-channel-updates-the-lists",
    run(page) {
      for (const needle of [
        "new WebSocket(",
        "'/api/v1/ws'",
        "type === 'snapshot'",
        "applyConsoleSnapshot",
        "startEventFallback",
        "FLOW_EVENTS_LIVE",
      ]) {
        if (!page.includes(needle)) {
          throw new Error("the console lost a realtime channel: " + needle);
        }
      }
      // 运行详情走 run 级 SSE：EventSource 断线重连不会带 Last-Event-ID，
      // 所以页面必须自己用 fetch 读流并带上续传点。
      for (const needle of [
        "/api/v1/runs/' + encodeURIComponent(state.id) + '/events'",
        "Last-Event-ID",
        "getReader()",
        "TextDecoder",
      ]) {
        if (!page.includes(needle)) {
          throw new Error("the run event stream lost its resume point: " + needle);
        }
      }
      if (/\/api\/v1\/events/.test(page)) {
        throw new Error("the console still carries the global SSE fallback channel");
      }
      if (/FLOW_TIMER|FLOW_POLL_MS|pollFlows/.test(page)) {
        throw new Error("the flows page still has its 2s polling loop");
      }
      const flows = functionBody(page, "applyFlowsSnapshot");
      for (const needle of ["FLOW_ROSTER", "FLOW_RUNS", "renderFlows"]) {
        if (!flows.includes(needle)) {
          throw new Error("the flows snapshot does not update " + needle);
        }
      }
      const plugins = functionBody(page, "applyServicesSnapshot");
      for (const needle of ["LAST_PLUGINS", "render()"]) {
        if (!plugins.includes(needle)) {
          throw new Error("the services snapshot does not update " + needle);
        }
      }
      const detail = functionBody(page, "refreshRunDialog");
      if (!detail.includes("isTerminalStatus(run.status)") || !detail.includes("stopRunStream()")) {
        throw new Error("the run detail keeps its stream open after the run reached a terminal state");
      }
      return "one WebSocket drives the plugin list; a run's SSE carries its own Last-Event-ID";
    },
    mutate(page) {
      return page.replace("new WebSocket(", "null");
    },
  },
  {
    id: "run-detail-syncs-the-list-status",
    run(page) {
      // 详情里看到的是权威投影；列表不能停在打开前的快照。
      const detail = functionBody(page, "openRunDetail");
      const closeAt = detail.indexOf("onClose: function () {");
      const refreshAt = detail.indexOf("refreshRuns()");
      if (closeAt < 0 || refreshAt < closeAt) {
        throw new Error("onClose must refresh the roster, not just the opener");
      }
      const frame = functionBody(page, "handleRunFrame");
      if (!frame.includes("mergeRunIntoList(parsed)")) {
        throw new Error("a run snapshot does not reach the roster row");
      }
      const dialog = functionBody(page, "refreshRunDialog");
      if (!dialog.includes("mergeRunIntoList(run)")) {
        throw new Error("the refreshed run projection does not reach the roster row");
      }
      if (!dialog.includes("renderFlows()") || !frame.includes("renderFlows()")) {
        throw new Error("a terminal run does not repaint the roster");
      }
      const merge = functionBody(page, "mergeRunIntoList");
      for (const needle of ["FLOW_RUNS", "run.run_id", "row.run_id"]) {
        if (!merge.includes(needle)) throw new Error("mergeRunIntoList lost " + needle);
      }
      return "run 详情到终态/关闭时同步列表的「最新状态」";
    },
    mutate(page) {
      return page.replace(
        "      refreshRuns();\n    }\n  });\n  const close = button('关闭'",
        "    }\n  });\n  const close = button('关闭'",
      );
    },
  },
  {
    id: "run-output-preview-is-clamped-to-five-lines",
    run(page) {
      // 输出只露 5 行，溢出才补「查看完整输出」；blob 的完整读取按钮保留。
      // 输出级联收在 appendOutputBlocks 里（#863）。
      const nodes = functionBody(page, "appendOutputBlocks");
      for (const needle of [
        "clampedPreview(source.preview",
        "source.truncated",
      ]) {
        if (!nodes.includes(needle)) throw new Error("a node output is not clamped: " + needle);
      }
      const result = functionBody(page, "runResult");
      if (!result.includes("appendOutputBlocks(section, run, run")) {
        throw new Error("the run output is not clamped");
      }
      const detail = functionBody(page, "renderRunDetail");
      if (!detail.includes("mountOutputClamps(body)")) {
        throw new Error("the detail never mounts the clamp buttons");
      }
      const mount = functionBody(page, "mountOutputClamps");
      for (const needle of ["pre[data-clamped]", "noClampButton", "scrollHeight", "clampButton", "clampTitle"]) {
        if (!mount.includes(needle)) throw new Error("mountOutputClamps lost " + needle);
      }
      // blob 分支自己挂「查看完整输出」，预览上不再重复一个按钮（#840）。
      if (!nodes.includes("noButton: true")) {
        throw new Error("the node output clamp lost noButton");
      }
      const css = cssRule(page, ".preview.clamped");
      if (!css || !/box-sizing:\s*content-box/.test(css) || !/max-height:\s*7\.5em/.test(css)) {
        throw new Error("the clamped preview is not exactly five lines");
      }
      return "输出只露 5 行，溢出补「查看完整输出」弹框，blob 的完整读取按钮保留";
    },
    mutate(page) {
      return page.replace("  mountOutputClamps(body);\n", "");
    },
  },
  {
    id: "large-previews-are-truncated-before-render",
    run(page) {
      // 后端只给 500 字符预览 + truncated 标记；前端按需走 content 接口（#840）。
      // 输出级联收在 appendOutputBlocks 里（#863），页面与 run 输出共用它。
      const output = functionBody(page, "appendOutputBlocks");
      for (const needle of ["source.preview", "source.truncated", "fullNodeContentButton(run, nodeId)"]) {
        if (!output.includes(needle)) throw new Error("appendOutputBlocks lost " + needle);
      }
      const result = functionBody(page, "runResult");
      // run.preview / run.truncated 在共享级联里读（source.*），这里只查接线。
      for (const needle of ["appendOutputBlocks(section, run, run"]) {
        if (!result.includes(needle)) throw new Error("runResult lost " + needle);
      }
      const open = functionBody(page, "openFullNodeContent");
      for (const needle of ["'/content'", "'?node='", "openContentValue(", "openFullOutput("]) {
        if (!open.includes(needle)) throw new Error("openFullNodeContent lost " + needle);
      }
      const media = functionBody(page, "mediaKindOf");
      for (const needle of ["data:image", "data:video", "url", "src"]) {
        if (!media.includes(needle)) throw new Error("mediaKindOf lost " + needle);
      }
      const frame = functionBody(page, "handleRunFrame");
      if (!frame.includes("}, 350);")) throw new Error("SSE 刷新没有合并到 350ms");
      const detail = functionBody(page, "renderRunDetail");
      for (const needle of ["const scrollTop = body.scrollTop", "body.scrollTop = scrollTop"]) {
        if (!detail.includes(needle)) throw new Error("renderRunDetail 没有保持滚动位置: " + needle);
      }
      return "后端 500 字符预览 + truncated，前端按需 content 接口，媒体 URL 渲染";
    },
    mutate(page) {
      // 把共享级联里的 truncated 按钮去掉，页面必须红。
      return page.replace("    if (source.truncated) container.appendChild(fullNodeContentButton(run, nodeId));\n", "");
    },
  },
  {
    id: "wait-payload-schema-renders-a-form",
    run(page) {
      // wait 暂停的 payload 字段由引擎从下游引用推导（#828），控制台渲染表单。
      const panel = functionBody(page, "pausePanel");
      for (const needle of ["run.signal_schema", "runFormFields(schema)", "signalRunForm(run, panel)"]) {
        if (!panel.includes(needle)) throw new Error("wait 面板没有用推导字段渲染表单: " + needle);
      }
      const payload = functionBody(page, "signalPayloadFromForm");
      for (const needle of ["gatherFormValues(panel)", "typeof value !== 'string'", "JSON.parse(raw)"]) {
        if (!payload.includes(needle)) throw new Error("signalPayloadFromForm lost " + needle);
      }
      const run = functionBody(page, "signalRunForm");
      if (!run.includes("signalPayloadFromForm(") || !run.includes("postSignal(run, payload)")) {
        throw new Error("signalRunForm does not post the derived payload");
      }
      const post = functionBody(page, "postSignal");
      for (const needle of ["wait_id", "payload", "/signal"]) {
        if (!post.includes(needle)) throw new Error("postSignal lost " + needle);
      }
      return "wait 暂停按下游引用推导的字段渲染表单，值按 JSON 解析后提交";
    },
    mutate(page) {
      return page.replace("      panel.appendChild(runFormFields(schema));\n", "");
    },
  },
  {
    id: "failed-node-retries-from-this-step",
    run(page) {
      // 失败节点行有重试入口（#829）：同一 run 从该节点继续。
      const nodes = functionBody(page, "runNodes");
      for (const needle of [
        "node.state === 'failed' && run.status === 'failed'",
        "retryNodeButton(run, entries[0].id)",
      ]) {
        if (!nodes.includes(needle)) throw new Error("失败节点行没有重试入口: " + needle);
      }
      const retry = functionBody(page, "retryNodeButton");
      for (const needle of ["ROW_ACTION_ICONS.retry", "run-node-retry", "retryRunFromNode(run, nodeId)"]) {
        if (!retry.includes(needle)) throw new Error("retryNodeButton lost " + needle);
      }
      // 动作本身抽到 retryRunFromNode，运行图的抽屉共用同一份（#906）。
      const action = functionBody(page, "retryRunFromNode");
      for (const needle of ["confirmAction(", "'/retry'", "node: nodeId", "controlDone("]) {
        if (!action.includes(needle)) throw new Error("retryRunFromNode lost " + needle);
      }
      const icon = cssRule(page, ".run-node-retry");
      if (!icon || !/width:\s*24px/.test(icon) || !/border-radius:\s*7px/.test(icon)) {
        throw new Error("重试入口不是 icon-only 的小按钮");
      }
      return "失败节点行有重试入口，确认后从该节点继续同一条 run";
    },
    mutate(page) {
      return page.replace("      stateCell.appendChild(retryNodeButton(run, entries[0].id));\n", "");
    },
  },
  {
    // #865：节点表按图的连线顺序从上到下，而不是事件投影的插入顺序。
    id: "nodes-follow-the-edge-order",
    run(page) {
      const nodes = functionBody(page, "runNodes");
      for (const needle of ["rankOf(left) - rankOf(right)", "logicalIds.forEach("]) {
        if (!nodes.includes(needle)) throw new Error("节点表没有按图的顺序排: " + needle);
      }
      // 节点序从调用方传入（#875）：这一层不能自己回头读 RUN_DIALOG。
      if (!page.includes("function runNodes(run, nodeOrder, orderError)")) {
        throw new Error("runNodes 没有接收节点序参数");
      }
      if (nodes.includes("RUN_DIALOG")) {
        throw new Error("runNodes 还在直接读 RUN_DIALOG.nodeOrder");
      }
      const detail = functionBody(page, "renderRunDetail");
      if (!detail.includes("runNodes(run, state.nodeOrder, state.orderError)")) {
        throw new Error("renderRunDetail 没有把节点序传下去");
      }
      const order = functionBody(page, "graphOrder");
      for (const needle of ["indegree", "queue.push(to)", "body.nodes.forEach(visit)"]) {
        if (!order.includes(needle)) throw new Error("graphOrder 没有沿边展开: " + needle);
      }
      const load = functionBody(page, "loadRunOrder");
      for (const needle of ["graphOrder(definition)", "catch(function (error)", "state.orderError ="]) {
        if (!load.includes(needle)) throw new Error("详情没有按定义算节点序或吞了错误: " + needle);
      }
    },
    mutate(page) {
      return page.replace("rankOf(left) - rankOf(right)", "0");
    },
  },
  {
    id: "loop-runs-collapse-into-one-row",
    run(page) {
      // 循环/区域轮次折叠成逻辑节点一行（#830）：事件 id 的帧前缀去掉，
      // 执行次数按帧号排序成数字按钮，点开才看输出。
      const nodes = functionBody(page, "runNodes");
      for (const needle of [
        "groupNodeRuns(nodes)",
        "isLoopGroup(entries, logical)",
        "nodeRunButton(run, entry",
        "nodeOutputCell(run, entries[0].id, node)",
      ]) {
        if (!nodes.includes(needle)) throw new Error("节点表没有折叠循环轮次: " + needle);
      }
      const button = functionBody(page, "nodeRunButton");
      if (!button.includes("openNodeRunDialog(")) {
        throw new Error("执行次数按钮没有打开单次输出");
      }
      const output = functionBody(page, "appendOutputBlocks");
      if (!output.includes("source.error") || !output.includes("clampedPreview(")) {
        throw new Error("普通节点没有保持内联输出");
      }
      const logical = functionBody(page, "logicalNodeId");
      if (!logical.includes("split('/').pop()") || !logical.includes("replace(/#\\d+$/")) {
        throw new Error("logicalNodeId 没有去掉帧前缀");
      }
      if (nodes.includes("head.offsetHeight")) {
        throw new Error("runNodes 还在挂载前测行高（会把表压成 0 高）");
      }
      const mount = functionBody(page, "mountNodeTables");
      for (const needle of ["thead", "tbody tr", "rows.length <= 5", "offsetHeight"]) {
        if (!mount.includes(needle)) throw new Error("mountNodeTables lost " + needle);
      }
      const detail = functionBody(page, "renderRunDetail");
      if (!detail.includes("mountNodeTables(body)")) {
        throw new Error("renderRunDetail 没有在挂载后量节点表");
      }
      const group = functionBody(page, "groupNodeRuns");
      if (!group.includes("nodeRunOrder")) {
        throw new Error("groupNodeRuns 没有按帧号排序");
      }
      const state = functionBody(page, "nodeGroupState");
      for (const needle of ["'failed'", "'started'", "'pending'", "'cancelled'"]) {
        if (!state.includes(needle)) throw new Error("nodeGroupState 没覆盖 " + needle);
      }
      const wrap = cssRule(page, ".run-nodes-wrap");
      if (!wrap || !/overflow-y:\s*auto/.test(wrap)) {
        throw new Error("节点表容器没有内部滚动");
      }
      return "循环/区域轮次按逻辑节点聚合，次数按钮带状态色，点开看输出";
    },
    mutate(page) {
      return page.replace("  const groups = groupNodeRuns(nodes);", "  const groups = new Map();");
    },
  },
  {
    id: "actions-refresh-through-the-console-channel",
    run(page) {
      if (!page.includes("function consoleChannelLive")) {
        throw new Error("the console lost its channel-liveness helper");
      }
      if (!page.includes("function refreshAfterAction")) {
        throw new Error("the console lost its post-action refresh helper");
      }
      for (const fn of ["act", "uploadInstall", "removePlugin"]) {
        const body = functionBody(page, fn);
        if (body.includes("load();")) {
          throw new Error(fn + " still re-queries the plugin list after the action");
        }
        if (!body.includes("refreshAfterAction();")) {
          throw new Error(fn + " does not refresh through the console channel");
        }
      }
      return "actions refresh through the live channel; a query is only the first load or the disconnected fallback";
    },
    mutate(page) {
      return page.replace("refreshAfterAction();", "load();");
    },
  },
  {
    id: "run-detail-drops-the-journal-sequence",
    run(page) {
      // #882：`last_seq` 是 SSE 续传用的内部字段，运行详情不给运维看；删除
      // 运行记录的功能要留着（终态可见）。
      const meta = functionBody(page, "runMeta");
      if (meta.includes("最后事件") || meta.includes("run.last_seq")) {
        throw new Error("运行详情又把 journal 事件序号显示出来了");
      }
      const controls = functionBody(page, "runControls");
      if (!controls.includes("删除运行记录")) {
        throw new Error("运行详情丢了删除运行记录");
      }
    },
    mutate(page) {
      return page.replace(
        "metaField(list, '状态'",
        "metaField(list, '最后事件', String(run.last_seq));\n  metaField(list, '状态'",
      );
    },
  },
  {
    id: "run-detail-shows-nodes-and-errors",
    run(page) {
      const detail = functionBody(page, "renderRunDetail");
      for (const needle of ["runHead(run)", "runMeta(run)", "runControls(run, state.definition)", "runNodes(run, state.nodeOrder, state.orderError)", "runResult(run)"]) {
        if (!detail.includes(needle)) throw new Error("the run detail lost its " + needle);
      }
      const nodes = functionBody(page, "runNodes");
      for (const needle of [
        "groupNodeRuns(nodes)",
        "nodeStateTag({ state: nodeGroupState(entries) })",
        "nodeStateTag(node)",
        "nodeRunButton(run, entry",
        "nodeOutputCell(run, entries[0].id, node)",
      ]) {
        if (!nodes.includes(needle)) throw new Error("the node table lost " + needle);
      }
      const record = functionBody(page, "openNodeRunDialog");
      if (!record.includes("appendOutputBlocks(dialog.body")) {
        throw new Error("the node output dialog lost its shared output blocks");
      }
      const output = functionBody(page, "appendOutputBlocks");
      for (const needle of ["source.error.detail", "flowEl('div', 'preview bad'"]) {
        if (!output.includes(needle)) throw new Error("the inline node output lost " + needle);
      }
      const result = functionBody(page, "runResult");
      for (const needle of ["run.error", "appendOutputBlocks(section, run, run"]) {
        if (!result.includes(needle)) throw new Error("the run result lost " + needle);
      }
      return "the run detail projects nodes, per-node errors, the final output and the run error";
    },
    mutate(page) {
      return page.replace(
        "nodeStateTag({ state: nodeGroupState(entries) })",
        "nodeStateTag({ state: 'succeeded' })",
      );
    },
  },
  {
    id: "run-blob-output-shows-preview",
    run(page) {
      const nodes = functionBody(page, "appendOutputBlocks");
      for (const needle of ["source.blob", "source.preview", "fullOutputButton(run, source.blob)"]) {
        if (!nodes.includes(needle)) throw new Error("共享输出级联没有走 blob 投影：" + needle);
      }
      const result = functionBody(page, "runResult");
      for (const needle of ["appendOutputBlocks(section, run, run"]) {
        if (!result.includes(needle)) throw new Error("run 输出没有走共享级联：" + needle);
      }
      const open = functionBody(page, "openFullOutput");
      for (const needle of ["/blobs/", "blobDigest(blob)", "encodeURIComponent(digest)"]) {
        if (!open.includes(needle)) throw new Error("完整输出没有走 /blobs 端点：" + needle);
      }
      return "blob 投影只显示 preview，完整输出按需从 run 的 /blobs 端点读取";
    },
    mutate(page) {
      return page.replace("fullOutputButton(run, source.blob)", "fullOutputButton(run, null)");
    },
  },
  {
    id: "output-dialog-selects-the-whole-value",
    run(page) {
      const dialog = functionBody(page, "openOutputDialog");
      for (const needle of [
        "flowEl('textarea', 'preview run-output-text')",
        "area.readOnly = true",
        "area.select();",
      ]) {
        if (!dialog.includes(needle)) {
          throw new Error("the output dialog must open a read-only textarea with everything selected: " + needle);
        }
      }
      if (!functionBody(page, "openFullOutput").includes("openOutputDialog(")) {
        throw new Error("the blob full-output view bypasses the selected output dialog");
      }
      return "run output and blob output open selected read-only textareas, ready for Ctrl+C";
    },
    mutate(page) {
      return page.replace("area.select();", "area.focus();");
    },
  },
  {
    // #840 / #863：blob 里的图片/视频也要能渲染，不能一律塞进 <pre>。
    id: "blob-media-still-renders",
    run(page) {
      const open = functionBody(page, "openFullOutput");
      for (const needle of ["mediaKindOf(value)", "openContentValue(", "blob.bytes"]) {
        if (!open.includes(needle)) throw new Error("openFullOutput lost " + needle);
      }
      if (!page.includes("openFullOutput(run, { id: payload.digest, bytes: payload.bytes")) {
        throw new Error("content 的 blob 分支没把 bytes 传下去");
      }
    },
    mutate(page) {
      return page.replace("if (mediaKindOf(value)) {", "if (false) {");
    },
  },
  {
    id: "pruned-output-shows-retention-notice",
    run(page) {
      const nodes = functionBody(page, "appendOutputBlocks");
      // 只看 pruned 分支本身（#875）：blob 分支里也有 `noButton: true`，全局
      // 搜 needle 会被它蒙混过去。
      const start = nodes.indexOf("} else if (source.pruned) {");
      const end = nodes.indexOf("} else if (source.blob) {");
      if (start < 0 || end < 0 || end < start) {
        throw new Error("appendOutputBlocks 里找不到 pruned 分支，或它排在 blob 之后");
      }
      const branch = nodes.slice(start, end);
      for (const needle of ["source.preview", "'查看保留的输出'"]) {
        if (!branch.includes(needle)) {
          throw new Error("pruned 分支没有展开保留输出的入口: " + needle);
        }
      }
      if (branch.includes("noButton")) {
        throw new Error("pruned 分支把展开按钮关掉了，预览展开不了");
      }
      // 有 preview 就不再显示「已删除」（#869）。
      if (branch.includes("已删除")) {
        throw new Error("pruned 有 preview 时仍报了「已删除」");
      }
      if (!nodes.includes("'输出已按保留策略删除'")) {
        throw new Error("没有 preview 时也要说明输出已被保留策略删除");
      }
      // #868：run 输出区不再显示「保留策略删除」汇总提示。
      const result = functionBody(page, "runResult");
      if (result.includes("保留策略")) {
        throw new Error("运行详情又出现了保留策略汇总提示");
      }
      return "被 prune 的输出显示保留预览与展开按钮，不再提供已删的完整输出";
    },
    mutate(page) {
      return page.replace("'查看保留的输出'", "'查看输出'");
    },
  },
  {
    id: "flow-start-dialog-builds-params-and-bindings",
    run(page) {
      const open = functionBody(page, "openRunDialog");
      for (const needle of ["loadStartContext(ui)", "inputArea", "paramsBox", "bindingsBox"]) {
        if (!open.includes(needle)) throw new Error("the start dialog lost " + needle);
      }
      const load = functionBody(page, "loadStartContext");
      for (const needle of ["/definition", "loadFlowTargets()", "renderParamFields(", "renderBindingRows(", "usesList("]) {
        if (!load.includes(needle)) throw new Error("the start dialog no longer loads the definition and catalog: " + needle);
      }
      const params = functionBody(page, "renderParamFields");
      for (const needle of ["param.schema", "param.default", "Object.keys(params)"]) {
        if (!params.includes(needle)) throw new Error("the params form ignores contract.params: " + needle);
      }
      const field = functionBody(page, "paramField");
      for (const needle of ["schema.enum", "type === 'boolean'", "type === 'object'", "JSON.stringify(fallback"]) {
        if (!field.includes(needle)) throw new Error("a param field lost its " + needle);
      }
      const bindings = functionBody(page, "renderBindingRows");
      for (const needle of ["targetMatchesUses(row, usesKey)", "candidates.length === 1", "candidates.length > 1", "dataset.bindingsJson"]) {
        if (!bindings.includes(needle)) throw new Error("the bindings form lost " + needle);
      }
      const submit = functionBody(page, "submitRun");
      for (const needle of ["flowPost('/api/v1/runs', body)", "bindings: bindings", "gatherParams(", "gatherBindings("]) {
        if (!submit.includes(needle)) throw new Error("起 run 的提交路径丢了 " + needle);
      }
      const post = functionBody(page, "flowPost");
      if (!post.includes("boundedFetch(") || !post.includes("refusalOf(response)")) {
        throw new Error("起 run 的错误没有按 API 的错误 envelope 显示");
      }
      return "the start dialog builds input/params/bindings from the definition and the capability catalog";
    },
    mutate(page) {
      return page.replace(
        "  flowPost('/api/v1/runs', body).then(function (reply) {",
        "  flowPost('/api/v1/flows', body).then(function (reply) {",
      );
    },
  },
  {
    id: "orchestration-page-has-no-v1-routes",
    run(page) {
      // v1 的路由已经删掉：页面里再出现这些路径就是点下去 404 的死入口。
      // `/api/v1/flows/logs` 归插件页的日志入口管，不在这条检查的范围里。
      // P4 复审把「暂停/恢复」作为 v4 的 run 控制动作放回页面：路径由
      // runControlPath 拼成 `/api/v1/runs/{id}/{pause,continue}`，不是 v1
      // 的 flow 级路由；下面的 v1 清单因此没有 pause/continue，字面量检查
      // 也不会误伤新入口。
      for (const stale of [
        "'/trigger'",
        "'/pause'",
        "'/continue'",
        "'/resume'",
        "flowDefinitionUrl",
        "'/api/v1/flows/events'",
      ]) {
        if (page.includes(stale)) {
          throw new Error("the 编排 page still carries the v1 route or field " + stale);
        }
      }
      if (functionBody(page, "flowRow").includes("openFlowLogs(")) {
        throw new Error("the flow row still opens the v1 logs drawer");
      }
      if (/api\('\/api\/v1\/runs'/.test(page)) {
        throw new Error("the page still deletes the whole run collection (v1 DELETE /runs)");
      }
      if (/openFlowEditor\(flow\.id\)/.test(page)) {
        throw new Error("the page still opens the v1 node editor");
      }
      return "the 编排 page only names v4 routes; the v1 trigger/resume/events paths are gone, pause/continue stay run-scoped";
    },
    mutate(page) {
      return page.replace("function flowEl(", "const OLD_FLOW_ROUTE = '/trigger';\nfunction flowEl(");
    },
  },
  {
    id: "run-controls-follow-the-pause-reason",
    run(page) {
      const controls = functionBody(page, "runControls");
      for (const needle of [
        "run.status === 'running' || run.status === 'queued'",
        "cancelRun(run)",
        "isTerminalStatus(run.status)",
        "deleteRun(run)",
        "pausePanel(run, definition)",
      ]) {
        if (!controls.includes(needle)) throw new Error("the run controls lost " + needle);
      }
      const panel = functionBody(page, "pausePanel");
      for (const needle of [
        "run.pause_reason === 'gate'",
        "approveRun(run)",
        "run.pause_reason === 'wait_input'",
        "runFormFields(run.form)",
        "submitRunForm(run, panel)",
        "run.pause_reason === 'wait'",
        "signalRun(run, payload)",
        "run.pause_reason === 'interrupted'",
        "recoverFields(run)",
        "recoverRun(run, panel)",
        "'等待审批'",
        "'等待数据'",
        "run-pause-actions",
        "'取消任务'",
      ]) {
        if (!panel.includes(needle)) throw new Error("the pause panel lost " + needle);
      }
      const approve = functionBody(page, "approveRun");
      for (const needle of ["'/approve'", "wait_id: waitId", "flowPost("]) {
        if (!approve.includes(needle)) throw new Error("approve lost " + needle);
      }
      const submit = functionBody(page, "submitRunForm");
      for (const needle of ["'/submit'", "values: values", "gatherFormValues(form)"]) {
        if (!submit.includes(needle)) throw new Error("form submit lost " + needle);
      }
      const signal = functionBody(page, "signalRun");
      if (!signal.includes("postSignal(run, payload)")) {
        throw new Error("signalRun does not post through postSignal");
      }
      const post = functionBody(page, "postSignal");
      for (const needle of ["'/signal'", "body.payload"]) {
        if (!post.includes(needle)) throw new Error("postSignal lost " + needle);
      }
      const recover = functionBody(page, "recoverRun");
      for (const needle of ["'/recover'", "node: node ? node.value", "body.output"]) {
        if (!recover.includes(needle)) throw new Error("recover lost " + needle);
      }
      const cancel = functionBody(page, "cancelRun");
      for (const needle of ["'/cancel?reason='", "confirmAction("]) {
        if (!cancel.includes(needle)) throw new Error("cancel lost " + needle);
      }
      const remove = functionBody(page, "deleteRun");
      for (const needle of ["'/api/v1/runs/'", "undefined, 'DELETE'", "confirmAction("]) {
        if (!remove.includes(needle)) throw new Error("run delete lost " + needle);
      }
      return "暂停态按 pause_reason 给 approve/form/signal/recover；运行中能取消，终态能删记录";
    },
    mutate(page) {
      return page.replace("panel.appendChild(runFormFields(run.form));", "panel.appendChild(runFormFields({}));");
    },
  },
  {
    id: "pause-form-lays-out-one-field-per-row",
    run(page) {
      // 暂停面板（#835）：标题用节点描述/名称，字段一行（左描述右控件），提交/取消。
      const panel = functionBody(page, "pausePanel");
      for (const needle of [
        "pauseHeading(pauseTitle(run, definition, '等待审批'))",
        "pauseHeading(pauseTitle(run, definition, '等待数据'))",
        "run-pause-actions",
        "button('取消任务'",
        "cancelRun(run)",
      ]) {
        if (!panel.includes(needle)) throw new Error("pausePanel lost " + needle);
      }
      const field = functionBody(page, "formField");
      if (!field.includes("schema.title || schema.description")) {
        throw new Error("输入框前面不再显示字段描述");
      }
      if (field.includes("schema.type !== 'json'")) {
        throw new Error("字段名后面还在显示默认 json 类型");
      }
      const css = cssRule(page, ".run-form .flow-field");
      if (!css || !/grid-template-columns:\s*minmax\(/.test(css)) {
        throw new Error("暂停表单不是一行两列布局");
      }
      const dialog = functionBody(page, "openContinueDialog");
      for (const needle of [
        "pauseTitle(run, definition, '等待数据')",
        "button('关闭'",
        "run.signal",
      ]) {
        if (!dialog.includes(needle)) throw new Error("continue dialog lost " + needle);
      }
      if (dialog.includes("字段由下游引用推导")) {
        throw new Error("等待数据弹框还带着通用说明文字");
      }
      return "暂停表单一行一字段、标题优先节点描述/名称，提交与取消（弹框关闭）";
    },
    mutate(page) {
      return page.replace("flowEl('div', 'run-pause-actions')", "flowEl('div', 'run-pause')");
    },
  },
  {
    id: "list-continue-paused-runs",
    run(page) {
      // 列表按 pause_reason 给继续入口（#831）：human/wait 先弹表单，gate 直接批准。
      const row = functionBody(page, "flowRow");
      for (const needle of ["listContinueAction(latest)", "openListContinue(latest)"]) {
        if (!row.includes(needle)) throw new Error("列表没有给暂停 run 的继续入口: " + needle);
      }
      const action = functionBody(page, "listContinueAction");
      for (const needle of [
        "run.pause_reason === 'gate'",
        "'wait_input'",
        "'wait'",
        "kind: 'approve'",
        "kind: 'form'",
        "kind: 'signal'",
      ]) {
        if (!action.includes(needle)) throw new Error("listContinueAction lost " + needle);
      }
      const open = functionBody(page, "openListContinue");
      for (const needle of [
        "'/api/v1/runs/'",
        "loadRunDefinition(id)",
        "openContinueDialog(full, 'form', definition)",
        "openContinueDialog(full, 'signal', definition)",
        "approveRun(full)",
      ]) {
        if (!open.includes(needle)) throw new Error("openListContinue lost " + needle);
      }
      const dialog = functionBody(page, "openContinueDialog");
      for (const needle of ["runFormFields(", "gatherFormValues(body)", "/submit", "postSignal(run, payload)"]) {
        if (!dialog.includes(needle)) throw new Error("openContinueDialog lost " + needle);
      }
      return "编排列表按暂停原因给继续入口，human/wait 先弹表单再提交";
    },
    mutate(page) {
      return page.replace("listContinueAction(latest)", "null");
    },
  },
  {
    id: "flow-toolbar-keeps-logs-and-clear",
    run(page) {
      // 运行子页签删掉后，「清空数据」回到编排页的工具栏。
      if (!page.includes("function openFlowLogs(")) {
        throw new Error("the toolbar 日志 button points at a missing global.openFlowLogs");
      }
      const controls = page.indexOf('class="catalog-controls"');
      const table = page.indexOf('id="flowTableWrap"', controls);
      if (controls < 0 || table < 0) {
        throw new Error("the 编排 toolbar or the definition table is gone");
      }
      const tools = page.slice(controls, table);
      for (const needle of ['id="flowRefresh"', 'id="flowQuery"', 'id="flowAdd"', 'id="flowAddMenu"']) {
        if (!tools.includes(needle)) throw new Error("the 编排 toolbar lost " + needle);
      }
      if (!/<button[^>]*id="flowLogsOpen"[^>]*onclick="openFlowLogs\(\)"/.test(tools)) {
        throw new Error("the toolbar lost the 日志 button");
      }
      if (!/<button[^>]*id="flowRunsClear"[^>]*onclick="clearAllRuns\(\)"/.test(tools)) {
        throw new Error("the toolbar lost the 清空数据 button");
      }
      const clear = functionBody(page, "clearAllRuns");
      for (const needle of [
        "confirmAction(",
        "checkbox:",
        "?include_active=true",
        "flowPost(url, undefined, 'DELETE')",
        "reportClearedRuns(reply)",
        "refreshFlows()",
      ]) {
        if (!clear.includes(needle)) throw new Error("清空数据 lost " + needle);
      }
      const report = functionBody(page, "reportClearedRuns");
      for (const needle of [
        "Array.isArray(reply.deleted)",
        "Array.isArray(reply.skipped)",
        "运行记录未清空",
      ]) {
        if (!report.includes(needle)) throw new Error("清空数据反馈 lost " + needle);
      }
      return "the 编排 toolbar keeps 日志 and 清空数据 (DELETE /api/v1/runs, 可选 include_active, deleted/skipped feedback)";
    },
    mutate(page) {
      return page.replace(
        "flowPost(url, undefined, 'DELETE')",
        "flowPost('/api/v1/flows/clear', undefined, 'DELETE')",
      );
    },
  },
  {
    id: "flow-source-filter-before-logs",
    run(page) {
      const controls = page.indexOf('class="catalog-controls"');
      const table = page.indexOf('id="flowTableWrap"', controls);
      if (controls < 0 || table < 0) {
        throw new Error("the 编排 toolbar or the definition table is gone");
      }
      const tools = page.slice(controls, table);
      const filterAt = tools.indexOf('id="flowSourceFilter"');
      const logsAt = tools.indexOf('id="flowLogsOpen"');
      if (filterAt < 0) throw new Error("the 编排 toolbar has no source filter");
      if (logsAt < 0 || filterAt > logsAt) {
        throw new Error("the source filter must sit before the 日志 button");
      }
      if (!page.includes("let FLOW_SOURCE = 'root';")) {
        throw new Error("the flow list must default to self-built flows only");
      }
      const filter = functionBody(page, "renderFlowSourceFilter");
      for (const label of ["'自建'", "'全部'", "'插件'"]) {
        if (!filter.includes(label)) throw new Error("the source filter lost option " + label);
      }
      if (filter.includes("appName")) {
        throw new Error("the source filter must be three fixed options, not one per app");
      }
      const scope = functionBody(page, "flowInSource");
      if (!scope.includes("FLOW_SOURCE === 'plugin'") || !scope.includes("Boolean(flow.app)")) {
        throw new Error("the plugin source filter must select app-owned flows");
      }
      const render = functionBody(page, "renderFlows");
      for (const needle of ["renderFlowSourceFilter()", "all.filter(flowInSource)"]) {
        if (!render.includes(needle)) throw new Error("the flow list source filter is not applied: " + needle);
      }
      const display = functionBody(page, "flowDisplayId");
      if (!display.includes("flow.app + '-' +")) {
        throw new Error("plugin flow ids must be displayed as <pluginId>-<flowId>");
      }
      const row = functionBody(page, "flowRow");
      if (!row.includes("flowDisplayId(flow)")) {
        throw new Error("the flow row must show the plugin-prefixed id");
      }
      if (!page.includes("function setFlowSource(")) {
        throw new Error("the source filter has no change handler");
      }
      return "the flow list filters by 自建/全部/插件 before the 日志 button and prefixes plugin flow ids with pluginId-";
    },
    mutate(page) {
      return page.replace(/<select id="flowSourceFilter"[^>]*><\/select>/, "");
    },
  },
  {
    id: "flow-row-shows-latest-run-and-toggle",
    run(page) {
      const latest = functionBody(page, "latestRun");
      for (const needle of ["run.flow === flowId", "queued_at", ".sort("]) {
        if (!latest.includes(needle)) throw new Error("latestRun lost " + needle);
      }
      const cell = functionBody(page, "flowRunCell");
      for (const needle of [
        "runStateTag(run)",
        "flowDuration(run)",
        "flowAgo(run.finished_at || run.queued_at)",
        "无",
      ]) {
        if (!cell.includes(needle)) throw new Error("the latest-run cell lost " + needle);
      }
      const runStyle = cssRule(page, ".flow-run");
      if (!runStyle || !/flex-direction:column/.test(runStyle) || !/align-items:flex-start/.test(runStyle)) {
        throw new Error("the latest-run cell is not a left-aligned two-line stack");
      }
      const lifecycle = functionBody(page, "runLifecycle");
      for (const needle of ["run.status === 'running'", "run.status === 'paused'", "run.pause_reason === 'manual'"]) {
        if (!lifecycle.includes(needle)) throw new Error("runLifecycle lost " + needle);
      }
      const row = functionBody(page, "flowRow");
      for (const needle of ["flowRunCell(flow)", "latestRun(flow.id)", "runLifecycle(latest)", "listContinueAction(latest)", "openListContinue(latest)", "actRun(latest.run_id, runAction.kind)", "openRunHistory(flow.id)"]) {
        if (!row.includes(needle)) throw new Error("the flow row lost " + needle);
      }
      if (row.includes("actFlowRuns") || row.includes("flowRunAction")) {
        throw new Error("the flow row still batches every run instead of using the latest one");
      }
      if (row.includes("label: '只看这个流的运行'")) {
        throw new Error("the flow row still carries the duplicate history action");
      }
      if (!page.includes('<th scope="col">最新状态</th>')) {
        throw new Error("the roster has no 最新状态 column");
      }
      return "the roster shows each flow's latest run status and pauses/resumes only that run";
    },
    mutate(page) {
      return page.replace(
        "const runAction = runLifecycle(latest) || listContinueAction(latest);",
        "const runAction = null;",
      );
    },
  },
  {
    id: "flow-run-history-dialog",
    run(page) {
      // 操作列「运行记录」：状态、排队时间、耗时、触发器、操作五列。
      const open = functionBody(page, "openRunHistory");
      for (const needle of ["'运行记录 · ' + flowId", "openDialog(", "run-history", "refreshRunHistory()", "width: 'min(720px, 96vw)'"]) {
        if (!open.includes(needle)) throw new Error("the run history dialog lost " + needle);
      }
      const url = functionBody(page, "runHistoryUrl");
      for (const needle of ["/api/v1/runs?limit=", "FLOW_RUN_LIMIT", "encodeURIComponent(flowId)"]) {
        if (!url.includes(needle)) throw new Error("the run history URL lost " + needle);
      }
      const render = functionBody(page, "renderRunHistory");
      for (const needle of [
        "'状态'", "'排队'", "'耗时'", "'触发器'",
        "runStateTag(run)",
        "flowTime(run.queued_at)",
        "flowDuration(run)",
        "triggerLabel(run.trigger)",
        "openRunDetail(run.run_id)",
        "runLifecycle(run)",
        "deleteRun(run)",
      ]) {
        if (!render.includes(needle)) throw new Error("the run history row lost " + needle);
      }
      return "运行记录 lists status / queued_at / duration / trigger / actions for one flow";
    },
    mutate(page) {
      return page.replace("flowTime(run.queued_at)", "flowTime(run.started_at)");
    },
  },
  {
    id: "flow-run-history-clears-one-flow",
    run(page) {
      // 运行记录弹框按流清空：默认只清已结束的，勾选后带 include_active=true；
      // 确认后按 {deleted, skipped} 报告并刷新。
      const open = functionBody(page, "openRunHistory");
      for (const needle of [
        "button('清空'",
        "clearFlowRuns(flowId)",
        "清空运行记录（默认只清已结束的；未结束的可勾选一并清空）",
      ]) {
        if (!open.includes(needle)) throw new Error("the run history dialog lost " + needle);
      }
      const clear = functionBody(page, "clearFlowRuns");
      for (const needle of [
        "confirmAction(",
        "checkbox:",
        "encodeURIComponent(flowId) + '/runs'",
        "?include_active=true",
        "flowPost(url, undefined, 'DELETE')",
        "reportClearedRuns(reply)",
        "refreshFlows()",
      ]) {
        if (!clear.includes(needle)) throw new Error("per-flow run clear lost " + needle);
      }
      return "the run history dialog clears one flow's runs through DELETE /api/v1/flows/{id}/runs (optional include_active) and reports deleted/skipped";
    },
    mutate(page) {
      return page.replace(
        "encodeURIComponent(flowId) + '/runs'",
        "encodeURIComponent(flowId)",
      );
    },
  },
  {
    id: "flow-detail-pauses-and-continues",
    run(page) {
      // 详情里的暂停/恢复与 submit/approve/signal/recover/cancel 并存，
      // 按状态显隐（manual 暂停才给恢复），并且与运行记录行共用 actRun。
      const controls = functionBody(page, "runControls");
      for (const needle of [
        "run.status === 'running'",
        "actRun(run.run_id, 'pause')",
        "run.status === 'paused' && run.pause_reason === 'manual'",
        "actRun(run.run_id, 'continue')",
      ]) {
        if (!controls.includes(needle)) throw new Error("the run detail controls lost " + needle);
      }
      if (page.includes("function pauseRun(") || page.includes("function continueRun(")) {
        throw new Error("the run detail must reuse actRun, not keep a second pause/continue pair");
      }
      const act = functionBody(page, "actRun");
      for (const needle of ["runControlPath(runId, kind)", "refreshRuns()", "refreshRunDialog()"]) {
        if (!act.includes(needle)) throw new Error("actRun lost " + needle);
      }
      const panel = functionBody(page, "pausePanel");
      if (!panel.includes("run.pause_reason === 'manual'")) {
        throw new Error("a manually paused run still falls through to the unknown pause panel");
      }
      return "a running run offers 暂停, a manually paused run offers 恢复, both through actRun, and the manual pause has its own panel";
    },
    mutate(page) {
      return page.replace(
        "button('暂停运行', '', function () { actRun(run.run_id, 'pause'); })",
        "button('暂停运行', '', function () { cancelRun(run); })",
      );
    },
  },
  {
    id: "flow-journal-limit-shows-the-hit-and-compacts",
    run(page) {
      // #800：journal_limit 暂停在详情里给上限现场（events/bytes/cause）与
      // 「压缩 journal 并继续」按钮，按钮走 POST /runs/{id}/compact。
      const meta = functionBody(page, "runMeta");
      for (const needle of ["run.journal_limit", "journalLimitText(run.journal_limit)"]) {
        if (!meta.includes(needle)) throw new Error("the run detail lost " + needle);
      }
      const panel = functionBody(page, "pausePanel");
      for (const needle of [
        "run.pause_reason === 'journal_limit'",
        "journalLimitText(run.journal_limit)",
        "compactRun(run)",
      ]) {
        if (!panel.includes(needle)) throw new Error("the journal-limit pause panel lost " + needle);
      }
      const readout = functionBody(page, "journalLimitText");
      for (const needle of ["limit.events", "limit.bytes", "limit.cause === 'bytes'"]) {
        if (!readout.includes(needle)) throw new Error("the journal-limit readout lost " + needle);
      }
      const compact = functionBody(page, "compactRun");
      for (const needle of [
        "runControlPath(run.run_id, 'compact')",
        "flowPost(",
        "refreshRuns()",
        "refreshRunDialog()",
      ]) {
        if (!compact.includes(needle)) throw new Error("compactRun lost " + needle);
      }
      return "journal_limit 暂停显示 events/bytes/cause，并通过 POST /runs/{id}/compact 压缩后继续";
    },
    mutate(page) {
      return page.replace(
        "runControlPath(run.run_id, 'compact')",
        "runControlPath(run.run_id, 'continue')",
      );
    },
  },
  {
    id: "flow-trigger-editor-writes-the-definition",
    run(page) {
      // 触发器编辑：整份读 definition，改 interface.triggers，带 If-Match 写回；
      // 409 时不覆盖，提示重新打开。
      const open = functionBody(page, "openTriggerEditor");
      for (const needle of [
        "/definition",
        "nextDefinition.interface.triggers = next",
        "saveFlowDefinition(nextDefinition, revision)",
        "failure.status === 409",
        "重新打开触发器编辑器",
        "width: 'min(680px, 96vw)'",
        "if (!triggerId) addDraft(triggerDraft(null), true)",
      ]) {
        if (!open.includes(needle)) throw new Error("the trigger editor lost " + needle);
      }
      if (open.includes("hint:")) {
        throw new Error("the trigger dialog still carries the long schedule/interval hint");
      }
      const rowGrid = cssRule(page, ".trigger-row");
      if (!rowGrid || !/grid-template-columns/.test(rowGrid) || !/align-items:end/.test(rowGrid)) {
        throw new Error("trigger rows are not an aligned grid");
      }
      const scheduleGrid = cssRule(page, ".trigger-schedule");
      if (!scheduleGrid || !/grid-column:3/.test(scheduleGrid) || !/grid-template-columns/.test(scheduleGrid)) {
        throw new Error("schedule fields are not aligned in the parameter column");
      }
      const row = functionBody(page, "triggerRow");
      for (const needle of [
        "kind === 'schedule'",
        "cron.split(/\\s+/).length !== 6",
        "FLOW_TZ_PATTERN.test(tz)",
        "Number.isInteger(secs) || secs < 1 || secs > 604800",
        "trigger.every_secs = secs",
      ]) {
        if (!row.includes(needle)) throw new Error("the trigger row lost " + needle);
      }
      const cell = functionBody(page, "flowTriggerCell");
      for (const needle of ["openTriggerEditor(flow.id, trigger.id)", "openTriggerEditor(flow.id, null)"]) {
        if (!cell.includes(needle)) throw new Error("the trigger column lost " + needle);
      }
      return "触发器的 chip 与「+ 触发器」都打开同一个编辑器；schedule 校验 6 段 cron，interval 校验 1–604800 秒";
    },
    mutate(page) {
      return page.replace(
        "saveFlowDefinition(nextDefinition, revision)",
        "saveFlowDefinition(nextDefinition, null)",
      );
    },
  },
  {
    id: "flow-armed-switch-hides-without-the-field",
    run(page) {
      // 旧页「启用/停用」= armed 开关；字段缺失时隐藏而不是画一个假开关。
      const cell = functionBody(page, "flowArmedCell");
      for (const needle of [
        "flow.armed === undefined",
        "flow.armed === true",
        "setAttribute('role', 'switch')",
        "aria-checked",
        "手动执行不受影响",
      ]) {
        if (!cell.includes(needle)) throw new Error("the armed switch lost " + needle);
      }
      const set = functionBody(page, "setFlowArmed");
      for (const needle of [
        "encodeURIComponent(flow.id) + '/armed'",
        "{ armed: armed }",
        "'PUT'",
        "reply.armed",
      ]) {
        if (!set.includes(needle)) throw new Error("the armed toggle lost " + needle);
      }
      if (!functionBody(page, "flowRow").includes("flowArmedCell(flow)")) {
        throw new Error("the roster row does not render the armed switch");
      }
      if (!page.includes('<th scope="col">状态</th>')) {
        throw new Error("the roster has no 状态 column for the armed switch");
      }
      return "the roster toggles armed with PUT /flows/{id}/armed, explains manual runs are unaffected, and hides when armed is missing";
    },
    mutate(page) {
      return page.replace(
        "  if (flow.armed === undefined || flow.armed === null) return cell;\n",
        "",
      );
    },
  },
  {
    id: "run-events-stream-resumes-with-last-event-id",
    run(page) {
      const open = functionBody(page, "openRunStream");
      for (const needle of [
        "'/api/v1/runs/' + encodeURIComponent(state.id) + '/events'",
        "headers['Last-Event-ID'] = String(state.lastEventId)",
        "AbortController",
        "signal: controller.signal",
        "response.body.getReader()",
      ]) {
        if (!open.includes(needle)) throw new Error("the run SSE lost " + needle);
      }
      const pump = functionBody(page, "pumpRunStream");
      for (const needle of ["TextDecoder", "indexOf('\\n\\n')", "handleRunFrame(state, frame)"]) {
        if (!pump.includes(needle)) throw new Error("the SSE frame parser lost " + needle);
      }
      const frame = functionBody(page, "handleRunFrame");
      for (const needle of [
        "line.indexOf('id:') === 0",
        "state.lastEventId = Number(",
        "event === 'snapshot'",
        "renderRunDetail(parsed)",
      ]) {
        if (!frame.includes(needle)) throw new Error("the SSE handler lost " + needle);
      }
      const schedule = functionBody(page, "scheduleRunStream");
      for (const needle of ["RUN_STREAM_BACKOFF", "openRunStream(state)"]) {
        if (!schedule.includes(needle)) throw new Error("the SSE reconnect lost " + needle);
      }
      const stop = functionBody(page, "stopRunStream") + functionBody(page, "abortRunStream");
      for (const needle of ["controller.abort()", "FLOW_EVENTS_LIVE = false"]) {
        if (!stop.includes(needle)) throw new Error("closing the run detail does not stop its stream: " + needle);
      }
      return "the run stream reads SSE with fetch, remembers journal seq from id: and sends Last-Event-ID on reconnect";
    },
    mutate(page) {
      return page.replace("  if (state.lastEventId > 0) headers['Last-Event-ID'] = String(state.lastEventId);\n", "");
    },
  },
  {
    id: "flow-table-scrolls-on-a-phone",
    run(page) {
      const block = mediaBlock(page, "max-width: 760px");
      if (!block || !block.includes(".tablewrap.flows")) {
        throw new Error("the flow table has no phone layout of its own");
      }
      if (!/\.tablewrap\.flows[^}]*overflow-x:auto/.test(block)) {
        throw new Error("the flow table cannot scroll sideways on a phone");
      }
      if (!/\.tablewrap\.flows table[^}]*min-width:860px/.test(block)) {
        throw new Error("the flow columns squeeze instead of keeping one width");
      }
      if (!/\.tablewrap\.flows td \+ td::before[^}]*content:none/.test(block)) {
        throw new Error("the plugin card labels leak into the flow table");
      }
      return "a phone scrolls the flow table sideways instead of turning the rows into plugin cards";
    },
    mutate(page) {
      return page.replace(
        "    .tablewrap.flows table { display:table; min-width:860px; }",
        "    .tablewrap.flows table { display:table; }",
      );
    },
  },
  {
    id: "flow-table-keeps-the-actions-in-view",
    run(page) {
      const table = cssRule(page, ".tablewrap.flows table");
      if (!table || !/table-layout:\s*fixed/.test(table)) {
        throw new Error("the flow list is back to automatic layout: a long flow id pushes the action column out of the card");
      }
      const actions = cssRule(page, ".tablewrap.flows th:last-child, .tablewrap.flows td:last-child");
      if (!actions || !/width:\s*\d+px/.test(actions)) {
        throw new Error("the action column has no fixed width, so its buttons can leave the viewport");
      }
      if (!/position:\s*sticky/.test(actions)) {
        throw new Error("a narrow window scrolls the flow table away from its action column");
      }
      const name = cssRule(page, ".flow-name");
      if (!name || !/max-width:\s*100%/.test(name)) {
        throw new Error("the flow name is not clipped to its own cell");
      }
      return "a long flow id ellipsizes inside the name column and the fixed action column stays in the card";
    },
    mutate(page) {
      return page.replace(
        ".tablewrap.flows table { min-width:990px; width:100%; table-layout:fixed; }",
        ".tablewrap.flows table { min-width:990px; width:100%; table-layout:auto; }",
      );
    },
  },
  {
    id: "flow-list-shares-the-plugin-margin",
    run(page) {
      const firstCell = cssRule(page, ".tablewrap.flows th:first-child, .tablewrap.flows td:first-child");
      if (!firstCell || !/padding-left:\s*24px/.test(firstCell)) {
        throw new Error("the flow list starts at 12px while the plugin list starts at 24px");
      }
      const lastCell = cssRule(page, ".tablewrap.flows th:last-child, .tablewrap.flows td:last-child");
      if (!lastCell || !/padding-right:\s*24px/.test(lastCell)) {
        throw new Error("the flow list ends at a different margin than the plugin list");
      }
      const row = functionBody(page, "flowRow");
      if (!row.includes("flowNameText(")) {
        throw new Error("the flow name is not clamped before it reaches the cell");
      }
      if (!/nameButton\.title\s*=\s*shownName/.test(row)) {
        throw new Error("a clamped flow name has no tooltip with the full displayed id");
      }
      const helper = functionBody(page, "flowNameText");
      if (!helper.includes("FLOW_NAME_LIMIT") || !helper.includes("'…'")) {
        throw new Error("the flow name clamp is not ellipsized");
      }
      const limit = page.match(/const FLOW_NAME_LIMIT = (\d+);/);
      if (!limit || Number(limit[1]) !== 30) {
        throw new Error("the flow name limit is not 30 characters");
      }
      return "the flow list uses the plugin list's 24px margins, and a 31+ character id shows 30 characters plus … with the full id in the tooltip";
    },
    mutate(page) {
      return page.replace(
        ".tablewrap.flows th:first-child, .tablewrap.flows td:first-child { padding-left:24px; }",
        ".tablewrap.flows th:first-child, .tablewrap.flows td:first-child { padding-left:12px; }",
      );
    },
  },
  {
    id: "editor-icons-stay-monochrome",
    run(page) {
      const cardIcon = cssRule(page, ".fv4-node-icon");
      if (!cardIcon || !/color:var\(--text\)/.test(cardIcon)) {
        throw new Error("the canvas icon is tinted; icons must stay one ink colour");
      }
      const catalogIcon = cssRule(page, ".fv4-cat-icon");
      if (!catalogIcon || !/color:var\(--text\)/.test(catalogIcon)) {
        throw new Error("the left catalog icon is tinted; icons must stay one ink colour");
      }
      for (const kind of [
        "task",
        "value",
        "region",
        "subflow",
        "recursion",
        "human",
        "wait",
        "opaque",
      ]) {
        if (page.includes(".fv4-icon-" + kind + " {")) {
          throw new Error("the " + kind + " icon still carries a per-kind colour");
        }
      }
      return "the canvas card and the left catalog draw the same icon path in one ink colour, with no per-kind tint";
    },
    mutate(page) {
      return page.replace(
        ".fv4-node-icon { color:var(--text); }",
        ".fv4-node-icon { color:#2f6fed; }",
      );
    },
  },
  {
    id: "flow-page-matches-the-v4-shell",
    run(page) {
      if (!/<section class="card list-card hidden" id="flowPage">/.test(page)) {
        throw new Error("the flow page is not the plugin page's list card");
      }
      const summary = page.indexOf('id="flowSummary"');
      const controls = page.indexOf('class="catalog-controls"', summary);
      const table = page.indexOf('id="flowTableWrap"', controls);
      if (summary < 0 || controls < 0 || table < 0 || summary > controls || controls > table) {
        throw new Error("the 编排 card is not a title followed by its toolbar and list");
      }
      if (!page.slice(summary, controls).includes('id="flowRefresh"')) {
        throw new Error("the refresh icon must sit between the flow summary and the search/actions");
      }
      const tools = page.slice(controls, table);
      for (const needle of ['id="flowQuery"', 'class="catalog-upload"', 'id="flowAdd"', 'id="flowAddMenu"']) {
        if (!tools.includes(needle)) throw new Error("the flow toolbar lost its " + needle);
      }
      if (page.includes("flow-layout") || page.includes("flow-list-card")) {
        throw new Error("the flow list still draws its own card inside the shell");
      }
      for (const stale of ['id="flowLogs"', 'id="flowEditorOpen"']) {
        if (page.includes(stale)) throw new Error("the flow page still carries the v1 control " + stale);
      }
      if (!page.includes('<th scope="col">流名称</th>') || !page.includes('<th scope="col">最新状态</th>')) {
        throw new Error("the roster lost the 流名称 or 最新状态 header");
      }
      if (!page.includes('id="flowRows"')) {
        throw new Error("the page lost its definition list");
      }
      // 运行不再是页面/子页签：只剩行内的最新运行状态与暂停/恢复。
      for (const stale of ['id="runPage"', 'id="flowTabRuns"', 'id="flowViewRuns"', 'id="flowViewFlows"', 'id="flowToolsRuns"', 'id="runRows"']) {
        if (page.includes(stale)) throw new Error("the console still carries the removed run view: " + stale);
      }
      const editorAt = page.indexOf('class="flow-editor hidden"');
      if (editorAt < table) {
        throw new Error("the flow editor does not sit after the 编排 card");
      }
      return "the 编排 page is one card with title/toolbar/list and a two-line 最新状态 column; no run page or sub-tab";
    },
    mutate(page) {
      return page.replace(
        'class="card list-card hidden" id="flowPage"',
        'class="orchestration hidden" id="flowPage"',
      );
    },
  },
  {
    id: "flow-editor-is-a-fixed-layer",
    run(page) {
      const layer = cssRule(page, ".flow-editor");
      if (!layer) throw new Error("the editor has no .flow-editor layer rule");
      for (const declaration of ["position:fixed", "inset:0", "display:flex", "flex-direction:column"]) {
        if (!layer.includes(declaration)) {
          throw new Error("the editor layer is missing " + declaration);
        }
      }
      if (!cssRule(page, ".flow-editor.hidden")) {
        throw new Error("closing the editor leaves the fixed layer in the page");
      }
      return "the flow editor opens as a fixed full-screen layer instead of a block under the run list";
    },
    mutate(page) {
      return page.replace(
        ".flow-editor { position:fixed;",
        ".flow-editor { position:absolute;",
      );
    },
  },
  {
    id: "running-run-badge-is-not-success-green",
    run(page) {
      const map = /const RUN_TAG = \{[^}]*\};/.exec(page);
      if (!map || !map[0].includes("running:'info'")) {
        throw new Error("running still uses the success tag class");
      }
      const rule = cssRule(page, ".tag.info");
      if (!rule || !/background:var\(--brand-soft\)/.test(rule) || !/color:var\(--brand\)/.test(rule)) {
        throw new Error("the running tag has no blue style of its own");
      }
      return "running runs use a blue badge; success keeps the green one";
    },
    mutate(page) {
      return page.replace("running:'info'", "running:'on'");
    },
  },
  {
    id: "flow-state-labels-are-chinese",
    run(page) {
      const run = functionBody(page, "runStateTag");
      if (!run.includes("RUN_STATE_TEXT[run.status]")) {
        throw new Error("the run state tag prints the wire state instead of Chinese");
      }
      const node = functionBody(page, "nodeStateTag");
      if (!node.includes("NODE_STATE_TEXT[node.state]")) {
        throw new Error("the node state tag prints the wire state instead of Chinese");
      }
      for (const label of ["排队中", "运行中", "部分成功", "已取消", "跳过", "中断待恢复", "等待填写表单", "等待审批", "等待信号", "journal 达到上限"]) {
        if (!page.includes(label)) throw new Error("the console has no Chinese label " + label);
      }
      return "run, node and pause states read in Chinese";
    },
    mutate(page) {
      return page.replace("RUN_STATE_TEXT[run.status]", "run.status");
    },
  },
  {
    id: "parked-runs-are-cancellable",
    run(page) {
      for (const name of ["runControls", "renderRunGraphActions"]) {
        const body = functionBody(page, name);
        if (!body.includes("run.status === 'parked'")) {
          throw new Error(name + " cannot cancel a parked run");
        }
      }
      return "parked runs can be cancelled from details and the run graph";
    },
    mutate(page) {
      return page.replace(
        "if (cancelBtn) cancelBtn.hidden = !(run && (run.status === 'running' || run.status === 'queued' || run.status === 'parked'));",
        "if (cancelBtn) cancelBtn.hidden = !(run && (run.status === 'running' || run.status === 'queued'));",
      );
    },
  },
  {
    id: "parked-run-tag",
    run(page) {
      const tag = /const RUN_TAG = \{[^}]*\};/.exec(page);
      if (!tag || !tag[0].includes("parked:'warn'")) {
        throw new Error("parked has no run tag class");
      }
      return "parked runs use the waiting tag class";
    },
    mutate(page) {
      return page.replace("parked:'warn'", "parked:'off'");
    },
  },
  {
    id: "parked-run-state-copy",
    run(page) {
      const state = /const RUN_STATE_TEXT = \{[\s\S]*?\};/.exec(page);
      if (!state || !state[0].includes("parked: '等待 Worker/请求'")) {
        throw new Error("parked has no Chinese waiting label");
      }
      return "parked runs show a label covering both workers and requests";
    },
    mutate(page) {
      return page.replace("parked: '等待 Worker/请求'", "parked: '暂停'");
    },
  },
  {
    id: "parked-runs-keep-streaming",
    run(page) {
      const isTerminalStatus = new Function(
        "status",
        "function isTerminalStatus(status) {" + functionBody(page, "isTerminalStatus") +
          "} return isTerminalStatus(status);",
      );
      if (isTerminalStatus("parked")) {
        throw new Error("parked is treated as terminal");
      }
      return "parked runs stay on SSE and polling until they reach a terminal status";
    },
    mutate(page) {
      return page.replace(
        "return status === 'succeeded' || status === 'failed' || status === 'cancelled';",
        "return status === 'succeeded' || status === 'failed' || status === 'cancelled' || status === 'parked';",
      );
    },
  },
  {
    id: "run-dialog-binds-activity-uses",
    run(page) {
      const usesList = new Function(
        "definition",
        "function usesList(definition) {" + functionBody(page, "usesList") +
          "} return usesList(definition);",
      );
      const uses = usesList({
        graph: {
          nodes: [
            { id: "a", kind: "activity", uses: "agent.turn@1" },
            { id: "t", kind: "task", uses: "http.get@1" },
            {
              id: "r",
              kind: "region",
              body: {
                nodes: [{ id: "b", kind: "activity", uses: "agent.turn@1" }],
                edges: [],
              },
            },
          ],
          edges: [],
        },
      });
      if (uses.join(",") !== "agent.turn@1,http.get@1") {
        throw new Error("task/activity uses are not collected: " + uses.join(","));
      }
      return "the run dialog asks bindings for every task and activity use";
    },
    mutate(page) {
      return page.replace(
        "if ((node.kind === 'task' || node.kind === 'activity') && node.uses) {",
        "if (node.kind === 'task' && node.uses) {",
      );
    },
  },
  {
    id: "flow-trigger-column-omits-empty-placeholder",
    run(page) {
      const cell = functionBody(page, "flowTriggerCell");
      if (cell.includes("无自动触发器")) {
        throw new Error("a flow without triggers still writes an empty placeholder");
      }
      return "a flow without triggers shows an empty cell; trigger details live in the chip title (checked separately)";
    },
    mutate(page) {
      return page.replace(
        "  triggers.forEach(function (trigger) {\n    const line = flowEl('div', 'flow-trigger');",
        "  if (!triggers.length) list.appendChild(flowEl('span', 'muted', '无自动触发器'));\n  triggers.forEach(function (trigger) {\n    const line = flowEl('div', 'flow-trigger');",
      );
    },
  },
  {
    id: "flow-trigger-chip-shows-only-the-id",
    run(page) {
      // 触发器的完整语义（kind/cron/tz/every_secs）只进悬停提示，列里只写 id；
      // 否则一条 schedule 的长 cron 就能把右侧操作列挤出可视区。
      const chip = functionBody(page, "triggerChip");
      for (const needle of [
        "const label = trigger.id || trigger.kind",
        "flowEl('button', 'trig trig-edit', label)",
        "trigger.cron",
        "trigger.tz",
        "trigger.every_secs + 's'",
        "detail.join(' · ')",
      ]) {
        if (!chip.includes(needle)) throw new Error("the roster chip lost " + needle);
      }
      if (chip.includes("parts.join(")) {
        throw new Error("the roster chip still writes the whole trigger expression into the cell");
      }
      return "触发器列只写 id（无 id 回退 kind），kind/cron/tz/every_secs 只在悬停提示里";
    },
    mutate(page) {
      return page.replace(
        "flowEl('button', 'trig trig-edit', label)",
        "flowEl('button', 'trig trig-edit', [label, trigger.cron].filter(Boolean).join(' · '))",
      );
    },
  },
  {
    id: "flow-trigger-chip-ellipsis-and-width",
    run(page) {
      // 超长 id 不能把表格撑宽：整列有宽度上限，chip 自己也要能省略。
      const strip = cssRule(page, ".flow-triggers");
      if (!strip || !/max-width:\s*\d/.test(strip)) {
        throw new Error("the trigger strip has no width ceiling; a long id can push the actions column away");
      }
      const label = cssRule(page, ".flow-trigger .trig");
      for (const needle of ["max-width:100%", "overflow:hidden", "text-overflow:ellipsis"]) {
        if (!label || !label.includes(needle)) {
          throw new Error("the trigger chip cannot truncate a long id: " + needle);
        }
      }
      return "触发器列有宽度上限，chip 自身省略超长 id";
    },
    mutate(page) {
      return page.replace(
        "  .flow-trigger .trig { display:block; line-height:20px; max-width:100%; overflow:hidden; text-overflow:ellipsis; }\n",
        "",
      );
    },
  },
  {
    id: "flow-triggers-stack-one-per-line",
    run(page) {
      const strip = cssRule(page, ".flow-triggers");
      if (!strip || !/flex-direction:\s*column/.test(strip)) {
        throw new Error("multiple triggers still share one line");
      }
      return "each trigger takes its own line inside the column";
    },
    mutate(page) {
      return page.replace(
        "  .flow-triggers { display:flex; flex-direction:column;",
        "  .flow-triggers { display:flex; flex-direction:row;",
      );
    },
  },
  {
    id: "flow-list-shows-desc-below-name",
    run(page) {
      const row = functionBody(page, "flowRow");
      for (const needle of [
        "flow.desc",
        "flowDescText(description)",
        "desc.title = description",
        "nameCell.appendChild(desc)",
      ]) {
        if (!row.includes(needle)) throw new Error("flowRow lost " + needle);
      }
      const helper = functionBody(page, "flowDescText");
      for (const needle of ["FLOW_DESC_LIMIT", "slice(0, FLOW_DESC_LIMIT)", "'…'"]) {
        if (!helper.includes(needle)) throw new Error("flowDescText lost " + needle);
      }
      if (!page.includes("const FLOW_DESC_LIMIT = 12;")) {
        throw new Error("the flow description limit is not 12 characters");
      }
      const css = cssRule(page, ".flow-desc");
      if (!css || !css.includes("text-overflow:ellipsis") || !css.includes("overflow:hidden")) {
        throw new Error("the flow description is not clipped inside its cell");
      }
      return "the flow list shows a 12-character description below the flow id with the full text in its tooltip";
    },
    mutate(page) {
      return page.replace("const FLOW_DESC_LIMIT = 12;", "const FLOW_DESC_LIMIT = 13;");
    },
  },
  {
    id: "flow-name-hover-and-delete",
    run(page) {
      const hover = cssRule(page, ".flow-name:hover:not(:disabled)");
      if (!hover || !/background:\s*none/.test(hover) || !/text-decoration:\s*underline/.test(hover)) {
        throw new Error("the flow name still inherits the primary button's hover fill");
      }
      if (page.includes(".flow-name:hover {")) {
        throw new Error("the bare flow-name hover rule is back");
      }
      const del = functionBody(page, "deleteFlow");
      for (const needle of ["confirmAction(", "'/api/v1/flows/' + encodeURIComponent(flow.id)", "undefined, 'DELETE'"]) {
        if (!del.includes(needle)) throw new Error("the row delete is not wired: " + needle);
      }
      return "the name only underlines on hover and the row deletes through the confirmed v4 API call";
    },
    mutate(page) {
      return page.replace(".flow-name:hover:not(:disabled) {", ".flow-name:hover {");
    },
  },
  {
    id: "run-dialog-scrolls-only-the-body",
    run(page) {
      const panel = cssRule(page, ".modal .panel.run-dialog");
      if (!panel || !/display:\s*flex/.test(panel) || !/overflow:\s*hidden/.test(panel)) {
        throw new Error("the run dialog keeps its own outer scrollbar");
      }
      const body = cssRule(page, ".run-dialog .dialog-body");
      if (!body || !/flex:1 1 auto/.test(body) || !/overflow-y:auto/.test(body) || /max-height/.test(body)) {
        throw new Error("the run dialog body is not the only scrolling region");
      }
      const preview = cssRule(page, ".preview");
      if (!preview || !/white-space:pre-wrap/.test(preview) || /text-overflow/.test(preview)) {
        throw new Error("a step result is still ellipsised instead of shown whole");
      }
      return "only the run dialog body scrolls and the step result wraps in full";
    },
    mutate(page) {
      return page.replace(
        "  .preview { margin-top:6px;",
        "  .preview { text-overflow:ellipsis; white-space:nowrap; margin-top:6px;",
      );
    },
  },
  {
    id: "run-partial-note-has-space-and-no-verdict",
    run(page) {
      const note = cssRule(page, ".run-note");
      if (!note || !/margin:\s*12px 0 10px/.test(note)) {
        throw new Error("the partial note is still cramped under the yellow state tag");
      }
      const result = functionBody(page, "runResult");
      if (result.includes("因此不是完整成功")) {
        throw new Error("the partial note still repeats the verdict in words");
      }
      if (!result.includes("个步骤失败、") || !result.includes("个跳过。")) {
        throw new Error("the partial note lost its failure/skip counts");
      }
      return "the partial note has breathing room and states only the counts";
    },
    mutate(page) {
      return page.replace(
        "  .run-note { margin:12px 0 10px; padding:",
        "  .run-note { margin:0 0 10px; padding:",
      );
    },
  },
  {
    id: "run-history-has-a-graph-entry",
    run(page) {
      const history = functionBody(page, "renderRunHistory");
      if (!history.includes("icon: 'graph'")) {
        throw new Error("the run history row has no graph entry");
      }
      if (!history.includes("openRunGraph(run)")) {
        throw new Error("the graph icon does not open the run graph");
      }
      if (!history.includes("icon: 'detail'")) {
        throw new Error("the detail (eye) entry disappeared");
      }
      return "the run history row keeps the eye and adds a graph entry";
    },
    mutate(page) {
      return page.replace(
        "icon: 'graph', label: '查看运行图 '",
        "icon: 'detail', label: '查看运行图 '",
      );
    },
  },
  {
    id: "run-graph-controls-runs-without-editing",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const end = page.indexOf("})(typeof globalThis", start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const canvas = page.slice(start, end);
      if (!canvas.includes("['frg-node', 'is-' + state]")) {
        throw new Error("run nodes must use the read-only frg-node classes");
      }
      if (canvas.includes("fv4-node-tools") || canvas.includes("delete-selection")) {
        throw new Error("the run canvas kept an editing tool");
      }
      // 图页可以操作 run（#906），但只能走弹框那套共享 helper。
      const render = functionBody(page, "renderRunGraph");
      if (!render.includes("frg-pause-action") || !render.includes("runGraphContinue()")) {
        throw new Error("the pause hint has no 继续 / 审批 action");
      }
      const cont = functionBody(page, "openRunContinue");
      if (!cont.includes("pausePanel(run, RUN_GRAPH && RUN_GRAPH.definition)")) {
        throw new Error("the continue dialog does not reuse the pause form");
      }
      const panel = functionBody(page, "renderRunGraphPanel");
      if (panel.includes("flowPost(")) {
        throw new Error("the graph drawer posts its own control requests");
      }
      if (!panel.includes("retryRunFromNode(state.run, nodeId)")) {
        throw new Error("a failed node cannot be retried from the graph");
      }
      return "the graph drives runs through the shared helpers and never edits the flow";
    },
    mutate(page) {
      return page.replace(
        "  dialog.body.appendChild(pausePanel(run, RUN_GRAPH && RUN_GRAPH.definition));",
        "  dialog.body.appendChild(document.createElement('div'));",
      );
    },
  },
  {
    id: "run-graph-actions-refresh-every-view",
    run(page) {
      for (const name of ["actRun", "controlDone", "controlFailed"]) {
        const body = functionBody(page, name);
        if (!body.includes("refreshRunGraph()")) {
          throw new Error(name + " does not refresh the graph after acting");
        }
      }
      const del = functionBody(page, "deleteRun");
      if (!del.includes("closeRunGraph()")) {
        throw new Error("deleting the open run leaves the graph on a missing run");
      }
      // 继续弹框是独立 DOM，图页轮询只重画标题与画布，不会把里面填了一半的
      // 表单清掉。
      const refresh = functionBody(page, "refreshRunGraph");
      if (refresh.includes("RUN_CONTINUE")) {
        throw new Error("the graph poll touches the continue dialog");
      }
      const actions = functionBody(page, "renderRunGraphActions");
      if (!actions.includes("isTerminalStatus(run.status)")) {
        throw new Error("the header actions ignore the run status");
      }
      return "acting on a run refreshes the graph and the continue form survives";
    },
    mutate(page) {
      return page.replace(
        "      if (RUN_GRAPH && RUN_GRAPH.id === run.run_id) closeRunGraph();",
        "",
      );
    },
  },
  {
    id: "run-graph-node-panel-shows-input-and-output",
    run(page) {
      const input = functionBody(page, "inputTabBody");
      if (!input.includes("node.input_blob")) {
        throw new Error("the input tab does not handle blob inputs");
      }
      if (!input.includes("openFullOutput(run, node.input_blob, '完整输入')")) {
        throw new Error("blob input has no full-value action");
      }
      if (!input.includes("这条运行没有可显示的输入")) {
        throw new Error("missing inputs must explain the failed/old record");
      }
      const output = functionBody(page, "outputTabBody");
      if (!output.includes("appendOutputBlocks(container, run, node")) {
        throw new Error("the output tab must reuse appendOutputBlocks");
      }
      return "the node panel shows input (inline/blob) and the shared output blocks";
    },
    mutate(page) {
      return page.replace(
        "openFullOutput(run, node.input_blob, '完整输入')",
        "openFullOutput(run, node.input_blob, '完整输出')",
      );
    },
  },
  {
    id: "run-graph-shares-the-run-stream",
    run(page) {
      const target = functionBody(page, "activeRunView");
      if (!target.includes("RUN_GRAPH")) {
        throw new Error("the graph is not a run-stream target");
      }
      const frame = functionBody(page, "handleRunFrame");
      if (!frame.includes("activeRunView(state.id)")) {
        throw new Error("handleRunFrame does not resolve the active run view");
      }
      if (!frame.includes("refreshRunGraph()")) {
        throw new Error("the graph does not refresh from the shared stream");
      }
      return "the run graph reuses the single run stream";
    },
    mutate(page) {
      return page.replace(
        "  if (RUN_GRAPH && RUN_GRAPH.id === runId) return RUN_GRAPH;\n",
        "",
      );
    },
  },
  {
    id: "run-graph-status-colors-and-legend",
    run(page) {
      const succeeded = cssRule(page, ".frg-node.is-succeeded .frg-box");
      const failed = cssRule(page, ".frg-node.is-failed .frg-box");
      const started = cssRule(page, ".frg-node.is-started .frg-box");
      if (!succeeded || !succeeded.includes("var(--ok)")) {
        throw new Error("a succeeded node is not green");
      }
      if (!failed || !failed.includes("var(--danger)")) {
        throw new Error("a failed node is not red");
      }
      if (!started || !started.includes("var(--brand)")) {
        throw new Error("a running node is not blue");
      }
      const edge = cssRule(page, ".frg-edge.is-started .frg-edge-line");
      if (!edge || !edge.includes("animation:")) {
        throw new Error("a running edge does not animate");
      }
      const legend = (page.match(/frg-legend-item/g) || []).length;
      if (legend < 6) throw new Error("the legend lost a state");
      return "node/edge colors and the six-state legend are wired";
    },
    mutate(page) {
      return page.replace(
        ".frg-node.is-failed .frg-box { fill:#fff; stroke:var(--danger); }",
        ".frg-node.is-failed .frg-box { fill:#fff; stroke:#999; }",
      );
    },
  },
  {
    id: "run-graph-canvas-renders-status",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      if (!canvas) throw new Error("the run canvas module exports nothing");
      const definition = {
        graph: {
          nodes: [
            { id: "start", kind: "value" },
            { id: "fetch", kind: "task", uses: "http.get@1" },
            { id: "after", kind: "task", uses: "http.post@1" },
          ],
          edges: [
            { from: "start", to: "fetch" },
            { from: "fetch", to: "after" },
          ],
        },
        layout: { positions: { start: { x: 0, y: 0 }, fetch: { x: 240, y: 0 }, after: { x: 480, y: 0 } } },
      };
      const run = { nodes: { start: { state: "succeeded" }, fetch: { state: "failed" }, after: { state: "idle" } } };
      const rendered = canvas.render(definition, run, "fetch");
      if (!rendered.html.includes("frg-node is-succeeded")) {
        throw new Error("a succeeded node lost its status class");
      }
      if (!rendered.html.includes("frg-node is-failed")) {
        throw new Error("a failed node lost its status class");
      }
      if (!rendered.html.includes("is-selected")) {
        throw new Error("the selected node is not marked");
      }
      // 选中用一圈细浅蓝，不靠浏览器默认的黑色 focus 框（#906）。
      if (!rendered.html.includes("frg-select-ring")) {
        throw new Error("the selected node has no light-blue ring");
      }
      const ring = cssRule(page, ".frg-select-ring");
      if (!ring || !ring.includes("#a8c7ff")) {
        throw new Error("the selection ring is not thin light blue");
      }
      if (!page.includes(".frg-node:focus { outline:none; }")) {
        throw new Error("the black focus outline is still there");
      }
      if (!rendered.html.includes("frg-edge is-succeeded")) {
        throw new Error("the edge from the succeeded node is not green");
      }
      if (!rendered.html.includes("frg-edge is-failed")) {
        throw new Error("the edge from the failed node is not red");
      }
      const bounds = canvas.bounds(rendered.boxes);
      if (!bounds || bounds.w !== 670) throw new Error("the canvas bounds are wrong");
      return "the run canvas renders node/edge status and selection";
    },
    mutate(page) {
      return page.replace(
        "var classes = ['frg-node', 'is-' + state];",
        "var classes = ['frg-node', 'is-idle'];",
      );
    },
  },
  {
    id: "run-graph-knows-activity-nodes",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      if (!canvas) throw new Error("the run canvas module exports nothing");
      if (canvas.kindLabel("activity") !== "持久活动") {
        throw new Error("activity has no kind label");
      }
      const definition = {
        graph: {
          nodes: [{ id: "worker", kind: "activity", uses: "agent.turn@1" }],
          edges: [],
        },
        layout: { positions: { worker: { x: 0, y: 0 } } },
      };
      const rendered = canvas.render(
        definition,
        { nodes: { worker: { state: "started" } } },
        null,
      );
      if (!rendered.html.includes("持久活动")) throw new Error("activity has no visible label");
      return "the run graph labels activity nodes";
    },
    mutate(page) {
      return page.replace(
        "    task: '任务',\n    activity: '持久活动',",
        "    task: '任务',\n    activity: '任务',",
      );
    },
  },
  {
    id: "run-graph-activity-uses",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      if (!canvas) throw new Error("the run canvas module exports nothing");
      const definition = {
        graph: {
          nodes: [{ id: "worker", kind: "activity", uses: "agent.turn@1" }],
          edges: [],
        },
        layout: { positions: { worker: { x: 0, y: 0 } } },
      };
      const rendered = canvas.render(
        definition,
        { nodes: { worker: { state: "started" } } },
        null,
      );
      if (!rendered.html.includes("agent.turn@1")) throw new Error("activity hides its uses");
      return "the run graph draws the activity uses subtitle";
    },
    mutate(page) {
      return page.replace(
        "if (node.kind === 'task' || node.kind === 'activity') return node.uses || '(未选能力)';",
        "if (node.kind === 'task') return node.uses || '(未选能力)';",
      );
    },
  },
  {
    id: "run-graph-activity-icon",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      if (!canvas) throw new Error("the run canvas module exports nothing");
      const definition = {
        graph: {
          nodes: [{ id: "worker", kind: "activity", uses: "agent.turn@1" }],
          edges: [],
        },
        layout: { positions: { worker: { x: 0, y: 0 } } },
      };
      const rendered = canvas.render(
        definition,
        { nodes: { worker: { state: "started" } } },
        null,
      );
      if (!rendered.html.includes("M3 12h4l2-5 4 10 2-5h6")) {
        throw new Error("activity does not use the shared icon");
      }
      return "the run graph draws the shared activity icon";
    },
    mutate(page) {
      return page.replace(
        "  // 颜色只由状态决定。运行图不共享编辑器状态，所以路径抄一份。\n  var NODE_ICONS = {\n    task: 'M13 3 5 14h5l-1 7 8-11h-5l1-7',\n    activity: 'M3 12h4l2-5 4 10 2-5h6',",
        "  // 颜色只由状态决定。运行图不共享编辑器状态，所以路径抄一份。\n  var NODE_ICONS = {\n    task: 'M13 3 5 14h5l-1 7 8-11h-5l1-7',\n    activity: 'M13 3 5 14h5l-1 7 8-11h-5l1-7',",
      );
    },
  },
  {
    id: "run-graph-nodes-show-duration",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      const definition = {
        graph: {
          nodes: [{ id: "a", kind: "task", uses: "http.get@1" }],
          edges: [],
        },
        layout: { positions: { a: { x: 0, y: 0 } } },
      };
      const run = {
        nodes: {
          a: {
            state: "succeeded",
            started_at: "2026-12-08T00:00:00Z",
            finished_at: "2026-12-08T00:00:01.500Z",
          },
        },
      };
      const rendered = canvas.render(definition, run, null, { path: [], iteration: {} });
      if (!rendered.html.includes("frg-duration")) {
        throw new Error("the run graph card does not show a duration");
      }
      if (!rendered.html.includes("1.5s")) {
        throw new Error("the run graph duration is not the started/finished delta");
      }
      if (!cssRule(page, ".frg-duration")) {
        throw new Error("the duration text has no style");
      }
      return "a run graph card shows the node's started/finished duration";
    },
    mutate(page) {
      return page.replace("frg-duration", "frg-duration-off");
    },
  },
  {
    id: "run-graph-drills-into-composite-nodes",
    run(page) {
      const canvasStart = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const canvasEnd = page.indexOf(marker, canvasStart);
      if (canvasStart < 0 || canvasEnd < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(canvasStart, canvasEnd + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      const definition = {
        graph: {
          nodes: [
            {
              id: "io",
              kind: "region",
              body: {
                nodes: [{ id: "work", kind: "task", uses: "http.get@1" }],
                edges: [],
              },
            },
          ],
          edges: [],
        },
      };
      if (canvas.bodyAt(definition, []).nodes.length !== 1) {
        throw new Error("the root body lost its nodes");
      }
      const inner = canvas.bodyAt(definition, ["io"]);
      if (inner.nodes.length !== 1 || inner.nodes[0].id !== "work") {
        throw new Error("drilling into a region does not show its body");
      }
      if (!canvas.drillable(definition.graph.nodes[0])) {
        throw new Error("a region with a body is not drillable");
      }
      const html = functionBody(page, "runGraphCanvasHtml");
      if (!html.includes("path: state.path")) {
        throw new Error("the canvas does not receive the drill path");
      }
      const crumbs = functionBody(page, "renderRunGraphCrumbs");
      if (!crumbs.includes("leaveRunGraphTo")) {
        throw new Error("the breadcrumb cannot go back up");
      }
      const enter = functionBody(page, "enterRunGraphNode");
      if (!enter.includes("state.path = path.concat([nodeId])")) {
        throw new Error("entering a composite node does not extend the path");
      }
      return "the graph drills into region/recursion bodies and keeps a breadcrumb";
    },
    mutate(page) {
      return page.replace(
        "path: state.path || [],\n    iteration: state.iteration || {}",
        "path: [],\n    iteration: {}",
      );
    },
  },
  {
    id: "run-graph-honors-saved-fold",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      const definition = {
        graph: {
          nodes: [
            {
              id: "io",
              kind: "region",
              mode: "sequence",
              body: {
                nodes: [
                  { id: "a", kind: "task", uses: "http.get@1" },
                  { id: "b", kind: "value" },
                ],
                edges: [{ from: "a", to: "b" }],
              },
            },
            { id: "tail", kind: "task", uses: "http.post@1" },
          ],
          edges: [{ from: "io", to: "tail" }],
        },
        layout: {
          positions: {
            io: { x: 0, y: 0 },
            a: { x: 40, y: 80 },
            b: { x: 300, y: 80 },
            tail: { x: 700, y: 0 },
          },
        },
      };
      const run = {
        nodes: {
          io: { state: "started" },
          a: { state: "succeeded" },
          b: { state: "succeeded" },
          tail: { state: "idle" },
        },
      };
      // 保存时是展开的：查看图也要展开 —— 画框、子节点在位、连线接框边。
      const expanded = canvas.render(definition, run, null, { path: [], iteration: {} });
      if (!expanded.html.includes("frg-frame")) {
        throw new Error("an expanded container is still a plain card in the run graph");
      }
      if (!expanded.html.includes('data-frg-node="a"')) {
        throw new Error("the body of an expanded container is not drawn");
      }
      if (!expanded.frames || expanded.frames.length !== 1) {
        throw new Error("the expanded container has no frame box");
      }
      const frame = expanded.frames[0];
      const inner = expanded.boxes.a;
      if (!(inner.x >= frame.x && inner.y >= frame.y && inner.x + inner.w <= frame.x + frame.w)) {
        throw new Error("the frame does not wrap its body");
      }
      if (JSON.stringify(expanded.paths.a) !== JSON.stringify(["io"])) {
        throw new Error("a body node does not know which layer it belongs to");
      }
      // 保存时是折叠的：查看图就只画那张卡片，双击照旧下钻。
      definition.layout.folded = ["io"];
      const folded = canvas.render(definition, run, null, { path: [], iteration: {} });
      if (folded.html.includes("frg-frame")) {
        throw new Error("a container saved as folded is expanded in the run graph");
      }
      if (folded.html.includes('data-frg-node="a"')) {
        throw new Error("a folded container still draws its body");
      }
      if (!folded.html.includes('data-frg-node="io"')) {
        throw new Error("a folded container lost its card");
      }
      return "the run graph shows containers expanded or folded as they were saved";
    },
    mutate(page) {
      return page.replace(
        "if (folded.indexOf(node.id) >= 0) return null;",
        "if (false) return null;",
      );
    },
  },
  {
    id: "run-graph-has-navigator-map",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      if (typeof canvas.minimap !== "function") {
        throw new Error("the run canvas has no minimap model");
      }
      if (!page.includes('id="frgMini"')) {
        throw new Error("the run graph page has no navigator map element");
      }
      if (!cssRule(page, ".frg-mini")) {
        throw new Error("the navigator map is not styled");
      }
      const render = functionBody(page, "renderRunGraphMinimap");
      if (!render.includes("FlowRunCanvas.minimap")) {
        throw new Error("the navigator map does not come from the run canvas model");
      }
      const jump = functionBody(page, "runGraphMinimapWorld");
      if (!jump.includes("viewBox")) {
        throw new Error("clicking the navigator map does not map back to world coordinates");
      }
      const boxes = { a: { x: 0, y: 0, w: 190, h: 64 }, b: { x: 400, y: 0, w: 190, h: 64 } };
      const view = canvas.minimap(boxes, { x: -100, y: 0, zoom: 2 }, { width: 900, height: 600 });
      if (!view) throw new Error("the navigator map has no model");
      if (view.rect.x !== 50 || view.rect.w !== 450) {
        throw new Error("the navigator map does not track the viewport");
      }
      if (view.nodes.length !== 2) throw new Error("the navigator map lost a node");
      if (!(view.view.w > view.rect.w)) {
        throw new Error("the navigator map view is not bigger than the viewport");
      }
      return "the run graph has a navigator map that follows the viewport";
    },
    mutate(page) {
      return page.replace(
        "x: -(viewport ? viewport.x : 0) / zoom,",
        "x: 0,",
      );
    },
  },
  {
    id: "run-graph-zoom-is-granular",
    run(page) {
      for (const needle of ["zoomRunGraphBy(1.25)", "zoomRunGraphBy(0.8)", "onclick=\"fitRunGraph()\""]) {
        if (!page.includes(needle)) {
          throw new Error("the run graph is missing a zoom control: " + needle);
        }
      }
      const zoom = functionBody(page, "zoomRunGraph");
      if (!zoom.includes("RUN_GRAPH_ZOOM_MIN") || !zoom.includes("RUN_GRAPH_ZOOM_MAX")) {
        throw new Error("zooming has no bounds");
      }
      if (!zoom.includes("px - (px - viewport.x) * ratio")) {
        throw new Error("zooming does not stay anchored on the pointer");
      }
      if (!page.includes("event.deltaMode === 1 ? 16")) {
        throw new Error("the wheel delta is not normalised across devices");
      }
      if (!page.includes("event.key === '+'")) {
        throw new Error("the +/-/0 keyboard shortcuts are missing");
      }
      return "the run graph zooms in fine steps, from buttons, wheel and keyboard";
    },
    mutate(page) {
      return page.replace(
        "Math.min(RUN_GRAPH_ZOOM_MAX, viewport.zoom * factor)",
        "viewport.zoom * factor",
      );
    },
  },
  {
    id: "run-graph-scrolls-with-keys-and-wheel",
    run(page) {
      const bind = functionBody(page, "bindRunGraphCanvas");
      for (const needle of [
        "event.key === 'ArrowLeft'",
        "event.key === 'ArrowRight'",
        "event.key === 'ArrowUp'",
        "event.key === 'ArrowDown'",
        "event.shiftKey",
        "event.ctrlKey || event.metaKey",
        ".viewport.x -= event.deltaX",
        ".viewport.y -= event.deltaY",
      ]) {
        if (!bind.includes(needle)) {
          throw new Error("the run graph is missing scroll handling: " + needle);
        }
      }
      if (!bind.includes("applyRunGraphViewport()")) {
        throw new Error("wheel/arrow scrolling does not move the viewport");
      }
      return "the graph pans with wheel, Shift/Ctrl and arrow keys";
    },
    mutate(page) {
      return page.replaceAll("event.key === 'ArrowLeft'", "event.key === 'Left'");
    },
  },
  {
    id: "run-graph-inline-expansion-keeps-interactions",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      const definition = {
        graph: {
          nodes: [
            {
              id: "loop",
              kind: "recursion",
              mode: "iterate",
              body: {
                nodes: [{ id: "step", kind: "task", uses: "http.get@1" }],
                edges: [],
              },
            },
          ],
          edges: [],
        },
        layout: { positions: { loop: { x: 0, y: 0 }, step: { x: 40, y: 80 } } },
      };
      // 展开的框也能双击进去：和折叠的卡片同一套交互。
      const rendered = canvas.render(definition, { nodes: {} }, null, { path: [], iteration: {} });
      if (!rendered.html.includes('data-frg-drill="body"')) {
        throw new Error("an expanded frame cannot be drilled into by double click");
      }
      // 展开的递归要能选帧：选择器覆盖「看得见的」产帧容器。
      if (typeof canvas.visibleFrameOwners !== "function") {
        throw new Error("the canvas cannot list the frame producers in view");
      }
      const owners = canvas.visibleFrameOwners(definition, []);
      if (owners.length !== 1 || owners[0].node.id !== "loop" || owners[0].path.length !== 0) {
        throw new Error("an expanded loop is missing from the frame selectors");
      }
      // 展开体里的子流双击要按它自己那层找定义节点，否则打不开子 run。
      const bind = functionBody(page, "bindRunGraphCanvas");
      if (!bind.includes("runGraphNodePath")) {
        throw new Error("double-click resolves the node against the drill path, not its own layer");
      }
      return "inline expansion keeps drilling, frame selection and double click working";
    },
    mutate(page) {
      return page.replace(
        "        RUN_GRAPH.definition, runGraphNodePath(RUN_GRAPH, id));",
        "        RUN_GRAPH.definition, RUN_GRAPH.path || []);",
      );
    },
  },
  {
    id: "run-graph-counts-recursion-frames",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      const definition = {
        graph: {
          nodes: [
            { id: "loop", kind: "recursion", mode: "iterate", max: 200 },
            { id: "plain", kind: "task", uses: "http.get@1" },
          ],
          edges: [],
        },
      };
      const run = {
        nodes: {
          loop: { state: "started" },
          "loop#1/step": { state: "succeeded" },
          "loop#7/step": { state: "failed" },
        },
      };
      const frames = canvas.iterations(run, definition, [], {}, "loop");
      if (frames.join(",") !== "1,7") {
        throw new Error("the recursion frames are not counted: " + JSON.stringify(frames));
      }
      const text = canvas.iterationText(run, definition, [], {}, definition.graph.nodes[0]);
      if (text !== "2 / 200") {
        throw new Error("the loop badge is not count/limit: " + text);
      }
      if (canvas.eventKeyAt(run, definition, ["loop"], { loop: 7 }, "step") !== "loop#7/step") {
        throw new Error("the subflow/child event key is not frame-qualified");
      }
      if (canvas.eventKeyAt(run, definition, ["loop"], { loop: "all" }, "step") !== "loop#7/step") {
        throw new Error("a merged view must fall back to the latest frame");
      }
      if (canvas.stateAt(run, definition, ["loop"], { loop: 7 }, "step") !== "failed") {
        throw new Error("the per-frame state does not win over the merged one");
      }
      if (canvas.stateAt(run, definition, ["loop"], { loop: 1 }, "step") !== "succeeded") {
        throw new Error("switching the frame does not switch the state");
      }
      // 祖先选「全部」时，内在那一层的帧号仍然生效：不能把每一次实例混在一起。
      const nestedRun = {
        nodes: {
          "outer#1/inner#1/leaf": { state: "succeeded" },
          "outer#1/inner#2/leaf": { state: "failed" },
        },
      };
      const nested = {
        graph: {
          nodes: [{
            id: "outer",
            kind: "recursion",
            body: {
              nodes: [{
                id: "inner",
                kind: "recursion",
                body: { nodes: [{ id: "leaf", kind: "value" }], edges: [] },
              }],
              edges: [],
            },
          }],
          edges: [],
        },
      };
      const inside = ["outer", "inner"];
      if (canvas.stateAt(nestedRun, nested, inside, { outer: "all", inner: 1 }, "leaf") !== "succeeded") {
        throw new Error("a specific inner frame is ignored when an ancestor is merged");
      }
      if (canvas.stateAt(nestedRun, nested, inside, { outer: "all", inner: 2 }, "leaf") !== "failed") {
        throw new Error("the inner frame does not select its own instance");
      }
      // region 的 map/loop 模式也会给 key 加帧段（`m#1/step`），和 recursion 一样
      // 要算「会产帧的祖先」；parallel/sequence 不算。
      const regionDef = {
        graph: {
          nodes: [
            { id: "m", kind: "region", mode: "map", body: { nodes: [{ id: "step", kind: "value" }], edges: [] } },
            { id: "p", kind: "region", mode: "parallel", body: { nodes: [], edges: [] } },
            { id: "rec", kind: "recursion", body: { nodes: [], edges: [] } },
          ],
        },
      };
      const owners = function (path) {
        return canvas.frameOwners(regionDef, path).map(function (entry) { return entry.node.id; }).join(",");
      };
      if (owners(["m"]) !== "m") throw new Error("a map region is not a frame owner: " + owners(["m"]));
      if (owners(["p"]) !== "") throw new Error("a parallel region was counted as a frame owner");
      if (owners(["rec"]) !== "rec") throw new Error("a recursion is not a frame owner");
      if (owners(["m", "p"]) !== "m") throw new Error("a nested parallel region was counted");
      if (canvas.eventKeyAt(nestedRun, nested, inside, { outer: 1, inner: 2 }, "leaf") !== "outer#1/inner#2/leaf") {
        throw new Error("nested frames are not chained in the event key");
      }
      const rendered = canvas.render(definition, run, null, { path: [], iteration: {} });
      if (!rendered.html.includes("frg-count")) {
        throw new Error("the canvas does not print the iteration count");
      }
      if (!rendered.html.includes("2 / 200")) {
        throw new Error("the canvas count is not count/limit");
      }
      return "recursion nodes print count/limit and per-frame state wins";
    },
    mutate(page) {
      return page.replace(
        "var badge = iterationText(run, definition, layer.path, iteration, node);",
        "var badge = '';",
      );
    },
  },
  {
    id: "the-input-tab-reads-the-recorded-dispatch-context",
    run(page) {
      // journal 记了 /frame、/item、/index（#913）：面板必须先看 node.frame，
      // 而不是一律回「本轮循环上下文没有记录」。
      const source = functionBody(page, "pointerSource");
      if (!source.includes("nodeView.frame !== undefined")) {
        throw new Error("the input tab ignores the recorded dispatch context");
      }
      if (!source.includes("frame_preview")) {
        throw new Error("a blob-backed context shows no preview");
      }
      if (!source.includes("旧 journal")) {
        throw new Error("an old run is not distinguished from a missing record");
      }
      const inputs = functionBody(page, "inputSources");
      if (!inputs.includes("nodeView")) {
        throw new Error("inputSources does not pass the node view");
      }
      const tab = functionBody(page, "inputTabBody");
      if (!tab.includes("definitionNode, node)")) {
        throw new Error("the input tab does not pass the node view");
      }
      return "the input tab resolves /frame, /item, /index from the journal";
    },
    mutate(page) {
      return page.replace(
        "      var context = nodeView && nodeView.frame !== undefined ? nodeView.frame : null;",
        "      var context = null;",
      );
    },
  },
  {
    id: "a-list-row-is-never-an-unchanged-projection",
    run(page) {
      // 判定集中在 projectionUnchanged（#916）：列表行的 nodes 是空对象，不能算
      // 完整投影；图页与运行详情都走这一条。
      const body = functionBody(page, "projectionUnchanged");
      if (!body.includes("Object.keys(previous.nodes).length > 0")) {
        throw new Error("an empty node map counts as a complete projection");
      }
      for (const name of ["refreshRunGraph", "refreshRunDialog"]) {
        if (!functionBody(page, name).includes("projectionUnchanged(")) {
          throw new Error(name + " does not use the shared projection check");
        }
      }
      return "list rows never count as an unchanged projection";
    },
    mutate(page) {
      return page.replace(
        "Object.keys(previous.nodes).length > 0 &&",
        "",
      );
    },
  },
  {
    id: "run-detail-poll-does-not-clear-the-form",
    run(page) {
      const refresh = functionBody(page, "refreshRunDialog");
      if (!refresh.includes("projectionUnchanged(")) {
        throw new Error("the run dialog rebuilds on every poll");
      }
      if (!refresh.includes("if (!unchanged)")) {
        throw new Error("the dialog does not skip an unchanged projection");
      }
      const shared = functionBody(page, "projectionUnchanged");
      if (!shared.includes("JSON.stringify(previous.form || null)")) {
        throw new Error("a pause form arriving later does not rebuild the dialog");
      }
      if (!shared.includes("wait_id")) {
        throw new Error("the dialog signature ignores the pause token");
      }
      return "the run dialog keeps a stable form while the poll runs";
    },
    mutate(page) {
      return page.replace(
        "    if (!unchanged) {\n      mergeRunIntoList(run);",
        "    if (true) {\n      mergeRunIntoList(run);",
      );
    },
  },
  {
    id: "run-graph-poll-does-not-churn-the-header",
    run(page) {
      // 轮询每秒都会 render；暂停提示与「继续」按钮必须按内容签名重建，否则
      // 点击会落在刚被替换掉的节点上（#909）。
      const render = functionBody(page, "renderRunGraph");
      if (!render.includes("pause.dataset.pauseSignature !== signature")) {
        throw new Error("the pause hint is rebuilt on every poll");
      }
      if (!render.includes("run.pause_node")) {
        throw new Error("the pause signature ignores the paused node");
      }
      // 投影没变就不重画。
      const refresh = functionBody(page, "refreshRunGraph");
      if (!refresh.includes("projectionUnchanged(")) {
        throw new Error("the poll redraws an unchanged projection");
      }
      if (!refresh.includes("if (unchanged) {")) {
        throw new Error("the unchanged projection is not skipped");
      }
      if (!refresh.includes("tickDurations()")) {
        throw new Error("an unchanged projection does not refresh running durations");
      }
      // 动作成功要收掉继续弹框；失败保持打开。
      const done = functionBody(page, "controlDone");
      if (!done.includes("closeRunContinue()")) {
        throw new Error("a successful control action leaves the continue dialog open");
      }
      const close = functionBody(page, "closeRunContinue");
      if (!close.includes("dialog.close()")) {
        throw new Error("closeRunContinue does not close the dialog");
      }
      return "the graph header is stable under the 1s poll and the dialog closes on success";
    },
    mutate(page) {
      return page.replace(
        "    if (pause.dataset.pauseSignature !== signature) {",
        "    if (true) {",
      );
    },
  },
  {
    id: "opening-a-run-view-closes-the-history-dialog",
    run(page) {
      // 运行记录弹框是选择器：打开图或运行详情后不能继续压在上面（#908）。
      for (const name of ["openRunGraph", "openRunDetail"]) {
        const body = functionBody(page, name);
        if (!body.includes("RUN_HISTORY.dialog.close()")) {
          throw new Error(name + " leaves the run history dialog open");
        }
      }
      return "the run views close the run history chooser";
    },
    mutate(page) {
      return page.replace(
        "  if (RUN_HISTORY) RUN_HISTORY.dialog.close();\n  // 运行详情弹框和运行图共用一条 run 事件流：先关掉另一侧，避免两条流。",
        "  // 运行详情弹框和运行图共用一条 run 事件流：先关掉另一侧，避免两条流。",
      );
    },
  },
  {
    id: "pause-forms-submit-from-any-surface",
    run(page) {
      // 提交人工表单 / 中断裁决只能从调用方给的面板里找 DOM：从运行图的继续
      // 弹框提交时 RUN_DIALOG 是 null，依赖它就会报 "reading 'dialog'"（#908）。
      for (const name of ["submitRunForm", "recoverRun"]) {
        const body = functionBody(page, name);
        if (body.includes("RUN_DIALOG.")) {
          throw new Error(name + " still reads the run dialog directly");
        }
        if (!body.includes("panel")) {
          throw new Error(name + " does not take the pause panel");
        }
      }
      const panel = functionBody(page, "pausePanel");
      if (!panel.includes("submitRunForm(run, panel)")) {
        throw new Error("the human form does not pass its panel");
      }
      if (!panel.includes("recoverRun(run, panel)")) {
        throw new Error("the recover form does not pass its panel");
      }
      const submit = functionBody(page, "submitRunForm");
      if (!submit.includes("没有可提交的表单")) {
        throw new Error("a missing form is not reported readably");
      }
      return "pause forms submit from the graph dialog as well as the run dialog";
    },
    mutate(page) {
      return page.replace(
        "    values = gatherFormValues(form);",
        "    values = gatherFormValues(RUN_DIALOG.dialog.body);",
      );
    },
  },
  {
    id: "wait-signal-values-are-typed-and-previewed",
    run(page) {
      const payload = functionBody(page, "signalPayloadFromForm");
      for (const needle of [
        "schema && schema.properties",
        "type === 'number' || type === 'integer'",
        "需要数字，收到",
        "type === 'boolean'",
      ]) {
        if (!payload.includes(needle)) throw new Error("signalPayloadFromForm lost " + needle);
      }
      const submit = functionBody(page, "signalRunForm");
      if (!submit.includes("run.signal_schema")) {
        throw new Error("the signal form ignores its derived schema");
      }
      if (!submit.includes("runError(error.message)")) {
        throw new Error("an invalid signal value is not reported");
      }
      if (!submit.includes("return;")) {
        throw new Error("an invalid signal value is still submitted");
      }
      const preview = functionBody(page, "mountSignalPreview");
      if (!preview.includes("将提交")) {
        throw new Error("the signal form has no payload preview");
      }
      const panel = functionBody(page, "pausePanel");
      if (!panel.includes("mountSignalPreview(panel, run)")) {
        throw new Error("the wait panel never mounts the payload preview");
      }
      // 等待/人工节点的输入页要能看到已提交的载荷（就是它的输出）。
      const input = functionBody(page, "inputTabBody");
      if (!input.includes("已提交的载荷（就是它的输出）")) {
        throw new Error("the wait/human input tab hides the submitted payload");
      }
      return "signal values are checked against the schema and previewed before sending";
    },
    mutate(page) {
      return page.replace(
        "      if (!Number.isFinite(number)) throw new Error('字段 ' + name + ' 需要数字，收到 ' + raw);",
        "      if (!Number.isFinite(number)) return;",
      );
    },
  },
  {
    id: "run-graph-count-text-follows-the-termination-condition",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      const run = {
        nodes: { "n#1/x": { state: "succeeded" }, "n#2/x": { state: "succeeded" } },
      };
      const byMode = function (node) {
        const definition = { graph: { nodes: [node], edges: [] } };
        return {
          badge: canvas.iterationText(run, definition, [], {}, node),
          summary: canvas.iterationSummary(run, definition, [], {}, node),
        };
      };
      // until 驱动的循环：max 只是保险，徽标不能再写成分数。
      const until = byMode({ id: "n", kind: "recursion", mode: "iterate", max: 200, until: { $ge: [1, 2] } });
      if (until.badge !== "已跑 2 次") {
        throw new Error("an until loop still prints a fraction: " + until.badge);
      }
      if (until.summary.indexOf("上限 200") < 0 || until.summary.indexOf("until") < 0) {
        throw new Error("the until loop summary lost its limit / end condition: " + until.summary);
      }
      // 只有 max 时它确实是进度。
      const capped = byMode({ id: "n", kind: "recursion", mode: "iterate", max: 5 });
      if (capped.badge !== "2 / 5") {
        throw new Error("a max-capped loop lost its progress fraction: " + capped.badge);
      }
      // recurse 说深度，max_depth 只在抽屉里。
      const recurseRun = { nodes: { "d#0/x": { state: "succeeded" }, "d#2/x": { state: "succeeded" } } };
      const recurseDef = { graph: { nodes: [{ id: "d", kind: "recursion", mode: "recurse", max_depth: 40 }], edges: [] } };
      const recurse = recurseDef.graph.nodes[0];
      if (canvas.iterationText(recurseRun, recurseDef, [], {}, recurse) !== "深度 3") {
        throw new Error("a recurse badge is not the depth");
      }
      if (canvas.iterationSummary(recurseRun, recurseDef, [], {}, recurse).indexOf("上限 40 层") < 0) {
        throw new Error("the recurse summary lost max_depth");
      }
      return "the count badge separates until / max / depth";
    },
    mutate(page) {
      return page.replace(
        "var capped = node.until === undefined || node.until === null;",
        "var capped = true;",
      );
    },
  },
  {
    id: "run-graph-panel-keeps-its-open-state",
    run(page) {
      const panel = functionBody(page, "renderRunGraphPanel");
      if (!panel.includes("side.dataset.panelSignature === signature")) {
        throw new Error("the panel rebuilds even when nothing changed");
      }
      if (!panel.includes("state.run && state.run.last_seq")) {
        throw new Error("the panel signature ignores new run events");
      }
      if (!panel.includes("element.open = true")) {
        throw new Error("an open <details> is not restored after a rebuild");
      }
      if (!panel.includes("scrolledBody")) {
        throw new Error("the tab scroll position is not restored");
      }
      if (!panel.includes("delete side.dataset.panelSignature")) {
        throw new Error("closing the drawer keeps a stale signature");
      }
      if (!panel.includes("'frg-tab-body'")) {
        throw new Error("the panel no longer looks up the tab body");
      }
      return "the drawer keeps its open/scroll state across re-renders";
    },
    mutate(page) {
      return page.replace(
        "  if (side.dataset.panelSignature === signature && !side.classList.contains('hidden')) return;",
        "",
      );
    },
  },
  {
    id: "run-graph-keeps-up-when-the-stream-stalls",
    run(page) {
      const poll = functionBody(page, "startRunViewPoll") + functionBody(page, "tickRunViewPoll");
      if (!poll.includes("refreshRunGraph()") || !poll.includes("refreshRunDialog()")) {
        throw new Error("the fallback poll does not refresh both run views");
      }
      const open = functionBody(page, "openRunGraph");
      if (!open.includes("startRunViewPoll()")) {
        throw new Error("opening the graph does not start the fallback poll");
      }
      const close = functionBody(page, "closeRunGraph");
      if (!close.includes("stopRunViewPoll()")) {
        throw new Error("closing the graph does not stop the fallback poll");
      }
      const refresh = functionBody(page, "refreshRunGraph");
      if (!refresh.includes("stopRunViewPoll()")) {
        throw new Error("a finished run keeps polling");
      }
      const pump = functionBody(page, "pumpRunStream");
      if (!pump.includes("try {") || !pump.includes("handleRunFrame(state, frame)")) {
        throw new Error("one bad frame still kills the stream");
      }
      return "a stalled stream no longer freezes the graph";
    },
    mutate(page) {
      return page.replace(
        "        try {\n          handleRunFrame(state, frame);\n        } catch (error) {",
        "        if (true) {\n          handleRunFrame(state, frame);\n        } else {",
      );
    },
  },
  {
    id: "run-graph-child-run-id-matches-the-engine",
    run(page) {
      const start = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const end = page.indexOf(marker, start);
      if (start < 0 || end < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(start, end + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      const plain = canvas.childRunId("run-1", "part", 1, "aggregate-part");
      if (plain !== "run-1.part.1.aggregate-part") {
        throw new Error("the child run id does not match child_run_id: " + plain);
      }
      const framed = canvas.childRunId("r", "loop#2/part", 3, "x");
      if (framed !== "r.loop#2%2Fpart.3.x") {
        throw new Error("a frame-qualified child run id is not escaped: " + framed);
      }
      return "the subflow child run id matches the engine's child_run_id";
    },
    mutate(page) {
      return page.replace(
        ".replace(/\\//g, '%2F')",
        ".replace(/#/g, '%23')",
      );
    },
  },
  {
    id: "run-graph-input-tab-explains-kinds-without-in",
    run(page) {
      const input = functionBody(page, "inputTabBody");
      for (const kind of ["value", "wait", "human", "region"]) {
        if (!input.includes("kind === '" + kind + "'")) {
          throw new Error("the input tab has no branch for " + kind);
        }
      }
      if (!input.includes("读到的上游值")) {
        throw new Error("a value node does not show the upstream values it reads");
      }
      if (!input.includes("FlowRunCanvas.inputSources(")) {
        throw new Error("the upstream values are not resolved through the canvas helper");
      }
      if (!input.includes("frg-details")) {
        throw new Error("the raw out mapping is not folded behind a disclosure");
      }
      // 纯函数：`$from` 收集与解析。value 节点读的是上游输出与本轮循环上下文。
      const canvasStart = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const canvasEnd = page.indexOf(marker, canvasStart);
      if (canvasStart < 0 || canvasEnd < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(canvasStart, canvasEnd + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      const definition = {
        graph: {
          nodes: [
            { id: "read", kind: "task", uses: "file.read@0" },
            {
              id: "acc",
              kind: "value",
              out: {
                eof: { $from: "/nodes/read/out/eof" },
                path: { $from: "/frame/input/path" },
                text: { $concat: [{ $from: "/nodes/read/out/text" }, { $from: "/input/suffix" }] },
              },
            },
          ],
        },
      };
      const run = {
        input: { suffix: "!" },
        nodes: {
          read: { state: "succeeded", output: { eof: true, text: "abc" } },
        },
      };
      const node = definition.graph.nodes[1];
      if (canvas.collectPointers(node.out, []).join(",") !==
          "/nodes/read/out/eof,/frame/input/path,/nodes/read/out/text,/input/suffix") {
        throw new Error("the $from pointers are not collected in order: " +
          canvas.collectPointers(node.out, []).join(","));
      }
      const sources = canvas.inputSources(run, definition, [], {}, node).sources;
      const byPointer = {};
      sources.forEach(function (source) { byPointer[source.pointer] = source; });
      if (byPointer["/nodes/read/out/eof"].value !== true) {
        throw new Error("an upstream output value is not resolved by path");
      }
      if (byPointer["/nodes/read/out/text"].value !== "abc") {
        throw new Error("a nested upstream value is not resolved");
      }
      if (byPointer["/input/suffix"].value !== "!") {
        throw new Error("a run input value is not resolved");
      }
      if (!byPointer["/frame/input/path"].note ||
          !byPointer["/frame/input/path"].note.includes("没有记录")) {
        throw new Error("a frame pointer must say the loop context is not recorded");
      }
      // 上游被保留策略删掉时，仍从预览里取值并说明来源。
      const pruned = {
        nodes: { read: { state: "succeeded", preview: '{"eof":false,"text":"ab' } },
      };
      const prunedSource = canvas.inputSources(pruned, definition, [], {}, node).sources
        .filter(function (source) { return source.pointer === "/nodes/read/out/text"; })[0];
      if (!prunedSource.note || prunedSource.note.indexOf("预览") < 0) {
        throw new Error("a pruned upstream must fall back to its retained preview");
      }
      if (prunedSource.value === undefined) {
        throw new Error("a pruned upstream must still show the retained preview text");
      }
      return "kinds without an in mapping list the upstream values they read";
    },
    mutate(page) {
      return page.replace(
        "if (list.indexOf(mapping.$from) < 0) list.push(mapping.$from);",
        "return list;",
      );
    },
  },
  {
    id: "human-pause-shows-direct-upstream-results",
    run(page) {
      const panel = functionBody(page, "pausePanel");
      if (panel.split("appendPauseContext(panel, run, definition)").length - 1 < 4) {
        throw new Error("pause panels do not show upstream context for paused nodes");
      }
      const section = functionBody(page, "upstreamResultsSection");
      for (const needle of [
        "FlowRunCanvas.upstreamResults(",
        "appendOutputBlocks(",
        "上游结果",
      ]) {
        if (!section.includes(needle)) throw new Error("the upstream section lost " + needle);
      }
      const detail = functionBody(page, "renderRunDetail");
      if (!detail.includes("runControls(run, state.definition)")) {
        throw new Error("the run detail does not pass its definition to the pause panel");
      }
      const order = functionBody(page, "loadRunOrder");
      if (!order.includes("state.definition = definition")) {
        throw new Error("the run detail drops the frozen definition snapshot");
      }
      const cont = functionBody(page, "openRunContinue");
      if (!cont.includes("pausePanel(run, RUN_GRAPH && RUN_GRAPH.definition)")) {
        throw new Error("the graph continue dialog does not pass the definition");
      }
      const input = functionBody(page, "inputTabBody");
      if (!input.includes("FlowRunCanvas.eventKeyAt(")) {
        throw new Error("the human/wait input tab does not resolve its event key");
      }
      const canvasStart = page.indexOf("// 只读运行图的 SVG 生成");
      const marker = "})(typeof globalThis !== 'undefined' ? globalThis : this);";
      const canvasEnd = page.indexOf(marker, canvasStart);
      if (canvasStart < 0 || canvasEnd < 0) throw new Error("the run canvas module is missing");
      const source = page.slice(canvasStart, canvasEnd + marker.length);
      const sandbox = { console };
      vm.runInContext(source, vm.createContext(sandbox), { filename: "run-canvas.js" });
      const canvas = sandbox.FlowRunCanvas;
      const definition = {
        graph: {
          nodes: [
            { id: "read", kind: "task", uses: "file.read@0" },
            { id: "ask", kind: "human", form: { schema: { type: "object" } } },
            {
              id: "loop",
              kind: "region",
              mode: "loop",
              body: {
                nodes: [
                  { id: "step", kind: "task", uses: "file.read@0" },
                  { id: "ask2", kind: "human", form: { schema: { type: "object" } } },
                ],
                edges: [{ from: "step", to: "ask2" }],
              },
            },
          ],
          edges: [{ from: "read", to: "ask" }, { from: "read", to: "ask" }],
        },
      };
      const run = {
        nodes: {
          read: { state: "succeeded", preview: '{"text":"hi"}', truncated: false },
          "loop#1/step": { state: "succeeded", preview: '{"text":"nested"}', truncated: false },
        },
      };
      const root = canvas.upstreamResults(run, definition, "ask");
      if (root.length !== 1 || root[0].id !== "read" || root[0].key !== "read" ||
          !root[0].node || root[0].node.preview !== '{"text":"hi"}') {
        throw new Error("a human node does not resolve its direct upstream result");
      }
      const nested = canvas.upstreamResults(run, definition, "loop#1/ask2");
      if (nested.length !== 1 || nested[0].key !== "loop#1/step" || !nested[0].node ||
          nested[0].node.preview !== '{"text":"nested"}') {
        throw new Error("a framed human node does not resolve its upstream in the same frame");
      }
      if (canvas.upstreamResults(run, definition, "missing").length !== 0) {
        throw new Error("an unknown node must not invent upstream results");
      }
      return "human/wait pause panels show direct upstream results without an in mapping";
    },
    mutate(page) {
      return page.replace(
        "results.push({ id: edge.from, key: key, node: nodes[key] || null });",
        "results.push({ id: edge.from, key: key, node: null });",
      );
    },
  },
  {
    id: "human-display-fields-render-on-review",
    run(page) {
      const display = functionBody(page, "appendPauseDisplay");
      for (const needle of [
        "run.display",
        "Object.keys(display)",
        "run-display-row",
        "run-display-key",
        "run-display-value",
        "clampedPreview(",
      ]) {
        if (!display.includes(needle)) throw new Error("the display section lost " + needle);
      }
      if (display.includes("展示字段") || display.includes("run-display-title")) {
        throw new Error("展示字段块还带着标题");
      }
      const text = functionBody(page, "displayValueText");
      for (const needle of ["typeof value === 'string'", "JSON.stringify(value, null, 2)"]) {
        if (!text.includes(needle)) throw new Error("displayValueText lost " + needle);
      }
      const context = functionBody(page, "appendPauseContext");
      if (!context.includes("if (appendPauseDisplay(panel, run)) return;") ||
          !context.includes("appendPauseUpstream(panel, run, definition)")) {
        throw new Error("explicit display fields do not take precedence over automatic upstream results");
      }
      const dialog = functionBody(page, "openContinueDialog");
      if (!dialog.includes("appendPauseDisplay(dialog.body, run)")) {
        throw new Error("the continue dialog does not render explicit display fields");
      }
      const panel = functionBody(page, "pausePanel");
      if (panel.split("appendPauseContext(panel, run, definition)").length - 1 < 4) {
        throw new Error("pause panels do not render explicit display fields");
      }
      if (!page.includes("key: 'display'") || !page.includes("label: '展示字段'")) {
        throw new Error("the human node schema has no display mapping field");
      }
      return "human display mappings render as read-only fields on the review panel";
    },
    mutate(page) {
      return page.replace("const keys = Object.keys(display);", "const keys = [];");
    },
  },
  {
    id: "pause-title-and-field-labels-prefer-description",
    run(page) {
      const title = functionBody(page, "pauseTitle");
      for (const needle of [
        "run.pause_node",
        "logicalNodeId(run.pause_node)",
        "definitionNodeById(definition, nodeId)",
        "node.desc",
        "return nodeId || fallback",
      ]) {
        if (!title.includes(needle)) throw new Error("pauseTitle lost " + needle);
      }
      const panel = functionBody(page, "pausePanel");
      for (const needle of [
        "pauseHeading(pauseTitle(run, definition, '等待审批'))",
        "pauseHeading(pauseTitle(run, definition, '等待数据'))",
      ]) {
        if (!panel.includes(needle)) throw new Error("pausePanel does not use pauseTitle: " + needle);
      }
      const dialog = functionBody(page, "openContinueDialog");
      if (!dialog.includes("title: pauseTitle(run, definition, '等待数据')")) {
        throw new Error("continue dialog title does not use pauseTitle");
      }
      const open = functionBody(page, "openListContinue");
      if (!open.includes("loadRunDefinition(id)") ||
          !open.includes("openContinueDialog(full, 'form', definition)")) {
        throw new Error("list continue does not load the frozen definition for the title");
      }
      const field = functionBody(page, "formField");
      for (const needle of [
        "const description = schema.title || schema.description || '';",
        "(description || name) + (required ? ' *' : '')",
      ]) {
        if (!field.includes(needle)) throw new Error("formField lost " + needle);
      }
      if (field.includes("name + (required")) {
        throw new Error("formField still prepends the raw field name");
      }
      return "pause titles follow node desc/name and form labels show only the field description";
    },
    mutate(page) {
      return page.replace(
        "const desc = node && typeof node.desc === 'string' ? node.desc.trim() : '';",
        "const desc = '';",
      );
    },
  },
  {
    id: "flow-and-node-desc-are-editable-and-not-content",
    run(page) {
      if (!page.includes("key: 'desc'") || !page.includes("label: '描述'")) {
        throw new Error("nodes have no desc field");
      }
      const inspector = functionBody(page, "inspector");
      for (const needle of ["描述 desc", "jsonAttr(['meta', 'desc'])", "state.doc.doc.meta"]) {
        if (!inspector.includes(needle)) throw new Error("flow desc editor lost " + needle);
      }
      const contentAt = page.indexOf("FlowV4Doc.prototype.contentJSON = function () {");
      if (contentAt < 0) throw new Error("the editor has no contentJSON view");
      const content = page.slice(contentAt, contentAt + 400);
      for (const needle of ["eachNode(copy.graph", "delete node.desc;"]) {
        if (!content.includes(needle)) throw new Error("content view lost " + needle);
      }
      return "flow and node descriptions are editable and node desc stays out of content";
    },
    mutate(page) {
      return page.replace("delete node.desc;", "delete node.nothing;");
    },
  },
  {
    id: "run-graph-breadcrumb-is-in-the-page",
    run(page) {
      if (!page.includes('id="frgCrumbs"')) {
        throw new Error("the graph page has no breadcrumb container");
      }
      const crumbs = functionBody(page, "renderRunGraphCrumbs");
      if (!crumbs.includes("frg-crumb")) {
        throw new Error("the breadcrumb does not render crumbs");
      }
      // #918：运行图的节点表/图要干净，迭代选择器从顶栏移走；只在有下钻路径
      // 或父 run 时显示面包屑。
      if (crumbs.includes("frg-iter")) {
        throw new Error("the graph still renders iteration selectors");
      }
      if (!crumbs.includes("box.hidden = true")) {
        throw new Error("the root graph does not collapse the empty breadcrumb");
      }
      const signature = functionBody(page, "runGraphCrumbsSignature");
      if (signature.includes("visibleFrameOwners")) {
        throw new Error("the breadcrumb signature still tracks iteration frames");
      }
      return "the page carries a path-only breadcrumb and no iteration selectors";
    },
    mutate(page) {
      return page.replace(
        '  <nav class="frg-crumbs" id="frgCrumbs" role="navigation" aria-label="下钻路径"></nav>\n',
        "",
      );
    },
  },
  {
    id: "run-graph-shows-the-pause-reason",
    run(page) {
      if (!page.includes('id="frgPause"')) {
        throw new Error("the run bar has no pause reason");
      }
      const render = functionBody(page, "renderRunGraph");
      if (!render.includes("PAUSE_TEXT[reason]")) {
        throw new Error("the pause reason is not localized");
      }
      if (!render.includes("pause_node")) {
        throw new Error("the paused node is not shown");
      }
      return "the run bar shows the pause reason and node";
    },
    mutate(page) {
      return page.replace(
        "(PAUSE_TEXT[reason] || reason)",
        "reason",
      );
    },
  },

  {
    id: "plugin-tool-only-row",
    run(page) {
      const load = functionBody(page, "load");
      if (!load.includes("data.packages")) {
        throw new Error("the installed list drops the packages inventory");
      }
      const render = functionBody(page, "renderInstalled");
      for (const needle of [
        "const toolOnly = plugin.toolOnly === true;",
        "已启用",
        "已禁用",
        "没有开机自启",
        "auto.textContent = '—'",
      ]) {
        if (!render.includes(needle)) {
          throw new Error("a tool-only row is not rendered as enabled/disabled: " + needle);
        }
      }
      return "a tool-only package shows enabled/disabled and hides boot autostart";
    },
    mutate(page) {
      return page.replace(
        "const toolOnly = plugin.toolOnly === true;",
        "const toolOnly = false;",
      );
    },
  },
  {
    id: "agent-extension-badge",
    run(page) {
      const badge = cssRule(page, ".plugin-agent-ext-badge");
      if (!badge) throw new Error("the Agent extension badge rule is missing");
      for (const needle of [
        "position:absolute",
        "width:15px",
        "height:15px",
        "border-radius:50%",
        "background:var(--brand)",
        "border:2px solid var(--bg)",
        "pointer-events:none",
      ]) {
        if (!badge.includes(needle)) {
          throw new Error("the Agent extension badge lost " + needle);
        }
      }
      const icon = cssRule(page, ".plugin-agent-ext-badge svg");
      if (!icon || !/width:\s*9px/.test(icon) || !/height:\s*9px/.test(icon)) {
        throw new Error("the Agent extension puzzle icon must be 9px");
      }
      const render = functionBody(page, "renderInstalled");
      if (!render.includes("plugin-agent-ext-badge")) {
        throw new Error("the installed plugin row never renders the Agent extension badge");
      }
      if (!render.includes("PLUGIN_AGENT_EXT_BADGE_ICON")) {
        throw new Error("the badge does not use the puzzle icon");
      }
      if (!render.includes("plugin.agentExtensions.count > 0")) {
        throw new Error("the badge appears for a plugin without Agent extensions");
      }
      if (!render.includes("' 个 Agent 扩展'")) {
        throw new Error("the accessible label does not announce Agent extensions");
      }
      return "an extension-declaring plugin gets the 15px brand puzzle badge and its row announces it";
    },
    mutate(page) {
      return page.replace(
        "pointer-events:none; box-shadow:0 1px 2px rgba(16,24,40,.18);",
        "pointer-events:auto; box-shadow:0 1px 2px rgba(16,24,40,.18);",
      );
    },
  },
  {
    id: "plugin-tool-only-badge",
    run(page) {
      const badge = cssRule(page, ".plugin-tool-badge");
      if (!badge) throw new Error("the tool-only badge rule is missing");
      for (const needle of [
        "position:absolute",
        "right:-2px",
        "bottom:-2px",
        "width:15px",
        "height:15px",
        "border-radius:50%",
        "background:var(--brand)",
        "border:2px solid var(--bg)",
        "pointer-events:none",
      ]) {
        if (!badge.includes(needle)) {
          throw new Error("the tool-only badge lost " + needle);
        }
      }
      const icon = cssRule(page, ".plugin-tool-badge svg");
      if (!icon || !/width:\s*9px/.test(icon) || !/height:\s*9px/.test(icon)) {
        throw new Error("the tool-only lightning icon must be 9px");
      }
      const render = functionBody(page, "renderInstalled");
      if (!render.includes("const toolOnly = plugin.toolOnly === true;")) {
        throw new Error("the tool-only badge is not gated on plugin.toolOnly");
      }
      if (!render.includes("plugin-tool-badge")) {
        throw new Error("the installed plugin row never renders the tool-only badge");
      }
      if (!render.includes("PLUGIN_TOOL_ONLY_BADGE_ICON")) {
        throw new Error("the tool-only badge does not use the lightning icon");
      }
      if (render.includes("mode-tag") || /textContent\s*=\s*'一次性'/.test(render)) {
        throw new Error("the visible one-shot text must not come back");
      }
      if (!render.includes("一次性插件：每次调用起一个短命进程；没有常驻服务")) {
        throw new Error("the tooltip no longer explains the one-shot badge");
      }
      return "a tool-only plugin gets the 15px lightning badge at the icon's lower right without visible text";
    },
    mutate(page) {
      return page.replace(
        "toolBadge.className = 'plugin-tool-badge';",
        "toolBadge.className = 'mode-tag';",
      );
    },
  },
  {
    id: "agent-extension-detail-readonly",
    run(page) {
      const section = functionBody(page, "catalogAgentExtensions");
      if (!section.includes("Agent 设置 → 扩展")) {
        throw new Error("the detail page does not point at Agent Settings → Extensions");
      }
      if (!section.includes("不在这里提供开关")) {
        throw new Error("the detail page must say the host does not offer the toggle");
      }
      if (/createElement\(['"]input|createElement\(['"]button/.test(section)) {
        throw new Error("the host detail page must stay read-only");
      }
      const detail = functionBody(page, "openCatalogDetail");
      if (!detail.includes("catalogAgentExtensions(")) {
        throw new Error("the detail dialog never renders the extension list");
      }
      return "the host detail lists Agent extensions and points to Agent Settings without a host toggle";
    },
    mutate(page) {
      return page.replace(
        "此插件向 Agent 声明了扩展。在 Agent 设置 → 扩展中启用或停用；宿主不在这里提供开关。",
        "此插件向 Agent 声明了扩展。",
      );
    },
  },
];

// The lazy README row only needs these five helpers from the page; the
// factory keeps the check on the real catalogDetailMore body.
function makeMoreFactory(source, document, storeCall) {
  const factory = new Function(
    "document",
    "storeCall",
    "catalogSafeHref",
    "catalogDetailLink",
    "button",
    "catalogRenderMarkdown",
    "CATALOG_DETAIL_CACHE",
    "CATALOG_MORE_SEQ",
    "function catalogDetailMore(row, variant) {" + source + "}\nreturn catalogDetailMore;",
  );
  return factory(
    document,
    storeCall,
    (raw) => (raw || null),
    (parent) => parent,
    (label, kind, onclick) => {
      const node = document.createElement("button");
      node.textContent = label;
      node.onclick = onclick;
      return node;
    },
    (container, markdown) => { container.textContent = markdown; },
    new Map(),
    0,
  );
}

function makeDefaultIcon(page) {
  const factory = new Function(
    "DEFAULT_UI_ICON",
    "DEFAULT_HEADLESS_ICON",
    "return function defaultPluginIcon(plugin) {" + functionBody(page, "defaultPluginIcon") + "};",
  );
  return factory("/assets/default.svg", "/assets/default-headless.svg");
}

function makeMarkNode(page, document) {
  const factory = new Function(
    "document",
    "defaultPluginIcon",
    "MARK_COLORS",
    "return function markNode(id, name, iconUrl, entry) {" + functionBody(page, "markNode") + "};",
  );
  return factory(document, makeDefaultIcon(page), [["#eef2f9", "#5c6b82"]]);
}

function fakeDocument() {
  return {
    createElement(tag) {
      return {
        tag: tag,
        id: "",
        children: [],
        className: "",
        textContent: "",
        href: "",
        src: "",
        hidden: false,
        type: "",
        title: "",
        innerHTML: "",
        dataset: {},
        attributes: {},
        isConnected: true,
        style: {
          values: {},
          setProperty(name, value) { this.values[name] = value; },
        },
        setAttribute(name, value) { this.attributes[name] = String(value); },
        getAttribute(name) { return this.attributes[name] === undefined ? null : this.attributes[name]; },
        removeAttribute(name) { delete this.attributes[name]; },
        replaceWith(node) { this.replacedWith = node; this.isConnected = false; },
        append(...children) { this.children.push(...children); },
        appendChild(child) { this.children.push(child); return child; },
        replaceChildren(...children) { this.children = children; },
        remove() { this.isConnected = false; },
      };
    },
    createTextNode(text) {
      return { tag: "#text", children: [], textContent: String(text) };
    },
  };
}

function findTag(node, tag, found) {
  const result = found || [];
  if (node.tag === tag) result.push(node);
  for (const child of node.children || []) findTag(child, tag, result);
  return result;
}

function textOf(node) {
  if (node.children && node.children.length) {
    return (node.textContent || "") + node.children.map(textOf).join("");
  }
  return node.textContent || "";
}

async function runAll(page) {
  const failures = [];
  for (const check of CHECKS) {
    try {
      await check.run(page);
    } catch (error) {
      failures.push(check.id + ": " + error.message);
    }
  }
  return failures;
}

async function selfTest(page) {
  let failed = 0;
  for (const check of CHECKS) {
    const broken = check.mutate(page);
    if (broken === page) {
      console.error("selftest: " + check.id + " has no mutation that changes the page");
      failed += 1;
      continue;
    }
    const caught = (await runAll(broken)).some((line) => line.startsWith(check.id + ":"));
    if (!caught) {
      console.error("selftest: " + check.id + " stays green on a broken page");
      failed += 1;
    }
  }
  return failed;
}

const pagePath = process.env.SVCD_CONSOLE_PAGE;
let page;
try {
  page = pagePath ? readPage(pagePath) : assembleConsole();
} catch (error) {
  console.error(
    "console: cannot " +
      (pagePath ? "read " + pagePath : "assemble src/assets/console") +
      ": " +
      error.message,
  );
  process.exit(2);
}

if (process.argv.includes("--self-test")) {
  const failures = await selfTest(page);
  if (failures > 0) {
    console.log("console: selftest FAILED (" + failures + " check(s) did not catch their mutation)");
    process.exit(1);
  }
  console.log("console: selftest ok (" + CHECKS.length + " checks, every mutation caught)");
}

const failures = await runAll(page);
for (const failure of failures) console.log("console: " + failure);
if (failures.length > 0) {
  console.log("console: FAILED (" + failures.length + " violation(s))");
  process.exit(1);
}
console.log("console: ok (" + CHECKS.length + " checks)");

// boundedFetch/api 只读自己的参数，所以这里用工厂把假 fetch 和计时器传进去：
// 截止时间可以立刻到点（或晚一拍），不必真等十五秒。
function makeBoundedApi(page) {
  const factory = new Function(
    "fetch",
    "setTimeout",
    "clearTimeout",
    "AbortController",
    "API_TIMEOUT_MS",
    "authHeaders",
    "showLogin",
    "errorText",
    "function apiTimeoutError(path, deadline) {" + functionBody(page, "apiTimeoutError") + "}\n" +
      "async function boundedFetch(path, options, read) {" + functionBody(page, "boundedFetch") + "}\n" +
      "async function api(path, options) {" + functionBody(page, "api") + "}\n" +
      "return api;",
  );
  return function (fetch, hooks, timer) {
    return factory(
      fetch,
      timer || function (callback) { callback(); },
      function () {},
      AbortController,
      15000,
      function (extra) { return Object.assign({ "X-Svcd-Csrf": "1" }, extra || {}); },
      hooks.showLogin,
      async function (response) { return "HTTP " + response.status; },
    );
  };
}
