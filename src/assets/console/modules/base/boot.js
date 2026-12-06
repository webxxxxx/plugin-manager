// Enter in the password field logs in, the same way the button does: on a
// phone the keyboard covers the button, and this is the only field on the page.
$('pass').addEventListener('keydown', function (event) {
  if (event.key !== 'Enter') return;
  event.preventDefault();
  login();
});
$('file').addEventListener('change', install);
$('trustfile').addEventListener('change', addTrust);
$('flowFile').addEventListener('change', function () {
  const file = this.files[0];
  this.value = '';
  uploadFlowFile(file);
});
document.addEventListener('click', function (event) {
  if (!event.target.closest('.menu-wrap')) closeMore();
  if (!event.target.closest('.flow-add-wrap')) closeFlowAdd();
  if (!event.target.closest('.help')) hideSettingsTip();
});
document.addEventListener('keydown', function (event) {
  if (event.key === 'Escape') {
    closeMore();
    closeFlowAdd();
    hideSettingsTip();
  }
});
document.addEventListener('visibilitychange', function () {
  if (document.hidden) {
    stopFlowPoll();
    return;
  }
  if (PAGE === 'flows') refreshFlows();
});
// 手改地址（以及历史导航产生的 hash 变化）时，页签跟着 hash 走（#659）。
window.addEventListener('hashchange', applyPageLocation);
window.addEventListener('scroll', hideSettingsTip, true);
boot();
