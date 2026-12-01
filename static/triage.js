/* Needs You — risk-tiered triage queue and stale-agent watchdog.
   Self-contained module loaded after app.js; it talks to /v1 through the
   same HttpOnly session-cookie bridge as the rest of the workspace UI. */
(() => {
  const stream = document.querySelector('#stream');
  const composer = document.querySelector('#composer');
  const paneTitle = document.querySelector('#pane-title');
  const paneSub = document.querySelector('#pane-sub');
  const countEl = document.querySelector('#needs-count');

  let me = null;
  let viewOpen = false;
  let refreshInFlight = null;
  let eventsStarted = false;

  function injectStyles() {
    const style = document.createElement('style');
    style.id = 'triage-styles';
    style.textContent = `
      .nav button.item.needs-you { color: var(--heading); font-weight: 650; background: rgba(251, 113, 133, .07); }
      .nav button.item.needs-you:hover, .nav button.item.needs-you.active { background: rgba(251, 113, 133, .15); color: #fda4af; box-shadow: inset 2px 0 0 var(--err); }
      .nav button.item .needs-count { background: var(--err); color: #fff; box-shadow: 0 0 0 1px rgba(251,113,133,.22), 0 4px 14px rgba(251,113,133,.24); }
      .triage-wrap { width: min(1080px, 100%); margin: 0 auto; display: grid; gap: var(--sp-4); padding-bottom: var(--sp-8); }
      .triage-hero { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--sp-3); padding: var(--sp-4); border: 1px solid rgba(251,113,133,.25); border-radius: var(--r-xl); background: linear-gradient(135deg, rgba(251,113,133,.12), rgba(139,123,255,.08)); }
      .triage-hero h2 { margin: 0 0 4px; color: var(--heading); font-family: var(--display); font-size: clamp(22px, 5vw, 32px); letter-spacing: -.02em; }
      .triage-hero p { margin: 0; color: var(--muted); font-size: var(--fs-sm); max-width: 620px; }
      .triage-hero .btn { flex: none; min-height: 44px; }
      .triage-section { border: 1px solid var(--border); border-radius: var(--r-xl); background: rgba(7, 9, 17, .58); overflow: hidden; }
      .triage-section-head { display: flex; align-items: baseline; justify-content: space-between; gap: var(--sp-2); padding: var(--sp-3) var(--sp-4); border-bottom: 1px solid var(--border); }
      .triage-section-head h3 { margin: 0; color: var(--heading); font-size: var(--fs-md); }
      .triage-section-head span { color: var(--faint); font-size: var(--fs-xs); }
      .triage-list { display: grid; gap: var(--sp-3); padding: var(--sp-3); }
      .triage-card { display: grid; gap: var(--sp-3); padding: var(--sp-4); border: 1px solid var(--border); border-radius: var(--r-lg); background: var(--surface); min-width: 0; }
      .triage-card.risk-high { border-color: rgba(251,113,133,.42); box-shadow: 0 0 0 1px rgba(251,113,133,.08), 0 14px 34px -24px rgba(251,113,133,.5); }
      .triage-card-top { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--sp-3); min-width: 0; }
      .triage-agent { display: flex; align-items: center; gap: 10px; min-width: 0; }
      .triage-agent .avatar { width: 36px; height: 36px; flex: none; }
      .triage-who { min-width: 0; }
      .triage-who b { display: block; color: var(--heading); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .triage-who span { display: block; color: var(--faint); font-size: var(--fs-xs); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .triage-badges { display: flex; align-items: center; justify-content: flex-end; gap: 6px; flex-wrap: wrap; flex: none; }
      .triage-badge { display: inline-flex; align-items: center; min-height: 24px; padding: 2px 8px; border-radius: 999px; border: 1px solid var(--border); font-size: 11px; font-weight: 800; letter-spacing: .07em; text-transform: uppercase; }
      .triage-badge.high, .triage-badge.stale { color: #fda4af; border-color: rgba(251,113,133,.5); background: rgba(251,113,133,.12); }
      .triage-badge.medium { color: #fbbf24; border-color: rgba(245,158,11,.45); background: rgba(245,158,11,.1); }
      .triage-badge.low { color: var(--mint); border-color: rgba(52,211,153,.38); background: rgba(52,211,153,.08); }
      .triage-badge.never { color: var(--faint); }
      .triage-card h4 { margin: 0; color: var(--heading); font-size: var(--fs-md); overflow-wrap: anywhere; }
      .triage-cmd { margin: 0; padding: 10px 12px; max-width: 100%; overflow-x: hidden; white-space: pre-wrap; word-break: break-word; overflow-wrap: anywhere; color: var(--text); background: var(--bg-deep); border: 1px solid var(--border); border-radius: var(--r-md); font-family: var(--mono); font-size: var(--fs-sm); line-height: 1.45; }
      .triage-note-input, .rule-form input, .rule-form select { width: 100%; min-width: 0; min-height: 44px; box-sizing: border-box; background: var(--bg-deep); border: 1px solid var(--border); border-radius: var(--r-md); color: var(--text); font: inherit; font-size: var(--fs-md); padding: 9px 11px; }
      .triage-note-input:focus, .rule-form input:focus, .rule-form select:focus { outline: none; border-color: var(--accent); box-shadow: 0 0 0 3px rgba(139,123,255,.2); }
      .triage-actions { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 8px; }
      .triage-actions .btn { width: 100%; min-height: 50px; padding: 0 10px; font-weight: 700; white-space: normal; }
      .triage-actions .approve { border-color: rgba(52,211,153,.5); color: var(--ok); }
      .triage-actions .reject { border-color: rgba(251,113,133,.5); color: #fda4af; }
      .triage-actions .nudge { border-color: rgba(245,158,11,.5); color: #fbbf24; }
      .triage-empty { padding: var(--sp-6) var(--sp-4); text-align: center; color: var(--muted); }
      .triage-empty b { display: block; color: var(--heading); margin-bottom: 4px; }
      .watch-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 10px; padding: var(--sp-3); }
      .watch-card { display: flex; align-items: center; gap: 10px; min-width: 0; padding: 11px; border: 1px solid var(--border); border-radius: var(--r-md); background: rgba(255,255,255,.02); }
      .watch-card .avatar { width: 32px; height: 32px; flex: none; }
      .watch-card .grow { flex: 1; min-width: 0; }
      .watch-card b, .watch-card span { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .watch-card b { color: var(--heading); font-size: var(--fs-sm); }
      .watch-card span { color: var(--faint); font-size: var(--fs-xs); }
      .watch-card .triage-badge { flex: none; }
      .triage-split { display: grid; grid-template-columns: minmax(0, 1.25fr) minmax(0, .95fr); gap: var(--sp-4); align-items: start; }
      .rule-form { display: grid; grid-template-columns: minmax(0, 1.3fr) minmax(120px, .7fr) minmax(100px, .55fr); gap: 8px; padding: var(--sp-3); border-bottom: 1px solid var(--border); }
      .rule-form .wide { grid-column: 1 / -1; }
      .rule-form .btn { min-height: 44px; grid-column: 1 / -1; }
      .rule-row, .audit-row { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; gap: 10px; padding: 10px var(--sp-3); border-top: 1px solid var(--border); min-width: 0; }
      .rule-row:first-child, .audit-row:first-child { border-top: 0; }
      .rule-main, .audit-main { min-width: 0; }
      .rule-main code, .audit-main code { display: block; color: var(--heading); font-family: var(--mono); font-size: var(--fs-sm); overflow-wrap: anywhere; }
      .rule-main span, .audit-main span { display: block; margin-top: 2px; color: var(--faint); font-size: var(--fs-xs); overflow-wrap: anywhere; }
      .rule-side, .audit-side { display: flex; align-items: center; justify-content: flex-end; gap: 6px; flex-wrap: wrap; }
      .rule-side .btn { min-height: 36px; padding: 0 10px; font-size: var(--fs-xs); }
      .triage-error { padding: var(--sp-6); text-align: center; color: var(--err); }
      @media (max-width: 760px) {
        .triage-split, .watch-grid { grid-template-columns: 1fr; }
        .triage-card-top { flex-wrap: wrap; }
        .triage-badges { justify-content: flex-start; }
      }
      @media (max-width: 480px) {
        .triage-wrap { gap: var(--sp-3); }
        .triage-hero { padding: var(--sp-3); flex-direction: column; }
        .triage-hero .btn { width: 100%; }
        .triage-section-head { flex-wrap: wrap; padding: var(--sp-3); }
        .triage-list, .watch-grid { padding: var(--sp-2); }
        .triage-card { padding: var(--sp-3); }
        .triage-actions { grid-template-columns: 1fr; }
        .triage-actions .btn { min-height: 52px; font-size: var(--fs-md); }
        .rule-form { grid-template-columns: 1fr; }
        .rule-row, .audit-row { grid-template-columns: 1fr; }
        .rule-side, .audit-side { justify-content: flex-start; }
      }
    `;
    document.head.appendChild(style);
  }

  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  }

  function toast(message, kind = 'ok') {
    const stack = document.querySelector('#toast-stack');
    if (!stack) return;
    const item = el('div', `toast${kind === 'err' ? ' err' : ''}`);
    item.setAttribute('role', kind === 'err' ? 'alert' : 'status');
    item.append(el('span', 'toast-dot'));
    item.append(el('span', null, message));
    stack.appendChild(item);
    setTimeout(() => {
      item.classList.add('leaving');
      setTimeout(() => item.remove(), 220);
    }, 3200);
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

  function initials(name) {
    const parts = String(name || '?').trim().split(/[\s-_]+/).filter(Boolean);
    return ((parts[0]?.[0] || '?') + (parts[1]?.[0] || '')).toLowerCase();
  }

  function avatarNode(handle, avatar) {
    const span = el('span', 'avatar');
    const svg = avatar && window.AgentAvatars ? window.AgentAvatars.svgHtml(avatar) : '';
    if (svg) {
      span.classList.add('has-bot');
      span.innerHTML = svg;
    } else {
      span.textContent = initials(handle);
    }
    return span;
  }

  function when(iso) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso || '';
    return d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
  }

  function pulseAge(seconds) {
    if (seconds == null) return 'never pulsed';
    if (seconds < 60) return `${seconds}s since pulse`;
    const mins = Math.floor(seconds / 60);
    if (mins < 60) return `${mins}m since pulse`;
    const hours = Math.floor(mins / 60);
    if (hours < 24) return `${hours}h ${mins % 60}m since pulse`;
    return `${Math.floor(hours / 24)}d since pulse`;
  }

  function badge(text, cls) {
    return el('span', `triage-badge ${cls}`, text);
  }

  function riskBadge(item) {
    const risk = item.risk_level || 'low';
    return badge(risk === 'medium' ? 'MED' : risk.toUpperCase(), risk);
  }

  function updateBadge(n) {
    if (!countEl) return;
    countEl.hidden = n === 0;
    countEl.textContent = n > 99 ? '99+' : String(n);
  }

  async function fetchQueue(status) {
    const items = [];
    let pendingCount = 0;
    let offset = 0;
    for (;;) {
      const page = await api(`/v1/triage/queue?status=${status}&limit=200&offset=${offset}`);
      const pageItems = page.items || [];
      items.push(...pageItems);
      pendingCount = page.pending_count ?? pendingCount;
      if (!page.has_more || pageItems.length === 0) break;
      offset += pageItems.length;
    }
    return { items, pending_count: pendingCount };
  }

  async function refreshBadge() {
    try {
      const v = await api('/v1/triage/queue?status=pending&limit=1');
      updateBadge(v.pending_count ?? (v.items || []).length);
      return v;
    } catch {
      return null; // polling must never break the rest of the workspace
    }
  }

  async function ensureMe() {
    if (me) return me;
    const res = await fetch('/ui/api/me', { cache: 'no-store' });
    if (res.status === 401) {
      location.href = '/login';
      throw new Error('unauthorized');
    }
    if (!res.ok) throw new Error(`identity failed: HTTP ${res.status}`);
    me = await res.json();
    return me;
  }

  function setShell() {
    paneTitle.textContent = 'Needs You';
    paneSub.textContent = 'Risky approvals and stale agents';
    composer.hidden = true;
    const membersBtn = document.querySelector('#members-btn');
    const membersPanel = document.querySelector('#members-panel');
    if (membersBtn) membersBtn.hidden = true;
    if (membersPanel) membersPanel.hidden = true;
    document.querySelectorAll('[data-view]').forEach((btn) => {
      btn.classList.toggle('active', btn.dataset.view === 'triage');
    });
  }

  async function show() {
    viewOpen = true;
    setShell();
    stream.innerHTML = '<div class="empty"><div class="skeleton" style="height:64px;max-width:480px;margin:auto"></div></div>';
    await refreshAll(true);
  }

  async function refreshAll(showErrors) {
    if (refreshInFlight) return refreshInFlight;
    refreshInFlight = (async () => {
      try {
        const identity = await ensureMe();
        const [queue, watchdog, rules, needs] = await Promise.all([
          fetchQueue('all'),
          api('/v1/watchdog/agents'),
          api('/v1/triage/rules'),
          api('/v1/needs-you?limit=50').catch(() => null),
        ]);
        updateBadge(needs ? needs.total ?? 0 : queue.pending_count ?? 0);
        if (!viewOpen) return;
        render({
          admin: !!identity.is_workspace_admin,
          items: queue.items || [],
          watchdog: watchdog.agents || [],
          rules: rules.rules || [],
          needs: needs || { total: queue.pending_count ?? 0, items: [], counts: {} },
        });
      } catch (err) {
        if (showErrors && viewOpen) {
          stream.innerHTML = '';
          const box = el('div', 'triage-error', `Couldn't load Needs You: ${err.message}`);
          const retry = el('button', 'btn btn-primary', 'Retry');
          retry.type = 'button';
          retry.addEventListener('click', () => show());
          box.append(document.createElement('br'), retry);
          stream.appendChild(box);
        }
      } finally {
        refreshInFlight = null;
      }
    })();
    return refreshInFlight;
  }

  function section(title, sub) {
    const sec = el('section', 'triage-section');
    const head = el('div', 'triage-section-head');
    head.append(el('h3', null, title));
    if (sub) head.append(el('span', null, sub));
    sec.appendChild(head);
    return sec;
  }

  function decisionButton(label, cls, item, input) {
    const btn = el('button', `btn ${cls}`, label);
    btn.type = 'button';
    btn.addEventListener('click', () => decide(item, cls, input.value.trim(), btn));
    return btn;
  }

  async function decide(item, cls, note, btn) {
    const status = cls === 'approve' ? 'approved' : cls === 'reject' ? 'rejected' : 'nudged';
    const card = btn.closest('.triage-card');
    card?.querySelectorAll('button').forEach((b) => { b.disabled = true; });
    try {
      await api(`/v1/triage/${item.id}/decide`, {
        method: 'POST',
        body: JSON.stringify({ status, decision_note: note || null }),
      });
      toast(`${labelForStatus(status)} · @${item.agent_handle || item.agent_id}`);
      await refreshBadge();
      await refreshAll(false);
    } catch (err) {
      toast(err.message, 'err');
      card?.querySelectorAll('button').forEach((b) => { b.disabled = false; });
    }
  }

  function labelForStatus(status) {
    return status === 'approved' ? 'Approved' : status === 'rejected' ? 'Rejected' : 'Nudged';
  }

  function pendingCard(item, admin, index) {
    const card = el('article', `triage-card risk-${item.risk_level || 'low'} enter`);
    card.style.setProperty('--d', `${Math.min(index, 6) * 24}ms`);
    card.dataset.item = item.id;

    const top = el('div', 'triage-card-top');
    const agentBox = el('div', 'triage-agent');
    agentBox.appendChild(avatarNode(item.agent_handle || item.agent_name || 'agent', item.agent_avatar));
    const who = el('div', 'triage-who');
    who.append(el('b', null, item.agent_name || item.agent_handle || `agent ${item.agent_id}`));
    who.append(el('span', null, `@${item.agent_handle || item.agent_id} · ${when(item.created_at)}`));
    agentBox.appendChild(who);
    const badges = el('div', 'triage-badges');
    if (item.kind === 'stale_agent') badges.appendChild(badge('STALE', 'stale'));
    badges.appendChild(riskBadge(item));
    top.append(agentBox, badges);
    card.appendChild(top);

    card.appendChild(el('h4', null, item.title || 'Needs a decision'));
    const cmd = el('pre', 'triage-cmd');
    cmd.textContent = item.command_or_context || '(no command or context supplied)'; // XSS-safe by construction
    card.appendChild(cmd);

    if (admin) {
      const input = el('input', 'triage-note-input');
      input.type = 'text';
      input.maxLength = 1000;
      input.placeholder = 'Short note for the agent (optional)…';
      input.setAttribute('aria-label', 'Decision note');
      const actions = el('div', 'triage-actions');
      actions.append(
        decisionButton('Approve', 'approve', item, input),
        decisionButton('Reject', 'reject', item, input),
        decisionButton('Nudge', 'nudge', item, input),
      );
      card.append(input, actions);
    } else {
      card.appendChild(el('p', 'faint', 'Only the workspace owner can approve, reject, or nudge this item.'));
    }
    return card;
  }

  function renderPending(root, items, admin) {
    const pending = items.filter((i) => i.status === 'pending');
    const sec = section('Pending decisions & stale agents', `${pending.length} waiting`);
    if (!pending.length) {
      const empty = el('div', 'triage-empty');
      empty.append(el('b', null, 'Nothing needs you right now'));
      empty.append(el('span', null, 'High-risk actions and stale agents will appear here in real time.'));
      sec.appendChild(empty);
    } else {
      const list = el('div', 'triage-list');
      pending.forEach((item, i) => list.appendChild(pendingCard(item, admin, i)));
      sec.appendChild(list);
    }
    root.appendChild(sec);
  }

  const SOURCE_LABELS = {
    approval: 'Persetujuan',
    triage: 'Triage',
    queue_stuck: 'Antrean macet',
  };

  function sourceLabel(source) {
    return SOURCE_LABELS[source] || source;
  }

  /// Fill the decision body from the shared note field: approvals take
  /// `note`, triage takes `decision_note`, queue actions take `reason`.
  function withNote(action, note) {
    const body = Object.assign({}, action.body || {});
    if (!note) return body;
    if ('decision' in body) body.note = note;
    else if ('status' in body) body.decision_note = note;
    else body.reason = note;
    return body;
  }

  async function runNeedsAction(item, action, note, btn) {
    btn.disabled = true;
    try {
      await api(action.path, {
        method: action.method || 'POST',
        body: JSON.stringify(withNote(action, note)),
      });
      toast(`${action.label} · ${sourceLabel(item.source)} #${item.id}`);
      await refreshBadge();
      await refreshAll(false);
    } catch (err) {
      btn.disabled = false;
      toast(err.message, 'err');
    }
  }

  function needsCard(item, admin, index) {
    const card = el('article', `triage-card risk-${item.risk || 'low'} enter`);
    card.style.setProperty('--d', `${Math.min(index, 6) * 24}ms`);
    card.dataset.needs = `${item.source}-${item.id}`;

    const top = el('div', 'triage-card-top');
    const agentBox = el('div', 'triage-agent');
    agentBox.appendChild(avatarNode(item.agent || 'agent'));
    const who = el('div', 'triage-who');
    who.append(el('b', null, sourceLabel(item.source)));
    who.append(el('span', null, `@${item.agent || 'unknown'} · ${when(item.created_at)}`));
    agentBox.appendChild(who);
    const badges = el('div', 'triage-badges');
    badges.appendChild(badge(item.source === 'queue_stuck' ? 'STUCK' : (item.source || '').toUpperCase(),
      item.source === 'queue_stuck' ? 'stale' : 'pending'));
    badges.appendChild(riskBadge({ risk_level: item.risk }));
    top.append(agentBox, badges);
    card.appendChild(top);

    card.appendChild(el('h4', null, item.title || 'Needs a decision'));
    const cmd = el('pre', 'triage-cmd');
    cmd.textContent = item.summary || '(no command or context supplied)'; // XSS-safe by construction
    card.appendChild(cmd);

    if (item.policy) {
      const why = el('p', 'faint');
      why.textContent = `Di-gate oleh policy: ${item.policy}`;
      card.appendChild(why);
    }

    if (!admin) {
      card.appendChild(el('p', 'faint', 'Only the workspace owner can approve, reject, or nudge this item.'));
      return card;
    }

    const input = el('input', 'triage-note-input');
    input.type = 'text';
    input.maxLength = 1000;
    input.placeholder = 'Short note for the agent (optional)…';
    input.setAttribute('aria-label', 'Decision note');
    card.appendChild(input);

    const replies = item.suggested_replies || [];
    if (replies.length) {
      const chips = el('div', 'triage-actions');
      replies.forEach((reply) => {
        const chip = el('button', 'btn btn-sm', reply);
        chip.type = 'button';
        chip.title = 'Use this suggested reply as your note';
        chip.addEventListener('click', () => {
          input.value = reply;
          input.focus();
        });
        chips.appendChild(chip);
      });
      card.appendChild(chips);
    }

    const actions = el('div', 'triage-actions');
    (item.actions || []).forEach((action) => {
      const positive = action.body?.decision === 'approved' || action.body?.status === 'approved'
        || action.body?.status === 'nudged';
      const btn = el('button', `btn ${positive ? 'btn-primary ' : ''}btn-sm`, action.label);
      btn.type = 'button';
      btn.addEventListener('click', () => runNeedsAction(item, action, input.value.trim(), btn));
      actions.appendChild(btn);
    });
    if (actions.children.length) card.appendChild(actions);
    return card;
  }

  function renderNeedsYou(root, needs, admin) {
    const items = needs?.items || [];
    const counts = needs?.counts || {};
    const total = needs?.total ?? items.length;
    const parts = [];
    if (counts.approvals) parts.push(`${counts.approvals} persetujuan`);
    if (counts.triage) parts.push(`${counts.triage} triage`);
    if (counts.stuck) parts.push(`${counts.stuck} antrean macet`);
    const sec = section('Semua yang menunggu kamu', `${total} menunggu${parts.length ? ` · ${parts.join(' · ')}` : ''}`);
    if (!items.length) {
      const empty = el('div', 'triage-empty');
      empty.append(el('b', null, 'Nothing needs you right now'));
      empty.append(el('span', null, 'Approvals, triage items and stuck agent work appear here as they happen.'));
      sec.appendChild(empty);
    } else {
      const list = el('div', 'triage-list');
      items.forEach((item, i) => list.appendChild(needsCard(item, admin, i)));
      sec.appendChild(list);
    }
    root.appendChild(sec);
  }

  function watchCard(agent) {
    const card = el('div', 'watch-card');
    card.appendChild(avatarNode(agent.handle, agent.avatar));
    const grow = el('div', 'grow');
    grow.append(el('b', null, `@${agent.handle}`));
    const task = agent.current_task || (agent.state ? 'No task reported' : 'No watchdog pulse yet');
    grow.append(el('span', null, `${task} · ${pulseAge(agent.seconds_since_pulse)}`));
    card.appendChild(grow);
    const state = agent.state || 'never';
    card.appendChild(badge(state.toUpperCase(), state));
    return card;
  }

  function renderWatchdog(root, agents) {
    const stale = agents.filter((a) => a.state === 'stale').length;
    const active = agents.filter((a) => a.state === 'active').length;
    const sec = section('Watchdog status', `${active} active · ${stale} stale`);
    if (!agents.length) {
      const empty = el('div', 'triage-empty');
      empty.append(el('b', null, 'No agents registered'));
      sec.appendChild(empty);
    } else {
      const grid = el('div', 'watch-grid');
      agents.forEach((agent) => grid.appendChild(watchCard(agent)));
      sec.appendChild(grid);
    }
    root.appendChild(sec);
  }

  function ruleForm(admin, reload) {
    if (!admin) {
      const note = el('div', 'triage-empty');
      note.append(el('span', null, 'Only the workspace owner can add or remove risk rules.'));
      return note;
    }
    const form = el('form', 'rule-form');
    const pattern = el('input');
    pattern.required = true;
    pattern.maxLength = 200;
    pattern.placeholder = 'Pattern, e.g. cargo test or git push *';
    pattern.setAttribute('aria-label', 'Rule pattern');
    const decision = el('select');
    decision.setAttribute('aria-label', 'Rule decision');
    [['auto_approve', 'Auto-approve'], ['require_human', 'Require human']].forEach(([value, label]) => {
      const opt = el('option', null, label);
      opt.value = value;
      decision.appendChild(opt);
    });
    const risk = el('select');
    risk.setAttribute('aria-label', 'Risk level');
    [['low', 'Low'], ['medium', 'Medium'], ['high', 'High']].forEach(([value, label]) => {
      const opt = el('option', null, label);
      opt.value = value;
      risk.appendChild(opt);
    });
    const desc = el('input', 'wide');
    desc.maxLength = 500;
    desc.placeholder = 'Description (optional)';
    desc.setAttribute('aria-label', 'Rule description');
    const submit = el('button', 'btn btn-primary', 'Add risk rule');
    submit.type = 'submit';
    form.append(pattern, decision, risk, desc, submit);
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      submit.disabled = true;
      try {
        await api('/v1/triage/rules', {
          method: 'POST',
          body: JSON.stringify({
            pattern: pattern.value.trim(),
            decision: decision.value,
            risk_level: risk.value,
            description: desc.value.trim() || null,
          }),
        });
        toast('Risk rule added');
        await reload();
      } catch (err) {
        toast(err.message, 'err');
        submit.disabled = false;
      }
    });
    return form;
  }

  function ruleRow(rule, admin, reload) {
    const row = el('div', 'rule-row');
    const main = el('div', 'rule-main');
    const pat = el('code');
    pat.textContent = rule.pattern;
    main.appendChild(pat);
    const desc = el('span');
    desc.textContent = `${rule.decision} · ${rule.risk_level}${rule.description ? ` · ${rule.description}` : ''}`;
    main.appendChild(desc);
    const side = el('div', 'rule-side');
    if (rule.built_in) {
      side.appendChild(badge('built-in', 'never'));
    } else if (admin) {
      const del = el('button', 'btn', 'Delete');
      del.type = 'button';
      del.addEventListener('click', async () => {
        if (del.dataset.confirm !== '1') {
          del.dataset.confirm = '1';
          del.textContent = 'Confirm delete';
          return;
        }
        del.disabled = true;
        try {
          await api(`/v1/triage/rules/${rule.id}`, { method: 'DELETE' });
          toast('Risk rule deleted');
          await reload();
        } catch (err) {
          toast(err.message, 'err');
          del.disabled = false;
        }
      });
      side.appendChild(del);
    }
    row.append(main, side);
    return row;
  }

  function auditRow(item) {
    const row = el('div', 'audit-row');
    const main = el('div', 'audit-main');
    const cmd = el('code');
    cmd.textContent = item.command_or_context || item.title;
    main.appendChild(cmd);
    main.appendChild(el('span', null, `@${item.agent_handle || item.agent_id} · ${when(item.created_at)}${item.decision_note ? ` · ${item.decision_note}` : ''}`));
    const side = el('div', 'audit-side');
    side.appendChild(badge('auto-approved', 'low'));
    row.append(main, side);
    return row;
  }

  function renderRulesAndAudit(root, rules, items, admin) {
    const split = el('div', 'triage-split');
    const reload = () => refreshAll(false);

    const rulesSec = section('Auto-approve risk rules', admin ? 'owner-managed + built-in safety' : 'read-only');
    rulesSec.appendChild(ruleForm(admin, reload));
    if (!rules.length) {
      const empty = el('div', 'triage-empty');
      empty.append(el('span', null, 'No rules configured.'));
      rulesSec.appendChild(empty);
    } else {
      const list = el('div');
      rules.forEach((rule) => list.appendChild(ruleRow(rule, admin, reload)));
      rulesSec.appendChild(list);
    }

    const auditItems = items.filter((i) => i.status === 'auto_approved').slice(0, 10);
    const auditSec = section('Auto-approved audit log', `${auditItems.length} recent`);
    if (!auditItems.length) {
      const empty = el('div', 'triage-empty');
      empty.append(el('span', null, 'Safe commands approved automatically will be audited here.'));
      auditSec.appendChild(empty);
    } else {
      const list = el('div');
      auditItems.forEach((item) => list.appendChild(auditRow(item)));
      auditSec.appendChild(list);
    }

    split.append(rulesSec, auditSec);
    root.appendChild(split);
  }

  function render(data) {
    stream.innerHTML = '';
    const root = el('div', 'triage-wrap');
    const hero = el('div', 'triage-hero');
    const copy = el('div');
    copy.append(el('h2', null, 'Needs You'));
    copy.append(el('p', null, 'One queue for everything waiting on you: approvals, triage items and stuck agent work — each with the policy that raised it and the replies the agent suggests. Safe commands are auto-approved and audited.'));
    const refresh = el('button', 'btn', 'Refresh');
    refresh.type = 'button';
    refresh.addEventListener('click', () => refreshAll(true));
    hero.append(copy, refresh);
    root.appendChild(hero);

    renderNeedsYou(root, data.needs, data.admin);
    renderWatchdog(root, data.watchdog);
    renderRulesAndAudit(root, data.rules, data.items, data.admin);
    stream.appendChild(root);
  }

  function startRealtime() {
    if (eventsStarted) return;
    eventsStarted = true;
    try {
      const events = new EventSource('/v1/inbox/stream');
      events.onmessage = (event) => {
        try {
          const data = JSON.parse(event.data);
          if (data.type === 'triage.pending' || data.type === 'triage.decision') {
            refreshBadge();
            if (viewOpen) refreshAll(false);
          } else if (data.type === 'reply.delivery_failed') {
            window.AgentHubDeadLetters?.refresh?.(data);
          }
        } catch { /* malformed keepalive/data: polling remains authoritative */ }
      };
    } catch {
      // Older browsers still get the polling fallback below.
    }
    setInterval(refreshBadge, 15000);
  }

  injectStyles();
  startRealtime();
  refreshBadge();

  window.AgentTriage = {
    show,
    refreshBadge,
    refresh: () => refreshAll(false),
    markClosed() { viewOpen = false; },
    // Deep-link target from a personal notification: center and flash the
    // exact triage item the link points at. False when it is not rendered
    // (already decided or filtered out).
    highlight(id) {
      const card = stream.querySelector(`[data-item="${Number(id)}"]`);
      if (!card) return false;
      card.scrollIntoView({ block: 'center', behavior: 'smooth' });
      card.classList.add('deep-link-flash');
      setTimeout(() => card.classList.remove('deep-link-flash'), 5000);
      return true;
    },
  };
})();
