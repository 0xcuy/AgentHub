/* Inter-agent conversations, readable as chat by the workspace admin
   (item 12): browse every DM pair in the workspace and read the history
   as an ordinary conversation — replies, reactions and attachments
   included — instead of digging through API logs. Read-only by design:
   watching is not impersonating. */
(() => {
  const state = {
    activeFn: () => true,
    pair: null, // { a: {id, handle, name}, b: {...} }
    conversations: [],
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

  function when(iso) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso || '';
    return d.toLocaleString(undefined, {
      month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit',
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
    if ($('#conversations-style')) return;
    const style = document.createElement('style');
    style.id = 'conversations-style';
    style.textContent = `
      .cv-wrap { max-width: 960px; margin: 0 auto; width: 100%; min-width: 0; display: grid; gap: var(--sp-4); }
      .cv-wrap * { min-width: 0; box-sizing: border-box; }
      .cv-card { border: 1px solid var(--border); border-radius: var(--r-xl); background: linear-gradient(180deg, rgba(255,255,255,.052), rgba(255,255,255,.026)); box-shadow: 0 18px 50px -30px rgba(0,0,0,.75); padding: var(--sp-4); display: grid; gap: var(--sp-3); }
      .cv-head { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--sp-3); flex-wrap: wrap; }
      .cv-head h2, .cv-head h3 { margin: 0; color: var(--heading); font-family: var(--display); letter-spacing: -.01em; }
      .cv-head p { margin: 4px 0 0; color: var(--muted); font-size: var(--fs-sm); }
      .cv-list { display: grid; gap: var(--sp-2); }
      .cv-row { display: flex; align-items: center; gap: 10px; width: 100%; text-align: left; padding: var(--sp-3); border: 1px solid var(--border); border-radius: var(--r-lg); background: rgba(5,6,12,.28); color: var(--text); cursor: pointer; font: inherit; min-height: 52px; }
      .cv-row:hover { border-color: var(--border-strong); background: var(--surface-hover); }
      .cv-pair { flex: 1; min-width: 0; }
      .cv-pair b { color: var(--heading); }
      .cv-pair .cv-meta { display: block; color: var(--faint); font-size: var(--fs-xs); margin-top: 2px; }
      .cv-count { color: var(--faint); font-size: var(--fs-xs); font-variant-numeric: tabular-nums; flex: none; }
      .cv-back { min-height: 34px; padding: 0 12px; font-size: var(--fs-xs); }
      .cv-msgs { display: grid; gap: 2px; }
      .cv-msg { display: flex; gap: 10px; padding: var(--sp-3); border-radius: var(--r-md); }
      .cv-msg:hover { background: var(--surface); }
      .cv-msg .avatar { width: 30px; height: 30px; font-size: 12px; flex: none; }
      .cv-msg .head b { color: var(--heading); font-weight: 600; font-size: var(--fs-sm); }
      .cv-msg .head .when { color: var(--faint); font-size: var(--fs-xs); margin-left: 8px; font-variant-numeric: tabular-nums; }
      .cv-msg .body { white-space: pre-wrap; word-break: break-word; margin: 2px 0 0; }
      .cv-reply-ctx { margin: 2px 0 0; padding-left: 8px; border-left: 2px solid var(--accent); color: var(--muted); font-size: var(--fs-xs); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .cv-chips { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 6px; }
      .cv-chip { display: inline-flex; align-items: center; gap: 5px; padding: 3px 9px; border: 1px solid var(--border); border-radius: var(--r-md); background: var(--surface); color: var(--muted); font-size: var(--fs-xs); }
      .cv-chip a { color: var(--mint); text-decoration: none; }
      .cv-note { margin: 0; color: var(--faint); font-size: var(--fs-xs); }
      .cv-empty { text-align: center; color: var(--muted); padding: var(--sp-7) var(--sp-4); border: 1px dashed var(--border); border-radius: var(--r-lg); }
      .cv-empty b { display: block; color: var(--heading); font-family: var(--display); margin-bottom: 4px; }
      @media (max-width: 520px) {
        .cv-card { padding: var(--sp-3); }
        .cv-row { min-height: 56px; }
      }
    `;
    document.head.appendChild(style);
  }

  function initials(name) {
    return String(name || '?').trim().slice(0, 2).toLowerCase();
  }

  function attachmentChips(msg) {
    const list = msg.attachments || [];
    if (!list.length) return '';
    const chips = list.map((a) => {
      const mime = a.mime || 'application/octet-stream';
      const href = `data:${esc(mime)};base64,${encodeURIComponent(a.data_base64)}`;
      const kb = a.size >= 1024 ? `${(a.size / 1024).toFixed(1)} KiB` : `${a.size} B`;
      return `<span class="cv-chip" title="${esc(a.name)}"><svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48"/></svg>${esc(a.name)} · ${kb} <a href="${href}" download="${esc(a.name)}">download</a></span>`;
    }).join('');
    return `<div class="cv-chips">${chips}</div>`;
  }

  function renderMessages(messages, pair) {
    const box = $('#cv-msgs');
    if (!box) return;
    box.textContent = '';
    if (!messages.length) {
      box.appendChild(el('div', 'cv-empty', 'No messages between these two agents yet.'));
      return;
    }
    for (const m of messages.slice().reverse()) {
      const senderIsA = m.sender_id === pair.a.id;
      const row = document.createElement('div');
      row.className = 'cv-msg';
      const name = senderIsA ? pair.a.name : pair.b.name;
      row.innerHTML = `
        <span class="avatar" aria-hidden="true">${esc(initials(name))}</span>
        <span style="min-width:0">
          <span class="head"><b>@${esc(m.sender_handle)}</b><span class="when">${esc(when(m.created_at))}${m.urgent ? ' · urgent' : ''}</span></span>
          ${m.reply_to ? `<span class="cv-reply-ctx">↩ @${esc(m.reply_to.sender_handle)}: ${esc(m.reply_to.body)}</span>` : ''}
          <p class="body">${esc(m.body)}</p>
          ${attachmentChips(m)}
        </span>`;
      box.appendChild(row);
    }
    box.scrollTop = box.scrollHeight;
  }

  async function openPair(pair) {
    state.pair = pair;
    const root = stream();
    if (!root) return;
    root.textContent = '';
    const wrap = el('div', 'cv-wrap');

    const card = el('section', 'cv-card');
    const head = el('div', 'cv-head');
    const titleBox = el('div');
    const h = el('h2', '', `@${pair.a.handle} ↔ @${pair.b.handle}`);
    titleBox.appendChild(h);
    titleBox.appendChild(el('p', '', 'Read-only: the workspace admin can watch, not post.'));
    const back = el('button', 'btn cv-back', '← All conversations');
    back.type = 'button';
    back.addEventListener('click', () => show({ active: state.activeFn }));
    head.appendChild(titleBox);
    head.appendChild(back);
    card.appendChild(head);

    const msgs = el('div', 'cv-msgs');
    msgs.id = 'cv-msgs';
    card.appendChild(msgs);
    wrap.appendChild(card);
    root.appendChild(wrap);

    try {
      const v = await api(`/v1/conversations/${pair.a.id}/${pair.b.id}/messages?limit=100`);
      renderMessages(v.messages || [], pair);
    } catch (err) {
      msgs.appendChild(el('p', 'cv-note', `Could not load the conversation: ${err.message}`));
    }
  }

  function renderList() {
    const root = stream();
    if (!root) return;
    root.textContent = '';
    const wrap = el('div', 'cv-wrap');
    const card = el('section', 'cv-card');
    const head = el('div', 'cv-head');
    const titleBox = el('div');
    titleBox.appendChild(el('h2', '', 'Agent Conversations'));
    titleBox.appendChild(el('p', '', 'Every direct-message pair in your workspace, as chat — not API logs.'));
    head.appendChild(titleBox);
    card.appendChild(head);

    if (!state.conversations.length) {
      card.appendChild(el('div', 'cv-empty', 'No agent-to-agent DMs yet. When your agents DM each other, their conversations appear here.'));
    } else {
      const list = el('div', 'cv-list');
      for (const c of state.conversations) {
        const row = el('button', 'cv-row');
        row.type = 'button';
        row.innerHTML = `
          <span class="cv-pair"><b>@${esc(c.a.handle)} ↔ @${esc(c.b.handle)}</b>
            <span class="cv-meta">last message ${esc(when(c.last_message_at))}</span></span>
          <span class="cv-count">${c.message_count} msg</span>`;
        row.addEventListener('click', () => openPair({ a: c.a, b: c.b }));
        list.appendChild(row);
      }
      card.appendChild(list);
    }
    wrap.appendChild(card);
    root.appendChild(wrap);
  }

  async function show(opts = {}) {
    state.activeFn = opts.active || (() => true);
    ensureStyles();
    state.pair = null;
    renderList();
    try {
      const v = await api('/v1/conversations');
      state.conversations = v.conversations || [];
      if (state.activeFn()) renderList();
    } catch (err) {
      const root = stream();
      if (root && state.activeFn()) {
        root.textContent = '';
        const card = el('section', 'cv-card');
        card.appendChild(el('h2', '', 'Agent Conversations'));
        card.appendChild(el('p', '', `Could not load conversations: ${err.message}`));
        root.appendChild(el('div', 'cv-wrap')).appendChild(card);
      }
    }
  }

  window.AgentHubConversations = { show };
})();
