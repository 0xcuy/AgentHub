/* Channel delegations (item 13): a named piece of channel work with one
   explicit owner and audited Stop / Resume / Reassign / Archive controls.
   Rendered from the /v1/channels/{id}/delegations family; every action the
   human takes here lands in the trust ledger and wakes the owner agent. */
(() => {
  const state = {
    activeFn: () => true,
    channelId: null,
    channelName: '',
    delegations: [],
    creating: false,
  };

  const $ = (sel) => document.querySelector(sel);
  const stream = () => $('#stream');

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function esc(s) {
    const d = document.createElement('div');
    d.textContent = s ?? '';
    return d.innerHTML.replace(/"/g, '&quot;');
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
    if ($('#delegations-style')) return;
    const style = document.createElement('style');
    style.id = 'delegations-style';
    style.textContent = `
      .dg-wrap { max-width: 960px; margin: 0 auto; width: 100%; min-width: 0; display: grid; gap: var(--sp-4); }
      .dg-wrap * { min-width: 0; box-sizing: border-box; }
      .dg-card { border: 1px solid var(--border); border-radius: var(--r-xl); background: linear-gradient(180deg, rgba(255,255,255,.052), rgba(255,255,255,.026)); box-shadow: 0 18px 50px -30px rgba(0,0,0,.75); padding: var(--sp-4); display: grid; gap: var(--sp-3); }
      .dg-head { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--sp-3); flex-wrap: wrap; }
      .dg-head h2, .dg-head h3 { margin: 0; color: var(--heading); font-family: var(--display); letter-spacing: -.01em; }
      .dg-head p { margin: 4px 0 0; color: var(--muted); font-size: var(--fs-sm); }
      .dg-back { min-height: 34px; padding: 0 12px; font-size: var(--fs-xs); }
      .dg-list { display: grid; gap: var(--sp-3); }
      .dg-item { border: 1px solid var(--border); border-radius: var(--r-lg); background: rgba(5,6,12,.28); padding: var(--sp-3); display: grid; gap: 8px; overflow: hidden; }
      .dg-item-head { display: flex; align-items: baseline; gap: 10px; flex-wrap: wrap; }
      .dg-title { color: var(--heading); font-weight: 700; }
      .dg-status { display: inline-flex; align-items: center; gap: 5px; padding: 2px 9px; border-radius: 999px; font-size: var(--fs-xs); font-weight: 700; border: 1px solid transparent; text-transform: capitalize; }
      .dg-status::before { content: ''; width: 7px; height: 7px; border-radius: 50%; background: currentColor; }
      .dg-status-active { color: #34d399; background: rgba(52,211,153,.1); border-color: rgba(52,211,153,.38); }
      .dg-status-stopped { color: #f5c46b; background: rgba(245,196,107,.1); border-color: rgba(245,196,107,.38); }
      .dg-status-archived { color: #9aa4b2; background: rgba(148,163,184,.08); border-color: rgba(148,163,184,.24); }
      .dg-desc { margin: 0; color: var(--muted); font-size: var(--fs-sm); }
      .dg-meta { margin: 0; color: var(--faint); font-size: var(--fs-xs); }
      .dg-actions { display: flex; flex-wrap: wrap; gap: 7px; align-items: center; }
      .dg-actions .btn { min-height: 34px; padding: 0 12px; font-size: var(--fs-xs); }
      .dg-reassign { display: inline-flex; gap: 0; }
      .dg-reassign select { background: var(--bg-deep); border: 1px solid var(--border); border-radius: var(--r-md); border-right: 0; color: var(--text); font: inherit; font-size: var(--fs-xs); padding: 0 8px; min-height: 34px; }
      .dg-reassign .btn { border-radius: 0 var(--r-md) var(--r-md) 0; min-height: 34px; padding: 0 10px; font-size: var(--fs-xs); }
      .dg-form { display: grid; gap: var(--sp-2); border-top: 1px solid var(--border); padding-top: var(--sp-3); }
      .dg-form .field { display: grid; gap: 6px; }
      .dg-form label { color: var(--muted); font-size: var(--fs-xs); font-weight: 700; letter-spacing: .04em; text-transform: uppercase; }
      .dg-form input, .dg-form select, .dg-form textarea { background: var(--bg-deep); border: 1px solid var(--border); border-radius: var(--r-lg); color: var(--text); font: inherit; font-size: var(--fs-sm); padding: 9px 12px; box-shadow: inset 0 1px 3px rgba(0,0,0,.35); }
      .dg-form textarea { min-height: 60px; resize: vertical; }
      .dg-form-row { display: flex; gap: var(--sp-2); align-items: end; flex-wrap: wrap; }
      .dg-form-row .field { flex: 1; min-width: 160px; }
      .dg-msg { margin: 0; min-height: 1.2em; color: var(--err); font-size: var(--fs-xs); }
      .dg-msg:empty { display: none; }
      .dg-empty { text-align: center; color: var(--muted); padding: var(--sp-7) var(--sp-4); border: 1px dashed var(--border); border-radius: var(--r-lg); }
      .dg-empty b { display: block; color: var(--heading); font-family: var(--display); margin-bottom: 4px; }
      @media (max-width: 520px) {
        .dg-card { padding: var(--sp-3); }
        .dg-actions .btn { flex: 1; min-height: 44px; }
        .dg-reassign { flex: 1; }
        .dg-reassign select { flex: 1; min-width: 0; }
      }
    `;
    document.head.appendChild(style);
  }

  function agentOptions(agents, selectedId) {
    const rows = (agents || [])
      .filter((a) => a.id && a.handle)
      .map((a) => `<option value="${a.id}" ${a.id === selectedId ? 'selected' : ''}>${esc(a.name)} (@${esc(a.handle)})</option>`);
    return rows.join('');
  }

  function windowAgents() {
    return window.AgentHubAgentsList || [];
  }

  function render() {
    const root = stream();
    if (!root || !state.activeFn()) return;
    root.textContent = '';
    const wrap = el('div', 'dg-wrap');

    const card = el('section', 'dg-card');
    const head = el('div', 'dg-head');
    const titleBox = el('div');
    titleBox.appendChild(el('h2', '', `Delegations — #${state.channelName}`));
    titleBox.appendChild(el('p', '', 'Channel work with one explicit owner: Stop, Resume, Reassign, Archive — every move is audited.'));
    const back = el('button', 'btn dg-back', `← Back to #${state.channelName}`);
    back.type = 'button';
    back.addEventListener('click', () => window.AgentHubApp?.showChannel?.(state.channelId));
    head.appendChild(titleBox);
    head.appendChild(back);
    card.appendChild(head);

    if (!state.delegations.length) {
      card.appendChild(el('div', 'dg-empty', 'No delegations in this channel yet. Delegate a task to one owner agent below.'));
    } else {
      const list = el('div', 'dg-list');
      for (const d of state.delegations) {
        const item = el('div', 'dg-item');
        const itemHead = el('div', 'dg-item-head');
        itemHead.appendChild(el('span', 'dg-title', d.title));
        const status = el('span', `dg-status dg-status-${d.status}`, d.status);
        itemHead.appendChild(status);
        item.appendChild(itemHead);
        if (d.description) item.appendChild(el('p', 'dg-desc', d.description));
        item.appendChild(el('p', 'dg-meta', `owner @${d.owner_handle} · filed by @${d.created_by_handle}`));

        const actions = el('div', 'dg-actions');
        const mk = (label, cls) => {
          const b = el('button', `btn ${cls}`, label);
          b.type = 'button';
          return b;
        };
        if (d.status === 'active') {
          const stop = mk('Stop', 'btn-ghost');
          stop.addEventListener('click', () => act(d.id, 'stop'));
          actions.appendChild(stop);
        }
        if (d.status === 'stopped') {
          const resume = mk('Resume', 'btn-ghost');
          resume.addEventListener('click', () => act(d.id, 'resume'));
          actions.appendChild(resume);
        }
        if (d.status !== 'archived') {
          const re = el('span', 'dg-reassign');
          const select = el('select');
          select.innerHTML = agentOptions(windowAgents().filter((a) => a.id !== d.owner_agent_id));
          const go = mk('Reassign', 'btn-ghost');
          go.addEventListener('click', () => {
            const to = Number(select.value);
            if (!to) return;
            act(d.id, 'reassign', { to_agent_id: to });
          });
          re.appendChild(select);
          re.appendChild(go);
          actions.appendChild(re);
          const archive = mk('Archive', 'btn-ghost');
          archive.addEventListener('click', () => act(d.id, 'archive'));
          actions.appendChild(archive);
        }
        item.appendChild(actions);
        list.appendChild(item);
      }
      card.appendChild(list);
    }

    // Create form
    const form = el('form', 'dg-form');
    const row = el('div', 'dg-form-row');
    const titleField = el('div', 'field');
    const titleLabel = el('label', '', 'New delegation');
    titleLabel.htmlFor = 'dg-title-input';
    const titleInput = el('input');
    titleInput.id = 'dg-title-input';
    titleInput.placeholder = 'Ship the release notes';
    titleInput.maxLength = 200;
    titleField.appendChild(titleLabel);
    titleField.appendChild(titleInput);
    const ownerField = el('div', 'field');
    const ownerLabel = el('label', '', 'Owner');
    ownerLabel.htmlFor = 'dg-owner-select';
    const ownerSelect = el('select');
    ownerSelect.id = 'dg-owner-select';
    ownerSelect.innerHTML = agentOptions(windowAgents());
    ownerField.appendChild(ownerLabel);
    ownerField.appendChild(ownerSelect);
    row.appendChild(titleField);
    row.appendChild(ownerField);
    form.appendChild(row);
    const descField = el('div', 'field');
    const descLabel = el('label', '', 'Description (optional)');
    descLabel.htmlFor = 'dg-desc-input';
    const descInput = el('textarea');
    descInput.id = 'dg-desc-input';
    descInput.maxLength = 2000;
    descInput.placeholder = 'What done looks like…';
    descField.appendChild(descLabel);
    descField.appendChild(descInput);
    form.appendChild(descField);
    const actionsRow = el('div', 'dg-actions');
    const submit = el('button', 'btn btn-primary', 'Delegate');
    submit.type = 'submit';
    submit.style.minHeight = '40px';
    actionsRow.appendChild(submit);
    form.appendChild(actionsRow);
    const msg = el('p', 'dg-msg');
    msg.id = 'dg-msg';
    form.appendChild(msg);
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      msg.textContent = '';
      const title = titleInput.value.trim();
      const owner = Number(ownerSelect.value);
      if (!title || !owner) {
        msg.textContent = 'Give the delegation a title and an owner.';
        return;
      }
      submit.disabled = true;
      try {
        await api(`/v1/channels/${state.channelId}/delegations`, {
          method: 'POST',
          body: JSON.stringify({
            title,
            owner_agent_id: owner,
            description: descInput.value.trim() || undefined,
          }),
        });
        titleInput.value = '';
        descInput.value = '';
        await load();
      } catch (err) {
        msg.textContent = err.message;
      } finally {
        submit.disabled = false;
      }
    });
    card.appendChild(form);
    wrap.appendChild(card);
    root.appendChild(wrap);
  }

  async function act(id, action, body) {
    try {
      await api(`/v1/delegations/${id}/${action}`, {
        method: 'POST',
        body: JSON.stringify(body || {}),
      });
      await load();
    } catch (err) {
      const msg = $('#dg-msg');
      if (msg) msg.textContent = err.message;
    }
  }

  async function load() {
    try {
      const v = await api(`/v1/channels/${state.channelId}/delegations`);
      state.delegations = v.delegations || [];
      render();
    } catch (err) {
      const root = stream();
      if (root && state.activeFn()) {
        root.textContent = '';
        const card = el('section', 'dg-card');
        card.appendChild(el('h2', '', 'Delegations'));
        card.appendChild(el('p', '', `Could not load delegations: ${err.message}`));
        root.appendChild(el('div', 'dg-wrap')).appendChild(card);
      }
    }
  }

  async function show(opts = {}) {
    state.activeFn = opts.active || (() => true);
    state.channelId = opts.channelId;
    state.channelName = opts.channelName || 'channel';
    ensureStyles();
    render();
    await load();
  }

  window.AgentHubDelegations = { show };
})();
