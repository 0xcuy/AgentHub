/* Run Checkpoints & Resume workspace view. This module owns checkpoint list
   loading, resume-plan inspection, operator resolution actions, and scoped
   styles. Dynamic API data is always written with textContent — never HTML. */
(() => {
  const state = {
    runs: [],
    selectedRunId: null,
    plan: null,
    resolving: '',
  };

  let showSeq = 0;
  let planSeq = 0;
  let activeFn = () => true;

  const $ = (sel) => document.querySelector(sel);
  const stream = () => $('#stream');

  function node(tag, className, text) {
    const el = document.createElement(tag);
    if (className) el.className = className;
    if (text !== undefined && text !== null) el.textContent = String(text);
    return el;
  }

  function clear(el) {
    while (el.firstChild) el.removeChild(el.firstChild);
  }

  function toast(message, kind = 'ok') {
    const stack = $('#toast-stack');
    if (!stack) return;
    const el = document.createElement('div');
    el.className = `toast${kind === 'err' ? ' err' : ''}`;
    el.setAttribute('role', kind === 'err' ? 'alert' : 'status');
    const dot = node('span', 'toast-dot');
    dot.setAttribute('aria-hidden', 'true');
    el.appendChild(dot);
    el.appendChild(node('span', '', message));
    stack.appendChild(el);
    setTimeout(() => {
      el.classList.add('leaving');
      setTimeout(() => el.remove(), 220);
    }, 3200);
  }

  function when(iso) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso || '—';
    return d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
  }

  function ensureStyles() {
    if ($('#run-steps-style')) return;
    const style = document.createElement('style');
    style.id = 'run-steps-style';
    style.textContent = `
      .rs-wrap { max-width: 1180px; margin: 0 auto; width: 100%; min-width: 0; display: grid; grid-template-columns: minmax(250px, 340px) minmax(0, 1fr); gap: var(--sp-4); padding: 0 var(--sp-4) var(--sp-5); box-sizing: border-box; }
      .rs-wrap * { min-width: 0; box-sizing: border-box; }
      .rs-panel { border: 1px solid var(--border); border-radius: var(--r-xl); background: linear-gradient(180deg, rgba(255,255,255,.035), rgba(255,255,255,.018)); overflow: hidden; }
      .rs-panel-head { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--sp-3); padding: var(--sp-4); border-bottom: 1px solid var(--border); }
      .rs-panel-head h2, .rs-panel-head h3 { margin: 0; color: var(--heading); font-size: var(--fs-md); font-weight: 650; }
      .rs-panel-head p { margin: 4px 0 0; color: var(--muted); font-size: var(--fs-xs); line-height: 1.45; }
      .rs-refresh { flex: none; min-height: 32px; padding: 0 12px; font-size: var(--fs-xs); }
      .rs-run-list { display: grid; max-height: calc(100vh - 230px); overflow-y: auto; }
      .rs-run { width: 100%; border: 0; border-bottom: 1px solid var(--border); background: transparent; color: var(--text); text-align: left; padding: var(--sp-3) var(--sp-4); cursor: pointer; display: grid; gap: 6px; font: inherit; transition: background .16s var(--ease); }
      .rs-run:hover { background: rgba(255,255,255,.035); }
      .rs-run.active { background: rgba(139,123,255,.13); box-shadow: inset 3px 0 0 var(--accent-strong); }
      .rs-run-top { display: flex; align-items: center; justify-content: space-between; gap: var(--sp-2); }
      .rs-run-title { color: var(--heading); font-weight: 650; overflow-wrap: anywhere; }
      .rs-run-meta, .rs-run-counts { color: var(--muted); font-size: var(--fs-xs); line-height: 1.4; overflow-wrap: anywhere; }
      .rs-detail { min-height: 320px; }
      .rs-detail-body { padding: var(--sp-4); display: grid; gap: var(--sp-4); }
      .rs-summary { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: var(--sp-3); }
      .rs-metric { border: 1px solid var(--border); border-radius: var(--r-lg); padding: var(--sp-3); background: rgba(5,6,12,.24); }
      .rs-metric b { display: block; color: var(--heading); font-size: 20px; line-height: 1.15; font-variant-numeric: tabular-nums; }
      .rs-metric span { color: var(--muted); font-size: var(--fs-xs); }
      .rs-step-list { display: grid; gap: var(--sp-3); }
      .rs-step { border: 1px solid var(--border); border-radius: var(--r-xl); background: rgba(255,255,255,.025); padding: var(--sp-3); display: grid; gap: var(--sp-3); overflow: hidden; }
      .rs-step-top { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--sp-3); }
      .rs-step-title { color: var(--heading); font-weight: 650; overflow-wrap: anywhere; }
      .rs-step-sub { margin-top: 3px; color: var(--muted); font-size: var(--fs-xs); }
      .rs-kv { display: grid; gap: 7px; }
      .rs-kv-row { display: grid; grid-template-columns: 132px minmax(0, 1fr); gap: var(--sp-3); align-items: start; font-size: var(--fs-xs); }
      .rs-kv-row dt { color: var(--faint); font-weight: 600; }
      .rs-kv-row dd { margin: 0; color: var(--text); overflow-wrap: anywhere; word-break: break-word; font-family: var(--mono); }
      .rs-actions { display: flex; flex-wrap: wrap; gap: var(--sp-2); }
      .rs-actions .btn { min-height: 34px; padding: 0 12px; font-size: var(--fs-xs); }
      .rs-badge { flex: none; display: inline-flex; align-items: center; gap: 6px; padding: 3px 9px; border-radius: 999px; font-size: 11px; font-weight: 700; letter-spacing: .01em; border: 1px solid transparent; white-space: normal; text-align: left; }
      .rs-badge::before { content: ''; width: 7px; height: 7px; border-radius: 999px; background: currentColor; flex: none; }
      .rs-badge.completed, .rs-badge.verified_completed { color: #34d399; background: rgba(52,211,153,.1); border-color: rgba(52,211,153,.3); }
      .rs-badge.uncertain_needs_check { color: #f5c46b; background: rgba(245,196,107,.11); border-color: rgba(245,196,107,.34); }
      .rs-badge.in_progress { color: #7dd3fc; background: rgba(125,211,252,.1); border-color: rgba(125,211,252,.3); }
      .rs-badge.failed { color: #fb7185; background: rgba(251,113,133,.1); border-color: rgba(251,113,133,.3); }
      .rs-badge.verified_safe_to_retry { color: #c4b5fd; background: rgba(196,181,253,.1); border-color: rgba(196,181,253,.3); }
      .rs-badge.run-status { color: var(--muted); background: rgba(148,163,184,.09); border-color: rgba(148,163,184,.22); }
      .rs-empty { padding: var(--sp-6) var(--sp-4); text-align: center; color: var(--muted); }
      .rs-empty b { display: block; color: var(--heading); margin-bottom: 5px; }
      .rs-error { padding: var(--sp-5); color: var(--err); display: grid; justify-items: start; gap: var(--sp-3); }
      @media (max-width: 760px) {
        .rs-wrap { grid-template-columns: minmax(0, 1fr); padding: 0 var(--sp-3) var(--sp-4); gap: var(--sp-3); }
        .rs-run-list { max-height: 280px; }
        .rs-summary { grid-template-columns: minmax(0, 1fr); }
        .rs-step-top { flex-direction: column; }
        .rs-kv-row { grid-template-columns: minmax(0, 1fr); gap: 2px; }
      }
    `;
    document.head.appendChild(style);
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

  function statusLabel(status) {
    if (status === 'completed' || status === 'verified_completed') return 'Completed (Skipped on resume)';
    if (status === 'uncertain_needs_check') return 'Uncertain — Check External Effect';
    if (status === 'in_progress') return 'In Progress';
    if (status === 'failed') return 'Failed';
    if (status === 'verified_safe_to_retry') return 'Safe to Retry';
    return status || 'unknown';
  }

  function badge(status) {
    return node('span', `rs-badge ${status || 'run-status'}`, statusLabel(status));
  }

  function smallRunBadge(status) {
    return node('span', 'rs-badge run-status', status || 'unknown');
  }

  function empty(title, body) {
    const box = node('div', 'rs-empty');
    box.appendChild(node('b', '', title));
    box.appendChild(node('span', '', body));
    return box;
  }

  function errorBox(message, retry) {
    const box = node('div', 'rs-error');
    box.setAttribute('role', 'alert');
    box.appendChild(node('b', '', 'Could not load checkpoint data'));
    box.appendChild(node('span', '', message));
    const btn = node('button', 'btn', 'Retry');
    btn.type = 'button';
    btn.addEventListener('click', retry);
    box.appendChild(btn);
    return box;
  }

  function shell() {
    const wrap = node('div', 'rs-wrap');

    const runsPanel = node('section', 'rs-panel');
    const runsHead = node('div', 'rs-panel-head');
    const runsTitle = node('div');
    runsTitle.appendChild(node('h2', '', 'Run Checkpoints & Resume'));
    runsTitle.appendChild(node('p', '', 'Durable step receipts prevent completed work and uncertain external side effects from being repeated blindly.'));
    runsHead.appendChild(runsTitle);
    const refresh = node('button', 'btn rs-refresh', 'Refresh');
    refresh.type = 'button';
    refresh.id = 'rs-refresh';
    runsHead.appendChild(refresh);
    runsPanel.appendChild(runsHead);
    const runList = node('div', 'rs-run-list');
    runList.id = 'rs-run-list';
    runsPanel.appendChild(runList);

    const detail = node('section', 'rs-panel rs-detail');
    detail.id = 'rs-detail';

    wrap.appendChild(runsPanel);
    wrap.appendChild(detail);
    return { wrap, refresh };
  }

  function renderRuns() {
    const list = $('#rs-run-list');
    if (!list) return;
    clear(list);
    if (state.runs.length === 0) {
      list.appendChild(empty('No runs yet', 'Webhook-triggered or manual runs will appear here once work starts.'));
      return;
    }
    state.runs.forEach((run) => {
      const btn = node('button', `rs-run${run.id === state.selectedRunId ? ' active' : ''}`);
      btn.type = 'button';
      btn.setAttribute('aria-label', `Inspect run ${run.id}`);
      const top = node('div', 'rs-run-top');
      top.appendChild(node('span', 'rs-run-title', `Run #${run.id}`));
      top.appendChild(smallRunBadge(run.status));
      btn.appendChild(top);
      btn.appendChild(node('span', 'rs-run-meta', `@${run.agent_handle} · ${when(run.updated_at)}`));
      const counts = `${run.completed_step_count}/${run.step_count} completed · ${run.uncertain_step_count} need checks`;
      btn.appendChild(node('span', 'run-counts rs-run-counts', counts));
      btn.addEventListener('click', () => selectRun(run.id));
      list.appendChild(btn);
    });
  }

  function metric(value, label) {
    const box = node('div', 'rs-metric');
    box.appendChild(node('b', '', value));
    box.appendChild(node('span', '', label));
    return box;
  }

  function kv(rows) {
    const dl = node('dl', 'rs-kv');
    rows.forEach(([label, value]) => {
      if (!value) return;
      const row = node('div', 'rs-kv-row');
      row.appendChild(node('dt', '', label));
      row.appendChild(node('dd', '', value));
      dl.appendChild(row);
    });
    return dl;
  }

  function stepCard(step) {
    const card = node('article', 'rs-step');
    const top = node('div', 'rs-step-top');
    const titleBox = node('div');
    titleBox.appendChild(node('div', 'rs-step-title', `${step.step_order}. ${step.step_key}`));
    titleBox.appendChild(node('div', 'rs-step-sub', `attempts ${step.attempt_count} · started ${when(step.started_at)}${step.completed_at ? ` · completed ${when(step.completed_at)}` : ''}`));
    top.appendChild(titleBox);
    top.appendChild(badge(step.status));
    card.appendChild(top);

    card.appendChild(kv([
      ['output_ref', step.output_ref],
      ['output_summary', step.output_summary],
      ['external_check_hint', step.external_check_hint],
      ['error_detail', step.error_detail],
      ['idempotency_key', step.idempotency_key],
    ]));

    if (step.status === 'uncertain_needs_check' || (step.status === 'in_progress' && step.has_external_effect)) {
      const actions = node('div', 'rs-actions');
      const done = node('button', 'btn', 'Mark Already Completed');
      done.type = 'button';
      done.disabled = state.resolving !== '';
      done.addEventListener('click', () => resolveStep(step, 'verified_completed'));
      const retry = node('button', 'btn btn-primary', 'Safe to Retry');
      retry.type = 'button';
      retry.disabled = state.resolving !== '';
      retry.addEventListener('click', () => resolveStep(step, 'verified_safe_to_retry'));
      actions.appendChild(done);
      actions.appendChild(retry);
      card.appendChild(actions);
    }
    return card;
  }

  function renderDetail() {
    const detail = $('#rs-detail');
    if (!detail) return;
    clear(detail);
    if (!state.selectedRunId) {
      detail.appendChild(empty('Select a run', 'Choose a run to inspect its ordered checkpoints, reusable outputs, and external-effect verification state.'));
      return;
    }
    if (!state.plan) {
      detail.appendChild(empty('Loading checkpoints…', 'Fetching the durable resume plan.'));
      return;
    }

    const run = state.runs.find((r) => r.id === state.selectedRunId);
    const head = node('div', 'rs-panel-head');
    const titleBox = node('div');
    titleBox.appendChild(node('h3', '', `Run #${state.selectedRunId} resume plan`));
    titleBox.appendChild(node('p', '', run ? `@${run.agent_handle} · run status ${run.status}` : 'Checkpoint receipt inspection'));
    head.appendChild(titleBox);
    if (run) head.appendChild(smallRunBadge(run.status));
    detail.appendChild(head);

    const body = node('div', 'rs-detail-body');
    const summary = node('div', 'rs-summary');
    summary.appendChild(metric(state.plan.skip_steps.length, 'completed steps skipped on resume'));
    summary.appendChild(metric(state.plan.check_before_retry_steps.length, 'external effects needing verification'));
    summary.appendChild(metric(state.plan.next_pending_order ?? '—', 'next pending step order'));
    body.appendChild(summary);

    const list = node('div', 'rs-step-list');
    if ((state.plan.steps || []).length === 0) {
      list.appendChild(empty('No step receipts yet', 'The worker has not begun any checkpointed step for this run.'));
    } else {
      state.plan.steps.forEach((step) => list.appendChild(stepCard(step)));
    }
    body.appendChild(list);
    detail.appendChild(body);
  }

  function render() {
    renderRuns();
    renderDetail();
  }

  async function loadRuns() {
    const v = await api('/v1/run-steps/recent-runs?limit=30');
    state.runs = v.runs || [];
    if (!state.runs.some((r) => r.id === state.selectedRunId)) {
      state.selectedRunId = state.runs[0]?.id || null;
      state.plan = null;
    }
  }

  async function loadPlan(runId) {
    const seq = ++planSeq;
    state.plan = null;
    renderDetail();
    try {
      const v = await api(`/v1/runs/${runId}/resume-plan`);
      if (!activeFn() || seq !== planSeq || state.selectedRunId !== runId) return;
      state.plan = v;
      render();
    } catch (err) {
      if (!activeFn() || seq !== planSeq || state.selectedRunId !== runId) return;
      const detail = $('#rs-detail');
      if (!detail) return;
      clear(detail);
      detail.appendChild(errorBox(err.message, () => loadPlan(runId)));
    }
  }

  function selectRun(runId) {
    state.selectedRunId = runId;
    renderRuns();
    loadPlan(runId);
  }

  async function refreshAll() {
    await loadRuns();
    render();
    if (state.selectedRunId) await loadPlan(state.selectedRunId);
  }

  async function resolveStep(step, resolution) {
    const key = `${step.run_id}:${step.step_key}:${resolution}`;
    state.resolving = key;
    renderDetail();
    try {
      await api(`/v1/runs/${step.run_id}/steps/${encodeURIComponent(step.step_key)}/resolve-check`, {
        method: 'POST',
        body: JSON.stringify({ resolution, attempt_count: step.attempt_count }),
      });
      toast(resolution === 'verified_completed' ? 'Step marked already completed' : 'Step marked safe to retry');
      state.resolving = '';
      await refreshAll();
    } catch (err) {
      state.resolving = '';
      toast(err.message, 'err');
      renderDetail();
    }
  }

  async function show(options = {}) {
    activeFn = options.active || (() => true);
    const seq = ++showSeq;
    ensureStyles();
    const title = $('#pane-title');
    const sub = $('#pane-sub');
    if (title) title.textContent = 'Run Checkpoints & Resume';
    if (sub) sub.textContent = 'Idempotent step receipts and safe restart decisions';
    const composer = $('#composer');
    if (composer) composer.hidden = true;
    const members = $('#members-panel');
    if (members) members.hidden = true;
    const box = stream();
    if (!box) return;
    clear(box);
    const { wrap, refresh } = shell();
    box.appendChild(wrap);
    refresh.addEventListener('click', () => {
      refreshAll().catch((err) => toast(err.message, 'err'));
    });
    render();

    try {
      await loadRuns();
      if (seq !== showSeq || !activeFn()) return;
      render();
      if (state.selectedRunId) await loadPlan(state.selectedRunId);
    } catch (err) {
      if (seq !== showSeq || !activeFn()) return;
      clear(box);
      box.appendChild(errorBox(err.message, () => show(options)));
    }
  }

  window.AgentHubRunSteps = { show };
})();
