//! ui http tests.

use super::*;

#[test]
fn serves_the_embedded_console() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let page = raw_request(&address, "GET", "/", "", b"");
    assert_eq!(page.status, 200);
    assert_eq!(
        raw_header_values(&page, "content-type"),
        vec!["text/html; charset=utf-8"]
    );
    assert_eq!(raw_header_values(&page, "content-encoding"), vec!["gzip"]);
    let mut html = String::new();
    flate2::read::GzDecoder::new(&page.body[..])
        .read_to_string(&mut html)
        .expect("gunzip console");
    assert!(html.contains("id=\"rows\""), "console table missing");
    assert!(
        !html.contains("允许安装未签名包"),
        "unsigned install is controlled by svcd.conf, not a console checkbox"
    );
    assert!(
        html.contains("/api/v1/services"),
        "console does not call the management API"
    );
    // The trust upload lives in Settings → Security, not in the toolbar or the
    // overflow menu; the key list and its delete action sit beside the other
    // security settings.
    assert!(
        !html.contains("上传公钥"),
        "the trust upload must stay out of the toolbar"
    );
    assert!(
        !html.contains("role=\"menuitem\" onclick=\"pickTrust()\""),
        "the trust upload must not be an overflow-menu item"
    );
    assert!(
        html.contains("function trustCard")
            && html.contains("/api/v1/trust")
            && html.contains("function removeTrust"),
        "trusted keys must be listed and removable in Settings → Security"
    );
    assert!(
        html.contains("id=\"morebtn\"") && html.contains("aria-haspopup=\"menu\""),
        "console missing the overflow menu"
    );
    assert!(
        html.contains("<link rel=\"icon\" type=\"image/svg+xml\" href=\"/assets/favicon.svg\">"),
        "the console must point the tab at /assets/favicon.svg"
    );
    for needle in [
        "上传安装",
        "添加公钥",
        "查看日志",
        "设置",
        "检查更新",
        "升级并重启",
        "保存",
        "正在重启",
        "清空",
        "确认清空？",
        "自动刷新（3s）",
        "hasConfig",
        "hasUI",
        "pluginEntry",
        "pluginTarget",
        "plugin-mark-button",
        "plugin-name-link",
        "openPluginEntry",
        "打开",
        "安装包",
        "导出备份",
        ".spkb",
        "purge=true",
        "/spk",
    ] {
        assert!(html.contains(needle), "console missing {}", needle);
    }
    // The settings sheet keeps its actions outside the scrolling body, and the
    // English key plus the docs live in the hover tip, not in the row.
    assert!(
        html.contains("panel sheet") && html.contains("sheet-foot"),
        "settings dialog must keep a fixed footer"
    );
    assert!(
        html.contains("id=\"tip\"") && html.contains("entry.label||entry.key"),
        "settings dialog shows Chinese labels and the English key in a hover tip"
    );
    // One page per group: a scrolling strip at the top of the sheet, one panel
    // per group, and a switch that only toggles classes — rebuilding on switch
    // would throw away an unsaved edit made in another tab (#297).
    assert!(
        html.contains("sheet-tabs") && html.contains(".settings-tab{display:none}"),
        "settings must render one tab per group"
    );
    assert!(
        html.contains("function showTab") && !html.contains("heading.className='setting-group'"),
        "the flat list of groups must be gone"
    );
    // Plugin roots are added or removed, never rewritten: re-typing an occupied
    // path is the move the host refuses, and the default root plus every
    // occupied root stay (#298/#305).
    assert!(
        html.contains("function pluginRootsField")
            && html.contains("root-row-path")
            && html.contains("remove.disabled=locked")
            && html.contains("text.textContent=path"),
        "plugins_dir must render the list editor, not editable rows"
    );
    assert!(
        html.contains("+ 新增根") && html.contains("root-add"),
        "a new root comes from the add field"
    );
    // A fixed-height sheet keeps the dialog from resizing as tabs change, and
    // the tab strip wraps instead of hiding tabs behind a scrollbar (#305).
    assert!(
        html.contains("height:min(720px,90vh)")
            && html.contains(".sheet-tabs")
            && html.contains("flex-wrap:wrap"),
        "the settings sheet keeps one height and its tab strip wraps"
    );
    assert!(
        !html.contains(">只读<") && !html.contains("setting-source"),
        "a read-only value needs no badge"
    );
    assert!(
        html.contains("class=\"app-foot\"")
            && html.contains("https://github.com/webxxxxx/plugin-manager"),
        "the list footer links to the open-source project"
    );
    assert!(
        html.contains("function settingsSwitch") && html.contains("settings-card"),
        "the settings sheet renders switches inside cards"
    );
    assert!(
        html.contains("aboutGroup='关于'") && html.contains("about-link"),
        "the settings sheet carries an About page with source links"
    );
    assert!(
        html.contains("function showPluginWindow")
            && html.contains("plugin-window-close")
            && html.contains("plugin-window-full")
            && !html.contains("window.open("),
        "plugin UIs open in the console window, not a new tab"
    );
    assert!(
        html.contains("function confirmAction") && html.contains("alertdialog"),
        "deletes ask in the console dialog"
    );
    // 只看插件列表的表头：编排页的运行记录表另有「运行」列。
    let plugin_head = html
        .split("id=\"thead\"")
        .nth(1)
        .and_then(|rest| rest.split("</thead>").next())
        .unwrap_or_default();
    assert!(
        plugin_head.contains(r#"<th scope="col">状态</th>"#)
            && !plugin_head.contains(r#"<th scope="col">运行</th>"#),
        "the plugin list names the state column 状态"
    );
    // Entering the app and its config are separate entries: the name/tile opens
    // the app, and the row's first action opens the config — but only for a
    // plugin that ships one (#370, #383). No overflow menu either way.
    assert!(
        !html.contains("rowActions")
            && !html.contains("rowmenu")
            && !html.contains("toggleRowMenu")
            && html.contains(
                "if(plugin.hasConfig===true){actionRow.appendChild(rowActionButton({label:'配置'"
            )
            && html.contains("rowActionButton({label:'导出'")
            && html.contains("rowActionButton({label:'日志'")
            && html.contains("rowActionButton({label:'删除',icon:'remove',danger:true"),
        "the row carries config, export, logs and delete"
    );
    assert!(
        html.find("rowActionButton({label:'配置'")
            .unwrap_or(usize::MAX)
            < html.find("rowActionButton({label:'导出'").unwrap_or(0),
        "the config action comes first in the row"
    );
    // Opening a stopped plugin's page starts it first and only then opens it:
    // the browser would otherwise load a page nothing answers. A shell request
    // keeps the same automatic start (#388).
    assert!(
        html.contains("function ensureStarted")
            && html.contains("if(!(await ensureStarted(plugin)))return;")
            && html.contains("await waitForPlugin(plugin.id,60000)")
            && html.contains("current.state==='starting'")
            && html.contains("await openPluginUI(service)"),
        "opening a stopped plugin starts it before the page opens"
    );
    // A plugin page may ask its own window to close (same origin, that frame
    // only); the store's detail page uses it instead of going back (#374).
    assert!(
        html.contains("svcd:close-plugin-window")
            && html.contains("event.source!==frame.contentWindow")
            && html.contains("event.origin!==location.origin"),
        "plugin pages can ask their window to close"
    );
    // The catalog is native: two exclusive views, a host-job install, and an
    // update filter. No embedded store page and no cross-window handoff.
    assert!(
        !html.contains("embed=1")
            && !html.contains("svcd:installed")
            && html.contains("function renderAvailable")
            && html.contains("function computeUpdates")
            && html.contains("function installCatalog")
            && html.contains("function cancelInstallJob")
            && html.contains("id=\"installJob\"")
            && html.contains("/api/v1/installs")
            && html.contains("id=\"availableTab\"")
            && html.contains("id=\"updatesBtn\""),
        "the console renders the catalog natively and installs through the host job"
    );
    assert!(
        html.contains("win.close();load()"),
        "closing through the message reloads the list"
    );
    assert!(
        html.contains("function openCatalogDetail")
            && html.contains("function storeCall")
            && html.contains("/api/v1/call")
            && html.contains("store.search")
            && html.contains("version-link"),
        "the catalog detail and update link are native"
    );
    assert!(
        html.contains("function catalogRenderMarkdown")
            && html.contains("catalog-detail-meta")
            && html.contains("catalog-detail-links")
            && html.contains("catalog-detail-summary")
            && html.contains("catalog-detail-close")
            && html.contains("catalogIssuesUrl")
            && html.contains("问题反馈 ↗")
            && html.contains("发布者")
            && html.contains("许可"),
        "the catalog detail renders markdown and shows author/publisher/issues facts"
    );
    assert!(
        html.contains("id=\"catalogRefresh\"")
            && html.contains("onclick=\"refreshCurrentView()\"")
            && html.contains("刷新已安装插件")
            && !html.contains("onclick=\"load()\""),
        "the circled refresh follows the active tab and replaced the header refresh"
    );
    // The window head carries only full screen and close, so the version detail
    // keeps the same chrome as the plugin UI; the config entry is a row action
    // now (#370, #383).
    assert!(
        html.contains("function openAppWindow")
            && html.contains("plugin-window-foot")
            && !html.contains("plugin-window-config")
            && html.contains("actions.appendChild(full);actions.appendChild(close)"),
        "the plugin window head has no config button"
    );
    // The autostart cell is a switch now, not one of two text labels: the
    // three- and four-character boot tags it replaced left the column's right
    // edge ragged, and the pill keeps every row aligned (#367, #441).
    assert!(
        html.contains("autoSwitch.className='autostart-switch'")
            && html.contains("autoSwitch.setAttribute('role','switch')")
            && !html.contains("tag click auto"),
        "the autostart cell is a switch, not a boot tag"
    );
    // 编排 tab 是同一个 shell 里的第二页（#726）：daemon 答得出 /api/v1/flows
    // 才出现；它列 flow/2.0 定义、用 v4 编辑器打开、用 /api/v1/runs 起 run，
    // run 详情走 run 级 SSE（fetch + Last-Event-ID）。v1 的定义 textarea、
    // trigger/日志抽屉与 retry plan 都不该再出现在页面里。
    assert!(
        html.contains("id=\"pageFlows\"")
            && html.contains("id=\"flowPage\"")
            && html.contains("function probeOrchestration")
            && html.contains("/api/v1/flows")
            && html.contains("/api/v1/runs")
            && html.contains("/flows/targets")
            && html.contains("function openFlowDocument")
            && html.contains("/definition")
            && html.contains("function openV4Editor")
            && html.contains("function deleteFlow")
            && html.contains("undefined,'DELETE'")
            && html.contains("function openRunDialog")
            && html.contains("function loadStartContext")
            && html.contains("function renderParamFields")
            && html.contains("function renderBindingRows")
            && html.contains("function usesList")
            && html.contains("function openRunDetail")
            && html.contains("function renderRunDetail")
            && html.contains("function runNodes")
            && html.contains("function submitRun")
            && html.contains("function approveRun")
            && html.contains("function signalRun")
            && html.contains("function recoverRun")
            && html.contains("function cancelRun")
            && html.contains("function openRunStream")
            && html.contains("function handleRunFrame")
            && html.contains("function clearFlowRuns")
            && html.contains("清空运行记录")
            && html.contains("Last-Event-ID")
            && html.contains("/events'")
            && !html.contains("EventSource")
            && !html.contains("function canRetryStep")
            && !html.contains("function retryPlanFor")
            && !html.contains("function retryStep")
            && !html.contains("?force=1")
            && html.contains("function connectConsole")
            && html.contains("new WebSocket(")
            && html.contains("'/api/v1/ws'")
            && html.contains("function applyFlowsSnapshot")
            && html.contains("function applyServicesSnapshot")
            && html.contains("function applyConsoleSnapshot")
            && !html.contains("function syncFlowPoll")
            && html.contains("id=\"flowQuery\"")
            && html.contains("function setFlowQuery")
            && html.contains("id=\"flowAdd\"")
            && html.contains("id=\"flowAddMenu\"")
            && html.contains("function openFlowCompose")
            && html.contains("function pickFlowFile")
            && html.contains("function uploadFlowFile")
            && !html.contains("1 入口")
            && !html.contains("tr.onclick"),
        "the console lists flow/2.0 definitions, opens the v4 editor and starts/controls runs"
    );
    // On a phone the card's icon sits on the same left edge as the labels
    // below it (#367).
    assert!(
        html.contains(".tablewrap td:first-child{padding:0}"),
        "the phone card aligns its icon with the labels"
    );
    assert!(
        !html.contains("svcd · 配置") && !html.contains("悬停参数旁的 ?"),
        "the settings head carries only its title"
    );
    assert!(
        html.contains(".empty.hidden{display:none}"),
        "the empty state must hide when the list has rows"
    );
    assert!(
        html.contains("empty-art-button") && html.contains("aria-label=\"上传安装插件\""),
        "the empty + opens the same upload picker as the toolbar"
    );
    // The upload install asks which root when the switch is on and there is
    // more than one; the plugin store reads the same flag (#299).
    assert!(
        html.contains("function chooseInstallRoot") && html.contains("manualInstallRoot"),
        "the upload page must offer the install-root picker"
    );
    assert!(
        html.contains("['来源'"),
        "settings dialog keeps provenance in the hover tip"
    );
    // The config window drops the format/field-count line on a phone, while the
    // footer status stays: save errors land in it (#368, #470, #475).
    assert!(
        html.contains("meta.className='config-meta'")
            && html.contains(".config-meta{display:none}")
            && html.contains("foot.appendChild(meta)")
            && html.contains("meta.hidden=Boolean(text)"),
        "the config window hides its meta line on a phone"
    );
    // The raw editor fills the window body and keeps its buttons on the right;
    // the schema form is still preferred whenever the package declares one.
    assert!(
        html.contains("win.body.classList.add('raw')")
            && html.contains(
                ".plugin-window-body.raw{display:flex;flex-direction:column;gap:10px;overflow:hidden}"
            )
            && html.contains(
                ".plugin-window-foot{flex:none;display:flex;align-items:center;justify-content:flex-end;gap:8px;padding:11px 16px;border-top:1px solid var(--line);background:#fff}"
            )
            && html.contains("data.available===true)showConfigFormModal(id,data)"),
        "the raw config window fills the body and keeps save on the right"
    );
    // The config panel is smaller than the plugin canvas; full screen still
    // fills the viewport (#373).
    assert!(
        html.contains(".plugin-window.config{width:min(920px,100%);height:min(720px,90vh)}")
            && html.contains("'plugin-window'+(options.form?' config':'')")
            && html.contains(
                ".plugin-window,.plugin-window.config{width:100%;height:100%;max-height:none;border-radius:0}"
            ),
        "the config window is smaller than the plugin window"
    );
    // The line under a plugin name is the id plus its plugin root's number in
    // the configured list; the full path is only a tip (#308, #313).
    assert!(
        html.contains("where.textContent=plugin.id")
            && html.contains("badge.textContent=plugin.installRootIndex")
            && html.contains("where.title='安装位置：'+plugin.installDir"),
        "the plugin list shows the id and its root number, with the path in the tip"
    );
    // 一次性（tool-only）包在图标右下角显示闪电角标，不再在 id 后显示“一次性”文字。
    assert!(
        html.contains("plugin-tool-badge")
            && html.contains("PLUGIN_TOOL_ONLY_BADGE_ICON")
            && !html.contains("mode-tag"),
        "a tool-only plugin uses the corner lightning badge instead of a visible text tag"
    );
    // Regression guards for the settings form: false spellings are "关", an
    // untouched password is not a mismatch, and a restart that expires the
    // session stops the poll instead of producing a stream of 401s.
    assert!(
        html.contains("function settingsBool"),
        "boolean settings need on/off/true/false normalization"
    );
    assert!(
        html.contains("if(passwordMismatch)") && !html.contains("changes.auth_passwd===undefined"),
        "saving a non-password setting must not trip the password mismatch check"
    );
    assert!(
        html.contains("登录会话已失效，请重新登录"),
        "the restart poll must stop when the changed password expires the session"
    );
    assert!(
        html.contains("function sessionExpired") && html.matches("sessionExpired();").count() >= 2,
        "settings and upgrade polls must share the expired-session handler"
    );
    let page_again = raw_request(&address, "GET", "/?next=%2Fstatic%2Findex.html", "", b"");
    assert_eq!(
        page_again.status, 200,
        "a login redirect must not turn the console into a 404"
    );
    assert_eq!(
        page_again.body, page.body,
        "the query string must not change the page"
    );
    let duplicate = raw_request(&address, "GET", "/assets/index.html", "", b"");
    assert_eq!(duplicate.status, 404, "the page has one URL only");
    let alias = raw_request(&address, "GET", "/index.html", "", b"");
    assert_eq!(alias.status, 404, "the console owns / only");
    let missing = raw_request(&address, "GET", "/assets/missing.css", "", b"");
    assert_eq!(
        missing.status, 404,
        "the asset table has no directory index"
    );

    let post = raw_request(&address, "POST", "/", "", b"");
    assert_eq!(post.status, 405);
    assert_eq!(raw_header_values(&post, "allow"), vec!["GET"]);
}

#[test]
fn console_is_served_precompressed() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    // The binary carries only the gzip representation; a client without
    // Accept-Encoding still receives it. Browsers decode gzip, and CLI clients
    // can use `curl --compressed`. Keeping the raw source would add ~46 KiB.
    let page = raw_request(&address, "GET", "/", "", b"");
    assert_eq!(page.status, 200);
    assert_eq!(raw_header_values(&page, "content-encoding"), vec!["gzip"]);
    assert!(raw_header_values(&page, "vary").is_empty());
    let mut decoded = String::new();
    flate2::read::GzDecoder::new(&page.body[..])
        .read_to_string(&mut decoded)
        .expect("gunzip console");
    assert_eq!(decoded, include_str!("../../src/assets/static/index.html"));
    assert!(
        page.body.len() < decoded.len(),
        "gzip must be smaller ({} vs {})",
        page.body.len(),
        decoded.len()
    );
}

#[test]
fn favicon_is_public_and_revalidates() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let source = include_bytes!("../../src/assets/static/favicon.svg");
    let icon = raw_request(&address, "GET", "/assets/favicon.svg", "", b"");
    assert_eq!(icon.status, 200);
    assert_eq!(
        raw_header_values(&icon, "content-type"),
        vec!["image/svg+xml"]
    );
    assert_eq!(raw_header_values(&icon, "content-encoding"), vec!["gzip"]);
    assert_eq!(raw_header_values(&icon, "cache-control"), vec!["no-cache"]);
    assert_eq!(
        raw_header_values(&icon, "x-content-type-options"),
        vec!["nosniff"]
    );
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(&icon.body[..])
        .read_to_end(&mut decoded)
        .expect("gunzip favicon");
    assert_eq!(&decoded[..], &source[..]);
    let etag = raw_header_values(&icon, "etag");
    assert_eq!(etag.len(), 1, "the icon needs one strong validator");

    let length = icon.body.len().to_string();
    let head = raw_request(&address, "HEAD", "/assets/favicon.svg", "", b"");
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty(), "HEAD must not carry a body");
    assert_eq!(
        raw_header_values(&head, "content-length"),
        vec![length.as_str()]
    );

    let revalidated = raw_request_with(
        &address,
        "GET",
        "/assets/favicon.svg",
        "",
        b"",
        &[("If-None-Match", etag[0])],
    );
    assert_eq!(revalidated.status, 304);
    assert!(revalidated.body.is_empty(), "a 304 carries no body");

    let post = raw_request(&address, "POST", "/assets/favicon.svg", "", b"");
    assert_eq!(post.status, 405);
    assert_eq!(raw_header_values(&post, "allow"), vec!["GET"]);

    let versioned = raw_request(&address, "GET", "/assets/favicon.svg?v=1", "", b"");
    assert_eq!(
        versioned.status, 200,
        "a cache-busting query string must not 404"
    );

    let alias = raw_request(&address, "GET", "/favicon.svg", "", b"");
    assert_eq!(alias.status, 404, "assets only live under /assets/");
}

#[test]
fn plugin_web_ui_serves_assets_with_base_and_etag() {
    let (_sandbox, address) = web_ui_sandbox(41);
    let key = SigningKey::from_bytes(&[41u8; 32]);
    let plain = web_plugin_bundle(&key, "plain", false);
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &plain,
    );
    assert_eq!(installed.status, 200, "{}", installed.body);
    assert_eq!(installed.body["id"], "plain");

    let services = request(&address, "GET", "/api/v1/services", "", b"");
    let summaries = services.body["services"].as_array().expect("services");
    let demo = summaries
        .iter()
        .find(|service| service["id"] == "demo")
        .expect("demo");
    let plain = summaries
        .iter()
        .find(|service| service["id"] == "plain")
        .expect("plain");
    assert_eq!(demo["hasUI"], true);
    assert_eq!(plain["hasUI"], false);
    assert_eq!(demo["icon"], "/api/v1/plugins/demo/icon");

    let icon = raw_request(&address, "GET", "/api/v1/plugins/demo/icon", "", b"");
    assert_eq!(icon.status, 200);
    assert_eq!(
        raw_header_values(&icon, "content-type"),
        vec!["image/svg+xml"]
    );
    assert_eq!(raw_header_values(&icon, "cache-control"), vec!["no-cache"]);
    assert!(String::from_utf8_lossy(&icon.body).starts_with("<svg"));
    let no_icon = raw_request(&address, "GET", "/api/v1/plugins/missing/icon", "", b"");
    assert_eq!(no_icon.status, 404, "a plugin without an icon is a 404");

    let base = plugin_ui_base(&address, "demo");

    let page = raw_request(&address, "GET", &base, "", b"");
    assert_eq!(page.status, 200, "{}", String::from_utf8_lossy(&page.body));
    assert_eq!(
        raw_header_values(&page, "content-type"),
        vec!["text/html; charset=utf-8"]
    );
    assert_eq!(raw_header_values(&page, "cache-control"), vec!["no-cache"]);
    assert_eq!(raw_header_values(&page, "vary"), vec!["Accept"]);
    assert_eq!(
        raw_header_values(&page, "x-content-type-options"),
        vec!["nosniff"]
    );
    let html = String::from_utf8_lossy(&page.body);
    assert!(
        html.starts_with(&format!("<!doctype html>\n<base href=\"{}\">\n", base)),
        "{html}"
    );
    assert!(html.contains("plugin page"), "{html}");

    let etags = raw_header_values(&page, "etag");
    assert_eq!(etags.len(), 1, "{:?}", page.headers);
    let etag = etags[0].to_string();
    let revalidated = raw_request_with(
        &address,
        "GET",
        &base,
        "",
        b"",
        &[("If-None-Match", etag.as_str())],
    );
    assert_eq!(revalidated.status, 304);
    assert!(revalidated.body.is_empty());
    assert_eq!(raw_header_values(&revalidated, "etag"), vec![etag.as_str()]);

    let script = raw_request(&address, "GET", &format!("{}app.js", base), "", b"");
    assert_eq!(script.status, 200);
    assert_eq!(
        raw_header_values(&script, "content-type"),
        vec!["text/javascript"]
    );
    assert_eq!(script.body, b"export const answer = 42;\n");

    // A page larger than the stream buffer is chunked through the bounded
    // output buffer; the response still arrives complete and with the base tag.
    let large = raw_request(&address, "GET", &format!("{}large.html", base), "", b"");
    assert_eq!(large.status, 200);
    assert!(large.body.len() > 20_000, "{}", large.body.len());
    let large_html = String::from_utf8_lossy(&large.body);
    assert!(
        large_html.starts_with(&format!("<!doctype html>\n<base href=\"{}\">\n", base)),
        "{}",
        &large_html[..large_html.len().min(120)]
    );
    assert!(large_html.ends_with("</body></html>\n"));

    // The canonical URL has a trailing slash so relative assets resolve.
    let no_slash = raw_request(&address, "GET", base.trim_end_matches('/'), "", b"");
    assert_eq!(no_slash.status, 308);
    assert_eq!(
        raw_header_values(&no_slash, "location"),
        vec![base.as_str()]
    );

    // SPA fallback only for HTML navigations; a missing asset stays a 404.
    let missing_asset = raw_request(&address, "GET", &format!("{}missing.js", base), "", b"");
    assert_eq!(missing_asset.status, 404);
    let spa = raw_request_with(
        &address,
        "GET",
        &format!("{}settings/tunnel", base),
        "",
        b"",
        &[("Accept", "text/html")],
    );
    assert_eq!(spa.status, 200);
    assert!(String::from_utf8_lossy(&spa.body).contains("plugin page"));

    for path in ["/plugin-ui/Demo/", "/plugin-ui/missing/"] {
        let denied = raw_request(&address, "GET", path, "", b"");
        assert_eq!(denied.status, 404, "{path}");
        // A rejected path is not a client-side route: an HTML navigation must
        // not turn traversal into the SPA entry.
        let denied_html =
            raw_request_with(&address, "GET", path, "", b"", &[("Accept", "text/html")]);
        assert_eq!(denied_html.status, 404, "{path} with Accept: text/html");
    }

    // A missing token is refused even for an installed UI.
    let no_token = raw_request(&address, "GET", "/plugin-ui/demo/", "", b"");
    assert_eq!(no_token.status, 401);

    // A plugin without manifest.ui has no route even if payload/web exists.
    let no_ui = raw_request(&address, "GET", "/plugin-ui/plain/", "", b"");
    assert_eq!(no_ui.status, 404);

    let post = raw_request(&address, "POST", &base, "", b"");
    assert_eq!(post.status, 405);
    assert_eq!(raw_header_values(&post, "allow"), vec!["GET"]);
}

#[test]
fn a_slow_realtime_client_does_not_block_other_requests() {
    let (_sandbox, address) = daemon_with_web_event_plugin(60);
    let base = plugin_ui_base(&address, "demo");
    let (mut ws, status, head) = ws_handshake(&address, &format!("{}ws", base), &[]);
    assert_eq!(status, 101, "{head}");

    // A 512 KiB binary message is echoed back. The test never reads the echo,
    // so the server's socket buffer fills and this connection is backpressured.
    ws_send(&mut ws, 0x2, &vec![0x41; 512 * 1024]);
    std::thread::sleep(Duration::from_millis(100));

    // Other connections must still be served while that reader is stalled.
    for _ in 0..4 {
        let response = request(&address, "GET", "/api/v1/version", "", b"");
        assert_eq!(response.status, 200, "{}", response.body);
    }
}

#[test]
fn plugin_ui_realtime_streams_consume_the_long_lived_stream_cap() {
    // One SSE stream fills max_streams. A second long-lived stream is refused
    // before its headers; a one-shot asset is still exempt; closing the stream
    // releases the slot.
    let (_sandbox, address) = web_ui_sandbox_with_conf(58, "max_streams = 1\n");
    let base = plugin_ui_base(&address, "demo");
    let events = format!("{}events", base);
    let ws = format!("{}ws", base);

    let first = sse_connect(&address, &events);
    let second = raw_request(&address, "GET", &events, "", b"");
    assert_eq!(
        second.status,
        503,
        "{}",
        String::from_utf8_lossy(&second.body)
    );
    assert!(String::from_utf8_lossy(&second.body).contains("busy"));
    assert_eq!(raw_header_values(&second, "retry-after"), vec!["1"]);

    let (_stream, status, head) = ws_handshake(&address, &ws, &[]);
    assert_eq!(status, 503, "{head}");

    // A page load is many one-shot responses; it must not trip the cap.
    let page = raw_request(&address, "GET", &base, "", b"");
    assert_eq!(page.status, 200);

    drop(first);
    let mut released = false;
    for _ in 0..100 {
        // A successful SSE response never ends, so probe the head instead of
        // reading to EOF.
        let (status, stream) = sse_probe(&address, &events);
        drop(stream);
        if status == 200 {
            released = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        released,
        "closing the SSE stream must release its max_streams slot"
    );
}

#[test]
fn plugin_ui_assets_do_not_consume_the_long_lived_stream_cap() {
    // One long-lived stream is the whole cap; a browser page still loads all
    // of its assets because one-shot responses are exempt from max_streams.
    let (_sandbox, address) = web_ui_sandbox_with_conf(57, "max_streams = 1\n");
    let base = plugin_ui_base(&address, "demo");

    let mut handles = Vec::new();
    for index in 0..16 {
        let address = address.clone();
        let base = base.clone();
        handles.push(std::thread::spawn(move || {
            let path = match index % 3 {
                0 => base.clone(),
                1 => format!("{}app.js", base),
                _ => format!("{}large.html", base),
            };
            let response = raw_request(&address, "GET", &path, "", b"");
            assert_eq!(response.status, 200, "{path}");
            assert!(!response.body.is_empty(), "{path} returned no body");
        }));
    }
    for handle in handles {
        handle.join().expect("asset request thread");
    }

    // The cap did not leak after the burst.
    let page = raw_request(&address, "GET", &base, "", b"");
    assert_eq!(page.status, 200);
}

#[test]
fn plugin_web_ui_rpc_bridges_tools_call() {
    let (_sandbox, address) = web_ui_sandbox(42);
    let base = plugin_ui_base(&address, "demo");

    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);

    let call = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &rpc_body(7, "status"),
    );
    assert_eq!(call.status, 200, "{}", call.body);
    assert_eq!(call.body["jsonrpc"], "2.0");
    assert_eq!(call.body["id"], 7);
    assert_eq!(call.body["result"]["content"][0]["text"], "pong");
    assert_eq!(call.body["result"]["isError"], false);

    // A fully qualified capability name is accepted too.
    let prefixed = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &rpc_body(8, "demo.status"),
    );
    assert_eq!(prefixed.body["id"], 8);
    assert_eq!(prefixed.body["result"]["content"][0]["text"], "pong");

    // Same-origin Origin is accepted; a foreign one is rejected.
    let origin = format!("http://{}", address);
    let body = rpc_body(9, "status");
    let same_origin = request_with(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &body,
        &[("Origin", origin.as_str())],
    );
    assert_eq!(same_origin.status, 200, "{}", same_origin.body);
    let cross_origin = request_with(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &body,
        &[("Origin", "http://evil.example")],
    );
    assert_eq!(cross_origin.status, 403);

    let unsupported = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        br#"{"jsonrpc":"2.0","id":10,"method":"svcd.ping"}"#,
    );
    assert_eq!(unsupported.status, 200);
    assert_eq!(unsupported.body["id"], 10);
    assert_eq!(unsupported.body["error"]["code"], -32601);

    let malformed = raw_request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        b"{",
    );
    assert_eq!(malformed.status, 200);
    assert_eq!(json_body(&malformed)["error"]["code"], -32700);

    let unknown = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &rpc_body(11, "nope"),
    );
    assert_eq!(unknown.body["id"], 11);
    assert_eq!(unknown.body["error"]["code"], -32602);

    let get = raw_request(&address, "GET", &format!("{}rpc", base), "", b"");
    assert_eq!(get.status, 405);
    assert_eq!(raw_header_values(&get, "allow"), vec!["POST"]);

    // A stopped plugin is a tool error inside a successful JSON-RPC envelope.
    let stopped = request(&address, "POST", "/api/v1/services/demo/stop", "", b"");
    assert_eq!(stopped.status, 200, "{}", stopped.body);
    let call = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &rpc_body(12, "status"),
    );
    assert_eq!(call.status, 200, "{}", call.body);
    assert_eq!(call.body["id"], 12);
    assert_eq!(call.body["result"]["isError"], true);
    assert!(
        call.body["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("not running"),
        "{}",
        call.body
    );
}

#[test]
fn plugin_web_ui_rpc_bridges_explicit_job_methods() {
    let (_sandbox, address) = web_ui_sandbox(42);
    let base = plugin_ui_base(&address, "demo");

    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);

    let job = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "jobs.start",
            "params": {
                "service": "demo",
                "capability": "status",
                "arguments": {},
                "timeout_ms": 600000
            }
        }))
        .expect("job start body"),
    );
    assert_eq!(job.status, 200, "{}", job.body);
    assert_eq!(job.body["id"], 21);
    assert_eq!(job.body["result"]["owner"], "ui:demo", "{}", job.body);
    assert_eq!(job.body["result"]["timeout_ms"], 600000, "{}", job.body);
    let id = job.body["result"]["id"]
        .as_str()
        .expect("job id")
        .to_string();

    let waited = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "jobs.wait",
            "params": {"id": id, "wait_ms": 5000}
        }))
        .expect("job wait body"),
    );
    assert_eq!(waited.status, 200, "{}", waited.body);
    assert_eq!(
        waited.body["result"]["state"], "completed",
        "{}",
        waited.body
    );
    assert_eq!(
        waited.body["result"]["result"], "pong",
        "the job view result is the capability value, not a tools/call envelope: {}",
        waited.body
    );

    let got = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 23,
            "method": "jobs.get",
            "params": {"id": id}
        }))
        .expect("job get body"),
    );
    assert_eq!(got.body["id"], 23);
    assert_eq!(got.body["result"]["id"], id, "{}", got.body);

    let denied = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 24,
            "method": "jobs.start",
            "params": {"service": "other", "capability": "status", "arguments": {}}
        }))
        .expect("denied job start body"),
    );
    assert_eq!(denied.status, 200, "{}", denied.body);
    assert_eq!(denied.body["error"]["code"], -32602, "{}", denied.body);
}

#[test]
fn a_capability_hook_answers_the_plugin_ui_rpc() {
    let (_sandbox, address) = hook_ui_sandbox(43);
    let base = plugin_ui_base(&address, "demo");

    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);

    // The page's `invoke()` lands on the same sink MCP does, so a hook that
    // answers MCP has to answer `/rpc` too (#342).
    let call = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &rpc_body(7, "mode"),
    );
    assert_eq!(call.status, 200, "{}", call.body);
    assert_eq!(call.body["jsonrpc"], "2.0");
    assert_eq!(call.body["id"], 7);
    assert_eq!(call.body["result"]["isError"], false, "{}", call.body);
    assert_eq!(
        call.body["result"]["content"][0]["text"], "{\"mode\":\"tproxy\"}",
        "{}",
        call.body
    );

    // A failing hook is a tool error inside the JSON-RPC envelope, and the one
    // error it must not be is a timeout.
    let failed = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        &rpc_body(8, "fail"),
    );
    assert_eq!(failed.status, 200, "{}", failed.body);
    assert_eq!(failed.body["result"]["isError"], true, "{}", failed.body);
    let detail = failed.body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(detail.contains("exited"), "{detail}");
    assert!(!detail.contains("timed out"), "{detail}");
}

#[test]
fn plugin_ui_sse_streams_plugin_notifications() {
    let (_sandbox, address) = daemon_with_web_event_plugin(51);
    let base = plugin_ui_base(&address, "demo");
    let mut sse = sse_connect(&address, &format!("{}events", base));
    let call = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"status","arguments":{}}}"#,
    );
    assert_eq!(call.status, 200, "{}", call.body);
    assert_eq!(call.body["result"]["content"][0]["text"], "pong");
    let event = sse_wait_for_data(&mut sse, "pong-event");
    assert!(
        event.contains("\"method\":\"notifications/message\""),
        "{event}"
    );
    assert!(event.contains("id: "), "{event}");
}

#[test]
fn plugin_ui_websocket_bridges_calls_notifications_and_control_frames() {
    let (_sandbox, address) = daemon_with_web_event_plugin(52);
    let base = plugin_ui_base(&address, "demo");
    let (mut ws, status, head) = ws_handshake(&address, &format!("{}ws", base), &[]);
    assert_eq!(status, 101, "{head}");
    let request = json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": { "name": "status", "arguments": {} }
    });
    ws_send(&mut ws, 0x1, request.to_string().as_bytes());

    let mut notification = false;
    let mut response = false;
    for _ in 0..6 {
        let (opcode, payload) = ws_read(&mut ws);
        if opcode != 0x1 {
            continue;
        }
        let value: Value = serde_json::from_slice(&payload).expect("ws json");
        if value["method"] == "notifications/message" {
            notification = true;
        }
        if value["id"] == 9 && value["result"]["content"][0]["text"] == "pong" {
            response = true;
        }
        if notification && response {
            break;
        }
    }
    assert!(notification, "notification frame missing");
    assert!(response, "response frame missing");

    ws_send(&mut ws, 0x9, b"ping");
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0xA);
    assert_eq!(payload, b"ping");

    let (mut binary, status, head) = ws_handshake(&address, &format!("{}ws", base), &[]);
    assert_eq!(status, 101, "{head}");
    ws_send(&mut binary, 0x2, b"binary");
    let (opcode, payload) = ws_read(&mut binary);
    assert_eq!(opcode, 0x2);
    assert_eq!(payload, b"binary");
}

/// The `/raw` route only exists for protocol-3 plugins: a JSON-RPC plugin has
/// no raw transport, and a platform without a plugin-stdio reactor says so
/// instead of returning a misleading 404.
#[test]
fn plugin_ui_raw_requires_a_raw_capable_plugin() {
    let (_sandbox, address) = web_ui_sandbox(63);
    let base = plugin_ui_base(&address, "demo");
    let (mut stream, status, head) = ws_handshake(&address, &format!("{}raw", base), &[]);
    let mut body = Vec::new();
    let _ = stream.read_to_end(&mut body);
    let body = String::from_utf8_lossy(&body).to_ascii_lowercase();
    assert_eq!(status, 409, "{head}");
    assert!(body.contains("raw_unavailable"), "{head}{body}");
    assert!(body.contains("protocol 3"), "{head}{body}");
}

#[cfg(unix)]
#[test]
fn plugin_ui_raw_round_trips_binary_frames() {
    let (_sandbox, address) = daemon_with_raw_plugin(61);
    let base = plugin_ui_base(&address, "echo");
    let (mut ws, status, head) = ws_handshake(&address, &format!("{}raw", base), &[]);
    assert_eq!(status, 101, "{head}");

    // One binary frame crosses the plugin link byte for byte.
    ws_send(&mut ws, 0x2, b"raw-bytes\x00\xff");
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0x2, "{}", String::from_utf8_lossy(&payload));
    assert_eq!(payload, b"raw-bytes\x00\xff");

    // A fragmented message is reassembled before it reaches the plugin.
    ws_send_with(&mut ws, 0x2, b"part-one/", false);
    ws_send_with(&mut ws, 0x0, b"part-two", true);
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0x2, "{}", String::from_utf8_lossy(&payload));
    assert_eq!(payload, b"part-one/part-two");

    // A zero-length frame is a valid frame, not a disconnect.
    ws_send(&mut ws, 0x2, b"");
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0x2);
    assert!(payload.is_empty());

    // The transport is binary-only.
    ws_send(&mut ws, 0x1, b"text");
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0x8, "{}", String::from_utf8_lossy(&payload));
    assert_eq!(u16::from_be_bytes([payload[0], payload[1]]), 1003);
}

#[cfg(unix)]
#[test]
fn plugin_ui_raw_closes_on_an_oversized_message() {
    let (_sandbox, address) = daemon_with_raw_plugin_with(62, "ws_raw_max_bytes = 1024\n");
    let base = plugin_ui_base(&address, "echo");
    let (mut ws, status, head) = ws_handshake(&address, &format!("{}raw", base), &[]);
    assert_eq!(status, 101, "{head}");
    ws_send(&mut ws, 0x2, &vec![0x41; 2048]);
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0x8, "{}", String::from_utf8_lossy(&payload));
    assert_eq!(u16::from_be_bytes([payload[0], payload[1]]), 1009);
}

#[cfg(unix)]
#[test]
fn plugin_ui_raw_reports_protocol_errors_with_a_close_frame() {
    let (_sandbox, address) = daemon_with_raw_plugin(64);
    let base = plugin_ui_base(&address, "echo");
    let (mut ws, status, head) = ws_handshake(&address, &format!("{}raw", base), &[]);
    assert_eq!(status, 101, "{head}");

    // A frame with reserved bits set is a protocol violation. The client must
    // see the 1002 close, not a bare EOF from the daemon dropping the socket.
    let mut frame = vec![0xF2, 0x80];
    frame.extend_from_slice(&[1, 2, 3, 4]);
    ws.write_all(&frame).expect("reserved-bit frame");
    ws.flush().expect("flush");
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0x8, "{}", String::from_utf8_lossy(&payload));
    assert_eq!(u16::from_be_bytes([payload[0], payload[1]]), 1002);
}

#[test]
fn plugin_ui_sse_replays_after_last_event_id() {
    let (_sandbox, address) = daemon_with_web_event_plugin(54);
    let base = plugin_ui_base(&address, "demo");
    let mut first = sse_connect(&address, &format!("{}events", base));
    let call = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        br#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"status","arguments":{}}}"#,
    );
    assert_eq!(call.status, 200, "{}", call.body);
    let event = sse_wait_for_data(&mut first, "pong-event");
    let last_id = sse_id(&event).expect("event id");
    drop(first);

    // No SSE subscriber is attached now, so this event survives only in the
    // replay ring until the next connection asks for it.
    let second = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        br#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"status","arguments":{}}}"#,
    );
    assert_eq!(second.status, 200, "{}", second.body);

    let mut replay = sse_connect_with_last_id(&address, &format!("{}events", base), Some(last_id));
    let replayed = sse_wait_for_data(&mut replay, "pong-event");
    let replayed_id = sse_id(&replayed).expect("replayed event id");
    assert!(
        replayed_id > last_id,
        "expected an event after {last_id}, got {replayed_id}: {replayed}"
    );
}

#[test]
fn plugin_ui_websocket_rejects_oversized_messages_with_1009() {
    let (_sandbox, address) = daemon_with_web_event_plugin(55);
    let base = plugin_ui_base(&address, "demo");
    let (mut ws, status, head) = ws_handshake(&address, &format!("{}ws", base), &[]);
    assert_eq!(status, 101, "{head}");
    ws_send(&mut ws, 0x1, &vec![b'x'; 1024 * 1024 + 1]);
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0x8);
    assert_eq!(u16::from_be_bytes([payload[0], payload[1]]), 1009);
}

/// #265: one protocol-3 plugin serves JSON-RPC (stream 0) and raw (stream >= 1)
/// at the same time. The ready ping, a capability call, its notification and a
/// `/raw` echo all cross the same pipes.
#[test]
fn protocol_three_plugin_serves_json_and_raw_together() {
    let (_sandbox, address) = daemon_with_raw_json_plugin(64, "rawjson");
    let base = plugin_ui_base(&address, "rawjson");

    let mut sse = sse_connect(&address, &format!("{}events", base));
    let call = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"echo","arguments":{}}}"#,
    );
    assert_eq!(call.status, 200, "{}", call.body);
    assert_eq!(
        call.body["result"]["content"][0]["text"], "pong",
        "{}",
        call.body
    );

    let event = sse_wait_for_data(&mut sse, "panel-event");
    assert!(
        event.contains("\"method\":\"notifications/message\""),
        "{event}"
    );

    // The same instance still echoes raw frames on its own stream.
    let (mut ws, status, head) = ws_handshake(&address, &format!("{}raw", base), &[]);
    assert_eq!(status, 101, "{head}");
    ws_send(&mut ws, 0x2, b"raw-bytes");
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0x2);
    assert_eq!(payload, b"raw-bytes");
}

/// #266: a plugin can end a raw stream, and it hears about a subscriber that
/// left instead of writing into a dead stream.
#[test]
fn a_plugin_ends_a_raw_stream_and_hears_about_a_subscriber_leaving() {
    let (_sandbox, address) = daemon_with_raw_json_plugin(66, "rawjson");
    let base = plugin_ui_base(&address, "rawjson");
    let mut sse = sse_connect(&address, &format!("{}events", base));

    // Plugin -> subscriber: the close frame becomes a clean WebSocket close.
    let (mut ws, status, head) = ws_handshake(&address, &format!("{}raw", base), &[]);
    assert_eq!(status, 101, "{head}");
    ws_send(&mut ws, 0x2, b"close-me");
    let (opcode, payload) = ws_read(&mut ws);
    assert_eq!(opcode, 0x2);
    assert_eq!(payload, b"close-me");
    let (opcode, _) = ws_read(&mut ws);
    assert_eq!(opcode, 0x8, "the plugin's close must reach the WebSocket");

    // Subscriber -> plugin: dropping the socket makes the hub tell the plugin.
    {
        let (_second, status, head) = ws_handshake(&address, &format!("{}raw", base), &[]);
        assert_eq!(status, 101, "{head}");
    }
    let event = sse_wait_for_data(&mut sse, "stream-closed");
    assert!(
        event.contains("\"method\":\"notifications/message\""),
        "{event}"
    );
}

/// #260: a protocol-2 plugin (length-prefixed JSON) installs and answers a call.
#[test]
fn a_protocol_two_plugin_installs_and_calls() {
    let (_sandbox, address) = daemon_with_protocol_two_plugin(65, "ptwo");
    let base = plugin_ui_base(&address, "ptwo");

    let call = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"echo","arguments":{}}}"#,
    );

    assert_eq!(call.status, 200, "{}", call.body);
    assert_eq!(
        call.body["result"]["content"][0]["text"], "pong",
        "{}",
        call.body
    );
}

/// #265: a non-JSON frame on stream 0 is a protocol violation; the instance is
/// stopped (and the fixture, which misbehaves once, can start again).
#[test]
fn a_non_json_stream_zero_frame_stops_the_instance() {
    let (sandbox, address) = install_raw_json_plugin(67, "garbled", true);
    let started = request(&address, "POST", "/api/v1/services/garbled/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);
    let base = plugin_ui_base(&address, "garbled");

    // The ready ping is answered properly (the fixture only misbehaves on a
    // call); the call gets a non-JSON frame and must take the instance down.
    let _ = request(
        &address,
        "POST",
        &format!("{}rpc", base),
        "application/json",
        br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"echo","arguments":{}}}"#,
    );
    let original_pid = started.body["summary"]["pid"].clone();
    assert!(
        original_pid.is_number(),
        "the first instance never got a pid: {}",
        started.body
    );

    let log = sandbox.logs.join("garbled.log");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut text = String::new();
    while Instant::now() < deadline {
        text = fs::read_to_string(&log).unwrap_or_default();
        if text.contains("protocol violation") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        text.contains("protocol violation"),
        "the violation was not logged: {text}"
    );

    // The violation is logged before the killed process is reaped, so the slot
    // is still `running` with its old pid when the log appears. A start in that
    // window is a no-op and would make this test pass without proving a new
    // instance started, so wait for the forced stop to settle: the pid leaves
    // `summary` only when the kernel has applied the exit.
    wait_until(
        &sandbox,
        "the violated instance never left running",
        || {
            let live = request(&address, "GET", "/api/v1/services/garbled", "", b"");
            live.body["summary"]["pid"].is_null()
        },
        || {
            let live = request(&address, "GET", "/api/v1/services/garbled", "", b"");
            format!("last status: {}", live.body)
        },
    );

    // A stopped slot must spawn a new instance on an explicit start, and the
    // new pid proves the kernel did not hand back the old one.
    let restarted = request(&address, "POST", "/api/v1/services/garbled/start", "", b"");
    assert_eq!(restarted.status, 200, "{}", restarted.body);
    let new_pid = restarted.body["summary"]["pid"].clone();
    assert!(
        new_pid.is_number(),
        "the manual start returned no pid: {}",
        restarted.body
    );
    assert_ne!(
        new_pid, original_pid,
        "the manual start returned the old pid: {}",
        restarted.body
    );

    // The replacement must survive the first moments: a teardown of the old
    // instance must not take the new one down. Backoff is one second, so a
    // death inside this window is still observable here instead of being
    // masked by the `on-failure` restart.
    std::thread::sleep(Duration::from_millis(300));
    let live = request(&address, "GET", "/api/v1/services/garbled", "", b"");
    assert_eq!(live.body["summary"]["state"], "running", "{}", live.body);
    assert_eq!(live.body["summary"]["pid"], new_pid, "{}", live.body);
}
