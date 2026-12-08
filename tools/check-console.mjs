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
      return "opening a stopped plugin starts it and goes straight in";
    },
    mutate(page) {
      return page.replace("    if (!(await ensureStarted(plugin))) return;\n", "");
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
      const cores = body.indexOf("const cores = services.filter");
      if (cores < 0 || !body.slice(cores, cores + 200).includes("service.hostManaged === true")) {
        throw new Error("the system components page must list only host-managed services");
      }
      for (const banned of ["/stop", "/start", "/uninstall", "卸载"]) {
        if (body.includes(banned)) {
          throw new Error("a system component may be upgraded, never stopped or uninstalled: " + banned);
        }
      }
      return "the system components page lists host-managed services only, with no stop/uninstall";
    },
    mutate(page) {
      return page.replace(
        "      const cores = services.filter(function (service) {\n        return service.hostManaged === true;\n      });",
        "      const cores = services.filter(function (service) {\n        return service.hostManaged === false;\n      });",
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
      const probe = functionBody(page, "probeOrchestration");
      if (!probe.includes("'/api/v1/flows'")) {
        throw new Error("the tab is shown without asking the daemon whether it has orchestration");
      }
      if (!/status === 404/.test(probe) || !/FLOW_AVAILABLE = false/.test(probe)) {
        throw new Error("a 404 must hide the tab instead of showing an empty page");
      }
      if (!functionBody(page, "setPage").includes("FLOW_AVAILABLE !== true")) {
        throw new Error("the flows page opens even when the daemon has no orchestration");
      }
      return "the 编排 tab appears only after /api/v1/flows answers; a 404 keeps it hidden";
    },
    mutate(page) {
      return page.replace(
        "  return boundedFetch('/api/v1/flows', { credentials: 'same-origin'",
        "  return boundedFetch('/api/v1/services', { credentials: 'same-origin'",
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
      for (const needle of ["openV4Editor(emptyFlowDoc(id, version), {})", "[A-Za-z0-9._-]{0,63}"]) {
        if (!create.includes(needle)) {
          throw new Error("creating a flow no longer opens the v4 editor with a flow/2.0 document: " + needle);
        }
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
      for (const needle of ["JSON.parse(", "openV4Editor(definition, {})"]) {
        if (!upload.includes(needle)) throw new Error("importing a JSON definition lost " + needle);
      }
      if (page.includes("openFlowEditor(flow.id)")) {
        throw new Error("the page still opens the v1 node editor");
      }
      return "new, open and import all hand a flow/2.0 document to the v4 editor";
    },
    mutate(page) {
      return page.replace("openV4Editor(definition, options);", "openFlowEditor(flowId);");
    },
  },
  {
    id: "flow-editor-run-uses-the-control-plane",
    run(page) {
      // ED-7 / §6.6：试运行必须拿到页面注入的 transport；只传 revision 的
      // 编辑器会一直提示「没有 run transport」。
      const open = functionBody(page, "openFlowDocument");
      for (const needle of ["record.revision", "openV4Editor(definition, options)"]) {
        if (!open.includes(needle)) {
          throw new Error("opening a flow no longer hands the revision to the editor: " + needle);
        }
      }
      const entry = functionBody(page, "openV4Editor");
      for (const needle of [
        "createFlowRunTransport(",
        "options.run = run",
        "run.attach(",
        "FLOW_EDITOR_TRANSPORT.stop()",
      ]) {
        if (!entry.includes(needle)) {
          throw new Error("the editor entry does not inject the run transport: " + needle);
        }
      }
      if (!page.includes("if (state()) state().stopRun();")) {
        throw new Error("closing the editor does not stop the run transport");
      }
      const factory = functionBody(page, "createFlowRunTransport");
      for (const needle of [
        "transport.start = function",
        "先给 flow 起个 id",
        "saveFlowDefinition(",
        "定义已被别处修改，请重新打开",
        "error.status === 409",
        "gatherBindings(doc, targets)",
        "input: {}",
        "flowPost('/api/v1/runs', body)",
        "/events",
        "AbortController",
        "transport.stop = function",
        "abortRunStream(",
        "openRunStream(",
        "transport.submit = function",
        "transport.approve = function",
        "transport.signal = function",
        "transport.recover = function",
        "transport.cancel = function",
      ]) {
        if (!factory.includes(needle)) throw new Error("the run transport lost " + needle);
      }
      const save = functionBody(page, "saveFlowDefinition");
      for (const needle of ["'/definition'", "'If-Match'", "'PUT'"]) {
        if (!save.includes(needle)) throw new Error("the trial run no longer saves the canvas first: " + needle);
      }
      const saveAt = factory.indexOf("saveFlowDefinition(");
      const runAt = factory.indexOf("flowPost('/api/v1/runs', body)");
      if (saveAt < 0 || runAt < 0 || saveAt > runAt) {
        throw new Error("the trial run starts before the canvas was saved");
      }
      if (!page.includes("试运行：先保存当前画布")) {
        throw new Error("the trial run never explains that it saves the canvas first");
      }
      return "试运行先按 revision 保存画布，再 POST /runs，并复用详情面板的 SSE 与暂停动作路由";
    },
    mutate(page) {
      return page.replace("options.run = run;", "options.run = null;");
    },
  },
  {
    id: "flow-editor-run-shares-the-sse-parser",
    run(page) {
      // 编辑器试运行与运行详情共用一份 SSE 帧解析；再写一份 TextDecoder
      // 就是两套续传/事件语义，迟早在其中一边漂开。
      const decoders = page.match(/new TextDecoder\(/g) || [];
      if (decoders.length !== 1) {
        throw new Error("the SSE parser must have exactly one implementation, found " + decoders.length);
      }
      const handlers = page.match(/function handleRunFrame\(/g) || [];
      if (handlers.length !== 1) {
        throw new Error("handleRunFrame must stay the only frame parser, found " + handlers.length);
      }
      const factory = functionBody(page, "createFlowRunTransport");
      if (factory.includes("new TextDecoder(") || factory.includes("getReader()")) {
        throw new Error("the editor transport duplicated the SSE reader");
      }
      if (!factory.includes("openRunStream(")) {
        throw new Error("the editor transport does not reuse the run detail's openRunStream");
      }
      const frame = functionBody(page, "handleRunFrame");
      if (!frame.includes("state.onEvent(event, parsed)")) {
        throw new Error("the shared frame parser never hands events to the transport's onEvent");
      }
      const open = functionBody(page, "openRunStream");
      for (const needle of ["'/events'", "new AbortController()", "pumpRunStream(state, response.body.getReader())"]) {
        if (!open.includes(needle)) throw new Error("the shared run event stream lost " + needle);
      }
      return "编辑器试运行与运行详情共用 handleRunFrame/openRunStream 这一份 SSE 解析，没有第二份 TextDecoder";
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
      // 试运行/触发没有表单可选 provider：唯一 provider 预填、多个拒绝、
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
      if (!multiple.includes("先手动起 run 选 provider")) {
        throw new Error("multiple providers are not refused with a manual-run hint");
      }
      let missing = "";
      try {
        bind(["svc.cap@1"])({}, null);
      } catch (error) {
        missing = error.message;
      }
      if (!missing.includes("先手动起 run 选 provider")) {
        throw new Error("a missing capability catalog is not refused with a manual-run hint");
      }
      const gather = functionBody(page, "gatherBindings");
      if (!gather.includes("arguments.length > 1") || !gather.includes("docBindings(")) {
        throw new Error("gatherBindings(doc, targets) does not route to the definition-derived bindings");
      }
      if (!functionBody(page, "createFlowRunTransport").includes("gatherBindings(doc, targets)")) {
        throw new Error("the trial run does not derive bindings from the canvas");
      }
      if (!functionBody(page, "triggerFlowNow").includes("gatherBindings(definition, result[1])")) {
        throw new Error("立即触发 does not derive bindings from the definition");
      }
      return "bindings 从 uses 推导：唯一 provider 预填、多/null 拒绝并提示先手动起 run，无外部调用传 {}";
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
    id: "run-list-follows-the-selected-flow",
    run(page) {
      const url = functionBody(page, "runListUrl");
      for (const needle of ["/api/v1/runs?limit=", "encodeURIComponent(RUN_FILTER)"]) {
        if (!url.includes(needle)) throw new Error("the run list URL lost " + needle);
      }
      const filter = functionBody(page, "setRunFlowFilter");
      for (const needle of ["RUN_FILTER = value", "refreshRuns()"]) {
        if (!filter.includes(needle)) throw new Error("the run filter lost " + needle);
      }
      const render = functionBody(page, "renderRuns");
      for (const needle of ["run.flow === RUN_FILTER", "runRow(run)"]) {
        if (!render.includes(needle)) throw new Error("the run list no longer filters by flow: " + needle);
      }
      const row = functionBody(page, "runRow");
      for (const needle of ["runStateTag(run)", "runPauseText(run)", "openRunDetail(run.run_id)", "run.partial"]) {
        if (!row.includes(needle)) throw new Error("the run row lost " + needle);
      }
      return "the run list asks the control plane for one flow and renders its status, pause and detail entry";
    },
    mutate(page) {
      return page.replace("run.flow === RUN_FILTER", "true");
    },
  },
  {
    id: "run-detail-shows-nodes-and-errors",
    run(page) {
      const detail = functionBody(page, "renderRunDetail");
      for (const needle of ["runHead(run)", "runMeta(run)", "runControls(run)", "runNodes(run)", "runResult(run)"]) {
        if (!detail.includes(needle)) throw new Error("the run detail lost its " + needle);
      }
      const nodes = functionBody(page, "runNodes");
      for (const needle of ["nodeStateTag(node)", "node.error.detail", "node.output", "JSON.stringify(node.output"]) {
        if (!nodes.includes(needle)) throw new Error("the node table lost " + needle);
      }
      if (!/flowEl\('div', 'preview bad'/.test(nodes)) {
        throw new Error("节点错误必须经 flowEl 当文本渲染，不能拼进 HTML");
      }
      const result = functionBody(page, "runResult");
      for (const needle of ["run.error", "run.output", "flowEl('pre', 'preview'"]) {
        if (!result.includes(needle)) throw new Error("the run result lost " + needle);
      }
      return "the run detail projects nodes, per-node errors, the final output and the run error";
    },
    mutate(page) {
      return page.replace(
        "outputCell.appendChild(flowEl('div', 'preview bad',",
        "outputCell.appendChild(flowEl('div', 'preview',",
      );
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
        "declared_triggers",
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
        "pausePanel(run)",
      ]) {
        if (!controls.includes(needle)) throw new Error("the run controls lost " + needle);
      }
      const panel = functionBody(page, "pausePanel");
      for (const needle of [
        "run.pause_reason === 'gate'",
        "approveRun(run)",
        "run.pause_reason === 'wait_input'",
        "runFormFields(run.form)",
        "submitRunForm(run)",
        "run.pause_reason === 'wait'",
        "signalRun(run, payload)",
        "run.pause_reason === 'interrupted'",
        "recoverFields(run)",
        "recoverRun(run)",
      ]) {
        if (!panel.includes(needle)) throw new Error("the pause panel lost " + needle);
      }
      const approve = functionBody(page, "approveRun");
      for (const needle of ["'/approve'", "wait_id: waitId", "flowPost("]) {
        if (!approve.includes(needle)) throw new Error("approve lost " + needle);
      }
      const submit = functionBody(page, "submitRunForm");
      for (const needle of ["'/submit'", "values: values", "gatherFormValues(panel)"]) {
        if (!submit.includes(needle)) throw new Error("form submit lost " + needle);
      }
      const signal = functionBody(page, "signalRun");
      for (const needle of ["'/signal'", "body.payload"]) {
        if (!signal.includes(needle)) throw new Error("signal lost " + needle);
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
      return page.replace("run.pause_reason === 'wait_input'", "run.pause_reason === 'wait-input'");
    },
  },
  {
    id: "flow-toolbar-restores-logs-and-clear",
    run(page) {
      // P4 只换执行引擎：旧页工具栏的「日志」「清空数据」都还在，且入口
      // 与旧页一样挂在 catalog-controls 里。
      if (!page.includes("function openFlowLogs(")) {
        throw new Error("the toolbar 日志 button points at a missing global.openFlowLogs");
      }
      const controls = page.indexOf('class="catalog-controls"');
      const table = page.indexOf('id="flowTableWrap"', controls);
      if (controls < 0 || table < 0) {
        throw new Error("the flow toolbar or the definition table is gone");
      }
      const tools = page.slice(controls, table);
      if (!/<button[^>]*id="flowLogsOpen"[^>]*onclick="openFlowLogs\(\)"/.test(tools)) {
        throw new Error("the toolbar lost the 日志 button");
      }
      if (!/<button[^>]*id="flowRunsClear"[^>]*onclick="clearAllRuns\(\)"/.test(tools)) {
        throw new Error("the toolbar lost the 清空数据 button");
      }
      const clear = functionBody(page, "clearAllRuns");
      for (const needle of [
        "flowPost('/api/v1/runs', undefined, 'DELETE')",
        "Array.isArray(reply.deleted)",
        "Array.isArray(reply.skipped)",
        "运行中的未删除",
        "refreshFlows()",
      ]) {
        if (!clear.includes(needle)) throw new Error("清空数据 lost " + needle);
      }
      return "the toolbar keeps 日志 (openFlowLogs) and 清空数据 (DELETE /api/v1/runs, deleted/skipped feedback)";
    },
    mutate(page) {
      return page.replace(
        "flowPost('/api/v1/runs', undefined, 'DELETE')",
        "flowPost('/api/v1/flows/clear', undefined, 'DELETE')",
      );
    },
  },
  {
    id: "flow-row-pause-resume-batches-runs",
    run(page) {
      // 老页的操作列暂停/恢复是 flow 级批量动作：running → 逐条 pause，
      // 手动 paused → 逐条 continue；结果汇总成一条 toast。
      const action = functionBody(page, "flowRunAction");
      for (const needle of [
        "run.status === 'running'",
        "run.status === 'paused'",
        "run.pause_reason === 'manual'",
        "ids: running.map(function (run) { return run.run_id; })",
      ]) {
        if (!action.includes(needle)) throw new Error("flowRunAction lost " + needle);
      }
      const act = functionBody(page, "actFlowRuns");
      for (const needle of ["Promise.all(", "runControlPath(runId, action.kind)", "aggregateRunActions(", "refreshFlows()"]) {
        if (!act.includes(needle)) throw new Error("the batch pause/resume lost " + needle);
      }
      const summary = functionBody(page, "aggregateRunActions");
      for (const needle of ["failed.length", "条成功", "条失败"]) {
        if (!summary.includes(needle)) throw new Error("the batch summary lost " + needle);
      }
      const row = functionBody(page, "flowRow");
      for (const needle of ["flowRunAction(flow.id)", "actFlowRuns(flow, runAction)", "openRunHistory(flow.id)"]) {
        if (!row.includes(needle)) throw new Error("the flow row lost " + needle);
      }
      return "the row 暂停/恢复 batches every running (or manually paused) run and reports per-run results";
    },
    mutate(page) {
      return page.replace(
        "      ids: running.map(function (run) { return run.run_id; })",
        "      ids: []",
      );
    },
  },
  {
    id: "flow-run-history-dialog",
    run(page) {
      // 操作列「运行记录」：状态、排队时间、耗时、触发器、操作五列。
      const open = functionBody(page, "openRunHistory");
      for (const needle of ["'运行记录 · ' + flowId", "openDialog(", "run-history", "refreshRunHistory()"]) {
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
    id: "flow-detail-pauses-and-continues",
    run(page) {
      // 详情里的暂停/恢复与 submit/approve/signal/recover/cancel 并存，
      // 按状态显隐（manual 暂停才给恢复）。
      const controls = functionBody(page, "runControls");
      for (const needle of [
        "run.status === 'running'",
        "pauseRun(run)",
        "run.status === 'paused' && run.pause_reason === 'manual'",
        "continueRun(run)",
      ]) {
        if (!controls.includes(needle)) throw new Error("the run detail controls lost " + needle);
      }
      const pause = functionBody(page, "pauseRun");
      for (const needle of ["runControlPath(run.run_id, 'pause')", "controlDone("]) {
        if (!pause.includes(needle)) throw new Error("pauseRun lost " + needle);
      }
      const cont = functionBody(page, "continueRun");
      for (const needle of ["runControlPath(run.run_id, 'continue')", "controlDone("]) {
        if (!cont.includes(needle)) throw new Error("continueRun lost " + needle);
      }
      const panel = functionBody(page, "pausePanel");
      if (!panel.includes("run.pause_reason === 'manual'")) {
        throw new Error("a manually paused run still falls through to the unknown pause panel");
      }
      return "a running run offers 暂停, a manually paused run offers 恢复, and the manual pause has its own panel";
    },
    mutate(page) {
      return page.replace("pauseRun(run);", "cancelRun(run);");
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
      ]) {
        if (!open.includes(needle)) throw new Error("the trigger editor lost " + needle);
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
      if (!/\.tablewrap\.flows table[^}]*min-width:660px/.test(block)) {
        throw new Error("the flow columns squeeze instead of keeping one width");
      }
      if (!/\.tablewrap\.flows td \+ td::before[^}]*content:none/.test(block)) {
        throw new Error("the plugin card labels leak into the flow table");
      }
      return "a phone scrolls the flow table sideways instead of turning the rows into plugin cards";
    },
    mutate(page) {
      return page.replace(
        "    .tablewrap.flows table { display:table; min-width:660px; }",
        "    .tablewrap.flows table { display:table; }",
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
      if (summary < 0 || controls < 0) {
        throw new Error("the flow toolbar is not split into title and controls");
      }
      if (!page.slice(summary, controls).includes('id="flowRefresh"')) {
        throw new Error("the refresh icon must sit between the flow summary and the search/actions");
      }
      const tools = page.slice(controls, page.indexOf('id="flowTableWrap"', controls));
      for (const needle of ['id="flowQuery"', 'class="catalog-upload"', 'id="flowAdd"', 'id="flowAddMenu"']) {
        if (!tools.includes(needle)) throw new Error("the flow toolbar lost its " + needle);
      }
      if (page.includes("flow-layout") || page.includes("flow-list-card")) {
        throw new Error("the flow list still draws its own card inside the shell");
      }
      for (const stale of ["declared_triggers", 'id="flowLogs"', 'id="flowEditorOpen"']) {
        if (page.includes(stale)) throw new Error("the flow page still carries the v1 control " + stale);
      }
      if (!page.includes('<th scope="col">流名称</th>')) {
        throw new Error("the first flow column is not named 流名称");
      }
      if (!page.includes('id="flowRows"') || !page.includes('id="runRows"')) {
        throw new Error("the page lost one of its two v4 lists (definitions / runs)");
      }
      if (page.indexOf('id="flowRuns"') < page.indexOf('id="flowTableWrap"')) {
        throw new Error("the run list is drawn above the definition list");
      }
      return "the 编排 page is the plugin list card with a definition table and a run list below it";
    },
    mutate(page) {
      return page.replace(
        'class="card list-card hidden" id="flowPage"',
        'class="orchestration hidden" id="flowPage"',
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
      const pause = functionBody(page, "runPauseText");
      for (const needle of ["PAUSE_TEXT[run.pause_reason]", "run.pause_node"]) {
        if (!pause.includes(needle)) throw new Error("the pause text lost " + needle);
      }
      for (const label of ["排队中", "运行中", "部分成功", "已取消", "跳过", "中断待恢复", "等待填写表单"]) {
        if (!page.includes(label)) throw new Error("the console has no Chinese label " + label);
      }
      return "run, node and pause states read in Chinese";
    },
    mutate(page) {
      return page.replace("RUN_STATE_TEXT[run.status]", "run.status");
    },
  },
  {
    id: "flow-trigger-column-omits-empty-placeholder",
    run(page) {
      const cell = functionBody(page, "flowTriggerCell");
      if (cell.includes("无自动触发器")) {
        throw new Error("a flow without triggers still writes an empty placeholder");
      }
      const chip = functionBody(page, "triggerChip");
      for (const needle of ["trigger.kind", "trigger.cron", "trigger.tz"]) {
        if (!chip.includes(needle)) throw new Error("a trigger chip lost " + needle);
      }
      return "a flow without triggers shows an empty cell; chips carry kind/cron/tz when present";
    },
    mutate(page) {
      return page.replace(
        "  triggers.forEach(function (trigger) {\n    const line = flowEl('div', 'flow-trigger');",
        "  if (!triggers.length) list.appendChild(flowEl('span', 'muted', '无自动触发器'));\n  triggers.forEach(function (trigger) {\n    const line = flowEl('div', 'flow-trigger');",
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
    id: "flow-editor-value-node-fields-are-named",
    run(page) {
      const text = functionBody(page, "feServerIssueChinese");
      if (!text.includes("output must be an object mapping")) {
        throw new Error("the output mapping error has no specific Chinese translation");
      }
      if (!text.includes("has no target, so")) {
        throw new Error("the value-node field error is still translated generically");
      }
      if (!text.includes("值节点不能带调用字段")) {
        throw new Error("the value-node field error does not name the offending field");
      }
      const step = functionBody(page, "flowEditorStepInspector");
      for (const needle of ["值节点不能带调用字段", "清理调用字段", "flowEditorFieldIssues"]) {
        if (!step.includes(needle)) throw new Error("value-node cleanup lost " + needle);
      }
      return "a call-only field on a value node is named and can be cleaned from the inspector";
    },
    mutate(page) {
      return page.replace("清理调用字段", "清理字段");
    },
  },
  {
    id: "flow-editor-value-node-and-capability-lifecycle",
    run(page) {
      const entries = functionBody(page, "flowEditorNodeEntries");
      for (const needle of ["'值节点'", "flowEditorAddValue", "'MCP 客户端'", "flowEditorAddMcpClient"]) {
        if (!entries.includes(needle)) throw new Error("the node category lost " + needle);
      }
      const add = functionBody(page, "flowEditorAddValue");
      for (const needle of ["addStep", "output", "feSelectNode", "value: { $from: '/input' }"]) {
        if (!add.includes(needle)) throw new Error("value-node add lost " + needle);
      }
      const start = functionBody(page, "flowEditorStartInspector");
      if (!start.includes("删除入口能力")) {
        throw new Error("the capability section has no delete action");
      }
      for (const needle of ["capOutput", "flow.capability.output"]) {
        if (!start.includes(needle)) throw new Error("capability output binding lost " + needle);
      }
      return "capability can be deleted and repointed; the node category adds value nodes";
    },
    mutate(page) {
      return page.replace("add: flowEditorAddValue", "add: valueNodeAdd");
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
    id: "flow-editor-catalog-groups-and-drop",
    run(page) {
      const catalog = functionBody(page, "flowEditorRenderCatalog");
      for (const needle of [
        "(groups[row.service] = groups[row.service] || []).push(row)",
        "state.group = open ? null : name",
        "item.draggable = true",
        "flowEditorAdd(feCurrentDocKey(), full, null)",
      ]) {
        if (!catalog.includes(needle)) {
          throw new Error("the editor catalog lost its grouped/drag wiring: " + needle);
        }
      }
      const drop = functionBody(page, "flowEditorDrop");
      for (const needle of ["event.dataTransfer", "[data-doc-scope]", "feDragSpec", "spec.input", "spec.target"]) {
        if (!drop.includes(needle)) throw new Error("the editor drop path is not wired: " + needle);
      }
      for (const name of ["feStartNode", "feEndNode"]) functionBody(page, name);
      const scroll = cssRule(page, ".fe-scroll");
      if (!scroll || !/overflow:auto/.test(scroll)) {
        throw new Error("the canvas is not a two-direction scroller");
      }
      return "the catalog groups capabilities, opens one at a time, and drops them onto the canvas";
    },
    mutate(page) {
      return page.replace("item.draggable = true;", "item.draggable = false;");
    },
  },
  {
    id: "flow-editor-hides-builtin-svc",
    run(page) {
      const catalog = functionBody(page, "flowEditorRenderCatalog");
      if (!catalog.includes("row.service === 'svc'")) {
        throw new Error("the catalog still offers the builtin svc surface");
      }
      return "the editor catalog hides the builtin svc group (#636)";
    },
    mutate(page) {
      return page.replace("row.service === 'svc'", "row.service === 'svc-hidden'");
    },
  },
  {
    id: "flow-editor-mcp-directory-routes",
    run(page) {
      const servers = functionBody(page, "flowEditorMcpLoadServers");
      for (const needle of ["'/api/v1/mcp/servers'", "mcp.servers", "mcp.status = 'ready'"]) {
        if (!servers.includes(needle)) throw new Error("the MCP server directory lost " + needle);
      }
      const tools = functionBody(page, "flowEditorMcpLoadTools");
      for (const needle of ["'/api/v1/mcp/tools'", "method: 'POST'", "refresh: true"]) {
        if (!tools.includes(needle)) throw new Error("the MCP tool directory lost " + needle);
      }
      const catalog = functionBody(page, "flowEditorRenderMcpCatalog");
      for (const needle of ["flowEditorMcpSettingsButton", "flowEditorRenderMcpServers"]) {
        if (!catalog.includes(needle)) throw new Error("the MCP catalog lost " + needle);
      }
      const serverItems = functionBody(page, "flowEditorRenderMcpServerItems");
      for (const needle of ["server.name", "flowEditorMcpLoadTools"]) {
        if (!serverItems.includes(needle)) throw new Error("the MCP server list lost " + needle);
      }
      const toolRow = functionBody(page, "flowEditorRenderMcpToolRow");
      for (const needle of ["flowEditorMcpAddTool", "server.name"]) {
        if (!toolRow.includes(needle)) throw new Error("the MCP tool row lost " + needle);
      }

      const settings = functionBody(page, "flowEditorOpenMcpSettings");
      for (const needle of ["openSettings('系统组件'", "flowEditorMcpLoadServers(true)"]) {
        if (!settings.includes(needle)) throw new Error("the MCP catalog lost its settings round-trip: " + needle);
      }
      if (!functionBody(page, "showSettingsModal").includes("onClose")) {
        throw new Error("the settings sheet cannot notify the editor that the server config changed");
      }
      return "MCP servers and tools come from the host's read-only routes and closing settings re-reads the directory";
    },
    mutate(page) {
      return page.replace("'/api/v1/mcp/servers'", "'/api/v1/mcp/serverz'");
    },
  },
  {
    id: "flow-editor-mcp-tool-add-prefill",
    run(page) {
      const add = functionBody(page, "flowEditorMcpAddTool");
      for (const needle of ["'mcp.call'", "server: serverName", "tool: toolName", "arguments: {}", "flowEditorAdd("]) {
        if (!add.includes(needle)) throw new Error("the MCP tool row lost " + needle);
      }
      const generic = functionBody(page, "flowEditorAdd");
      if (!generic.includes("JSON.parse(JSON.stringify(input || {}))")) {
        throw new Error("the generic add path no longer pre-fills step input");
      }
      return "clicking a tool adds an mcp.call node with server, tool and an empty arguments object pre-filled";
    },
    mutate(page) {
      return page.replace("server: serverName,", "server: 'other',");
    },
  },
  {
    id: "flow-editor-mcp-client-node",
    run(page) {
      const entries = functionBody(page, "flowEditorNodeEntries");
      for (const needle of ["'MCP 客户端'", "flowEditorAddMcpClient"]) {
        if (!entries.includes(needle)) throw new Error("the node category lost " + needle);
      }
      const group = functionBody(page, "flowEditorRenderNodeGroup");
      for (const needle of ["entry.add()", "state.nodeOpen", "flowEditorNodeMatches"]) {
        if (!group.includes(needle)) throw new Error("the node category is not renderable: " + needle);
      }
      const add = functionBody(page, "flowEditorAddMcpClient");
      for (const needle of ["'mcp.call'", "flowEditorAdd(", "{}", "'MCP 客户端'"]) {
        if (!add.includes(needle)) throw new Error("the MCP client node lost " + needle);
      }
      const generic = functionBody(page, "flowEditorAdd");
      if (!generic.includes("label || target")) {
        throw new Error("the add path cannot show the MCP client label");
      }
      const form = functionBody(page, "flowEditorMcpForm");
      for (const needle of ["serverSelect", "toolSelect", "flowEditorMcpSelectServer", "flowEditorMcpSelectTool"]) {
        if (!form.includes(needle)) throw new Error("each MCP client node cannot choose its own server/tool: " + needle);
      }
      return "an empty MCP client node opens the per-node server/tool/schema form";
    },
    mutate(page) {
      return page.replace("add: flowEditorAddMcpClient", "add: clientNodeAdd");
    },
  },
  {
    id: "flow-editor-node-category",
    run(page) {
      const catalog = functionBody(page, "flowEditorRenderCatalog");
      for (const needle of ["['node', '节点']", "flowEditorRenderNodeGroup", "searchMode ? 'all' : state.kind"]) {
        if (!catalog.includes(needle)) throw new Error("the catalog lost the node category: " + needle);
      }
      if (page.includes("fe-add-row")) throw new Error("the old bare add row is still present");
      const group = functionBody(page, "flowEditorRenderNodeGroup");
      for (const needle of ["'节点'", "feTag('新建'", "state.nodeOpen", "entry.add()"]) {
        if (!group.includes(needle)) throw new Error("the node group lost " + needle);
      }
      return "值节点 and MCP 客户端 live in one 节点 category, open at the top of 全部";
    },
    mutate(page) {
      return page.replace("['node', '节点']", "['node', '节点X']");
    },
  },
  {
    id: "flow-editor-mcp-collapse-and-drag",
    run(page) {
      const servers = functionBody(page, "flowEditorRenderMcpServerItems");
      for (const needle of [
        "!mcp.autoOpened && mcp.servers.length === 1",
        "mcp.openServer = mcp.servers[0].name",
        "mcp.autoOpened = true",
        "mcp.openServer = open ? null : server.name",
        "const open = search ? true : mcp.openServer === server.name",
        "fe-cat-static",
      ]) {
        if (!servers.includes(needle)) throw new Error("the MCP server accordion lost " + needle);
      }
      const row = functionBody(page, "flowEditorRenderMcpToolRow");
      for (const needle of [
        "item.draggable = true",
        "target: 'mcp.call'",
        "JSON.stringify(payload)",
        "server: server.name",
        "tool: tool.name",
        "arguments: {}",
      ]) {
        if (!row.includes(needle)) throw new Error("the MCP tool drag lost " + needle);
      }
      const drop = functionBody(page, "flowEditorDrop");
      for (const needle of ["feDragSpec", "spec.input", "spec.label"]) {
        if (!drop.includes(needle)) throw new Error("the drop path lost " + needle);
      }
      return "MCP servers open one at a time and tool rows carry server/tool through drag";
    },
    mutate(page) {
      const row = functionBody(page, "flowEditorRenderMcpToolRow");
      const broken = row.replace("item.draggable = true;", "item.draggable = false;");
      return page.replace(row, broken);
    },
  },
  {
    id: "flow-editor-mcp-show-more",
    run(page) {
      const servers = functionBody(page, "flowEditorRenderMcpServerItems");
      for (const needle of [
        "FE_MCP_TOOL_PAGE",
        "item.tools.slice(0, limit)",
        "显示更多（剩余 ",
        "mcp.toolLimits[server.name]",
        "limit + FE_MCP_TOOL_PAGE",
        "search ? (item.nameMatch ? item.tools : item.matched)",
      ]) {
        if (!servers.includes(needle)) throw new Error("the MCP tool page lost " + needle);
      }
      return "a long tool list shows 50 at a time with 显示更多, and search bypasses the page";
    },
    mutate(page) {
      return page.replace("item.tools.slice(0, limit)", "item.tools.slice(0, 999)");
    },
  },
  {
    id: "flow-editor-mcp-global-search",
    run(page) {
      const catalog = functionBody(page, "flowEditorRenderCatalog");
      for (const needle of ["searchMode ? 'all' : state.kind", "flowEditorRenderMcpSearch", "flowEditorMcpPending"]) {
        if (!catalog.includes(needle)) throw new Error("the global search lost " + needle);
      }
      const search = functionBody(page, "flowEditorRenderMcpSearch");
      for (const needle of ["flowEditorMcpMatchingServers", "'MCP 工具'"]) {
        if (!search.includes(needle)) throw new Error("the MCP search section lost " + needle);
      }
      const matching = functionBody(page, "flowEditorMcpMatchingServers");
      for (const needle of ["server.name", "tool.name", "tool.desc", "flowEditorMcpLoadTools"]) {
        if (!matching.includes(needle)) throw new Error("the MCP search matching lost " + needle);
      }
      const items = functionBody(page, "flowEditorRenderMcpServerItems");
      for (const needle of ["search ? true : mcp.openServer", "fe-cat-static"]) {
        if (!items.includes(needle)) throw new Error("search no longer expands the matching MCP servers: " + needle);
      }
      for (const needle of ["搜索节点、能力或工具…", "搜索节点、能力或 MCP 工具"]) {
        if (!page.includes(needle)) throw new Error("the search box still advertises capabilities only: " + needle);
      }
      return "a query searches every category and opens the matching MCP server";
    },
    mutate(page) {
      return page.replace("searchMode ? 'all' : state.kind", "searchMode ? state.kind : state.kind");
    },
  },
  {
    id: "flow-editor-mcp-catalog-copy",
    run(page) {
      for (const old of ["去设置 → 系统组件配置", "设置 → 系统组件 → 配置"]) {
        if (page.includes(old)) throw new Error("the MCP entry still shows the full settings path");
      }
      const catalog = functionBody(page, "flowEditorRenderMcpCatalog");
      for (const needle of [
        "'server 在设置里配置；点工具加入预配置节点。'",
        "'刷新'",
        "flowEditorMcpSettingsButton",
      ]) {
        if (!catalog.includes(needle)) throw new Error("the MCP catalog lost " + needle);
      }
      if (!functionBody(page, "flowEditorRenderMcpServers").includes("'还没有 MCP server。'")) {
        throw new Error("the MCP catalog lost its short empty state");
      }
      if (catalog.includes("刷新 server")) throw new Error("the refresh action still says server");
      return "the MCP catalog uses one short note, a short empty state and a compact refresh";
    },
    mutate(page) {
      const catalog = functionBody(page, "flowEditorRenderMcpCatalog");
      const note = "'server 在设置里配置；点工具加入预配置节点。'";
      const broken = catalog.replace(note, "'server 列表只读；增删改在 设置 → 系统组件 → 配置。'");
      return page.replace(catalog, broken);
    },
  },
  {
    id: "flow-editor-mcp-settings-button",
    run(page) {
      const button = functionBody(page, "flowEditorMcpSettingsButton");
      for (const needle of ["'配置 server'", "flowEditorOpenMcpSettings"]) {
        if (!button.includes(needle)) throw new Error("the MCP settings button lost " + needle);
      }
      return "the shared MCP settings button keeps its short label and opens the settings sheet";
    },
    mutate(page) {
      const button = functionBody(page, "flowEditorMcpSettingsButton");
      const broken = button.replace("'配置 server'", "'去设置 → 系统组件配置'");
      return page.replace(button, broken);
    },
  },
  {
    id: "flow-editor-mcp-inspector-copy",
    run(page) {
      const form = functionBody(page, "flowEditorMcpForm");
      for (const needle of ["MCP 客户端", "flowEditorMcpSettingsButton", "还没有 MCP server。"]) {
        if (!form.includes(needle)) throw new Error("the MCP inspector lost " + needle);
      }
      if (form.includes("去设置 → 系统组件配置")) {
        throw new Error("the MCP inspector still shows the full settings path");
      }
      return "the MCP inspector names the client node and uses the short entry and empty state";
    },
    mutate(page) {
      const form = functionBody(page, "flowEditorMcpForm");
      const broken = form.replace("'MCP 客户端'", "'MCP 工具'");
      return page.replace(form, broken);
    },
  },
  {
    id: "flow-editor-mcp-tool-schema-form",
    run(page) {
      const form = functionBody(page, "flowEditorMcpForm");
      for (const needle of [
        "flowEditorMcpToolSchema",
        "flowEditorMcpArgControl",
        "flowEditorMcpSetArgumentsJson",
        "flowEditorMcpLoadTools(input.server",
        "arguments 退回原始 JSON 文本域",
        "schema.properties",
      ]) {
        if (!form.includes(needle)) throw new Error("the MCP arguments form lost " + needle);
      }
      const arg = functionBody(page, "flowEditorMcpArgControl");
      for (const needle of ["feSchemaControl", "flowEditorMcpSetArg", "flowEditorRefChip"]) {
        if (!arg.includes(needle)) throw new Error("the MCP argument control lost " + needle);
      }
      return "tool inputSchema drives the arguments form; a tool without properties falls back to the JSON textarea";
    },
    mutate(page) {
      return page.replace("arguments 退回原始 JSON 文本域", "arguments 退回 JSON");
    },
  },
  {
    id: "flow-editor-mcp-errors-block-save",
    run(page) {
      const issues = functionBody(page, "flowEditorMcpIssues");
      for (const needle of ["mcp.component", "mcp.server_unknown", "mcp.tools_failed", "mcp.tool_unknown", "mcp.arguments_missing", "mcp.required"]) {
        if (!issues.includes(needle)) throw new Error("MCP preflight no longer reports " + needle);
      }
      const save = functionBody(page, "flowEditorSave");
      for (const needle of ["flowEditorHasMcpSteps", "flowEditorMcpPreflight", "保存被拦住"]) {
        if (!save.includes(needle)) throw new Error("MCP preflight no longer gates save: " + needle);
      }
      const validate = functionBody(page, "flowEditorValidate");
      if (!validate.includes("flowEditorMcpPreflight")) {
        throw new Error("manual validation skips the MCP directory");
      }
      for (const name of ["flowEditorFieldIssues", "flowEditorDocIssues"]) {
        if (!functionBody(page, name).includes("mcpIssues")) {
          throw new Error(name + " drops the MCP issues");
        }
      }
      const errorText = functionBody(page, "flowEditorMcpErrorText");
      for (const needle of ["error.timeout", "status === 404", "status === 409", "status === 401"]) {
        if (!errorText.includes(needle)) throw new Error("MCP failures lost their actionable text: " + needle);
      }
      return "missing component/server/tool/argument issues are reported and both save and validate run the MCP preflight";
    },
    mutate(page) {
      return page.replace("保存被拦住", "保存失败");
    },
  },
  {
    id: "flow-editor-mcp-error-text",
    run(page) {
      const factory = new Function(
        "function flowEditorMcpErrorText(error) {" + functionBody(page, "flowEditorMcpErrorText") + "}\nreturn flowEditorMcpErrorText;",
      );
      const text = factory();
      const cases = [
        [{ timeout: true, message: "slow" }, "读取 MCP 目录超时：slow"],
        [{ status: 404, message: "mcp 系统组件未安装" }, "MCP 系统组件未安装：mcp 系统组件未安装"],
        [{ status: 404, message: "mcp 还没有配置" }, "MCP 配置不可用：mcp 还没有配置"],
        [{ status: 409, message: "mcp 系统组件未运行" }, "MCP 系统组件未运行：mcp 系统组件未运行"],
        [{ status: 401, message: "denied" }, "MCP 鉴权失败：denied"],
        [{ status: 502, message: "upstream timeout" }, "MCP 工具调用超时：upstream timeout"],
        [{ status: 502, message: "鉴权失败 401" }, "MCP 鉴权失败：鉴权失败 401"],
        [{ status: 502, message: "loopback" }, "MCP 回环拒绝：loopback"],
        [{ status: 502, message: "other" }, "读取 MCP 目录失败：other"],
      ];
      for (const [error, expected] of cases) {
        if (text(error) !== expected) throw new Error("MCP error text changed: " + text(error));
      }
      return "MCP failures keep distinct, actionable text for timeout, missing/unconfigured component, stopped component, auth and gateway errors";
    },
    mutate(page) {
      return page.replace("读取 MCP 目录超时：", "读取 MCP 超时：");
    },
  },
  {
    id: "flow-editor-mcp-issue-classification",
    run(page) {
      const factory = new Function(
        "FLOW_EDITOR",
        "flowEditorSteps",
        "flowEditorIsMcpStep",
        "flowEditorMcpIssue",
        "flowEditorMcpServer",
        "flowEditorMcpToolState",
        "flowEditorMcpTool",
        "flowEditorMcpToolSchema",
        "function flowEditorMcpIssues() {" + functionBody(page, "flowEditorMcpIssues") + "}\nreturn flowEditorMcpIssues;",
      );
      const step = { id: "s1", target: "mcp.call", input: { server: "gh", tool: "search", arguments: {} } };
      const server = { name: "gh", transport: "http" };
      const tool = { name: "search", inputSchema: { type: "object", properties: { q: { type: "string" } }, required: ["q"] } };
      const run = function (mcp, current) {
        const state = { docs: { root: {} }, mcp: mcp, mcpIssues: [] };
        const issues = [];
        const classify = factory(
          state,
          function () { return [current || step]; },
          function (at) { return !!at && (at.target === "mcp.call" || at.target === "mcp.tools"); },
          function (out, docKey, at, path, code, detail) {
            out.push({ docKey: docKey, step: at.id, path: path, code: code, detail: detail });
          },
          function (name) { return state.mcp.servers.find((item) => item.name === name) || null; },
          function (name) { return state.mcp.tools[name] || null; },
          function (name, wanted) { return name === "gh" && wanted === "search" ? tool : null; },
          function (row) { return row && row.inputSchema && row.inputSchema.properties ? row.inputSchema : null; },
        );
        return classify().map((issue) => issue.code).join(",");
      };
      const base = { status: "ready", servers: [server], tools: { gh: { status: "ready", tools: [tool] } } };
      if (run({ status: "error", error: "x", servers: [], tools: {} }, step) !== "mcp.component") {
        throw new Error("a component failure is not classified");
      }
      if (run(Object.assign({}, base, { servers: [] }), step) !== "mcp.server_unknown") {
        throw new Error("an unknown server is not classified");
      }
      if (run(Object.assign({}, base, { tools: { gh: { status: "error", error: "x", tools: [] } } }), step) !== "mcp.tools_failed") {
        throw new Error("a failed tool directory is not classified");
      }
      if (run(base, { id: "s1", target: "mcp.call", input: { server: "gh", tool: "nope", arguments: {} } }) !== "mcp.tool_unknown") {
        throw new Error("an unknown tool is not classified");
      }
      if (run(base, { id: "s1", target: "mcp.call", input: { server: "gh", tool: "search" } }) !== "mcp.arguments_missing") {
        throw new Error("missing arguments is not classified");
      }
      if (run(base, { id: "s1", target: "mcp.call", input: { server: "gh", tool: "search", arguments: {} } }) !== "mcp.required") {
        throw new Error("a missing required argument is not classified");
      }
      if (run(base, { id: "s1", target: "mcp.call", input: { server: "gh", tool: "search", arguments: { q: "x" } } }) !== "") {
        throw new Error("a valid MCP call is still reported");
      }
      if (run(base, { id: "s1", target: "mcp.call", input: { server: "gh", tool: "search", arguments: { $from: "/input/q" } } }) !== "") {
        throw new Error("a whole arguments reference is reported as missing");
      }
      return "MCP issue classification covers component/server/tool/arguments/required and accepts valid and whole-reference arguments";
    },
    mutate(page) {
      return page.replace("'mcp.required'", "'mcp.needed'");
    },
  },
  {
    id: "flow-editor-mcp-keyboard-and-empty-states",
    run(page) {
      const toolRow = functionBody(page, "flowEditorRenderMcpToolRow");
      for (const needle of ["item.tabIndex = 0", "event.key !== 'Enter'"]) {
        if (!toolRow.includes(needle)) throw new Error("the MCP tool row lost " + needle);
      }
      const servers = functionBody(page, "flowEditorRenderMcpServerItems");
      if (!servers.includes("这个 server 没有暴露工具（tools 为空）。")) {
        throw new Error("the MCP server list lost its empty state");
      }
      if (!functionBody(page, "flowEditorRenderMcpCatalog").includes("flowEditorMcpLoadServers(true)")) {
        throw new Error("the MCP catalog lost its refresh action");
      }
      const toolCss = cssRule(page, ".fe-cap-tool");
      if (!toolCss || !/cursor:pointer/.test(toolCss)) {
        throw new Error("MCP tool rows are not styled as clickable rows");
      }
      return "MCP server/tool rows are keyboard reachable, show an empty state, and expose a refresh action";
    },
    mutate(page) {
      return page.replace("这个 server 没有暴露工具（tools 为空）。", "这个 server 没有工具。");
    },
  },
  {
    id: "flow-editor-canvas-connections-copy-and-subflow",
    run(page) {
      const node = functionBody(page, "feNodeEl");
      for (const needle of ["feNodeTools", "fePort('in')", "feConnStart"]) {
        if (!node.includes(needle)) throw new Error("the step node lost " + needle);
      }
      const tools = functionBody(page, "feNodeTools");
      for (const needle of ["'fe-node-tools'", "flowEditorCopyStep", "flowEditorExpand", "flowEditorDeleteStep"]) {
        if (!tools.includes(needle)) throw new Error("the node toolbar lost " + needle);
      }
      const copy = functionBody(page, "flowEditorCopyStep");
      for (const needle of ["copy.id = copyId", "at.y + index * 20"]) {
        if (!copy.includes(needle)) throw new Error("the copy action lost " + needle);
      }
      if (!functionBody(page, "feCopyId").includes("'copy' + index")) {
        throw new Error("copies no longer get the copyN id suffix");
      }
      const edges = functionBody(page, "feRedrawEdges");
      for (const needle of ["fe-edge-del", "feSameSelection", "flowEditorDeleteEdge"]) {
        if (!edges.includes(needle)) throw new Error("the edge layer lost " + needle);
      }
      const shell = functionBody(page, "openFlowEditor");
      for (const needle of ["'Delete'", "flowEditorDeleteEdge(state.selection.docKey"]) {
        if (!shell.includes(needle)) throw new Error("Delete is not wired to the selected edge: " + needle);
      }
      const group = functionBody(page, "feGroupEl");
      for (const needle of ["fe-group-collapse", "flowEditorCollapse"]) {
        if (!group.includes(needle)) throw new Error("the expanded group lost " + needle);
      }
      const collapse = functionBody(page, "flowEditorCollapse");
      for (const needle of ["delete state.expanded[key]", "flowEditorRender"]) {
        if (!collapse.includes(needle)) throw new Error("collapse is not wired: " + needle);
      }
      const groupCss = cssRule(page, ".fe-group");
      if (!groupCss || !/border:2px solid #d9534f/.test(groupCss)) {
        throw new Error("the expanded subflow lost its red border");
      }
      const selected = cssRule(page, ".fe-edge.sel .fe-edge-line");
      if (!selected || !/stroke:var\(--brand\)/.test(selected)) {
        throw new Error("a selected connection no longer highlights");
      }
      return "nodes copy/expand/delete, connections select and delete, and a subflow expands under a red border";
    },
    mutate(page) {
      return page.replace("copy.id = copyId;", "copy.id = source.id;");
    },
  },
  {
    id: "flow-editor-manual-start-end-connections",
    run(page) {
      const edges = functionBody(page, "flowEditorEdges");
      for (const needle of ["feEnsureLinks", "links.start", "links.end"]) {
        if (!edges.includes(needle)) throw new Error("canvas edges no longer come from the manual start/end links: " + needle);
      }
      const links = functionBody(page, "feEnsureLinks");
      for (const needle of ["degree.incoming", "degree.outgoing", "links.start[step.id]", "links.end[step.id]"]) {
        if (!links.includes(needle)) throw new Error("the start/end link inference lost " + needle);
      }
      for (const name of ["flowEditorStartLink", "flowEditorEndLink"]) {
        const body = functionBody(page, name);
        if (!body.includes("flowEditorTouched")) throw new Error(name + " is not wired to validation");
      }
      const lint = functionBody(page, "flowEditorLint");
      if (lint.includes("lint.connection.")) {
        throw new Error("unconnected steps are still rejected by the editor lint");
      }
      if (!lint.includes("lint.ref")) {
        throw new Error("the editor lint lost its dangling-reference check");
      }
      const related = functionBody(page, "feRelatedEdgeKeys");
      for (const needle of ["edge.from === sel.id", "edge.to === sel.id"]) {
        if (!related.includes(needle)) throw new Error("a selected node no longer claims its upstream/downstream edges: " + needle);
      }
      const redraw = functionBody(page, "feRedrawEdges");
      for (const needle of ["feRelatedEdgeKeys", "classList.add('related')"]) {
        if (!redraw.includes(needle)) throw new Error("the related-edge highlight lost " + needle);
      }
      const refCss = cssRule(page, ".fe-edge-ref.related .fe-edge-line");
      const needsCss = cssRule(page, ".fe-edge-needs.related .fe-edge-line");
      if (!refCss || !/stroke:#2f7a53/.test(refCss) ||
        !needsCss || !/stroke:#5f6f85/.test(needsCss)) {
        throw new Error("related edges do not use the darker versions of their normal colors");
      }
      return "start/end are decorations, isolated steps stay valid, and selected nodes darken their edges";
    },
    mutate(page) {
      return page.replace("code: 'lint.ref'", "code: 'lint.connection.in'");
    },
  },
  {
    id: "flow-editor-edge-delete-icon-only-on-selection",
    run(page) {
      const redraw = functionBody(page, "feRedrawEdges");
      const selectedAt = redraw.indexOf("const selected = feSameSelection(");
      const guardAt = redraw.indexOf("if (selected) {");
      const deleteAt = redraw.indexOf("class: 'fe-edge-del'");
      if (selectedAt < 0 || guardAt < 0 || deleteAt < 0 || deleteAt < guardAt) {
        throw new Error("the edge delete icon is not gated by the selected edge");
      }
      if (!redraw.includes("group.classList.add('sel')")) {
        throw new Error("the selected edge no longer gets the selected class");
      }
      return "the red delete icon appears only on the selected edge, not on node-related highlights";
    },
    mutate(page) {
      return page.replace("if (selected) {", "if (true) {");
    },
  },
  {
    id: "flow-editor-edge-delete-follows-curve",
    run(page) {
      const redraw = functionBody(page, "feRedrawEdges");
      if (!redraw.includes("const center = feEdgeMidpoint(x1, y1, x2, y2)")) {
        throw new Error("edge labels and the delete icon still use the chord midpoint");
      }
      if (!redraw.includes("x: center.x") || !redraw.includes("y: center.y - 7")) {
        throw new Error("the edge label is not placed on the curve");
      }
      if (!redraw.includes("translate(' + center.x + ',' + center.y + ')'")) {
        throw new Error("the delete icon is not placed on the curve");
      }
      const api = new Function(
        "function feEdgeControlX(x1, x2) {" + functionBody(page, "feEdgeControlX") + "}\n" +
          "function feEdgePoint(x1, y1, x2, y2, t) {" + functionBody(page, "feEdgePoint") + "}\n" +
          "function feEdgeMidpoint(x1, y1, x2, y2) {" + functionBody(page, "feEdgeMidpoint") + "}\n" +
          "return { feEdgeControlX, feEdgePoint, feEdgeMidpoint };",
      )();
      const right = api.feEdgeMidpoint(100, 100, 500, 300);
      if (Math.abs(right.x - 297.9) > 0.5 || Math.abs(right.y - 203.9) > 0.5) {
        throw new Error("a rightward edge midpoint is " + right.x + "," + right.y + ", not the arc midpoint");
      }
      const straight = api.feEdgeMidpoint(100, 100, 500, 100);
      if (Math.abs(straight.x - 300) > 0.01 || straight.y !== 100) {
        throw new Error("a straight edge midpoint is " + straight.x + "," + straight.y + ", not the line midpoint");
      }
      const left = api.feEdgeMidpoint(500, 100, 100, 300);
      if (Math.abs(left.x - 447.5) > 0.5 || Math.abs(left.y - 266.8) > 0.5) {
        throw new Error("a leftward edge midpoint is " + left.x + "," + left.y + ", not the arc midpoint");
      }
      return "the delete icon and edge label sit at the arc midpoint of the drawn edge, straight or curved";
    },
    mutate(page) {
      return page.replace(
        "  let walked = 0;",
        "  return { x: (x1 + x2) / 2, y: (y1 + y2) / 2 };\n  let walked = 0;",
      );
    },
  },
  {
    id: "flow-editor-validation-errors-are-chinese",
    run(page) {
      const server = functionBody(page, "feServerIssueChinese");
      if (!server.includes("FE_ISSUE_KIND")) {
        throw new Error("server validation details are shown without the Chinese translation layer");
      }
      const issueText = functionBody(page, "feIssueChinese");
      if (!issueText.includes("feServerIssueChinese(issue)")) {
        throw new Error("server issues no longer go through the Chinese summary");
      }
      const list = functionBody(page, "flowEditorIssueList");
      for (const needle of ["feIssueChinese(issue)", "feIssueLabel(issue)", "data-issue-detail"]) {
        if (!list.includes(needle)) throw new Error("the issue list lost " + needle);
      }
      if (list.includes("feEl('span', '', issue.detail)")) {
        throw new Error("the issue list still prints the raw English detail");
      }
      return "server validation details render as Chinese summaries with the raw text kept off-screen";
    },
    mutate(page) {
      return page.replace("const text = feEl('span', '', feIssueChinese(issue));", "const text = feEl('span', '', issue.detail);");
    },
  },
  {
    id: "flow-editor-server-validation-is-authoritative",
    run(page) {
      const touched = functionBody(page, "flowEditorTouched");
      if (!touched.includes("flowEditorScheduleValidate")) {
        throw new Error("edits no longer schedule a server validation");
      }
      const schedule = functionBody(page, "flowEditorScheduleValidate");
      for (const needle of ["/api/v1/flows/validate'", "validationSeq", "state.validation"]) {
        if (!schedule.includes(needle)) throw new Error("server validation lost " + needle);
      }
      const field = functionBody(page, "feFieldWithIssues");
      if (!field.includes("flowEditorFieldIssues")) {
        throw new Error("field errors no longer come from the server issue path");
      }
      const issues = functionBody(page, "flowEditorFieldIssues");
      for (const needle of ["/flow/steps/", "issue.path", "prefix"]) {
        if (!issues.includes(needle)) throw new Error("field issue mapping lost " + needle);
      }
      const save = functionBody(page, "flowEditorSave");
      if (save.includes("issues.length || lint.length")) {
        throw new Error("local lint still blocks a save the server accepted");
      }
      for (const needle of ["'join/mode'", "'retry/attempts'", "'stream.fold.acc'", "'loop/max'"]) {
        if (!page.includes(needle)) throw new Error("inspector no longer covers " + needle);
      }
      return "edits schedule an authoritative /flows/validate and map issue paths back to fields";
    },
    mutate(page) {
      return page.replace("flowEditorScheduleValidate(docKey);", "flowEditorRender();");
    },
  },
  {
    id: "flow-editor-mobile-tabs",
    run(page) {
      const apply = functionBody(page, "feApplyMobileTab");
      for (const needle of ["data-mobile-tab", "aria-selected", "state.mobileTab"]) {
        if (!apply.includes(needle)) throw new Error("mobile tab wiring lost " + needle);
      }
      const tab = functionBody(page, "flowEditorMobileTab");
      for (const needle of ["'canvas'", "flowEditorRender()", "flowEditorRenderCatalog()", "flowEditorRenderInspector()"]) {
        if (!tab.includes(needle)) throw new Error("mobile tab switching lost " + needle);
      }
      const narrow = functionBody(page, "feIsNarrow");
      if (!/max-width:1100px/.test(narrow)) throw new Error("mobile detection no longer uses the 1100px breakpoint");
      const mobile = mediaBlock(page, "max-width:1100px");
      for (const needle of [".fe-mobile-tabs { display:flex;", '.flow-editor[data-mobile-tab="canvas"] .fe-canvas', ".fe-legend { display:none; }"]) {
        if (!mobile || !mobile.includes(needle)) throw new Error("the narrow layout lost " + needle);
      }
      return "narrow screens get 能力/画布/属性 tabs with one full-height pane at a time";
    },
    mutate(page) {
      return page.replace("function feApplyMobileTab(", "function feApplyMobileTabRenamed(");
    },
  },
  {
    id: "flow-editor-group-ports-stay-on-the-header",
    run(page) {
      if (!page.includes(".fe-group > .fe-port-in, .fe-group > .fe-port-out { top:17px")) {
        throw new Error("the group header port rule is not scoped to the group's own ports");
      }
      if (page.includes(".fe-group .fe-port-in") || page.includes(".fe-group .fe-port-out")) {
        throw new Error("a descendant port selector still moves every child node's ports to the group header line");
      }
      const base = cssRule(page, ".fe-port-in");
      if (!base || !/top:50%/.test(base)) {
        throw new Error("ordinary step ports no longer sit at the vertical center");
      }
      return "only the group header ports use top:17px; child node ports stay centered";
    },
    mutate(page) {
      return page.replace(".fe-group > .fe-port-in", ".fe-group .fe-port-in");
    },
  },
  {
    id: "flow-editor-related-edges-flow-green-dots",
    run(page) {
      const dotCss = cssRule(page, ".fe-edge-dot");
      if (!dotCss || !/fill:#22c55e/.test(dotCss)) {
        throw new Error("the flowing dots lost their green fill");
      }
      const redraw = functionBody(page, "feRedrawEdges");
      for (const needle of ["feAddFlowDots", "classList.add('related')", "feAddFlowDots(group, d)"]) {
        if (!redraw.includes(needle)) throw new Error("related edges are no longer given flow dots: " + needle);
      }
      const dots = functionBody(page, "feAddFlowDots");
      for (const needle of ["animateMotion", "repeatCount", "path: pathData", "fe-edge-dot"]) {
        if (!dots.includes(needle)) throw new Error("the flow-dot animation lost " + needle);
      }
      return "related edges use darker line colors and two green dots flow from source to target";
    },
    mutate(page) {
      return page.replace("feSvg('animateMotion'", "feSvg('motion'");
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
