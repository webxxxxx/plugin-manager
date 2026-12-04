function button(label, kind, onclick) {
  const el = document.createElement('button');
  el.className = kind;
  el.textContent = label;
  el.onclick = onclick;
  return el;
}

// One shell for the console's small dialogs: the modal, the panel, the caption,
// the hint, the action row, outside-click and Escape. A dialog supplies its
// body and buttons instead of rebuilding the frame each time (#475).
function openDialog(options) {
  options = options || {};
  const modal = document.createElement('div');
  modal.className = 'modal';
  const panel = document.createElement('div');
  panel.className = 'panel' + (options.className ? ' ' + options.className : '');
  if (options.width) {
    panel.style.width = options.width;
    panel.style.maxWidth = options.maxWidth || '92vw';
  }
  if (options.role) {
    panel.setAttribute('role', options.role);
    panel.setAttribute('aria-modal', 'true');
  }
  if (options.label) panel.setAttribute('aria-label', options.label);
  modal.appendChild(panel);
  if (options.title) {
    const title = document.createElement('h1');
    title.className = 'dialog-title';
    title.textContent = options.title;
    panel.appendChild(title);
  }
  if (options.hint) {
    const hint = document.createElement('p');
    hint.className = 'dialog-hint';
    hint.textContent = options.hint;
    panel.appendChild(hint);
  }
  const body = document.createElement('div');
  body.className = 'dialog-body';
  panel.appendChild(body);
  const actions = document.createElement('div');
  actions.className = 'dialog-actions';
  panel.appendChild(actions);
  let closed = false;
  function close() {
    if (closed) return;
    closed = true;
    document.removeEventListener('keydown', onKey);
    modal.remove();
    if (options.onClose) options.onClose();
  }
  function onKey(event) {
    if (event.key !== 'Escape') return;
    event.preventDefault();
    close();
  }
  document.addEventListener('keydown', onKey);
  modal.onclick = function (event) { if (event.target === modal) close(); };
  document.body.appendChild(modal);
  if (options.focus && options.focus.focus) options.focus.focus();
  return { modal: modal, panel: panel, body: body, actions: actions, close: close };
}

