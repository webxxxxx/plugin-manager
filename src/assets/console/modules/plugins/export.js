function exportPlugin(id, kind) {
  if (BUSY) return;
  lock(true);
  const backup = kind === 'backup';
  const path = backup
    ? '/api/v1/export/' + encodeURIComponent(id)
    : '/api/v1/export/' + encodeURIComponent(id) + '/spk';
  boundedFetch(path, { credentials: 'same-origin', headers: authHeaders() }).then(async function (response) {
    if (!response.ok) throw new Error(await errorText(response));
    const blob = await response.blob();
    const disposition = response.headers.get('Content-Disposition') || '';
    let filename = id + (backup ? '.spkb' : '.spk');
    const match = /filename="([^"]+)"/.exec(disposition);
    if (match) filename = match[1];
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement('a');
    anchor.href = url;
    anchor.download = filename;
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    setTimeout(function () { URL.revokeObjectURL(url); }, 1000);
    toast((backup ? '已导出备份（含当前配置） ' : '已导出安装包 ') + filename, 'ok');
  }).catch(function (error) {
    toast('导出失败：' + error.message, 'err');
  }).finally(function () { lock(false); });
}

// Desktop shell hooks. They are only reachable when the WebView injected
// `window.ipc`; the browser console has no caller for them.
window.svcdOpenPlugin = async function (id) {
  try {
    let plugins = LAST_PLUGINS || [];
    let service = plugins.filter(function (item) { return item.id === id; })[0];
    if (!service) {
      plugins = await load();
      service = plugins.filter(function (item) { return item.id === id; })[0];
    }
    if (!service) {
      // The page is behind the LAN login modal; the shell will call this again
      // after a successful login.
      if (!$('login').classList.contains('hidden')) {
        DESKTOP_PENDING_PLUGIN = { id: id, name: id };
        return;
      }
      reportOpenFailure('找不到插件 ' + id);
      toast('找不到插件 ' + id, true);
      return;
    }
    await openPluginUI(service);
  } catch (error) {
    if (String(error.message) === '需要登录') {
      DESKTOP_PENDING_PLUGIN = { id: id, name: id };
      return;
    }
    reportOpenFailure(error.message);
    toast('打开插件失败：' + error.message, 'err');
  }
};

window.svcdOpenResult = function (ok, message) {
  hideDesktopBoot();
  if (!ok) toast('打开插件窗口失败：' + message, 'err');
};

window.svcdShortcutAll = function () {
  const plugins = (LAST_PLUGINS || []).filter(function (item) { return item.hasUI === true; });
  if (!plugins.length) {
    toast('没有带 UI 的插件', true);
    return;
  }
  window.ipc.postMessage(JSON.stringify({
    cmd: 'shortcuts',
    plugins: plugins.map(function (item) {
      return { id: item.id, name: item.displayName || item.id };
    })
  }));
};

window.svcdShortcutResult = function (ok, message) {
  toast(message, !ok);
};

window.svcdToast = function (message) {
  toast(message, false);
};

function createShortcut(id, name) {
  if (!desktopClient()) {
    toast('快捷方式只能在桌面客户端里创建', true);
    return;
  }
  window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', id: id, name: name }));
}

