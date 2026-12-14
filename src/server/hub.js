const list = document.querySelector('#editors');
const frame = document.querySelector('#view');
const empty = document.querySelector('#empty');
const status = document.querySelector('#status');
const workspaceList = document.querySelector('#workspaces');
const actionError = document.querySelector('#action-error');
const addDialog = document.querySelector('#add-dialog');
const stopDialog = document.querySelector('#stop-dialog');
const waiting = new Set(), stopping = new Set();
let selected = location.hash.slice(1), records = [], workspaces = [], stopId = null;
let editorSnapshot = '', workspaceSnapshot = '';
let refreshTimer, refreshing = false, refreshQueued = false;
const sidebar = document.querySelector('#hub-sidebar');
const sidebarToggle = document.querySelector('#sidebar-toggle');
const sidebarBackdrop = document.querySelector('#sidebar-backdrop');
const compactHub = matchMedia('(max-width: 899px)');
let sidebarOpen = !compactHub.matches || !selected;
function showSidebar(open, restoreFocus = false) {
  sidebarOpen = open;
  document.body.classList.toggle('sidebar-collapsed', !open);
  sidebar.inert = !open;
  sidebarToggle.setAttribute('aria-expanded', String(open));
  const label = open ? 'Collapse sidebar' : 'Open sidebar';
  sidebarToggle.setAttribute('aria-label', label);
  sidebarToggle.title = label;
  sidebarBackdrop.hidden = !open || !compactHub.matches;
  if (restoreFocus) sidebarToggle.focus();
}
sidebarToggle.addEventListener('click', () => showSidebar(!sidebarOpen));
sidebarBackdrop.addEventListener('click', () => showSidebar(false, true));
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && compactHub.matches && sidebarOpen && !addDialog.open && !stopDialog.open) {
    showSidebar(false, true);
    event.preventDefault();
  }
});
compactHub.addEventListener('change', () => showSidebar(sidebarOpen));
showSidebar(sidebarOpen);


function error(element, message = '') { element.textContent = message; element.hidden = !message; }
async function api(path, method = 'GET', body, signal) {
  const response = await fetch(path, {method, signal, cache:'no-store', ...(body === undefined ? {} : {body:JSON.stringify(body), headers:{'Content-Type':'application/json'}})});
  const text = await response.text();
  let value;
  try { value = JSON.parse(text); } catch { value = {error:text}; }
  return {response, value};
}
function select(id) {
  if (selected !== id || !frame.getAttribute('src')) frame.src = `/editors/${id}/`;
  selected = id;
  history.replaceState(null, '', `#${id}`);
  frame.hidden = false; empty.hidden = true;
  if (compactHub.matches) showSidebar(false, sidebar.contains(document.activeElement));
  for (const row of list.children) row.querySelector('.editor-select').setAttribute('aria-current', String(row.dataset.id === id));
}
async function start(workspace) {
  if (waiting.has(workspace.id)) return;
  waiting.add(workspace.id); workspaceSnapshot = ''; render();
  error(actionError);
  try {
    const {response, value} = await api(`/api/workspaces/${workspace.id}/start`, 'POST', {});
    if (!response.ok) throw new Error(value.error || 'Could not start editor');
    if (value.editor_id) { waiting.delete(workspace.id); select(value.editor_id); }
  } catch (failure) { waiting.delete(workspace.id); error(actionError, failure.message); }
  workspaceSnapshot = '';
  render();
  void refresh();
}
async function stop(id, choice = null) {
  if (stopping.has(id)) return;
  stopping.add(id);
  error(document.querySelector('#stop-error'));
  try {
    const {response, value} = await api(`/api/editors/${id}/stop`, 'POST', {choice});
    if (response.status === 409 && value.dirty) {
      stopId = id;
      document.querySelector('#stop-message').textContent = `Save changes before stopping ${records.find(record => record.id === id)?.title || 'this editor'}?`;
      if (!stopDialog.open) stopDialog.showModal();
    } else if (!response.ok) throw new Error(value.error || 'Could not stop editor');
    else { stopDialog.close(); stopId = null; void refresh(); }
  } catch (failure) { error(stopDialog.open ? document.querySelector('#stop-error') : actionError, failure.message); }
  finally { stopping.delete(id); }
}
const taskStatusLabels = {
  preparing: 'Preparing', completed: 'Completed', publishing: 'Publishing', planned: 'Planned',
  published: 'Published', merging: 'Merging', merged: 'Merged', blocked: 'Error',
  needs_input: 'Needs input', interrupted: 'Interrupted', cancelled: 'Cancelled',
  deleting: 'Deletion pending', other: 'Other',
};
function taskGauge(label, count, total) {
  const gauge = document.createElement('div'); gauge.className = 'task-gauge';
  const caption = document.createElement('span'); caption.textContent = label;
  const ratio = document.createElement('span'); ratio.textContent = total == null ? count : `${count}/${total}`;
  gauge.append(caption, ratio);
  if (total == null) return gauge;
  const meter = document.createElement('meter');
  meter.max = Math.max(total, 1); meter.value = Math.min(count, meter.max);
  meter.setAttribute('aria-label', label);
  meter.setAttribute('aria-valuetext', `${count} of ${total} tasks`);
  gauge.append(meter);
  return gauge;
}
function renderTaskSummaries() {
  for (const [index, row] of [...workspaceList.children].entries()) {
    const workspace = workspaces[index];
    if (!workspace) continue;
    for (const session of row.querySelectorAll('.workspace-session')) {
      const summary = workspace.task_summaries?.[session.dataset.editor];
      const key = JSON.stringify(summary ?? null);
      if (session.dataset.tasks === key) continue;
      session.dataset.tasks = key;
      const running = session.querySelector('.workspace-running');
      const statuses = session.querySelector('.workspace-task-statuses');
      statuses.replaceChildren();
      if (!summary) {
        running.textContent = 'Task status unavailable';
        continue;
      }
      running.replaceChildren(taskGauge('Running tasks', summary.running, summary.max_parallel_tasks));
      for (const [status, label] of Object.entries(taskStatusLabels)) {
        const count = summary.by_status[status];
        if (count) statuses.append(taskGauge(label, count, summary.total));
      }
    }
  }
}
function render() {
  const editorKey = JSON.stringify(records);
  if (editorSnapshot !== editorKey) {
    editorSnapshot = editorKey; list.replaceChildren();
    for (const record of records) {
      const row = document.createElement('div'); row.className = 'editor-row'; row.dataset.id = record.id;
      const button = document.createElement('button'); button.className = 'editor-select'; button.title = record.workspace || record.title;
      button.setAttribute('aria-current', String(record.id === selected));
      const title = document.createElement('strong'); title.textContent = record.title.replace(/^Focus Editor — /, '');
      const detail = document.createElement('small'); detail.textContent = `${({native:'Native', app:'App window', headless:'Browser session'})[record.mode] || 'Editor'} · ${record.id.slice(0,6)}`;
      button.append(title, detail); button.addEventListener('click', () => select(record.id)); row.append(button);
      if (record.mode === 'headless') {
        const button = document.createElement('button'); button.className = 'stop-editor'; button.textContent = 'Stop'; button.title = 'Stop this browser session';
        button.addEventListener('click', () => void stop(record.id)); row.append(button);
      }
      list.append(row);
    }
  }
  const workspaceKey = JSON.stringify([workspaces.map(({task_summaries, ...workspace}) => workspace), [...waiting]]);
  if (workspaceSnapshot !== workspaceKey) {
    workspaceSnapshot = workspaceKey; workspaceList.replaceChildren();
    for (const workspace of workspaces) {
      const row = document.createElement('section'); row.className = 'workspace'; row.dataset.workspace = workspace.id;
      const title = document.createElement('strong'); title.textContent = workspace.name;
      const path = document.createElement('small'); path.textContent = workspace.path; path.title = workspace.path;
      const detail = document.createElement('span'); detail.className = 'workspace-state';
      detail.textContent = waiting.has(workspace.id) || workspace.state === 'starting' ? 'Starting…' : ({running:'Running', stopped:'Stopped', unavailable:'Folder unavailable', failed:'Start failed'})[workspace.state];
      row.append(title, path, detail);
      if (workspace.editors.length) {
        for (const id of workspace.editors) {
          const session = document.createElement('div'); session.className = 'workspace-session'; session.dataset.editor = id;
          const open = document.createElement('div'); open.className = 'workspace-open';
          const button = document.createElement('button'); button.textContent = workspace.editors.length > 1 ? `Open ${id.slice(0,6)}` : 'Open';
          button.addEventListener('click', () => select(id));
          const running = document.createElement('div'); running.className = 'workspace-running';
          const statuses = document.createElement('div'); statuses.className = 'workspace-task-statuses';
          open.append(button, running); session.append(open, statuses); row.append(session);
        }
      } else {
        const button = document.createElement('button'); button.className = 'start-workspace'; button.textContent = 'Start';
        button.disabled = waiting.has(workspace.id) || workspace.launching || workspace.state === 'unavailable';
        button.addEventListener('click', () => void start(workspace)); row.append(button);
      }
      if (workspace.error) { const message = document.createElement('p'); message.className = 'workspace-error'; message.textContent = workspace.error; row.append(message); }
      workspaceList.append(row);
    }
    if (!workspaces.length) { const hint = document.createElement('p'); hint.className = 'subtitle'; hint.textContent = 'Previously opened workspaces will be listed here.'; workspaceList.append(hint); }
  }
  renderTaskSummaries();
  status.textContent = records.length ? `${records.length} editor${records.length === 1 ? '' : 's'} running` : 'No editors are open';
}
async function refresh(onLoad = false) {
  if (document.hidden && !onLoad) return;
  clearTimeout(refreshTimer);
  if (refreshing) { refreshQueued = true; return; }
  refreshing = true;
  const controller = new AbortController();
  const deadline = setTimeout(() => controller.abort(), 10000);
  try {
    const responses = await Promise.allSettled([
      api('/api/editors', 'GET', undefined, controller.signal),
      api('/api/workspaces', 'GET', undefined, controller.signal),
    ]);
    if (responses.some(result => result.status === 'rejected')) throw new Error('Could not load editors and workspaces');
    const [editors, known] = responses.map(result => result.value);
    if (!editors.response.ok || !known.response.ok) throw new Error('Could not load editors and workspaces');
    records = editors.value; workspaces = known.value;
    for (const id of [...waiting]) {
      const workspace = workspaces.find(workspace => workspace.id === id);
      if (workspace?.editors.length && records.some(record => record.id === workspace.editors[0])) { waiting.delete(id); select(workspace.editors[0]); }
      else if (workspace?.state === 'failed' || workspace?.state === 'unavailable') waiting.delete(id);
    }
    render();
    if (!records.some(record => record.id === selected)) {
      frame.removeAttribute('src'); frame.hidden = true; empty.hidden = false; selected = '';
      if (records.length) select(records[0].id);
    } else if (!frame.getAttribute('src')) select(selected);
  } catch (failure) { status.textContent = failure.message; }
  finally {
    clearTimeout(deadline);
    refreshing = false;
    if (refreshQueued) { refreshQueued = false; void refresh(); }
    else if (!document.hidden) refreshTimer = setTimeout(refresh, 5000);
  }
}
document.querySelector('#add-workspace').addEventListener('click', () => { error(document.querySelector('#add-error')); addDialog.showModal(); document.querySelector('#workspace-path').focus(); });
document.querySelector('#add-cancel').addEventListener('click', () => addDialog.close());
document.querySelector('#add-form').addEventListener('submit', async event => {
  event.preventDefault();
  const button = document.querySelector('#add-submit'); button.disabled = true;
  try {
    const {response, value} = await api('/api/workspaces', 'POST', {path:document.querySelector('#workspace-path').value.trim()});
    if (!response.ok) throw new Error(value.error || 'Could not add workspace');
    addDialog.close(); document.querySelector('#add-form').reset(); void refresh();
  } catch (failure) { error(document.querySelector('#add-error'), failure.message); }
  finally { button.disabled = false; }
});
document.querySelector('#stop-save').addEventListener('click', () => void stop(stopId, 'save'));
document.querySelector('#stop-discard').addEventListener('click', () => void stop(stopId, 'discard'));
document.querySelector('#stop-cancel').addEventListener('click', () => { stopDialog.close(); stopId = null; });
document.addEventListener('visibilitychange', () => {
  if (document.hidden) clearTimeout(refreshTimer);
  else void refresh();
});
void refresh(true);
