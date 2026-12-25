const invoke = window.__TAURI_INTERNALS__.invoke;
const refresh = async () => {
  try {
    const state = await invoke('update_status');
    document.getElementById('title').textContent = state.title;
    document.getElementById('message').textContent = state.message;
    document.getElementById('close').hidden = !(state.done || state.can_install);
    document.getElementById('install').hidden = !state.can_install;
  } catch { /* The process may be exiting after a successful update. */ }
};
document.getElementById('close').onclick = () => invoke('close_update');
document.getElementById('install').onclick = async () => {
  document.getElementById('install').hidden = true;
  document.getElementById('close').hidden = true;
  await invoke('install_update');
  refresh();
};
refresh();
setInterval(refresh, 300);
