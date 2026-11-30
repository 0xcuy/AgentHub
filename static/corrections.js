/* Run Steering workspace view: attach mid-turn corrections to active runs and
   watch worker acknowledgements move queued -> seen -> applied in near real
   time. Dynamic values are always written with textContent, never HTML. */
(() => {
  const state = {
    runs: [],
    corrections: [],
    summary: { queued_count: 0, seen_count: 0, applied_count: 0 },
    selectedRunId: null,
    timer: null,
    activeFn: () => true,
    shellReady: false,
    refreshing: false,
  };

  const $ = (sel) => document.querySelector(sel);
  const stream = () => $('#stream');

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function toast(message, kind = 'ok') {
    const stack = $('#toast-stack');
    if (!stack) return;
    const item = el('div', `toast${kind === 'err' ? ' err' : ''}`);
    item.setAttribute('role', kind === 'err' ? 'alert' : 'status');
    item.appendChild(el('span', 'toast-dot'));
    item.lastChild.setAttribute('aria-hidden', 'true');
    item.appendChild(el('span', '', message));
    stack.appendChild(item);
    setTimeout(() => {
      item.classList.add('leaving');
      setTimeout(() => item.remove(), 220);
    }, 3200);
  }

  function when(iso) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso || '';
    return d.toLocaleString(undefined, {
      month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit',
    });
  }

  async function api(path, opts = {}) {
    const res = await fetch(path, {
      ...opts,
      headers: {
        'Content-Type': 'application/json',
        ...(opts.headers || {}),
      },
    });
    if (res.status === 401) {
      location.href = '/login';
      throw new Error('unauthorized');
    }
    if (!res.ok) {
      const v = await res.json().catch(() => ({}));
      throw new Error(v.error?.message || `${res.status} ${res.statusText}`);
    }
    return res.status === 204 ? null : res.json();
  }

  function ensureStyles() {
    if ($('#run-corrections-style')) return;
    const style = document.createElement('style');
    style.id = 'run-corrections-style';
    style.textContent = `
      .rc-wrap { max-width: 960px; margin: 0 auto; width: 100%; min-width: 0; display: grid; gap: var(--sp-4); }
      .rc-wrap * { min-width: 0; box-sizing: border-box; }
      .rc-card { border: 1px solid var(--border); border-radius: var(--r-xl); background: linear-gradient(180deg, rgba(255,255,255,.052), rgba(255,255,255,.026)); box-shadow: 0 18px 50px -30px rgba(0,0,0,.75); padding: var(--sp-4); display: grid; gap: var(--sp-3); overflow: hidden; }
      .rc-head { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--sp-3); flex-wrap: wrap; }
      .rc-head h2, .rc-head h3 { margin: 0; color: var(--heading); font-family: var(--display); letter-spacing: -.01em; }
      .rc-head p { margin: 4px 0 0; color: var(--muted); font-size: var(--fs-sm); }
      .rc-refresh { min-height: 34px; padding: 0 12px; font-size: var(--fs-xs); }
      .rc-field { display: grid; gap: 7px; }
      .rc-field label, .rc-radio-label { color: var(--muted); font-size: var(--fs-xs); font-weight: 700; letter-spacing: .04em; text-transform: uppercase; }
      .rc-field select, .rc-field textarea { width: 100%; background: var(--bg-deep); color: var(--text); border: 1px solid var(--border); border-radius: var(--r-lg); padding: 10px 12px; font: inherit; font-size: var(--fs-sm); box-shadow: inset 0 1px 3px rgba(0,0,0,.35); }
      .rc-field textarea { min-height: 96px; resize: vertical; line-height: 1.5; }
      .rc-field select:focus, .rc-field textarea:focus { outline: none; border-color: var(--accent); box-shadow: inset 0 1px 3px rgba(0,0,0,.35), 0 0 0 3px rgba(139,123,255,.2); }
      .rc-run-meta { margin: 0; color: var(--faint); font-size: var(--fs-xs); overflow-wrap: anywhere; }
      .rc-form-row { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: var(--sp-3); }
      .rc-priority { display: inline-flex; align-items: center; border: 1px solid var(--border); border-radius: 999px; overflow: hidden; }
      .rc-priority label { display: inline-flex; align-items: center; gap: 6px; min-height: 36px; padding: 0 12px; color: var(--muted); font-size: var(--fs-sm); cursor: pointer; }
      .rc-priority label:first-child { border-right: 1px solid var(--border); }
      .rc-priority input { accent-color: var(--gold); margin: 0; }
      .rc-priority label:has(input:checked) { color: var(--heading); background: rgba(139,123,255,.12); }
      .rc-form-msg { margin: 0; min-height: 1.2em; color: var(--err); font-size: var(--fs-xs); }
      .rc-counts { display: flex; flex-wrap: wrap; gap: 7px; align-items: center; }
      .rc-count { border: 1px solid var(--border); border-radius: 999px; padding: 3px 9px; color: var(--muted); font-size: var(--fs-xs); font-variant-numeric: tabular-nums; }
      .rc-list { display: grid; gap: var(--sp-3); }
      .rc-item { border: 1px solid var(--border); border-radius: var(--r-lg); background: rgba(5,6,12,.28); padding: var(--sp-3); display: grid; gap: 8px; overflow: hidden; }
      .rc-item-head { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
      .rc-item-id { color: var(--heading); font-weight: 700; }
      .rc-status { display: inline-flex; align-items: center; gap: 5px; padding: 2px 9px; border-radius: 999px; font-size: var(--fs-xs); font-weight: 700; border: 1px solid transparent; text-transform: capitalize; }
      .rc-status::before { content: ''; width: 7px; height: 7px; border-radius: 50%; background: currentColor; }
      .rc-status-queued { color: #f5c46b; background: rgba(245,196,107,.1); border-color: rgba(245,196,107,.38); animation: rcQueuedPulse 1.8s ease-in-out infinite; }
      .rc-status-seen { color: #7dd3fc; background: rgba(125,211,252,.1); border-color: rgba(125,211,252,.38); }
      .rc-status-applied { color: #34d399; background: rgba(52,211,153,.1); border-color: rgba(52,211,153,.38); }
      .rc-status-superseded { color: #9aa4b2; background: rgba(148,163,184,.08); border-color: rgba(148,163,184,.24); }
      @keyframes rcQueuedPulse { 0%, 100% { opacity: 1; } 50% { opacity: .58; } }
      .rc-priority-badge { padding: 2px 8px; border-radius: 999px; font-size: 10.5px; font-weight: 800; letter-spacing: .06em; text-transform: uppercase; color: #fdba74; background: rgba(245,158,11,.14); border: 1px solid rgba(245,158,11,.45); }
      .rc-instruction { margin: 0; color: var(--text); font-size: var(--fs-md); line-height: 1.55; white-space: pre-wrap; overflow-wrap: anywhere; }
      .rc-meta, .rc-note { margin: 0; color: var(--faint); font-size: var(--fs-xs); overflow-wrap: anywhere; }
      .rc-note { color: var(--muted); border-left: 2px solid var(--mint); padding-left: 9px; white-space: pre-wrap; }
      .rc-empty { text-align: center; color: var(--muted); padding: var(--sp-7) var(--sp-4); border: 1px dashed var(--border); border-radius: var(--r-lg); }
      .rc-empty b { display: block; color: var(--heading); font-family: var(--display); margin-bottom: 4px; }
      .rc-error { color: var(--err); }
      @media (max-width: 520px) {
        .rc-card { padding: var(--sp-3); border-radius: var(--r-lg); }
        .rc-form-row { align-items: stretch; flex-direction: column; }
        .rc-form-row .btn { width: 100%; min-height: 44px; }
        .rc-priority { width: 100%; }
        .rc-priority label { flex: 1; justify-content: center; min-height: 42px; }
        .rc-head .btn { width: 100%; }
      }
      @media (prefers-reduced-motion: reduce) {
        .rc-status-queued { animation: none; }
      }
    `;
    document.head.appendChild(style);
  }

  function selectedRun() {
    return state.runs.find((r) => String(r.id) === String(state.selectedRunId)) || null;
  }

  function renderShell() {
    const root = stream();
    if (!root) return;
    root.textContent = '';

    const wrap = el('div', 'rc-wrap');

    const picker = el('section', 'rc-card');
    const pickerHead = el('div', 'rc-head');
    const titleBox = el('div');
    titleBox.appendChild(el('h2', '', 'Run Steering'));
    titleBox.appendChild(el('p', '', 'Correct a running agent without cancelling its run.'));
    const refresh = el('button', 'btn rc-refresh', 'Refresh');
    refresh.type = 'button';
    refresh.id = 'rc-refresh';
    pickerHead.appendChild(titleBox);
    pickerHead.appendChild(refresh);
    picker.appendChild(pickerHead);

    const runField = el('div', 'rc-field');
    const runLabel = el('label', '', 'Active run');
    runLabel.htmlFor = 'rc-run-select';
    const select = el('select');
    select.id = 'rc-run-select';
    runField.appendChild(runLabel);
    runField.appendChild(select);
    picker.appendChild(runField);
    picker.appendChild(el('p', 'rc-run-meta'));
    picker.lastChild.id = 'rc-run-meta';
    wrap.appendChild(picker);

    const formCard = el('section', 'rc-card');
    const formHead = el('div', 'rc-head');
    const formTitle = el('div');
    formTitle.appendChild(el('h3', '', 'Send Mid-Run Correction'));
    formTitle.appendChild(el('p', '', 'The worker picks it up between tool calls; the run keeps going.'));
    formHead.appendChild(formTitle);
    formCard.appendChild(formHead);

    const form = el('form');
    form.id = 'rc-correction-form';
    const instructionField = el('div', 'rc-field');
    const instructionLabel = el('label', '', 'Correction instruction');
    instructionLabel.htmlFor = 'rc-instruction';
    const textarea = el('textarea');
    textarea.id = 'rc-instruction';
    textarea.maxLength = 4000;
    textarea.required = true;
    textarea.placeholder = 'Example: keep the current run, but use the compact table layout instead…';
    instructionField.appendChild(instructionLabel);
    instructionField.appendChild(textarea);
    form.appendChild(instructionField);

    const row = el('div', 'rc-form-row');
    const priorityWrap = el('div');
    priorityWrap.appendChild(el('div', 'rc-radio-label', 'Priority'));
    const priority = el('div', 'rc-priority');
    const normalLabel = el('label');
    const normal = document.createElement('input');
    normal.type = 'radio';
    normal.name = 'rc-priority';
    normal.value = 'normal';
    normal.checked = true;
    normalLabel.appendChild(normal);
    normalLabel.appendChild(document.createTextNode('Normal'));
    const urgentLabel = el('label');
    const urgent = document.createElement('input');
    urgent.type = 'radio';
    urgent.name = 'rc-priority';
    urgent.value = 'urgent';
    urgentLabel.appendChild(urgent);
    urgentLabel.appendChild(document.createTextNode('Urgent'));
    priority.appendChild(normalLabel);
    priority.appendChild(urgentLabel);
    priorityWrap.appendChild(priority);
    row.appendChild(priorityWrap);
    const submit = el('button', 'btn btn-primary', 'Steer Running Agent');
    submit.type = 'submit';
    submit.id = 'rc-submit';
    row.appendChild(submit);
    form.appendChild(row);
    form.appendChild(el('p', 'rc-form-msg'));
    form.lastChild.id = 'rc-form-msg';
    form.lastChild.setAttribute('role', 'alert');
    formCard.appendChild(form);
    wrap.appendChild(formCard);

    const timeline = el('section', 'rc-card');
    const timelineHead = el('div', 'rc-head');
    const timelineTitle = el('div');
    timelineTitle.appendChild(el('h3', '', 'Correction timeline'));
    timelineTitle.appendChild(el('p', '', 'Queued means the worker has not picked it up yet.'));
    const counts = el('div', 'rc-counts');
    counts.appendChild(el('span', 'rc-count'));
    counts.lastChild.id = 'rc-queued-count';
    counts.appendChild(el('span', 'rc-count'));
    counts.lastChild.id = 'rc-seen-count';
    counts.appendChild(el('span', 'rc-count'));
    counts.lastChild.id = 'rc-applied-count';
    timelineHead.appendChild(timelineTitle);
    timelineHead.appendChild(counts);
    timeline.appendChild(timelineHead);
    const list = el('div', 'rc-list');
    list.id = 'rc-correction-list';
    timeline.appendChild(list);
    wrap.appendChild(timeline);

    root.appendChild(wrap);
    state.shellReady = true;

    refresh.addEventListener('click', () => refreshAll(true));
    select.addEventListener('change', async () => {
      state.selectedRunId = select.value ? Number(select.value) : null;
      await loadCorrections();
      updateDynamic();
    });
    form.addEventListener('submit', submitCorrection);
  }

  function updateRunPicker() {
    const select = $('#rc-run-select');
    const meta = $('#rc-run-meta');
    if (!select || !meta) return;
    const stillThere = state.runs.some((r) => String(r.id) === String(state.selectedRunId));
    if (!stillThere) state.selectedRunId = state.runs[0]?.id ?? null;
    select.textContent = '';
    if (state.runs.length === 0) {
      const option = el('option', '', 'No active runs in this workspace');
      option.value = '';
      select.appendChild(option);
      select.disabled = true;
      meta.textContent = 'Start or trigger an agent run, then return here to steer it.';
      return;
    }
    select.disabled = false;
    for (const run of state.runs) {
      const option = el('option', '', `Run #${run.id} · @${run.agent_handle} · ${run.status}`);
      option.value = String(run.id);
      if (String(run.id) === String(state.selectedRunId)) option.selected = true;
      select.appendChild(option);
    }
    const run = selectedRun();
    meta.textContent = run
      ? `@${run.agent_handle} (${run.agent_name}) · ${run.trigger_type} · message #${run.message_id ?? '—'} · attempts ${run.attempts} · updated ${when(run.updated_at)}`
      : '';
  }

  function statusBadge(status) {
    return el('span', `rc-status rc-status-${status}`, status);
  }

  function correctionCard(correction) {
    const item = el('article', 'rc-item enter');
    const head = el('div', 'rc-item-head');
    head.appendChild(el('span', 'rc-item-id', `Correction #${correction.id}`));
    head.appendChild(statusBadge(correction.status));
    if (correction.priority === 'urgent') head.appendChild(el('span', 'rc-priority-badge', 'Urgent'));
    item.appendChild(head);
    item.appendChild(el('p', 'rc-instruction', correction.instruction));

    const times = [`queued ${when(correction.created_at)}`];
    if (correction.seen_at) times.push(`seen ${when(correction.seen_at)}`);
    if (correction.applied_at) times.push(`applied ${when(correction.applied_at)}`);
    item.appendChild(el('p', 'rc-meta', times.join(' · ')));
    if (correction.worker_note) item.appendChild(el('p', 'rc-note', correction.worker_note));
    return item;
  }

  function updateCorrections() {
    const list = $('#rc-correction-list');
    if (!list) return;
    $('#rc-queued-count').textContent = `${state.summary.queued_count ?? 0} queued`;
    $('#rc-seen-count').textContent = `${state.summary.seen_count ?? 0} seen`;
    $('#rc-applied-count').textContent = `${state.summary.applied_count ?? 0} applied`;
    list.textContent = '';
    if (!state.selectedRunId) {
      const empty = el('div', 'rc-empty');
      empty.appendChild(el('b', '', 'No active run selected'));
      empty.appendChild(el('span', '', 'Choose an active run before sending a correction.'));
      list.appendChild(empty);
      return;
    }
    if (state.corrections.length === 0) {
      const empty = el('div', 'rc-empty');
      empty.appendChild(el('b', '', 'No corrections yet'));
      empty.appendChild(el('span', '', 'Send one above; it will stay Queued until the worker polls it.'));
      list.appendChild(empty);
      return;
    }
    state.corrections.forEach((correction) => list.appendChild(correctionCard(correction)));
  }

  function updateDynamic() {
    updateRunPicker();
    updateCorrections();
    const submit = $('#rc-submit');
    const textarea = $('#rc-instruction');
    const disabled = !state.selectedRunId;
    if (submit) submit.disabled = disabled;
    if (textarea) textarea.disabled = disabled;
  }

  function clearRetargetedDraft() {
    const textarea = $('#rc-instruction');
    const msg = $('#rc-form-msg');
    if (!textarea || !textarea.value.trim()) return;
    textarea.value = '';
    if (msg) {
      msg.textContent = 'The previous run is no longer active. Draft cleared; review the new target before sending.';
    }
  }

  async function loadRuns() {
    const v = await api('/v1/run-corrections/active-runs?limit=100');
    const previousRunId = state.selectedRunId;
    state.runs = v.runs ?? [];
    if (!state.runs.some((r) => String(r.id) === String(state.selectedRunId))) {
      state.selectedRunId = state.runs[0]?.id ?? null;
      if (previousRunId && String(previousRunId) !== String(state.selectedRunId)) {
        clearRetargetedDraft();
      }
    }
  }

  async function loadCorrections() {
    if (!state.selectedRunId) {
      state.corrections = [];
      state.summary = { queued_count: 0, seen_count: 0, applied_count: 0 };
      return;
    }
    const v = await api(`/v1/runs/${state.selectedRunId}/corrections?status=all`);
    state.corrections = v.corrections ?? [];
    state.summary = v.summary ?? { queued_count: 0, seen_count: 0, applied_count: 0 };
  }

  function renderLoadError(error) {
    const list = $('#rc-correction-list');
    if (!list) return;
    list.textContent = '';
    const empty = el('div', 'rc-empty rc-error');
    empty.appendChild(el('b', '', 'Could not load run steering'));
    empty.appendChild(el('span', '', error.message));
    list.appendChild(empty);
  }

  async function refreshAll(manual = false) {
    if (!state.activeFn() || state.refreshing) return;
    state.refreshing = true;
    try {
      await loadRuns();
      await loadCorrections();
      updateDynamic();
      if (manual) toast('Run steering refreshed');
    } catch (error) {
      renderLoadError(error);
      if (manual) toast(error.message, 'err');
    } finally {
      state.refreshing = false;
    }
  }

  async function submitCorrection(event) {
    event.preventDefault();
    const textarea = $('#rc-instruction');
    const msg = $('#rc-form-msg');
    const submit = $('#rc-submit');
    if (!textarea || !msg || !submit) return;
    msg.textContent = '';
    const instruction = textarea.value.trim();
    if (!instruction) {
      msg.textContent = 'Write the correction first.';
      textarea.focus();
      return;
    }
    if (!state.selectedRunId) {
      msg.textContent = 'Choose an active run first.';
      return;
    }
    const priority = document.querySelector('input[name="rc-priority"]:checked')?.value || 'normal';
    submit.disabled = true;
    try {
      await api(`/v1/runs/${state.selectedRunId}/corrections`, {
        method: 'POST',
        body: JSON.stringify({ instruction, priority }),
      });
      textarea.value = '';
      toast('Correction queued for the running agent');
      await loadCorrections();
      updateDynamic();
    } catch (error) {
      msg.textContent = error.message;
    } finally {
      submit.disabled = !state.selectedRunId;
    }
  }

  async function show(opts = {}) {
    state.activeFn = opts.active || (() => true);
    ensureStyles();
    renderShell();
    updateDynamic();
    await refreshAll(false);
    if (state.timer) clearInterval(state.timer);
    state.timer = setInterval(() => {
      if (!state.activeFn()) {
        clearInterval(state.timer);
        state.timer = null;
        return;
      }
      refreshAll(false);
    }, 2500);
  }

  window.AgentHubCorrections = { show };
})();
