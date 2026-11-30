/* Undelivered Replies workspace view. Dynamic data is assigned through
   textContent only; saved LLM answers are never interpolated as HTML. */
(() => {
  const FILTER_KEY = 'aghub.deadLettersStatus';
  function savedStatus() {
    try {
      const v = localStorage.getItem(FILTER_KEY);
      return ['pending_resend', 'resent', 'discarded'].includes(v) ? v : 'pending_resend';
    } catch { return 'pending_resend'; }
  }
  const state = {
    items: [],
    agents: [],
    channels: [],
    status: savedStatus(),
    loading: false,
    afterId: null,
    hasMore: false,
    totalCount: 0,
    loadingMore: false,
  };
  let activeFn = () => false;
  let showSeq = 0;
  let liveRefreshQueue = Promise.resolve();

  const $ = (sel) => document.querySelector(sel);
  const stream = () => $('#stream');

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text ?? '';
    return node;
  }

  function toast(message, kind = 'ok') {
    const stack = $('#toast-stack');
    if (!stack) return;
    const node = el('div', `toast${kind === 'err' ? ' err' : ''}`);
    node.setAttribute('role', kind === 'err' ? 'alert' : 'status');
    node.appendChild(el('span', 'toast-dot'));
    node.lastChild.setAttribute('aria-hidden', 'true');
    node.appendChild(el('span', '', message));
    stack.appendChild(node);
    setTimeout(() => {
      node.classList.add('leaving');
      setTimeout(() => node.remove(), 220);
    }, 3200);
  }

  function ensureStyles() {
    if ($('#dead-letters-style')) return;
    const style = document.createElement('style');
    style.id = 'dead-letters-style';
    style.textContent = `
      .dl-wrap{max-width:980px;margin:0 auto;width:100%;min-width:0;display:grid;gap:var(--sp-4)}
      .dl-wrap *{min-width:0;box-sizing:border-box}
      .dl-toolbar{display:flex;align-items:center;justify-content:space-between;gap:var(--sp-3);flex-wrap:wrap;border-bottom:1px solid var(--border);padding-bottom:var(--sp-3)}
      .dl-toolbar h2{margin:0;color:var(--heading);font-family:var(--display);font-size:var(--fs-xl);letter-spacing:-.02em}
      .dl-toolbar p{margin:2px 0 0;color:var(--muted);font-size:var(--fs-sm)}
      .dl-controls{display:flex;gap:8px;align-items:center;flex-wrap:wrap}
      .dl-select,.dl-target{background:var(--bg-deep);color:var(--text);border:1px solid var(--border);border-radius:var(--r-lg);min-height:40px;padding:8px 10px;font:inherit;font-size:var(--fs-sm);max-width:100%}
      .dl-select:focus,.dl-target:focus{outline:none;border-color:var(--accent);box-shadow:0 0 0 3px rgba(139,123,255,.2)}
      .dl-list{display:grid;gap:var(--sp-3)}
      .dl-card{border:1px solid var(--border);border-radius:var(--r-xl);background:linear-gradient(180deg,rgba(255,255,255,.052),rgba(255,255,255,.026));box-shadow:0 18px 50px -30px rgba(0,0,0,.75);padding:var(--sp-4);display:grid;gap:var(--sp-3);overflow:hidden}
      .dl-head{display:flex;align-items:flex-start;justify-content:space-between;gap:var(--sp-3);flex-wrap:wrap}
      .dl-title{display:grid;gap:4px;min-width:0}
      .dl-title b{color:var(--heading);font-size:var(--fs-lg);overflow-wrap:anywhere}
      .dl-meta{color:var(--faint);font-size:var(--fs-xs);overflow-wrap:anywhere}
      .dl-badges{display:flex;gap:6px;flex-wrap:wrap;align-items:center}
      .dl-badge{display:inline-flex;align-items:center;gap:5px;padding:3px 8px;border-radius:999px;border:1px solid var(--border);font-size:11px;font-weight:700;line-height:1.2;overflow-wrap:anywhere}
      .dl-badge-fail{color:var(--err);background:rgba(251,113,133,.1);border-color:rgba(251,113,133,.4)}
      .dl-badge-pending{color:var(--gold);background:rgba(245,196,107,.1);border-color:rgba(245,196,107,.4)}
      .dl-badge-resent{color:var(--ok);background:rgba(52,211,153,.1);border-color:rgba(52,211,153,.4)}
      .dl-badge-discarded{color:var(--muted);background:rgba(148,163,184,.08);border-color:rgba(148,163,184,.25)}
      .dl-facts{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px}
      .dl-fact{border:1px solid var(--border);border-radius:var(--r-md);background:rgba(5,6,12,.35);padding:8px 10px}
      .dl-fact span{display:block;color:var(--faint);font-size:10.5px;text-transform:uppercase;letter-spacing:.09em;margin-bottom:3px}
      .dl-fact code{font-family:var(--mono);font-size:12px;color:var(--text);overflow-wrap:anywhere}
      .dl-answer-label{color:var(--faint);font-size:10.5px;font-weight:700;text-transform:uppercase;letter-spacing:.09em}
      .dl-answer{margin:0;max-width:100%;white-space:pre-wrap;overflow-wrap:anywhere;border:1px solid var(--border);border-radius:var(--r-lg);background:rgba(5,6,12,.72);color:#dbe3ff;padding:12px 14px;font-family:var(--mono);font-size:12.5px;line-height:1.55}
      .dl-actions{display:grid;grid-template-columns:minmax(180px,1fr) auto auto;gap:8px;align-items:center;border-top:1px solid var(--border);padding-top:var(--sp-3)}
      .dl-actions .btn{min-height:40px;padding:0 12px;font-size:var(--fs-xs);white-space:normal}
      .dl-result{color:var(--muted);font-size:var(--fs-xs);overflow-wrap:anywhere}
      .dl-empty{text-align:center;color:var(--muted);padding:var(--sp-8) var(--sp-4);border:1px dashed var(--border);border-radius:var(--r-xl)}
      .dl-empty b{display:block;color:var(--heading);font-family:var(--display);font-size:var(--fs-lg);margin-bottom:var(--sp-1)}
      @media (max-width:640px){
        .dl-card{padding:var(--sp-3)}
        .dl-facts{grid-template-columns:1fr}
        .dl-actions{grid-template-columns:1fr}
        .dl-actions .btn,.dl-target{width:100%}
        .dl-toolbar{align-items:stretch;flex-direction:column}
        .dl-controls,.dl-controls .btn,.dl-select{width:100%}
      }
    `;
    document.head.appendChild(style);
  }

  async function api(path, opts = {}) {
    const res = await fetch(path, {
      ...opts,
      headers: { 'Content-Type': 'application/json', ...(opts.headers || {}) },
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

  function when(iso) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso || '';
    return d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
  }

  function targetLabel(item) {
    const prefix = item.intended_target_type === 'channel' ? 'channel' : 'DM';
    return `${prefix} · ${item.intended_target_raw}`;
  }

  function badge(text, kind) {
    return el('span', `dl-badge dl-badge-${kind}`, text);
  }

  function statusBadge(status) {
    if (status === 'resent') return badge('Resent', 'resent');
    if (status === 'discarded') return badge('Discarded', 'discarded');
    return badge('Pending resend', 'pending');
  }

  function targetOptions(select, item) {
    select.appendChild(new Option('Choose new recipient…', ''));
    const dmGroup = document.createElement('optgroup');
    dmGroup.label = 'Agents (DM)';
    state.agents.forEach((agent) => {
      if (agent.id === item.source_agent_id) return;
      const opt = new Option(`@${agent.handle} — ${agent.name}`, `dm:${agent.id}`);
      dmGroup.appendChild(opt);
    });
    const channelGroup = document.createElement('optgroup');
    channelGroup.label = 'Channels';
    state.channels.forEach((channel) => {
      channelGroup.appendChild(new Option(`#${channel.name}`, `channel:${channel.id}`));
    });
    select.appendChild(dmGroup);
    select.appendChild(channelGroup);
  }

  async function refreshBadge() {
    const badgeNode = $('#dead-letters-count');
    if (!badgeNode) return;
    try {
      const v = await api('/v1/dead-letters?status=pending_resend&limit=1', { cache: 'no-store' });
      const count = Number(v.total_count ?? (v.dead_letters || []).length);
      badgeNode.textContent = String(count);
      badgeNode.hidden = count === 0;
    } catch {
      badgeNode.hidden = true;
    }
  }

  async function loadReferenceData() {
    const [agents, channels] = await Promise.all([
      api('/v1/agents', { cache: 'no-store' }),
      api('/v1/channels', { cache: 'no-store' }),
    ]);
    state.agents = agents.agents || [];
    state.channels = channels.channels || [];
  }

  async function loadItems(reset = true) {
    const params = new URLSearchParams({ status: state.status, limit: '100' });
    if (!reset && state.afterId) params.set('after_id', String(state.afterId));
    const v = await api(`/v1/dead-letters?${params.toString()}`, { cache: 'no-store' });
    const page = v.dead_letters || [];
    state.items = reset ? page : state.items.concat(page);
    state.afterId = v.next_after_id ?? null;
    state.hasMore = state.afterId !== null;
    state.totalCount = Number(v.total_count ?? state.items.length);
  }

  function fact(label, value) {
    const box = el('div', 'dl-fact');
    box.appendChild(el('span', '', label));
    const code = el('code', '', value || '—');
    box.appendChild(code);
    return box;
  }

  function card(item) {
    const node = el('article', 'dl-card');
    node.dataset.deadLetterId = String(item.id);

    const head = el('div', 'dl-head');
    const title = el('div', 'dl-title');
    title.appendChild(el('b', '', `${item.source_agent_name || item.source_agent_handle} (@${item.source_agent_handle})`));
    title.appendChild(el('span', 'dl-meta', `Saved ${when(item.created_at)} · dead letter #${item.id}${item.run_id ? ` · run #${item.run_id}` : ''}`));
    const badges = el('div', 'dl-badges');
    badges.appendChild(statusBadge(item.status));
    badges.appendChild(badge(item.failure_code, 'fail'));
    head.appendChild(title);
    head.appendChild(badges);
    node.appendChild(head);

    const facts = el('div', 'dl-facts');
    facts.appendChild(fact('Failed target', targetLabel(item)));
    facts.appendChild(fact('Failure reason', item.failure_reason));
    node.appendChild(facts);

    node.appendChild(el('span', 'dl-answer-label', 'Saved answer'));
    node.appendChild(el('pre', 'dl-answer', item.reply_body));

    if (item.status === 'resent') {
      const result = el('div', 'dl-result', `Resent as message #${item.resent_message_id ?? '—'} to ${item.resent_target_type || '—'} #${item.resent_target_id ?? '—'} · resend count ${item.resend_count}`);
      node.appendChild(result);
    }

    if (item.status === 'pending_resend') {
      const actions = el('div', 'dl-actions');
      const select = el('select', 'dl-target');
      select.setAttribute('aria-label', `New recipient for dead letter ${item.id}`);
      targetOptions(select, item);
      const resend = el('button', 'btn btn-primary', 'Resend Saved Reply (No Re-run)');
      resend.type = 'button';
      const discard = el('button', 'btn btn-danger', 'Discard');
      discard.type = 'button';
      actions.appendChild(select);
      actions.appendChild(resend);
      actions.appendChild(discard);
      node.appendChild(actions);

      resend.addEventListener('click', async () => {
        const chosen = select.value;
        if (!chosen) {
          toast('Choose a new recipient first', 'err');
          select.focus();
          return;
        }
        const [targetType, targetId] = chosen.split(':');
        resend.disabled = true;
        discard.disabled = true;
        try {
          await api(`/v1/dead-letters/${item.id}/resend`, {
            method: 'POST',
            body: JSON.stringify({ target_type: targetType, target_id: Number(targetId) }),
          });
          state.status = 'resent';
          try { localStorage.setItem(FILTER_KEY, state.status); } catch { /* storage may be unavailable */ }
          toast('Saved reply resent without re-running the agent');
          await reload();
        } catch (err) {
          toast(err.message || 'Resend failed', 'err');
          resend.disabled = false;
          discard.disabled = false;
        }
      });
      discard.addEventListener('click', async () => {
        discard.disabled = true;
        resend.disabled = true;
        try {
          await api(`/v1/dead-letters/${item.id}/discard`, { method: 'POST', body: '{}' });
          toast('Dead-letter reply discarded');
          await reload();
        } catch (err) {
          toast(err.message || 'Discard failed', 'err');
          discard.disabled = false;
          resend.disabled = false;
        }
      });
    }
    return node;
  }

  function render() {
    const root = stream();
    if (!root) return;
    ensureStyles();
    const wrap = el('div', 'dl-wrap');
    const toolbar = el('div', 'dl-toolbar');
    const heading = el('div');
    heading.appendChild(el('h2', '', 'Undelivered Replies'));
    heading.appendChild(el('p', '', 'Generated answers are preserved when delivery fails. Resend the same text without another inference run.'));
    const controls = el('div', 'dl-controls');
    const filter = el('select', 'dl-select');
    filter.setAttribute('aria-label', 'Dead-letter status filter');
    [
      ['pending_resend', 'Pending resend'],
      ['resent', 'Resent'],
      ['discarded', 'Discarded'],
    ].forEach(([value, label]) => filter.appendChild(new Option(label, value, false, value === state.status)));
    const refresh = el('button', 'btn', 'Refresh');
    refresh.type = 'button';
    controls.appendChild(filter);
    controls.appendChild(refresh);
    toolbar.appendChild(heading);
    toolbar.appendChild(controls);
    wrap.appendChild(toolbar);

    const list = el('div', 'dl-list');
    if (state.items.length === 0) {
      const empty = el('div', 'dl-empty');
      empty.appendChild(el('b', '', state.status === 'pending_resend' ? 'No undelivered replies' : `No ${state.status.replace('_', ' ')} replies`));
      empty.appendChild(el('span', '', 'Saved answers that fail delivery will appear here with their exact failure reason.'));
      list.appendChild(empty);
    } else {
      state.items.forEach((item) => list.appendChild(card(item)));
    }
    wrap.appendChild(list);
    if (state.hasMore) {
      const more = el('button', 'btn dl-more', state.loadingMore ? 'Loading…' : `Load more (${state.totalCount} total)`);
      more.type = 'button';
      more.disabled = state.loadingMore;
      more.addEventListener('click', async () => {
        state.loadingMore = true;
        more.disabled = true;
        try {
          await loadItems(false);
          state.loadingMore = false;
          render();
        } catch (err) {
          state.loadingMore = false;
          more.disabled = false;
          toast(err.message || 'Could not load more dead letters', 'err');
        }
      });
      wrap.appendChild(more);
    }
    root.replaceChildren(wrap);

    filter.addEventListener('change', () => {
      state.status = filter.value;
      state.afterId = null;
      state.hasMore = false;
      try { localStorage.setItem(FILTER_KEY, state.status); } catch { /* storage may be unavailable */ }
      reload();
    });
    refresh.addEventListener('click', () => reload());
  }


  function renderPreservingSelections() {
    const selections = new Map();
    document.querySelectorAll('.dl-card').forEach((node) => {
      const select = node.querySelector('.dl-target');
      if (select?.value) selections.set(node.dataset.deadLetterId, select.value);
    });
    render();
    document.querySelectorAll('.dl-card').forEach((node) => {
      const value = selections.get(node.dataset.deadLetterId);
      const select = node.querySelector('.dl-target');
      if (value && select) select.value = value;
    });
  }

  async function reload() {
    const seq = ++showSeq;
    state.loading = true;
    state.afterId = null;
    state.hasMore = false;
    try {
      await Promise.all([loadReferenceData(), loadItems(true)]);
      if (!activeFn() || seq !== showSeq) return;
      render();
      refreshBadge();
    } catch (err) {
      if (!activeFn() || seq !== showSeq) return;
      const root = stream();
      if (root) {
        const empty = el('div', 'empty');
        empty.setAttribute('role', 'alert');
        empty.appendChild(el('b', '', 'Undelivered Replies did not load'));
        empty.appendChild(el('p', '', err.message || 'Network error'));
        root.replaceChildren(empty);
      }
    } finally {
      state.loading = false;
    }
  }

  async function show(opts = {}) {
    activeFn = opts.active || (() => true);
    const paneTitle = $('#pane-title');
    const paneSub = $('#pane-sub');
    const composer = $('#composer');
    if (paneTitle) paneTitle.textContent = 'Undelivered Replies';
    if (paneSub) paneSub.textContent = 'Saved answers awaiting corrected delivery';
    if (composer) composer.hidden = true;
    const root = stream();
    if (root) {
      const loading = el('div', 'empty', 'Loading undelivered replies…');
      root.replaceChildren(loading);
    }
    await reload();
  }

  async function fetchMissingDeadLetters() {
    const knownIds = new Set(state.items.map((item) => item.id));
    const boundary = state.items[0]?.id;
    const missing = [];
    let afterId = null;
    let totalCount = state.totalCount;
    if (boundary === undefined) {
      const params = new URLSearchParams({ status: state.status, limit: '100' });
      const v = await api(`/v1/dead-letters?${params.toString()}`, { cache: 'no-store' });
      return {
        missing: v.dead_letters || [],
        totalCount: Number(v.total_count ?? 0),
        nextAfterId: v.next_after_id ?? null,
      };
    }
    let foundBoundary = false;
    // Workspace quota caps pending rows at 1000; ten 100-row pages are a full sync.
    for (let pageNo = 0; pageNo < 10 && !foundBoundary; pageNo += 1) {
      const params = new URLSearchParams({ status: state.status, limit: '100' });
      if (afterId) params.set('after_id', String(afterId));
      const v = await api(`/v1/dead-letters?${params.toString()}`, { cache: 'no-store' });
      totalCount = Number(v.total_count ?? totalCount);
      for (const item of v.dead_letters || []) {
        if (item.id === boundary) {
          foundBoundary = true;
          break;
        }
        if (!knownIds.has(item.id)) missing.push(item);
      }
      if (!v.next_after_id) break;
      afterId = v.next_after_id;
    }
    return { missing, totalCount, nextAfterId: undefined };
  }

  async function applyLiveDeadLetter(deadLetter) {
    if (!activeFn() || deadLetter.status !== state.status) return;
    try {
      const [, sync] = await Promise.all([loadReferenceData(), fetchMissingDeadLetters()]);
      if (!activeFn() || deadLetter.status !== state.status) return;
      if (sync.missing.length === 0) return;
      state.items = sync.missing.concat(state.items);
      state.totalCount = sync.totalCount;
      if (sync.nextAfterId !== undefined) {
        state.afterId = sync.nextAfterId;
        state.hasMore = sync.nextAfterId !== null;
      }
      renderPreservingSelections();
    } catch {
      // The badge still reflects the server count; the manual Refresh button
      // remains available if this live reconciliation fails.
    }
  }

  function refresh(data) {
    refreshBadge();
    const deadLetter = data?.dead_letter;
    if (!deadLetter || !activeFn()) return;
    liveRefreshQueue = liveRefreshQueue.then(() => applyLiveDeadLetter(deadLetter));
  }

  window.AgentHubDeadLetters = { show, refreshBadge, refresh };
})();
