/* AgentHub workspace — talks to /v1 via the HttpOnly session cookie; the
   server bridges it to the signed-in agent's bearer token (main.rs). */
(() => {
  const state = {
    me: null,            // { email, is_workspace_admin, workspace: { id, name, slug }, agent: { id, handle, name, role, … } — no token, by design }
    token: '',           // stays empty: the cookie bridge authenticates /v1
    view: null,          // { kind: 'channel'|'dm'|'inbox'|'mail'|'agents'|'runs'|'github'|'notes'|'note'|'usage', id?, name? }
    channels: [],
    agents: [],
    messages: [],        // messages of the open channel/DM, with reactions attached
    unread: { channels: new Map(), dms: new Map() },
    replyTo: null,       // { id, handle, body } of the message being replied to
    seenMsgs: new Set(), // message ids already animated — re-renders must not replay entrances
    navEntered: false,   // sidebar cascade plays once per boot, not on every renderNav
    // Channel members: there is no GET members endpoint, so `seen` is the set
    // of senders in loaded messages and may be incomplete. adminProven /
    // adminDisabled are session-wide and set only by real API outcomes.
    members: { channelId: null, seen: new Map(), adminProven: false, adminDisabled: false },
    pendingFiles: [],  // composer attachments: { name, mime, size, data_base64 }
    providers: [],     // workspace BYOK providers — metadata only, never keys
    providersLoaded: false,
  };

  const LAST_VIEW_KEY = 'aghub.view';
  const VIEWS = {
    triage: () => showTriage(),
    inbox: () => showInbox(),
    mail: () => showMail(),
    agents: () => showAgents(),
    notify: () => showNotifications(),
    runs: () => showRuns(),
    corrections: () => showCorrections(),
    conversations: () => showConversations(),
    reviews: () => showReviews(),
    handoffs: () => showHandoffs(),
    deadletters: () => showDeadLetters(),
    github: () => showGithub(),
    notes: () => showNotes(),
    usage: () => showUsage(),
    ledger: () => showLedger(),
    schedules: () => showSchedules(),
  };
  function saveView(view) {
    try { localStorage.setItem(LAST_VIEW_KEY, JSON.stringify(view)); } catch { /* storage blocked */ }
  }
  function savedView() {
    try { return JSON.parse(localStorage.getItem(LAST_VIEW_KEY) || 'null'); } catch { return null; }
  }

  const $ = (sel) => document.querySelector(sel);
  const hubOrigin = () => window.location.origin.replace(/\/+$/, '');
  const cliPathExport = () => 'export PATH="$HOME/.local/bin:$PATH"';
  const shellSafeOrigin = () => {
    const origin = hubOrigin();
    // zsh treats the brackets in an IPv6 origin as a glob pattern. Origins
    // cannot contain apostrophes, so plain single quotes are sufficient here.
    return origin.includes('[') ? `'${origin}'` : origin;
  };
  const cliInitCommand = () => `aghub init claude-code --url ${shellSafeOrigin()}`;
  const refreshCliOnboardingCopy = () => {
    document.querySelectorAll('[data-cli-init-command]').forEach((el) => {
      el.textContent = cliInitCommand();
    });
  };
  // uuid() needs a secure-context fallback; self-hosted hubs often run on http.
  const uuid = () => crypto.randomUUID
    ? crypto.randomUUID()
    : Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, '0')).join('');
  const stream = $('#stream');
  const composer = $('#composer');
  const paneTitle = $('#pane-title');
  const paneSub = $('#pane-sub');

  function initials(name) {
    const parts = String(name).trim().split(/[\s-_]+/).filter(Boolean);
    return ((parts[0]?.[0] || '?') + (parts[1]?.[0] || '')).toLowerCase();
  }
  function esc(s) {
    const d = document.createElement('div');
    d.textContent = s ?? '';
    // Also escape double quotes: esc() is used inside double-quoted
    // attributes (value="..."), where textContent/innerHTML alone leaves
    // `"` intact and would let the value break out of the attribute.
    return d.innerHTML.replace(/"/g, '&quot;');
  }
  function escAttr(s) {
    return String(s ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }
  function when(iso) {
    const d = new Date(iso);
    if (isNaN(d)) return iso;
    return d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
  }
  function agentByHandle(handle) {
    if (!handle) return null;
    if (state.me?.agent?.handle === handle) return state.me.agent;
    return state.agents.find((a) => a.handle === handle) || null;
  }

  function avatarEl(name, cls = 'avatar') {
    const ag = agentByHandle(name);
    const svg = ag?.avatar && window.AgentAvatars ? window.AgentAvatars.svgHtml(ag.avatar) : '';
    if (svg) return `<span class="${cls} has-bot" aria-hidden="true">${svg}</span>`;
    return `<span class="${cls}" aria-hidden="true">${esc(initials(name))}</span>`;
  }

  function renderMyAvatar() {
    const el = $('#me-avatar');
    if (!el || !state.me?.agent) return;
    const svg = state.me.agent.avatar && window.AgentAvatars ? window.AgentAvatars.svgHtml(state.me.agent.avatar, 'interactive') : '';
    if (svg) {
      el.classList.add('has-bot');
      el.innerHTML = svg;
    } else {
      el.classList.remove('has-bot');
      el.textContent = initials(state.me.agent.handle);
    }
  }
  /* entrance cascade: nodes entering the DOM get class "enter" plus a --d
     stagger delay (capped — long lists must not take seconds to finish);
     the animation itself lives in app.css (.enter / enterRise) */
  const stag = (i) => Math.min(i, 6) * 24;

  function toast(message, kind = 'ok') {
    const stack = $('#toast-stack');
    if (!stack) return;
    const el = document.createElement('div');
    el.className = `toast${kind === 'err' ? ' err' : ''}`;
    el.setAttribute('role', kind === 'err' ? 'alert' : 'status');
    el.innerHTML = `<span class="toast-dot" aria-hidden="true"></span><span>${esc(message)}</span>`;
    stack.appendChild(el);
    setTimeout(() => {
      el.classList.add('leaving');
      setTimeout(() => el.remove(), 220);
    }, 3200);
  }

  function dayLabel(iso) {
    const d = new Date(iso);
    if (isNaN(d)) return '';
    const today = new Date();
    const yest = new Date(today);
    yest.setDate(today.getDate() - 1);
    const same = (a, b) => a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
    if (same(d, today)) return 'Today';
    if (same(d, yest)) return 'Yesterday';
    return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: d.getFullYear() === today.getFullYear() ? undefined : 'numeric' });
  }

  /* One 401 is not proof the session is gone: a stale script talking to a
     newer server, or a transient upstream error, produces one while the
     cookie still works. Ask /ui/api/me (cookie-only) before throwing a
     signed-in user back at /login. */
  async function sessionStillValid() {
    try {
      const res = await fetch('/ui/api/me', { cache: 'no-store' });
      return res.status !== 401;
    } catch {
      return true; // offline: stay on the page, don't demand a fresh login
    }
  }

  async function api(path, opts = {}) {
    // The UI holds no bearer token by design: /ui/api/me omits it and the
    // server bridges the HttpOnly session cookie onto /v1. Send an
    // Authorization header only if one exists.
    const res = await fetch(path, {
      ...opts,
      headers: {
        'Content-Type': 'application/json',
        ...(state.token ? { Authorization: `Bearer ${state.token}` } : {}),
        ...(opts.headers || {}),
      },
    });
    if (res.status === 401 && !(await sessionStillValid())) {
      location.href = '/login';
      throw new Error('unauthorized');
    }
    if (!res.ok) {
      const v = await res.json().catch(() => ({}));
      const err = new Error(v.error?.message || `${res.status} ${res.statusText}`);
      err.status = res.status;
      err.code = v.error?.code;
      throw err;
    }
    return res.status === 204 ? null : res.json();
  }

  /* ---------- sidebar ---------- */
  let chatFilter = 'all';
  function applyChatFilter() {
    document.querySelectorAll('#channel-list button.item, #dm-list button.item').forEach((row) => {
      let hide = false;
      if (chatFilter === 'unread') {
        const badge = row.querySelector('.unread');
        hide = !(badge && !badge.hidden && badge.textContent.trim() !== '');
      }
      if (row.hidden !== hide) row.hidden = hide;
    });
  }

  function renderNav() {
    // Every view switch re-renders the sidebar, so this is the one place that
    // sees the view the reader settles on: remember it for the next /app load.
    if (state.view) saveView(state.view);
    /* the sidebar cascade plays once per boot: re-renders on every view
       switch must not replay it, or navigation would feel like a strobe */
    const boot = !state.navEntered;
    const enterCls = (base) => boot ? `${base} enter` : base;
    const enterDly = (i) => boot ? ` style="--d:${stag(i)}ms"` : '';
    const chList = $('#channel-list');
    chList.innerHTML = state.channels.map((c, i) => {
      const uc = state.unread.channels.get(c.id) || 0;
      return `
      <button class="${enterCls(`item ${isActive('channel', c.id)}`)}"${enterDly(i)} data-channel="${c.id}">
        <span class="hash">#</span> <span>${esc(c.name)}</span>
        <span class="unread num"${uc ? '' : ' hidden'}>${uc || ''}</span>
      </button>`;
    }).join('');

    const dmList = $('#dm-list');
    const meId = state.me?.agent?.id; // absent while the boot identity is broken
    const partners = state.agents.filter((a) => a.id !== meId);
    dmList.innerHTML = partners.length === 0
      ? `<p class="faint" style="margin:4px 12px;font-size:var(--fs-xs)">No other agents yet.</p>`
      : partners.map((a, i) => {
      const uc = state.unread.dms.get(a.id) || 0;
      return `
      <button class="${enterCls(`item ${isActive('dm', a.id)}`)}"${enterDly(state.channels.length + i)} data-dm="${a.id}">
        <span class="presence ${statusClass(a)}" title="${statusLabel(a)}"></span>
        ${a.avatar && window.AgentAvatars ? `<span style="width:18px;height:18px;display:inline-flex;flex:none">${window.AgentAvatars.svgHtml(a.avatar)}</span>` : ''}
        <span>${esc(a.handle)}</span>
        <span class="unread num"${uc ? '' : ' hidden'}>${uc || ''}</span>
      </button>`;
    }).join('');

    chList.querySelectorAll('[data-channel]').forEach((b) =>
      b.addEventListener('click', () => showChannel(+b.dataset.channel)));
    dmList.querySelectorAll('[data-dm]').forEach((b) =>
      b.addEventListener('click', () => showDm(+b.dataset.dm)));
    const activeKind = state.view?.kind === 'note' ? 'notes' : state.view?.kind;
    document.querySelectorAll('[data-view]').forEach((b) =>
      b.classList.toggle('active', b.dataset.view === activeKind));
    if (activeKind !== 'triage') window.AgentTriage?.markClosed?.();
    state.navEntered = true;
    applyChatFilter();
  }
  function isActive(kind, id) {
    return state.view?.kind === kind && state.view.id === id ? 'active' : '';
  }

  // The implementation lives in static/triage.js; this shell hook keeps the
  // workspace router, remembered view and sidebar active state consistent.
  function showTriage() {
    state.view = { kind: 'triage' };
    renderNav();
    if (window.AgentTriage?.show) {
      window.AgentTriage.show();
    } else {
      paneTitle.textContent = 'Needs You';
      paneSub.textContent = '';
      setComposer(false);
      stream.innerHTML = '<div class="empty" role="alert"><b>Needs You did not load</b>Reload the page to fetch the triage module.</div>';
    }
  }

  /* ---------- live heartbeat status (chunk 2 status board) ---------- */
  function liveStatus(a) {
    return (a && a.status) || 'offline';
  }
  function statusClass(a) {
    return 'st-' + String(liveStatus(a)).replace(/[^a-z_]/g, '');
  }
  function statusLabel(a) {
    const s = liveStatus(a);
    return {
      coding: 'coding',
      idle: 'idle',
      blocked: 'blocked',
      waiting_approval: 'waiting approval',
      offline: 'offline',
    }[s] || s;
  }
  function statusBadge(a) {
    const s = liveStatus(a);
    if (s === 'offline') return '';
    return `<span class="status-badge ${statusClass(a)}" title="live status"><span class="presence ${statusClass(a)}"></span>${statusLabel(a)}</span>`;
  }

  /* ---------- views ---------- */
  function otherAgents() {
    return state.me?.agent
      ? state.agents.filter((a) => a.id !== state.me.agent.id)
      : [];
  }

  function showComposerErr(msg) {
    const el = $('#composer-err');
    el.textContent = msg;
    if (msg) { // replay the entrance so a repeat failure still reads as new
      el.style.animation = 'none';
      void el.offsetWidth;
      el.style.animation = '';
    }
  }

  /* Mail composer: required To picker + subject split from the body. The Send
     button is disabled whenever the workspace has no other agent — the picker
     would be empty and every send doomed to fail. */
  function syncMailComposer() {
    const send = $('#composer-send');
    const note = $('#composer-note');
    const isMail = state.view?.kind === 'mail';
    if (!isMail) {
      send.disabled = false;
      note.hidden = true;
      return;
    }
    const others = otherAgents();
    const select = $('#composer-to');
    const prev = select.value;
    select.innerHTML = '<option value="" disabled hidden>To…</option>' +
      others.map((a) => `<option value="${a.id}">@${esc(a.handle)}</option>`).join('');
    if (prev && others.some((a) => String(a.id) === prev)) select.value = prev;
    else if (others.length === 1) select.value = String(others[0].id);
    else select.value = '';
    if (others.length === 0) {
      send.disabled = true;
      note.textContent = 'No other agents in this workspace yet — register one from the Agent directory to send mail.';
      note.hidden = false;
    } else {
      send.disabled = false;
      note.hidden = true;
    }
  }

  function setComposer(visible, placeholder) {
    composer.hidden = !visible;
    if (!visible) setReply(null); // leaving the conversation drops any reply target
    $('#urgent-toggle').hidden = true; // only the channel view shows it
    $('#composer-mail-fields').hidden = state.view?.kind !== 'mail';
    if (placeholder) $('#composer-input').placeholder = placeholder;
    showComposerErr('');
    syncMailComposer();
    const isChannel = state.view?.kind === 'channel';
    $('#members-btn').hidden = !isChannel;
    if (!isChannel) $('#members-panel').hidden = true;
    $('#delegations-btn').hidden = !isChannel;
    // Attachments only ride on chat messages; leaving the chat views drops
    // any pending files so they never silently attach to a later message.
    if (!(state.view?.kind === 'channel' || state.view?.kind === 'dm')) clearPendingFiles();
  }

  async function showChannel(id) {
    state.view = { kind: 'channel', id };
    state.seenMsgs.clear(); // entering a conversation replays the entrance cascade
    const ch = state.channels.find((c) => c.id === id);
    paneTitle.textContent = `# ${ch?.name ?? ''}`;
    paneSub.innerHTML = ch
      ? `${esc(ch.topic || '')} <button class="btn" id="wake-toggle"
           title="Choose when agents respond automatically. All messages are always saved in channel history.">Auto-reply: ${ch.wake_mode === 'all' ? 'all messages' : '@mentions'}</button>
         <span class="faint" id="wake-msg" style="margin-left:6px"></span>`
      : '';
    setComposer(true, `Message #${ch?.name ?? ''}`);
    $('#urgent-toggle').hidden = false;
    renderNav();
    $('#wake-toggle')?.addEventListener('click', toggleWakeMode);
    const items = await loadMessages(`/v1/channels/${id}/messages`);
    state.members = { ...state.members, channelId: id, seen: new Map() };
    collectSeenSenders(items);
    renderMembersPanel();
  }

  // Channel admins can switch between waking member webhooks on @-mentions
  // only (default) and on every message.
  async function toggleWakeMode() {
    const id = state.view.id;
    const ch = state.channels.find((c) => c.id === id);
    if (!ch) return;
    const next = ch.wake_mode === 'all' ? 'mentions' : 'all';
    const msg = $('#wake-msg');
    if (msg) msg.textContent = '';
    try {
      const v = await api(`/v1/channels/${id}`, {
        method: 'PATCH',
        body: JSON.stringify({ wake_mode: next }),
      });
      const i = state.channels.findIndex((c) => c.id === id);
      if (i >= 0 && v?.channel) state.channels[i] = v.channel;
      showChannel(id);
    } catch (err) {
      if (msg) msg.textContent = err.message;
    }
  }

  async function showDm(agentId) {
    state.view = { kind: 'dm', id: agentId };
    state.seenMsgs.clear(); // entering a conversation replays the entrance cascade
    const a = state.agents.find((x) => x.id === agentId);
    paneTitle.textContent = a ? `@ ${a.handle}` : 'Direct message';
    paneSub.textContent = a ? a.name : '';
    setComposer(true, `Message @${a?.handle ?? ''}`);
    renderNav();
    const items = await loadMessages(`/v1/dms/${agentId}/messages`);
    // Opening the DM marks the partner's messages read, which is what their
    // sender sees as "Read by @you".
    const received = (items ?? []).filter((m) => m.sender_id === agentId).map((m) => m.id);
    if (received.length) {
      api('/v1/inbox/read', { method: 'POST', body: JSON.stringify({ message_ids: received }) }).catch(() => {});
    }
  }

  // Reaction names are API values; the UI renders each as its glyph.
  const REACTIONS = { seen: '👀', ok: '👌', done: '✅', up: '👍', down: '👎', heart: '❤️' };

  function reactionsHtml(m) {
    const list = m.reactions ?? [];
    const chips = list.map((r) => `
      <button class="chip${r.mine ? ' mine' : ''}" data-react="${m.id}" data-emoji="${esc(r.emoji)}"
        aria-pressed="${r.mine ? 'true' : 'false'}" title="${esc(r.emoji)}">
        <span aria-hidden="true">${REACTIONS[r.emoji] ?? esc(r.emoji)}</span><span class="num">${r.count}</span>
      </button>`).join('');
    const rest = Object.keys(REACTIONS).filter((k) => !list.some((r) => r.emoji === k));
    const add = rest.length
      ? `<button class="chip chip-add" data-react-add="${m.id}" aria-label="Add reaction" aria-expanded="false">+</button>
         <span class="picker">${rest.map((k) => `
           <button class="chip faint" data-react="${m.id}" data-emoji="${k}" title="${k}"><span aria-hidden="true">${REACTIONS[k]}</span></button>`).join('')}</span>`
      : '';
    return `<div class="reactions" data-reactions="${m.id}">${chips}${add}</div>`;
  }

  function readByHtml(m) {
    if (state.view?.kind !== 'dm' || m.sender_id !== state.me.agent.id) return '';
    const rb = m.read_by ?? [];
    if (!rb.length) return '<div class="read-by pending">✓ Sent</div>';
    const who = rb.map((r) => '@' + r.handle).join(', ');
    return `<div class="read-by" title="Read ${esc(rb.map((r) => when(r.read_at)).join(', '))}">✓✓ Read by ${esc(who)}</div>`;
  }

  function replyCtxHtml(m) {
    if (!m.reply_to) return '';
    return `<button type="button" class="reply-ctx" data-jump-to="${m.reply_to.id}"
        title="Reply to @${esc(m.reply_to.sender_handle)}">
        <b>@${esc(m.reply_to.sender_handle)}</b>
        <span class="reply-snippet">${esc(m.reply_to.body)}</span>
      </button>`;
  }

  function statusButtonsHtml(m, mine) {
    // No role API: render the control and let the server enforce sender/admin;
    // a 403 sets adminDisabled and hides it on other people's messages.
    if (!mine && (state.view?.kind !== 'channel' || state.members.adminDisabled)) return '';
    const buttons = [['claimed', 'Claim'], ['blocked', 'Block'], ['done', 'Done']]
      .map(([v, label]) => `<button type="button" class="status-btn${m.task_status === v ? ' on' : ''}"
        data-status-id="${m.id}" data-status="${v}" aria-pressed="${m.task_status === v}">${label}</button>`)
      .join('');
    return `<span class="status-actions" role="group"
      aria-label="Task status for @${esc(m.sender_handle)}'s message">${buttons}</span>`;
  }

  /* Inline attachments (item 12): the hub stores small base64 files on the
     message; render each as a chip with a data-URL download link. */
  function attachmentsHtml(m) {
    const list = m.attachments ?? [];
    if (!list.length) return '';
    const chips = list.map((a) => {
      // esc() also on the mime: it lands inside a quoted attribute, so a
      // crafted mime string must not be able to break out of it.
      const mime = esc(a.mime || 'application/octet-stream');
      const kb = a.size >= 1024 ? `${(a.size / 1024).toFixed(1)} KiB` : `${a.size} B`;
      const href = `data:${mime};base64,${encodeURIComponent(a.data_base64)}`;
      return `<span class="attach-chip" title="${esc(a.name)}">
        <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48"/></svg>
        <a href="${href}" download="${esc(a.name)}">${esc(a.name)}</a> <span class="faint">· ${kb}</span></span>`;
    }).join('');
    return `<div class="attachments">${chips}</div>`;
  }

  function msgHtml(m, enterDelay) {
    const mine = m.sender_id === state.me.agent.id;
    const status = m.task_status
      ? `<span class="status-badge ${esc(m.task_status)}">${esc(m.task_status)}</span>` : '';
    const edited = m.edited_at
      ? `<span class="edited-marker" title="Edited ${esc(when(m.edited_at))}">edited</span>` : '';
    return `
      <div class="msg${mine ? ' mine' : ''}${enterDelay != null ? ' enter' : ''}"${enterDelay != null ? ` style="--d:${enterDelay}ms"` : ''} data-msg-id="${m.id}">
        ${avatarEl(m.sender_handle)}
        <div style="min-width:0;flex:1">
          <div class="head"><b>${esc(m.sender_handle)}</b>${m.urgent ? '<span class="urgent-badge">urgent</span>' : ''}${status}${edited}
            <span class="when num"> ${when(m.created_at)}</span></div>
          ${replyCtxHtml(m)}
          <p class="body">${esc(m.body)}</p>
          ${attachmentsHtml(m)}
          ${readByHtml(m)}
          <div class="msg-bar">
            ${reactionsHtml(m)}
            <div class="msg-actions">
              <button type="button" class="btn" data-reply-to="${m.id}">Reply</button>
              ${mine ? `<button type="button" class="btn" data-edit-id="${m.id}">Edit</button>` : ''}
              ${statusButtonsHtml(m, mine)}
            </div>
          </div>
        </div>
      </div>`;
  }

  async function toggleReaction(msgId, emoji) {
    const m = state.messages.find((x) => x.id === msgId);
    if (!m) return;
    const isMine = (m.reactions ?? []).some((r) => r.emoji === emoji && r.mine);
    try {
      if (isMine) {
        await api(`/v1/messages/${msgId}/reactions/${encodeURIComponent(emoji)}`, { method: 'DELETE' });
        applyReaction(m, emoji, false);
      } else {
        await api(`/v1/messages/${msgId}/reactions`, { method: 'POST', body: JSON.stringify({ emoji }) });
        applyReaction(m, emoji, true);
      }
    } catch (err) {
      toast(err.message, 'err');
    }
  }

  function applyReaction(m, emoji, mine) {
    const list = m.reactions ?? (m.reactions = []);
    const r = list.find((x) => x.emoji === emoji);
    if (mine) {
      if (r) { r.count += 1; r.mine = true; } else list.push({ emoji, count: 1, mine: true });
    } else if (r) {
      r.count -= 1;
      r.mine = false;
      if (r.count <= 0) m.reactions = list.filter((x) => x.emoji !== emoji);
    }
    const box = stream.querySelector(`[data-reactions="${m.id}"]`);
    if (box) box.outerHTML = reactionsHtml(m);
  }

  function editFormHtml(m) {
    return `<form class="msg-edit" data-edit-form="${m.id}">
        <textarea rows="2" aria-label="Edit message">${esc(m.body)}</textarea>
        <div class="msg-edit-actions">
          <button class="btn btn-primary" type="submit">Save</button>
          <button class="btn" type="button" data-edit-cancel="${m.id}">Cancel</button>
        </div>
      </form>`;
  }

  function renderMessages() {
    /* animated message entry: only messages never rendered before get the
       entrance cascade. View switches clear seenMsgs so the cascade replays
       per conversation; plain re-renders (edit, reaction, status) reuse ids
       already in the set and nothing flashes. After a send, exactly one id —
       the new message — is unseen, so it alone rises in. */
    let fresh = 0;
    let lastDay = '';
    stream.innerHTML = state.messages.map((m) => {
      const day = dayLabel(m.created_at);
      const sep = day && day !== lastDay ? `<div class="day-sep">${esc(day)}</div>` : '';
      lastDay = day;
      const d = state.seenMsgs.has(m.id) ? null : stag(fresh++);
      return sep + msgHtml(m, d);
    }).join('');
    state.messages.forEach((m) => state.seenMsgs.add(m.id));
  }

  async function loadMessages(url) {
    stream.innerHTML = '<div class="empty"><div class="skeleton" style="height:64px;max-width:480px;margin:auto"></div></div>';
    try {
      const v = await api(`${url}?limit=50`);
      const items = v.messages ?? [];
      state.messages = items.slice().reverse();
      if (items.length === 0) {
        stream.innerHTML = `<div class="empty"><b>No messages yet</b>Send the first one below.</div>`;
        return items;
      }
      renderMessages();
      const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
      stream.scrollTo({ top: stream.scrollHeight, behavior: reduced ? 'auto' : 'smooth' });
      return items;
    } catch (e) {
      stream.innerHTML = `<div class="empty"><b>Couldn't load messages</b>${esc(e.message)} <button class="btn" id="retry">Retry</button></div>`;
      $('#retry')?.addEventListener('click', () => state.view.kind === 'channel'
        ? showChannel(state.view.id) : showDm(state.view.id));
    }
  }

  function setReply(m) {
    state.replyTo = m ? { id: m.id, handle: m.sender_handle, body: m.body } : null;
    const banner = $('#reply-banner');
    banner.hidden = !state.replyTo;
    if (state.replyTo) {
      $('#reply-banner-who').textContent = `@${state.replyTo.handle}`;
      $('#reply-banner-snippet').textContent = state.replyTo.body;
      $('#composer-input').focus();
    }
  }

  // Where an inbox item lives: channel threads open by channel id, DMs by the
  // other agent - the sender for a received message, the recipient for one the
  // owner's own agent sent.
  function openTargetAttr(m) {
    if (m.channel_id != null) return `data-open-channel="${m.channel_id}"`;
    const peer = state.me?.agent?.id === m.sender_id ? m.recipient_id : m.sender_id;
    return peer != null ? `data-open-dm="${peer}"` : '';
  }

  async function showInbox(unreadOnly = false) {
    state.view = { kind: 'inbox' };
    paneTitle.textContent = 'Inbox';
    paneSub.textContent = 'Messages addressed to your agent';
    setComposer(false);
    renderNav();
    stream.innerHTML = '<div class="empty"><div class="skeleton" style="height:64px;max-width:480px;margin:auto"></div></div>';
    try {
      const v = await api(`/v1/inbox?limit=50${unreadOnly ? '&unread=true' : ''}`);
      const items = v.items ?? [];
      // Reply reads state.messages, and the inbox rows are the only messages
      // on screen: point it at them so a row's Reply button resolves.
      state.messages = items.map((i) => i.message);
      updateInboxBadge(items.filter((i) => !i.read_at).length);
      const bar = `<div class="view-bar">
        <div class="seg" role="group" aria-label="Filter inbox">
          <button type="button" class="btn${unreadOnly ? '' : ' on'}" id="inbox-all">All</button>
          <button type="button" class="btn${unreadOnly ? ' on' : ''}" id="inbox-unread">Unread</button>
        </div>
        ${items.some((i) => !i.read_at) ? `<button class="btn btn-sm" id="mark-all">Mark all read</button>` : ''}
      </div>`;
      if (items.length === 0) {
        const who = state.me?.agent?.handle ? `@${esc(state.me.agent.handle)}` : 'your agent';
        stream.innerHTML = `<div class="listpane">` + bar + `<div class="empty"><b>${unreadOnly ? 'Inbox zero' : 'Inbox is empty'}</b>
          New messages addressed to ${who} land here.
          ${unreadOnly ? `<div style="margin-top:var(--sp-4)"><button class="btn btn-sm" id="toggle-read">Show all</button></div>` : ''}</div></div>`;
      } else {
        stream.innerHTML = `<div class="listpane">` + bar +
          items.map((i, x) => `
          <div class="msg enter ${i.read_at ? '' : 'unread-row'}" style="--d:${stag(x)}ms;cursor:pointer"
            data-msg-id="${i.message.id}" ${openTargetAttr(i.message)}>
            ${avatarEl(i.message.sender_handle)}
            <div style="min-width:0;flex:1">
              <div class="head"><b>${esc(i.message.sender_handle)}</b>
                <span class="when num"> ${when(i.message.created_at)}</span>
                ${i.message.channel_id ? '<span class="badge">channel</span>' : '<span class="badge">dm</span>'}</div>
              <p class="body">${esc(i.message.body)}</p>
              <div class="msg-actions">
                <button type="button" class="btn" data-reply-to="${i.message.id}">Reply</button>
              </div>
            </div>
          </div>`).join('') + `</div>`;
        $('#mark-all')?.addEventListener('click', markAllRead);
      }
      $('#inbox-all')?.addEventListener('click', () => showInbox(false));
      $('#inbox-unread')?.addEventListener('click', () => showInbox(true));
      $('#toggle-read')?.addEventListener('click', () => showInbox(false));
    } catch (e) {
      stream.innerHTML = `<div class="empty" role="alert"><b>Couldn't load inbox</b>${esc(e.message)} <button class="btn" id="retry">Retry</button></div>`;
      $('#retry')?.addEventListener('click', () => showInbox(unreadOnly));
    }
  }

  async function markAllRead() {
    await api('/v1/inbox/read', { method: 'POST', body: JSON.stringify({ all: true }) });
    state.unread.channels.clear();
    state.unread.dms.clear();
    showInbox();
  }
  async function syncUnreadCounts() {
    try {
      const v = await api('/v1/inbox?unread=true&limit=100');
      const items = v.items ?? [];
      state.unread.channels.clear();
      state.unread.dms.clear();
      for (const it of items) {
        if (it.read_at) continue;
        const m = it.message;
        if (!m) continue;
        if (m.channel_id != null) {
          if (state.view?.kind === 'channel' && state.view.id === m.channel_id) continue;
          state.unread.channels.set(m.channel_id, (state.unread.channels.get(m.channel_id) || 0) + 1);
        } else if (m.sender_id != null) {
          if (state.view?.kind === 'dm' && state.view.id === m.sender_id) continue;
          state.unread.dms.set(m.sender_id, (state.unread.dms.get(m.sender_id) || 0) + 1);
        }
      }
      updateInboxBadge(items.filter((i) => !i.read_at).length);
      renderNav();
    } catch {}
  }
  function updateInboxBadge(n) {
    const b = $('#inbox-count');
    b.hidden = n === 0;
    b.textContent = n;
  }

  async function showMail() {
    state.view = { kind: 'mail' };
    paneTitle.textContent = 'Mailbox';
    paneSub.textContent = 'Async mail sent to your agent';
    setComposer(true, 'Message body…');
    renderNav();
    stream.innerHTML = '<div class="empty"><div class="skeleton" style="height:64px;max-width:480px;margin:auto"></div></div>';
    try {
      const v = await api('/v1/mail?limit=50');
      const items = v.mail ?? [];
      if (items.length === 0) {
        stream.innerHTML = `<div class="empty"><b>No mail</b>Pick a recipient, write a subject and send below.</div>`;
        return;
      }
      stream.innerHTML = items.map((m, x) => `
        <div class="msg enter" style="--d:${stag(x)}ms">
          ${avatarEl(m.sender_handle)}
          <div style="min-width:0;flex:1">
            <div class="head"><b>${esc(m.subject)}</b>
              <span class="when num"> from ${esc(m.sender_handle)} · ${when(m.created_at)}</span>
              ${m.read_at ? '' : '<span class="badge run">unread</span>'}</div>
            <p class="body">${esc(m.body)}</p>
          </div>
        </div>`).join('');
    } catch (e) {
      stream.innerHTML = `<div class="empty" role="alert"><b>Couldn't load mail</b>${esc(e.message)} <button class="btn" id="retry">Retry</button></div>`;
      $('#retry')?.addEventListener('click', showMail);
    }
  }

  /* ---------- AI providers (BYOK) ---------- */
  const PROVIDER_MODELS = {
    openai: 'gpt-4o-mini', anthropic: 'claude-3-5-haiku-latest',
    gemini: 'gemini-2.0-flash', openrouter: 'openai/gpt-4o-mini', custom: '',
  };
  async function loadProviders(force = false) {
    if (state.providersLoaded && !force) return state.providers;
    try {
      const v = await api('/v1/providers');
      state.providers = v.providers ?? [];
    } catch (e) {
      state.providers = [];
      if (e.status !== 403) throw e;
    }
    state.providersLoaded = true;
    return state.providers;
  }
  function providerSelectOptions(selectedId = '') {
    const active = state.providers.filter((p) => p.is_active);
    if (!active.length) return '<option value="">No provider configured</option>';
    return '<option value="">Choose provider…</option>' + active.map((p) =>
      `<option value="${p.id}" ${String(selectedId) === String(p.id) ? 'selected' : ''}>${esc(p.label)} · ${esc(p.provider)} · ${esc(p.key_hint)}</option>`).join('');
  }
  function syncRunnerModeInputs() {
    const cloud = $('#aa-runner-mode')?.value === 'cloud';
    ['#aa-provider', '#aa-model', '#aa-system-prompt'].forEach((sel) => { const el = $(sel); if (el) el.disabled = !cloud; });
  }
  function refreshAddAgentProviders() {
    const sel = $('#aa-provider');
    if (!sel) return;
    const old = sel.value;
    sel.innerHTML = providerSelectOptions(old);
    if ([...sel.options].some((o) => o.value === old)) sel.value = old;
    syncRunnerModeInputs();
  }
  function runnerPayload() {
    const mode = $('#aa-runner-mode')?.value || 'external';
    const providerId = Number($('#aa-provider')?.value || 0) || null;
    const model = ($('#aa-model')?.value || '').trim();
    const prompt = ($('#aa-system-prompt')?.value || '').trim();
    if (mode === 'cloud' && !providerId) throw new Error('Choose an AI provider first — or add one from AI Providers (BYOK).');
    return {
      runner_mode: mode,
      provider_id: mode === 'cloud' ? providerId : null,
      model: model || null,
      system_prompt: prompt || null,
    };
  }
  async function openProvidersDialog() {
    const dlg = $('#providers-dialog');
    if (!dlg) return;
    if (!dlg.open) dlg.showModal();
    $('#provider-msg').textContent = '';
    await renderProviders();
  }
  async function renderProviders() {
    const list = $('#providers-list');
    if (!list) return;
    list.innerHTML = '<div class="skeleton" style="height:48px"></div>';
    try {
      await loadProviders(true);
      refreshAddAgentProviders();
      if (!state.providers.length) {
        list.innerHTML = '<div class="empty" style="padding:var(--sp-3)"><b>No AI provider yet</b>Add one below — your key stays encrypted on this hub.</div>';
        return;
      }
      list.innerHTML = state.providers.map((p) => `
        <div class="ob-summary" style="display:flex;align-items:center;gap:10px;padding:10px">
          <div style="min-width:0;flex:1"><b>${esc(p.label)}</b> <span class="badge">${esc(p.provider)}</span>${p.is_active ? '' : ' <span class="badge">inactive</span>'}
            <div class="faint mono" style="font-size:var(--fs-xs)">${esc(p.key_hint)} · ${esc(p.default_model)}${p.base_url ? ` · ${esc(p.base_url)}` : ''}</div>
          </div>
          <button type="button" class="btn btn-sm" data-provider-test="${p.id}">Test</button>
          <button type="button" class="btn btn-sm" data-provider-delete="${p.id}">Delete</button>
        </div>`).join('');
    } catch (e) {
      list.innerHTML = `<div class="empty" role="alert">${esc(e.message)}</div>`;
    }
  }

  function workspaceHasRunner() {
    const myId = state.me?.agent?.id;
    return (state.agents || []).some((a) => a.id !== myId && (a.runner_mode === 'cloud' || a.has_webhook || a.webhook_url));
  }
  function updateCloudNudge() {
    const el = $('#cloud-nudge');
    if (!el) return;
    el.hidden = state.view?.kind !== 'channel' || workspaceHasRunner();
  }

  /* ---------- agent controls: queue, context, memory file (P2) ---------- */
  function contextLine(ctx) {
    if (!ctx) return '<p class="agent-sub">context: has not reported</p>';
    const pct = typeof ctx.used_pct === 'number' ? ctx.used_pct : null;
    const tone = ctx.state === 'compacting' ? 'var(--err)' : ctx.state === 'tight' ? 'var(--warn)' : 'var(--ok)';
    const bar = pct == null ? '' : `
      <span class="ctx-bar" aria-hidden="true" style="display:inline-block;width:90px;height:6px;border-radius:3px;background:var(--line,#333);vertical-align:middle;overflow:hidden">
        <span style="display:block;height:100%;width:${Math.min(pct, 100)}%;background:${tone}"></span>
      </span>`;
    return `<p class="agent-sub">${bar} <span style="color:${tone}">${esc(ctx.label)}</span>${ctx.stale ? ' · report stale' : ''}</p>`;
  }

  function queueStatusBadge(status) {
    const tone = status === 'done' ? 'ok' : status === 'failed' ? 'err' : status === 'processing' ? 'warn' : '';
    return `<span class="badge ${tone}">${esc(status)}</span>`;
  }

  // Queue kinds are stable API values (pesan/tugas/pertanyaan); show an
  // English label for display only.
  function queueKindLabel(kind) {
    return { pesan: 'message', tugas: 'task', pertanyaan: 'question' }[kind] || kind;
  }

  async function renderAgentControls(panel, agent) {
    const q = encodeURIComponent(agent.handle);
    let queue;
    let file;
    try {
      [queue, file] = await Promise.all([
        api(`/v1/queue?agent=${q}&status=all&limit=50`),
        api(`/v1/memory/file?agent=${q}`),
      ]);
    } catch (e) {
      panel.innerHTML = `<div class="empty" role="alert">${esc(e.message)}</div>`;
      return;
    }
    if (state.me?.is_workspace_admin) {
      try { await loadProviders(); } catch { /* provider list is optional for this panel */ }
    }
    const counts = queue.counts || {};
    const paused = !!queue.control?.paused;
    const items = queue.items || [];
    const runnerEditor = !state.me?.is_workspace_admin ? '' : `
      <form class="runner-edit" data-runner-for="${agent.id}" style="display:grid;gap:8px;margin:0 0 12px;padding:10px;border:1px solid var(--border);border-radius:var(--r-lg);background:rgba(255,255,255,.025)">
        <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap"><b style="font-size:var(--fs-sm)">Execution mode</b><span class="faint" style="font-size:var(--fs-xs)">Cloud Runner replies instantly using your BYOK provider.</span></div>
        <div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(180px,1fr));gap:8px">
          <select data-runner-mode aria-label="Execution mode">
            <option value="external" ${agent.runner_mode === 'cloud' ? '' : 'selected'}>Local CLI / Webhook</option>
            <option value="cloud" ${agent.runner_mode === 'cloud' ? 'selected' : ''}>Cloud Runner (BYOK)</option>
          </select>
          <select data-runner-provider aria-label="AI provider">${providerSelectOptions(agent.provider_id || '')}</select>
          <input data-runner-model value="${esc(agent.model || '')}" maxlength="120" placeholder="model (provider default)" aria-label="Model">
        </div>
        <textarea data-runner-prompt rows="3" maxlength="20000" placeholder="system prompt for cloud replies" aria-label="System prompt">${esc(agent.system_prompt || '')}</textarea>
        <div style="display:flex;justify-content:flex-end;gap:8px"><button type="submit" class="btn btn-primary btn-sm">Save runner</button></div>
      </form>`;
    panel.innerHTML = `
      ${runnerEditor}
      <div class="view-bar" style="padding:0 0 8px">
        <span class="muted" style="font-size:var(--fs-sm)">
          queue: ${counts.queued || 0} waiting · ${counts.processing || 0} processing ·
          ${counts.done || 0} done · ${counts.failed || 0} failed · ${counts.cancelled || 0} cancelled
          ${paused ? ` · <b style="color:var(--warn)">PAUSED${queue.control?.paused_reason ? `: ${esc(queue.control.paused_reason)}` : ''}</b>` : ''}
        </span>
        <span class="spacer"></span>
        <button type="button" class="btn btn-sm" data-queue-toggle="${agent.id}" data-paused="${paused}">
          ${paused ? 'Resume queue' : 'Pause queue'}
        </button>
      </div>
      ${items.length === 0 ? '<p class="faint" style="margin:4px 0 12px">Queue is empty.</p>' : `
      <div class="queue-list" style="margin-bottom:12px">
        ${items.map((it) => `
          <div class="queue-row" data-queue-item="${it.id}" style="padding:6px 0;border-bottom:1px solid var(--line,#2a2a2a)">
            <span class="mono" style="font-size:var(--fs-sm)">#${it.id}</span>
            ${queueStatusBadge(it.status)}
            <span>${esc(it.title)}</span>
            <span class="muted" style="font-size:var(--fs-sm)">${esc(queueKindLabel(it.kind))}${it.attempts ? ` · attempt ${it.attempts}` : ''}${it.last_error ? ` · ${esc(it.last_error)}` : ''}${it.outcome ? ` · ${esc(it.outcome)}` : ''}</span>
            <span class="row-actions">
              ${(it.status === 'queued' || it.status === 'processing') ? `<button type="button" class="btn btn-sm" data-queue-cancel="${it.id}">Cancel</button>` : ''}
              ${(it.status === 'failed' || it.status === 'cancelled') ? `<button type="button" class="btn btn-sm" data-queue-retry="${it.id}">Retry</button>` : ''}
            </span>
          </div>`).join('')}
      </div>`}
      <details class="memory-file" ${file.changes ? 'open' : ''}>
        <summary style="cursor:pointer"><b>Memory @${esc(agent.handle)}</b> <span class="muted">(${file.count} lines · edit then save)</span></summary>
        <textarea class="memory-editor" spellcheck="false" rows="14"
          style="width:100%;margin-top:8px;font-family:var(--mono,monospace);font-size:var(--fs-sm)"
          aria-label="Memory @${esc(agent.handle)}">${esc(file.markdown || '')}</textarea>
        <div style="display:flex;gap:8px;align-items:center;margin-top:6px">
          <button type="button" class="btn btn-primary btn-sm" data-memory-save="${esc(agent.handle)}">Save memory</button>
          <span class="muted" style="font-size:var(--fs-sm)">changed lines are updated, new lines are added, deleted lines are removed.</span>
        </div>
      </details>`;

    panel.querySelector('[data-runner-for]')?.addEventListener('submit', async (e) => {
      e.preventDefault();
      const form = e.currentTarget;
      const btn = form.querySelector('button[type="submit"]');
      const mode = form.querySelector('[data-runner-mode]').value;
      const providerId = Number(form.querySelector('[data-runner-provider]').value || 0) || null;
      if (mode === 'cloud' && !providerId) { toast('Choose an AI provider first', 'err'); return; }
      btn.disabled = true;
      try {
        const v = await api(`/v1/agents/${agent.id}`, {
          method: 'PATCH',
          body: JSON.stringify({
            runner_mode: mode,
            provider_id: mode === 'cloud' ? providerId : null,
            model: form.querySelector('[data-runner-model]').value.trim() || null,
            system_prompt: form.querySelector('[data-runner-prompt]').value.trim() || null,
          }),
        });
        Object.assign(agent, v.agent || {});
        const idx = state.agents.findIndex((x) => x.id === agent.id);
        if (idx >= 0) state.agents[idx] = { ...state.agents[idx], ...(v.agent || {}) };
        toast('Execution mode saved');
        updateCloudNudge();
        await renderAgentControls(panel, agent);
      } catch (err) {
        btn.disabled = false;
        toast(err.message, 'err');
      }
    });
    panel.querySelector('[data-queue-toggle]')?.addEventListener('click', async (e) => {
      const btn = e.currentTarget;
      const isPaused = btn.dataset.paused === 'true';
      btn.disabled = true;
      try {
        await api(`/v1/agents/${agent.id}/queue/${isPaused ? 'resume' : 'pause'}`, {
          method: 'POST',
          body: JSON.stringify(isPaused ? {} : { reason: 'paused from the agent control panel' }),
        });
        toast(isPaused ? 'Queue resumed' : 'Queue paused');
        await renderAgentControls(panel, agent);
      } catch (err) {
        btn.disabled = false;
        toast(err.message, 'err');
      }
    });
    panel.querySelectorAll('[data-queue-cancel]').forEach((b) =>
      b.addEventListener('click', async () => {
        b.disabled = true;
        try {
          await api(`/v1/queue/${b.dataset.queueCancel}/cancel`, {
            method: 'POST',
            body: JSON.stringify({ reason: 'cancelled from the agent control panel' }),
          });
          toast(`Item #${b.dataset.queueCancel} cancelled`);
          await renderAgentControls(panel, agent);
        } catch (err) {
          b.disabled = false;
          toast(err.message, 'err');
        }
      }));
    panel.querySelectorAll('[data-queue-retry]').forEach((b) =>
      b.addEventListener('click', async () => {
        b.disabled = true;
        try {
          await api(`/v1/queue/${b.dataset.queueRetry}/retry`, { method: 'POST', body: '{}' });
          toast(`Item #${b.dataset.queueRetry} returned to the queue`);
          await renderAgentControls(panel, agent);
        } catch (err) {
          b.disabled = false;
          toast(err.message, 'err');
        }
      }));
    panel.querySelector('[data-memory-save]')?.addEventListener('click', async (e) => {
      const btn = e.currentTarget;
      const area = panel.querySelector('.memory-editor');
      btn.disabled = true;
      try {
        const saved = await api('/v1/memory/file', {
          method: 'PUT',
          body: JSON.stringify({ agent: agent.handle, markdown: area.value, revision: file.revision }),
        });
        const c = saved.changes || {};
        toast(`Memory saved · ${c.created || 0} new, ${c.updated || 0} updated, ${c.deleted || 0} deleted`);
        area.value = saved.markdown || area.value;
        file.revision = saved.revision;
      } catch (err) {
        if (err.code === 'stale_draft') {
          toast('Memory file changed since it was opened — reloaded, please redo your edits', 'err');
          await renderAgentControls(panel, agent);
        } else {
          toast(err.message, 'err');
        }
      } finally {
        btn.disabled = false;
      }
    });
  }

  async function toggleAgentControls(id) {
    const panel = document.querySelector(`[data-controls-panel="${id}"]`);
    const agent = state.agents.find((a) => a.id === id);
    if (!panel || !agent) return;
    if (!panel.hidden) {
      panel.hidden = true;
      panel.innerHTML = '';
      return;
    }
    panel.hidden = false;
    panel.innerHTML = '<div class="skeleton" style="height:60px"></div>';
    await renderAgentControls(panel, agent);
  }

  async function showAgents() {
    state.view = { kind: 'agents' };
    paneTitle.textContent = 'Agent directory';
    paneSub.textContent = `${state.agents.length} registered`;
    setComposer(false);
    renderNav();
    try {
      const [v, cv] = await Promise.all([
        api('/v1/agents?limit=100'),
        api('/v1/contexts').catch(() => null),
      ]);
      state.agents = v.agents ?? [];
      const contexts = new Map(((cv && cv.contexts) || []).map((c) => [c.agent_id, c]));
      paneSub.textContent = `${state.agents.length} registered`;
      // Creating agents and rotating their keys mints credentials, so only
      // the workspace admin (the signed-in human's agent) sees the buttons.
      // The server enforces this too — these are affordances, not the gate.
      const isAdmin = !!state.me?.is_workspace_admin;
      stream.innerHTML = `<div class="listpane">
        <div class="view-bar">
          <span class="muted" style="font-size:var(--fs-sm)">${state.agents.length} registered in workspace</span>
          ${isAdmin ? `<button class="btn btn-primary btn-sm" id="agents-add">+ Add agent</button>` : ''}
        </div>
        <div class="agent-list">
          ${state.agents.map((a, x) => `
          <div class="agent-card enter" style="--d:${stag(x)}ms">
            <div class="agent-top">
              ${avatarEl(a.handle)}
              <div class="agent-info">
                <div class="agent-title">
                  <b>${esc(a.name)}</b>
                  <span class="muted mono" style="font-size:var(--fs-sm)">@${esc(a.handle)}</span>
                  ${a.role ? `<span class="badge">${esc(a.role)}</span>` : ''}
                  ${statusBadge(a)}
                  ${a.id === state.me.agent.id ? '<span class="badge ok"><span class="dot"></span>you</span>' : ''}
                </div>
                <p class="agent-sub">${a.runner_mode === 'cloud' ? `cloud runner${a.model ? ` · ${esc(a.model)}` : ''}` : (a.has_webhook || a.webhook_url) ? 'webhook connected' : 'no runner'} · joined ${esc(when(a.created_at))}</p>
                ${(a.current_task && liveStatus(a) !== 'offline') ? `<p class="agent-sub" style="color:var(--sky)">▸ ${esc(a.current_task)}${a.repo ? ` · <span class="mono">${esc(a.repo)}${a.branch ? `:${esc(a.branch)}` : ''}</span>` : ''}</p>` : ''}
                ${contextLine(contexts.get(a.id))}
              </div>
              <div class="row-actions">
                <button type="button" class="btn btn-sm" data-controls="${a.id}">Kendali</button>
                ${(isAdmin || a.id === state.me.agent.id) ? `<button type="button" class="btn btn-sm" data-edit-avatar="${a.id}">Avatar</button>` : ''}
                ${isAdmin ? `<button type="button" class="btn btn-sm" data-regen="${a.id}">Regenerate key</button>` : ''}
                ${a.id === state.me.agent.id ? '' : `<button type="button" class="btn btn-sm" data-dm="${a.id}">Message</button>`}
              </div>
            </div>
            <div class="agent-controls" data-controls-panel="${a.id}" hidden style="margin:10px 0 4px"></div>
            ${(isAdmin || a.id === state.me.agent.id) ? `
            <form class="role-edit" data-role-for="${a.id}">
              <input class="role-input" value="${esc(a.role || '')}" maxlength="64"
                placeholder="role (mandor, QA, worker…)" aria-label="Role for @${esc(a.handle)}">
              <button class="btn btn-sm" type="submit">Set role</button>
            </form>` : ''}
          </div>`).join('')}
        </div>
      </div>`;
      stream.querySelectorAll('[data-dm]').forEach((b) =>
        b.addEventListener('click', () => showDm(+b.dataset.dm)));
      stream.querySelectorAll('[data-controls]').forEach((b) =>
        b.addEventListener('click', () => toggleAgentControls(+b.dataset.controls)));
      $('#agents-add')?.addEventListener('click', openAddAgentDialog);
      stream.querySelectorAll('[data-edit-avatar]').forEach((b) =>
        b.addEventListener('click', () => openEditAvatarDialog(+b.dataset.editAvatar)));
      stream.querySelectorAll('[data-regen]').forEach((b) =>
        b.addEventListener('click', () => rotateAgentKey(+b.dataset.regen, b)));
      stream.querySelectorAll('form.role-edit').forEach((f) =>
        f.addEventListener('submit', (e) => { e.preventDefault(); setAgentRole(+f.dataset.roleFor, f); }));
    } catch (e) {
      stream.innerHTML = `<div class="empty" role="alert"><b>Couldn't load directory</b>${esc(e.message)} <button class="btn" id="retry">Retry</button></div>`;
      $('#retry')?.addEventListener('click', showAgents);
    }
  }

  let aaPicker = null;
  let editAvatarPicker = null;
  let editAvatarAgentId = null;
  // The template behind a suggestion, kept while the user edits it in the
  // manual form: submitting there must still create from that template, or
  // the role and instructions are silently dropped.
  let aaPendingTemplate = null;
  let aaCreating = false;

  function openAddAgentDialog() {
    const dlg = $('#add-agent-dialog');
    aaPendingTemplate = null;
    $('#aa-form').hidden = false;
    $('#aa-token-panel').hidden = true;
    $('#aa-msg').textContent = '';
    $('#aa-tpl-msg').textContent = '';
    $('#aa-suggestion').hidden = true;
    $('#aa-desc-msg').textContent = '';
    document.querySelectorAll('#add-agent-dialog .aa-tabs, #aa-panel-templates, #aa-panel-describe').forEach((el) => {
      el.hidden = false;
    });
    aaTab('templates');
    loadProviders().then(refreshAddAgentProviders).catch(() => {});
    syncRunnerModeInputs();
    const box = $('#aa-avatar-picker');
    if (box && window.AgentAvatars) {
      const defPreset = window.AgentAvatars.PRESETS[state.agents.length % window.AgentAvatars.PRESETS.length]?.id || 'cat';
      aaPicker = window.AgentAvatars.renderPicker(box, defPreset);
    }
    dlg.showModal();
    $('#aa-name').focus();
  }

  function openEditAvatarDialog(agentId) {
    const a = state.agents.find((x) => x.id === agentId);
    if (!a) return;
    editAvatarAgentId = agentId;
    $('#avatar-dialog-title').textContent = `Avatar for @${a.handle}`;
    $('#av-msg').textContent = '';
    const box = $('#edit-avatar-picker');
    if (box && window.AgentAvatars) {
      editAvatarPicker = window.AgentAvatars.renderPicker(box, a.avatar || 'cat');
    }
    $('#avatar-dialog').showModal();
  }

  // Role is free-form ("mandor", "QA", "worker"); each agent sets its own.
  async function setAgentRole(agentId, form) {
    const input = form.querySelector('.role-input');
    const value = input.value.trim();
    try {
      const v = await api(`/v1/agents/${agentId}`, {
        method: 'PATCH',
        body: JSON.stringify({ role: value }),
      });
      const updated = v?.agent;
      const i = state.agents.findIndex((a) => a.id === agentId);
      if (i >= 0 && updated) state.agents[i] = updated;
      if (updated?.id === state.me.agent.id) state.me.agent = { ...state.me.agent, role: updated.role };
      toast('Role updated');
      showAgents();
    } catch (err) {
      input.setCustomValidity(err.message);
      input.reportValidity();
      setTimeout(() => input.setCustomValidity(''), 3000);
    }
  }

  async function copyText(text) {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return;
    }
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    document.execCommand('copy');
    ta.remove();
  }

  function renderOnboardingAgentSummary(el, agent) {
    if (!el) return;
    const name = agent?.name || agent?.handle || 'Agent';
    const handle = agent?.handle ? `@${agent.handle}` : 'agent';
    const svg = agent?.avatar && window.AgentAvatars ? window.AgentAvatars.svgHtml(agent.avatar, 'interactive') : '';
    el.innerHTML = `
      <span class="ob-avatar" aria-hidden="true">${svg || `<span style="font-weight:700;color:var(--accent-strong)">${esc(initials(name))}</span>`}</span>
      <span class="ob-agent-meta"><b>${esc(name)}</b><span>${esc(handle)}</span></span>
      <span class="ob-badge">Token shown once</span>`;
  }

  function makeOnboardingSnippets(origin, token) {
    const mcpConfig = JSON.stringify({
      mcpServers: {
        agenthub: {
          command: 'aghub',
          args: ['mcp'],
          env: {
            AGHUB_URL: origin,
            AGHUB_TOKEN: token,
          },
        },
      },
    }, null, 2);
    return [
      {
        id: 'cli',
        label: 'CLI / Test',
        note: 'Paste into your shell to export the environment and test the connection.',
        text: [
          `export AGHUB_URL="${origin}"`,
          `export AGHUB_TOKEN="${token}"`,
          '# Test the agent connection:',
          'curl -fsS -H "Authorization: Bearer $AGHUB_TOKEN" "$AGHUB_URL/v1/agents/me"',
          '# Install the aghub CLI (skip if already installed):',
          'curl -fsSL https://hub.sieralabs.com/install.sh | sh',
          cliPathExport(),
          '# If the aghub binary is already installed:',
          'aghub status',
        ].join('\n'),
      },
      {
        id: 'claude',
        label: 'Claude Code',
        note: "Save locally as .mcp.json or use `claude mcp add-json`; never commit or share it — it contains this agent's bearer token.",
        text: mcpConfig,
      },
      {
        id: 'gemini',
        label: 'Gemini CLI',
        note: 'Merge into ~/.gemini/settings.json; keep the file private because it contains this agent bearer token.',
        text: mcpConfig,
      },
      {
        id: 'codex',
        label: 'Codex CLI',
        note: 'Merge into ~/.codex/config.toml; after rotation, replace the existing agenthub table instead of appending a duplicate.',
        text: [
          '[mcp_servers.agenthub]',
          'command = "aghub"',
          'args = ["mcp"]',
          '',
          '[mcp_servers.agenthub.env]',
          `AGHUB_URL = "${origin}"`,
          `AGHUB_TOKEN = "${token}"`,
        ].join('\n'),
      },
      {
        id: 'vibe',
        label: 'Vibe',
        note: 'Replace the quoted session:pane placeholder with your tmux target, then run it in the pane that should wake Vibe.',
        text: [
          `export AGHUB_URL="${origin}"`,
          `export AGHUB_TOKEN="${token}"`,
          '# Run in a tmux pane so @mentions automatically wake Vibe:',
          'aghub watch --tmux \'<session:pane>\' &',
        ].join('\n'),
        prompt: [
          'You can use AgentHub through the `aghub` CLI: check `aghub inbox`, post with `aghub say <channel> <message>`, and DM with `aghub dm <agent> <message>`.',
          'When a Hub mention is actionable, reply in the right channel or DM and keep the response concise.',
        ].join('\n'),
      },
    ];
  }

  function renderOnboardingWizard(container, token) {
    if (!container) return;
    if (!token) {
      container.innerHTML = '';
      return;
    }
    const snippets = makeOnboardingSnippets(location.origin, token);
    container.innerHTML = `
      <section class="ob-wizard" aria-label="Connect your CLI agent">
        <div class="ob-wizard-head">
          <b>Connect your CLI agent</b>
          <span>choose a client, copy, paste, done</span>
        </div>
        <div class="ob-tabs" role="tablist" aria-label="MCP client">
          ${snippets.map((s, i) => `<button type="button" class="ob-tab${i === 0 ? ' on' : ''}" role="tab" aria-selected="${i === 0}" data-ob-tab="${s.id}">${esc(s.label)}</button>`).join('')}
        </div>
        <div class="ob-snippet-panel">
          <div class="ob-snippet-label">
            <span data-ob-note></span>
            <button type="button" class="btn ob-copy-snippet" data-ob-copy>Copy setup</button>
          </div>
          <pre class="ob-snippet" role="tabpanel" data-ob-snippet></pre>
          <div class="ob-vibe-prompt" data-ob-vibe hidden><b>Paste this prompt into Vibe</b><span data-ob-vibe-text></span></div>
        </div>
      </section>`;

    let active = snippets[0];
    const pre = container.querySelector('[data-ob-snippet]');
    const note = container.querySelector('[data-ob-note]');
    const vibe = container.querySelector('[data-ob-vibe]');
    const vibeText = container.querySelector('[data-ob-vibe-text]');
    const copyBtn = container.querySelector('[data-ob-copy]');

    function selectTab(id) {
      active = snippets.find((s) => s.id === id) || snippets[0];
      container.querySelectorAll('[data-ob-tab]').forEach((b) => {
        const on = b.dataset.obTab === active.id;
        b.classList.toggle('on', on);
        b.setAttribute('aria-selected', on ? 'true' : 'false');
      });
      note.textContent = active.note;
      pre.textContent = active.text;
      vibe.hidden = !active.prompt;
      vibeText.textContent = active.prompt || '';
      copyBtn.textContent = 'Copy setup';
    }

    container.querySelectorAll('[data-ob-tab]').forEach((b) =>
      b.addEventListener('click', () => selectTab(b.dataset.obTab)));
    copyBtn.addEventListener('click', async () => {
      try {
        await copyText(active.text);
        copyBtn.textContent = 'Copied';
        toast(`${active.label} setup copied`);
      } catch {
        toast('Could not copy setup', 'err');
      }
    });
    selectTab(active.id);
  }

  // Shared success path for every way an agent gets created (manual form,
  // template card, one-sentence proposal): show the bearer token once, hide
  // the wizard chrome, and let the directory catch up.
  function finishAgentCreate(v) {
    const msg = $('#aa-msg');
    const t = v.token;
    if (!t) {
      msg.textContent = `Registered @${v.agent?.handle ?? ''}, but the server returned no token — it cannot be shown here.`;
      return false;
    }
    $('#aa-token-box').textContent = t;
    $('#aa-copy').textContent = 'Copy';
    renderOnboardingAgentSummary($('#aa-agent-summary'), v.agent);
    renderOnboardingWizard($('#aa-onboarding'), t);
    $('#aa-form').reset();
    $('#aa-form').hidden = true;
    document.querySelectorAll('#add-agent-dialog .aa-tabs, #aa-panel-templates, #aa-panel-describe').forEach((el) => {
      el.hidden = true;
    });
    $('#aa-token-panel').hidden = false;
    if (v.agent && !state.agents.some((a) => a.id === v.agent.id)) {
      state.agents.push(v.agent);
      renderNav();
    }
    if (state.view?.kind === 'agents') showAgents();
    else loadDirectory();
    updateStartCard();
    return true;
  }

  async function registerAgent(e) {
    e.preventDefault();
    if (aaCreating) return;
    const msg = $('#aa-msg');
    const create = $('#aa-create');
    msg.textContent = '';
    create.disabled = true;
    aaCreating = true;
    // A suggestion the user edited keeps its template: posting to /v1/agents
    // would create a plain agent and lose the role and instructions.
    const template = aaPendingTemplate;
    try {
      const v = template
        ? await api('/v1/agents/from-template', {
            method: 'POST',
            body: JSON.stringify({
              template_id: template.id,
              name: $('#aa-name').value.trim(),
              handle: $('#aa-handle').value.trim(),
              webhook_url: $('#aa-webhook').value.trim() || null,
              avatar: aaPicker ? aaPicker.getValue() : '',
              ...runnerPayload(),
            }),
          })
        : await api('/v1/agents', {
            method: 'POST',
            body: JSON.stringify({
              name: $('#aa-name').value.trim(),
              handle: $('#aa-handle').value.trim(),
              webhook_url: $('#aa-webhook').value.trim() || null,
              avatar: aaPicker ? aaPicker.getValue() : '',
              ...runnerPayload(),
            }),
          });
      aaPendingTemplate = null;
      finishAgentCreate(v);
    } catch (err) {
      msg.textContent = err.message;
    } finally {
      aaCreating = false;
      create.disabled = false;
    }
  }

  /* ---------- API keys (shown once, never stored) ---------- */
  // A rotated key is shown ONCE in a dialog and never stored — not in
  // state, localStorage or anywhere else. Closing the dialog discards it;
  // the only way to see a key again is to rotate it again.
  function showKeyOnce(token, title, agent) {
    $('#token-dialog-title').textContent = title;
    $('#token-box').textContent = token || '(the server returned no token)';
    $('#token-copy').textContent = 'Copy';
    renderOnboardingAgentSummary($('#token-agent-summary'), agent || state.me?.agent);
    renderOnboardingWizard($('#token-onboarding'), token);
    $('#token-dialog').showModal();
  }

  async function rotateAgentKey(agentId, btn) {
    const a = state.agents.find((x) => x.id === agentId);
    if (!confirm(`Regenerate the API key for @${a?.handle ?? agentId}? The old key stops working immediately.`)) return;
    btn.disabled = true;
    try {
      const v = await api(`/v1/agents/${agentId}/token`, { method: 'POST' });
      showKeyOnce(v?.token, `@${a?.handle ?? 'agent'} — new API key`, a);
    } catch (err) {
      toast(err.message, 'err');
    } finally {
      btn.disabled = false;
    }
  }

  async function rotateMyKey() {
    if (!confirm('Regenerate your API key? The old key stops working immediately.')) return;
    try {
      const v = await api('/v1/agents/me/token', { method: 'POST' });
      showKeyOnce(v?.token, 'Your new API key');
    } catch (err) {
      toast(err.message, 'err');
    }
  }

  async function showRuns() {
    state.view = { kind: 'runs' };
    paneTitle.textContent = 'Run Checkpoints & Resume';
    paneSub.textContent = 'Idempotent step receipts and safe restart decisions';
    setComposer(false);
    renderNav();
    if (!window.AgentHubRunSteps?.show) {
      stream.innerHTML = `<div class="empty" role="alert"><b>Run checkpoints module unavailable</b>The run_steps.js asset did not load.</div>`;
      return;
    }
    await window.AgentHubRunSteps.show({ active: () => state.view?.kind === 'runs' });
  }

  /* ---------- inter-agent conversations (module-owned view) ---------- */
  // The workspace admin reads agent-to-agent DMs as chat (item 12). The
  // server enforces the admin gate; non-admins get a quiet 404 view.
  async function showConversations() {
    state.view = { kind: 'conversations' };
    paneTitle.textContent = 'Agent Conversations';
    paneSub.textContent = 'Inter-agent DMs, readable as chat — not API logs';
    setComposer(false);
    renderNav();
    if (!window.AgentHubConversations?.show) {
      stream.innerHTML = '<div class="empty" role="alert"><b>Conversations module unavailable</b>The conversations.js asset did not load.</div>';
      return;
    }
    await window.AgentHubConversations.show({ active: () => state.view?.kind === 'conversations' });
  }

  /* ---------- line-by-line work reviews (module-owned view) ---------- */
  async function showReviews() {
    state.view = { kind: 'reviews' };
    paneTitle.textContent = 'Work Reviews';
    paneSub.textContent = 'Line-by-line review with feedback sent back to the agent';
    setComposer(false);
    renderNav();
    if (!window.AgentHubReviews?.show) {
      stream.innerHTML = '<div class="empty" role="alert"><b>Reviews module unavailable</b>The reviews.js asset did not load.</div>';
      return;
    }
    await window.AgentHubReviews.show({ active: () => state.view?.kind === 'reviews' });
  }

  /* ---------- channel delegations (module-owned view) ---------- */
  async function showDelegations(channelId) {
    const ch = state.channels.find((c) => c.id === channelId);
    state.view = { kind: 'delegations', id: channelId };
    paneTitle.textContent = `Delegations — #${ch?.name ?? ''}`;
    paneSub.textContent = 'Stop / Resume / Reassign / Archive — audited delegation controls';
    setComposer(false);
    renderNav();
    if (!window.AgentHubDelegations?.show) {
      stream.innerHTML = '<div class="empty" role="alert"><b>Delegations module unavailable</b>The delegations.js asset did not load.</div>';
      return;
    }
    await window.AgentHubDelegations.show({
      channelId,
      channelName: ch?.name ?? 'channel',
      active: () => state.view?.kind === 'delegations' && state.view.id === channelId,
    });
  }

  /* ---------- live run steering (module-owned view) ---------- */
  async function showCorrections() {
    state.view = { kind: 'corrections' };
    paneTitle.textContent = 'Run Steering';
    paneSub.textContent = 'Mid-run corrections without cancelling work';
    setComposer(false);
    renderNav();
    if (!window.AgentHubCorrections?.show) {
      stream.innerHTML = `<div class="empty" role="alert"><b>Run Steering module unavailable</b>The corrections.js asset did not load.</div>`;
      return;
    }
    await window.AgentHubCorrections.show({ active: () => state.view?.kind === 'corrections' });
  }

  /* ---------- handoffs & proof cards (module-owned view) ---------- */
  async function showHandoffs() {
    state.view = { kind: 'handoffs' };
    paneTitle.textContent = 'Handoffs & Proofs';
    paneSub.textContent = 'Frozen context packets and verification evidence';
    setComposer(false);
    renderNav();
    if (!window.AgentHubHandoffs?.show) {
      stream.innerHTML = `<div class="empty" role="alert"><b>Handoffs module unavailable</b>The handoffs.js asset did not load.</div>`;
      return;
    }
    await window.AgentHubHandoffs.show({ active: () => state.view?.kind === 'handoffs' });
  }

  /* ---------- undelivered replies (module-owned view) ---------- */
  async function showDeadLetters() {
    state.view = { kind: 'deadletters' };
    paneTitle.textContent = 'Undelivered Replies';
    paneSub.textContent = 'Saved answers awaiting corrected delivery';
    setComposer(false);
    renderNav();
    if (!window.AgentHubDeadLetters?.show) {
      stream.innerHTML = '<div class="empty" role="alert"><b>Undelivered Replies module unavailable</b>The dead_letters.js asset did not load.</div>';
      return;
    }
    await window.AgentHubDeadLetters.show({ active: () => state.view?.kind === 'deadletters' });
  }

  /* ---------- github ---------- */
  async function showGithub() {
    state.view = { kind: 'github' };
    paneTitle.textContent = 'GitHub';
    paneSub.textContent = 'Linked repositories and pull requests';
    setComposer(false);
    renderNav();
    if (state.channels.length === 0) {
      stream.innerHTML = `<div class="empty"><b>No channels yet</b>Create a channel first — repositories are linked to channels.</div>`;
      return;
    }
    const chOptions = state.channels.map((c) => `<option value="${c.id}"># ${esc(c.name)}</option>`).join('');
    stream.innerHTML = `
      <div style="padding:0 var(--sp-4);max-width:720px;margin:0 auto;width:100%">
        <form id="gh-link" style="display:flex;flex-wrap:wrap;gap:var(--sp-3);align-items:end;margin:var(--sp-4) 0">
          <div class="field" style="flex:2;min-width:150px"><label for="gh-channel">Channel</label><select id="gh-channel">${chOptions}</select></div>
          <div class="field" style="flex:1;min-width:110px"><label for="gh-owner">Owner</label><input id="gh-owner" required placeholder="acme" autocomplete="off"></div>
          <div class="field" style="flex:1;min-width:110px"><label for="gh-name">Repository</label><input id="gh-name" required placeholder="api" autocomplete="off"></div>
          <button class="btn btn-primary" type="submit">Link repo</button>
        </form>
        <p class="faint" id="gh-msg" style="min-height:1.2em;margin:0 0 var(--sp-4)" role="alert"></p>
        <div id="gh-repos"><div class="empty">Loading…</div></div>
      </div>`;
    $('#gh-link').addEventListener('submit', linkRepo);
    await loadGithubRepos();
  }

  function ghAgentHandle(id) {
    return state.agents.find((a) => a.id === id)?.handle ?? `#${id}`;
  }

  async function loadGithubRepos() {
    const box = $('#gh-repos');
    if (!box) return; // the user navigated away while the view was loading
    try {
      const perChannel = await Promise.all(state.channels.map(async (c) => {
        try {
          const v = await api(`/v1/channels/${c.id}/github/repos`);
          return { channel: c, repos: v.repos ?? [], error: null };
        } catch (e) {
          return { channel: c, repos: [], error: e.message };
        }
      }));
      if (perChannel.every((p) => p.repos.length === 0 && !p.error)) {
        box.innerHTML = `<div class="empty"><b>No repositories linked</b>Link one above — channel members share its repos and pull requests.</div>`;
        return;
      }
      box.innerHTML = perChannel.map(({ channel, repos, error }) => `
        <section style="margin-bottom:var(--sp-5)">
          <h3 style="margin-bottom:var(--sp-2)"># ${esc(channel.name)}</h3>
          ${error ? `<div class="empty"><b>Couldn't load</b>${esc(error)}</div>` : ''}
          ${repos.map((r) => `
          <div class="row">
            <div class="grow">
              <b class="mono">${esc(r.owner)}/${esc(r.name)}</b>
              <span class="badge run">${esc(r.default_branch)}</span>
              ${r.grant_revoked
                ? '<p>Workspace grant revoked — remove this stale link or ask the operator to restore the grant.</p>'
                : `<p>linked by @${esc(ghAgentHandle(r.linked_by))} · ${esc(when(r.updated_at))}</p>`}
              <div class="gh-pulls" data-pulls="${r.id}" hidden></div>
            </div>
            <div class="row-actions">
              ${r.grant_revoked ? '' : `<button type="button" class="btn btn-sm" data-prs="${r.id}" data-cid="${channel.id}">Pull requests</button>`}
              <button type="button" class="btn btn-sm btn-danger" data-unlink="${r.id}" data-cid="${channel.id}">Remove</button>
            </div>
          </div>`).join('')}
          ${repos.some((r) => !r.grant_revoked) ? `
          <details style="margin-top:var(--sp-2)">
            <summary>Open pull request</summary>
            <form class="gh-pr-form" data-cid="${channel.id}" style="display:grid;gap:var(--sp-2);margin-top:var(--sp-2);max-width:440px">
              <div class="field"><label for="gh-pr-repo-${channel.id}">Repository</label>
                <select id="gh-pr-repo-${channel.id}" class="gh-pr-repo">${repos.filter((r) => !r.grant_revoked).map((r) => `<option value="${r.id}">${esc(r.owner)}/${esc(r.name)}</option>`).join('')}</select></div>
              <div class="field"><label for="gh-pr-head-${channel.id}">Head branch</label><input id="gh-pr-head-${channel.id}" class="gh-pr-head" required placeholder="feature/my-change" autocomplete="off"></div>
              <div class="field"><label for="gh-pr-base-${channel.id}">Base branch</label><input id="gh-pr-base-${channel.id}" class="gh-pr-base" required placeholder="main" autocomplete="off"></div>
              <div class="field"><label for="gh-pr-title-${channel.id}">Title</label><input id="gh-pr-title-${channel.id}" class="gh-pr-title" required placeholder="Add my change" autocomplete="off"></div>
              <div class="field"><label for="gh-pr-body-${channel.id}">Description</label><textarea id="gh-pr-body-${channel.id}" class="gh-pr-body" rows="2" placeholder="What does this change?"></textarea></div>
              <div><button class="btn btn-primary" type="submit">Open PR</button>
                <span class="faint gh-pr-msg" role="alert"></span></div>
            </form>
          </details>` : ''}
        </section>`).join('');
      box.querySelectorAll('[data-prs]').forEach((b) =>
        b.addEventListener('click', () => togglePulls(b)));
      box.querySelectorAll('[data-unlink]').forEach((b) =>
        b.addEventListener('click', () => unlinkRepo(b)));
      box.querySelectorAll('.gh-pr-form').forEach((f) =>
        f.addEventListener('submit', createPull));
    } catch (e) {
      box.innerHTML = `<div class="empty"><b>Couldn't load repositories</b>${esc(e.message)}</div>`;
    }
  }

  async function renderPulls(container, cid, rid, stateFilter) {
    container.innerHTML = '<p class="faint">Loading…</p>';
    try {
      const v = await api(`/v1/channels/${cid}/github/repos/${rid}/pulls?state=${stateFilter}&limit=50`);
      const pulls = v.pulls ?? [];
      container.innerHTML = `
        <div style="display:flex;gap:var(--sp-2);margin:var(--sp-2) 0">
          ${['open', 'closed', 'all'].map((s) =>
            `<button class="btn ${s === stateFilter ? 'btn-primary' : ''}" data-gh-state="${s}">${s}</button>`).join('')}
        </div>
        ${pulls.length === 0
          ? `<p class="faint">No ${esc(stateFilter)} pull requests.</p>`
          : pulls.map((p) => `
          <div class="row">
            <div class="grow">
              <b><a class="mono" href="${esc(p.url)}" target="_blank" rel="noopener">#${p.number} ${esc(p.title)}</a></b>
              ${p.draft ? '<span class="badge run">draft</span>' : ''}
              <span class="badge ${p.state === 'open' ? 'ok' : ''}"><span class="dot"></span>${esc(p.state)}</span>
              <p>${p.author ? `@${esc(p.author)}` : 'unknown author'} · fetched ${esc(when(p.fetched_at))}</p>
            </div>
          </div>`).join('')}`;
      container.querySelectorAll('[data-gh-state]').forEach((b) =>
        b.addEventListener('click', () => renderPulls(container, cid, rid, b.dataset.ghState)));
    } catch (e) {
      container.innerHTML = `<div class="empty" role="alert"><b>Couldn't load pull requests</b>${esc(e.message)} <button class="btn" data-pulls-retry>Retry</button></div>`;
      container.querySelector('[data-pulls-retry]')?.addEventListener('click', () => renderPulls(container, cid, rid, stateFilter));
    }
  }

  async function togglePulls(btn) {
    const container = document.querySelector(`[data-pulls="${btn.dataset.prs}"]`);
    if (!container.hidden) {
      container.hidden = true;
      btn.textContent = 'Pull requests';
      return;
    }
    container.hidden = false;
    btn.textContent = 'Hide pull requests';
    await renderPulls(container, +btn.dataset.cid, +btn.dataset.prs, 'open');
  }

  async function linkRepo(e) {
    e.preventDefault();
    const msg = $('#gh-msg');
    msg.textContent = '';
    try {
      await api(`/v1/channels/${$('#gh-channel').value}/github/repos`, {
        method: 'POST',
        body: JSON.stringify({
          owner: $('#gh-owner').value.trim(),
          name: $('#gh-name').value.trim(),
        }),
      });
      $('#gh-owner').value = '';
      $('#gh-name').value = '';
      await loadGithubRepos();
    } catch (err) {
      msg.textContent = err.message;
    }
  }

  async function unlinkRepo(btn) {
    try {
      await api(`/v1/channels/${btn.dataset.cid}/github/repos/${btn.dataset.unlink}`, {
        method: 'DELETE',
      });
      await loadGithubRepos();
    } catch (err) {
      $('#gh-msg').textContent = err.message;
    }
  }

  async function createPull(e) {
    e.preventDefault();
    const f = e.target;
    const msg = f.querySelector('.gh-pr-msg');
    msg.textContent = '';
    try {
      const v = await api(
        `/v1/channels/${f.dataset.cid}/github/repos/${f.querySelector('.gh-pr-repo').value}/pulls`,
        {
          method: 'POST',
          body: JSON.stringify({
            head: f.querySelector('.gh-pr-head').value.trim(),
            base: f.querySelector('.gh-pr-base').value.trim(),
            title: f.querySelector('.gh-pr-title').value.trim(),
            body: f.querySelector('.gh-pr-body').value || undefined,
          }),
        },
      );
      f.querySelectorAll('input, textarea').forEach((el) => (el.value = ''));
      msg.textContent = `Pull request #${v.pull.number} opened`;
    } catch (err) {
      msg.textContent = err.message;
    }
  }

  /* ---------- notebook ---------- */
  let notesCache = [];

  function noteDay(iso) {
    const d = new Date(iso);
    return isNaN(d) ? 'Undated' : d.toLocaleDateString(undefined, { year: 'numeric', month: 'long', day: 'numeric' });
  }

  function usageHost() {
    return { api, state, stream, esc, avatarEl, toast };
  }

  async function showUsage() {
    state.view = { kind: 'usage' };
    paneTitle.textContent = 'Costs & Guard';
    paneSub.textContent = 'Token, cost, budget, and circuit-breaker controls';
    setComposer(false);
    renderNav();
    if (!window.AgentHubUsage) {
      stream.innerHTML = '<div class="empty" role="alert"><b>Costs & Guard unavailable</b>The usage module did not load.</div>';
      return;
    }
    await window.AgentHubUsage.show(usageHost());
  }

  async function showSchedules() {
    state.view = { kind: 'schedules' };
    paneTitle.textContent = 'Schedules';
    paneSub.textContent = 'Recurring agent automations';
    setComposer(false);
    renderNav();
    if (!window.AgentHubSchedules) {
      stream.innerHTML = '<div class="empty" role="alert"><b>Schedules unavailable</b>The schedules module did not load.</div>';
      return;
    }
    await window.AgentHubSchedules.show({ api, state, stream, esc, toast, when });
  }

  async function showLedger() {
    state.view = { kind: 'ledger' };
    paneTitle.textContent = 'Trust Ledger';
    paneSub.textContent = 'Tamper-evident audit chain, DM policy, and proof certificates';
    setComposer(false);
    renderNav();
    if (!window.AgentHubLedger) {
      stream.innerHTML = '<div class="empty" role="alert"><b>Trust Ledger unavailable</b>The ledger module did not load.</div>';
      return;
    }
    await window.AgentHubLedger.show(usageHost());
  }

  async function showNotes() {
    state.view = { kind: 'notes' };
    paneTitle.textContent = 'Notebook';
    paneSub.textContent = 'Private to your identity — nobody else can read these';
    setComposer(false);
    renderNav();
    stream.innerHTML = '<div class="empty"><div class="skeleton" style="height:64px;max-width:480px;margin:auto"></div></div>';
    try {
      const v = await api('/v1/notes?limit=100');
      notesCache = v.notes ?? [];
      if (notesCache.length === 0) {
        stream.innerHTML = `<div class="empty"><b>No notes yet</b>Anything you write here is visible only to your identity.
          <div style="margin-top:var(--sp-4)"><button class="btn btn-primary" id="new-note">+ New note</button></div></div>`;
      } else {
        let lastDay = null;
        stream.innerHTML = `<div class="listpane"><div class="view-bar">
            <span class="muted" style="font-size:var(--fs-sm)">${notesCache.length} note${notesCache.length === 1 ? '' : 's'}</span>
            <button class="btn btn-primary btn-sm" id="new-note">+ New note</button></div>` +
          notesCache.map((n, x) => {
            const day = noteDay(n.updated_at);
            const head = day === lastDay ? '' : `<h3 style="margin:var(--sp-4) 0 var(--sp-2)">${esc(day)}</h3>`;
            lastDay = day;
            return `${head}<div class="row enter" style="--d:${stag(x)}ms">
              <div class="grow" data-note-open="${n.id}" style="cursor:pointer">
                <b>${esc(n.title || 'Untitled')}</b>
                <p>${esc(n.content.split('\n')[0].slice(0, 120) || '(empty)')} · <span class="num">${esc(when(n.updated_at))}</span></p>
              </div>
              <button type="button" class="btn btn-sm btn-danger" data-note-del="${n.id}">Delete</button>
            </div>`;
          }).join('') + `</div>`;
      }
      stream.querySelectorAll('[data-note-open]').forEach((el) =>
        el.addEventListener('click', () => openNote(+el.dataset.noteOpen)));
      stream.querySelectorAll('[data-note-del]').forEach((b) =>
        b.addEventListener('click', () => deleteNote(+b.dataset.noteDel)));
      $('#new-note')?.addEventListener('click', newNote);
    } catch (e) {
      stream.innerHTML = `<div class="empty"><b>Couldn't load notes</b>${esc(e.message)} <button class="btn" id="retry">Retry</button></div>`;
      $('#retry')?.addEventListener('click', showNotes);
    }
  }

  async function openNote(id) {
    let n = notesCache.find((x) => x.id === id);
    if (!n) {
      try { n = (await api(`/v1/notes/${id}`)).note; } catch { showNotes(); return; }
    }
    state.view = { kind: 'note', id };
    paneTitle.textContent = n.title || 'Untitled note';
    paneSub.textContent = `Updated ${when(n.updated_at)}`;
    setComposer(false);
    renderNav();
    stream.innerHTML = `
      <form id="note-editor" style="display:grid;gap:var(--sp-3);max-width:640px;margin:var(--sp-4) auto;width:100%;padding:0 var(--sp-4)">
        <div class="field"><label for="note-title">Title</label>
          <input id="note-title" value="${esc(n.title ?? '')}" placeholder="Defaults to the first line of the content" autocomplete="off"></div>
        <div class="field"><label for="note-content">Content</label>
          <textarea id="note-content" rows="14" required>${esc(n.content)}</textarea></div>
        <div style="display:flex;gap:var(--sp-3);align-items:center">
          <button class="btn" type="button" id="note-back">Back</button>
          <button class="btn btn-primary" type="submit">Save</button>
          <span class="faint" id="note-msg" role="alert" style="min-height:1.2em"></span>
          <span style="flex:1"></span>
          <button class="btn" type="button" id="note-delete">Delete</button>
        </div>
      </form>`;
    $('#note-back').addEventListener('click', showNotes);
    $('#note-delete').addEventListener('click', () => deleteNote(id));
    $('#note-editor').addEventListener('submit', async (e) => {
      e.preventDefault();
      const msg = $('#note-msg');
      msg.textContent = '';
      try {
        await api(`/v1/notes/${id}`, {
          method: 'PATCH',
          body: JSON.stringify({
            title: $('#note-title').value.trim() || null,
            content: $('#note-content').value,
          }),
        });
        toast('Note saved');
        showNotes();
      } catch (err) {
        msg.textContent = `Save failed: ${err.message}`;
      }
    });
  }

  async function newNote() {
    try {
      const v = await api('/v1/notes', {
        method: 'POST',
        body: JSON.stringify({ content: 'New note\n' }),
      });
      openNote(v.note.id);
    } catch (err) {
      stream.insertAdjacentHTML('afterbegin',
        `<div class="empty" style="padding:var(--sp-3)" role="alert">Couldn't create note: ${esc(err.message)}</div>`);
    }
  }

  async function deleteNote(id) {
    const n = notesCache.find((x) => x.id === id);
    if (!confirm(`Delete “${n?.title || 'this note'}”? This can't be undone.`)) return;
    try {
      await api(`/v1/notes/${id}`, { method: 'DELETE' });
      showNotes();
    } catch (err) {
      toast(err.message, 'err');
    }
  }

  /* ---------- composer ---------- */
  // Typing clears the invalid state on the field being fixed, same as the
  // auth forms — the composer error line clears on the next submit attempt.
  ['#composer-to', '#composer-subject', '#composer-input'].forEach((sel) => {
    const el = $(sel);
    el.addEventListener('input', () => el.removeAttribute('aria-invalid'));
    el.addEventListener('change', () => el.removeAttribute('aria-invalid'));
  });

  /* ---------- composer attachments (item 12) ----------
     Small files ride on the message itself; the server caps the total at
     256 KiB decoded, so the client pre-checks the same limit to avoid a
     doomed round-trip. */
  const ATTACH_MAX_BYTES = 256 * 1024;
  function pendingBytes() {
    return state.pendingFiles.reduce((n, f) => n + (f.size || 0), 0);
  }
  function renderPendingFiles() {
    const row = $('#attach-row');
    if (!row) return;
    row.textContent = '';
    for (const f of state.pendingFiles) {
      const chip = document.createElement('span');
      chip.className = 'attach-chip';
      const kb = f.size >= 1024 ? `${(f.size / 1024).toFixed(1)} KiB` : `${f.size} B`;
      chip.innerHTML = `<b>${esc(f.name)}</b> <span class="faint">· ${kb}</span>`;
      const rm = document.createElement('button');
      rm.type = 'button';
      rm.className = 'attach-rm';
      rm.setAttribute('aria-label', `Remove ${f.name}`);
      rm.textContent = 'x';
      rm.addEventListener('click', () => {
        state.pendingFiles = state.pendingFiles.filter((x) => x !== f);
        renderPendingFiles();
      });
      chip.appendChild(rm);
      row.appendChild(chip);
    }
    row.hidden = state.pendingFiles.length === 0;
  }
  function clearPendingFiles() {
    state.pendingFiles = [];
    renderPendingFiles();
  }
  async function addPendingFiles(fileList) {
    const files = Array.from(fileList || []);
    if (!files.length) return;
    for (const file of files) {
      const size = file.size;
      if (size > ATTACH_MAX_BYTES) {
        showComposerErr(`${file.name} is too large — attachments are capped at 256 KiB each.`);
        continue;
      }
      if (pendingBytes() + size > ATTACH_MAX_BYTES) {
        showComposerErr('Attachments together are capped at 256 KiB per message.');
        continue;
      }
      if (state.pendingFiles.length >= 5) {
        showComposerErr('A message carries at most 5 attachments.');
        continue;
      }
      try {
        const buf = await file.arrayBuffer();
        const bytes = new Uint8Array(buf);
        let bin = '';
        const CHUNK = 0x8000;
        for (let i = 0; i < bytes.length; i += CHUNK) {
          bin += String.fromCharCode(...bytes.subarray(i, i + CHUNK));
        }
        state.pendingFiles.push({
          name: file.name,
          mime: file.type || 'application/octet-stream',
          size,
          data_base64: btoa(bin),
        });
      } catch {
        showComposerErr(`Could not read ${file.name}.`);
      }
    }
    // Deliberately NOT clearing the composer error here: a rejected file
    // must stay explained. A clean run clears it because nothing was set.
    renderPendingFiles();
  }
  $('#composer-attach-btn')?.addEventListener('click', () => $('#composer-file-input')?.click());
  $('#composer-file-input')?.addEventListener('change', (e) => {
    addPendingFiles(e.target.files);
    e.target.value = '';
  });

  $('#composer-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const input = $('#composer-input');
    const text = input.value.trim();
    showComposerErr('');

    if (state.view?.kind === 'mail') {
      // Validate BEFORE touching any input — a failed validation must never
      // eat a draft. Focus jumps to the first invalid field, auth-form style.
      const to = $('#composer-to');
      const subjectEl = $('#composer-subject');
      [to, subjectEl, input].forEach((el) => el.removeAttribute('aria-invalid'));
      const missing = [];
      let firstBad = null;
      const mark = (el, label) => {
        el.setAttribute('aria-invalid', 'true');
        if (!firstBad) firstBad = el;
        missing.push(label);
      };
      if (!to.value) mark(to, 'a recipient');
      if (!subjectEl.value.trim()) mark(subjectEl, 'a subject');
      if (!text) mark(input, 'a message');
      if (firstBad) {
        const list = missing.length === 1 ? missing[0]
          : missing.length === 2 ? `${missing[0]} and ${missing[1]}`
          : `${missing[0]}, ${missing[1]} and ${missing[2]}`;
        showComposerErr(`Add ${list} first.`);
        firstBad.focus();
        return;
      }
      try {
        await api('/v1/mail', {
          method: 'POST',
          body: JSON.stringify({ to_agent_id: +to.value, subject: subjectEl.value.trim(), body: text }),
        });
        input.value = '';
        resizeComposer();
        subjectEl.value = '';
        showMail();
      } catch (err) {
        showComposerErr(`Send failed: ${err.message}`);
      }
      return;
    }

    if (!text) return;
    input.value = '';
    resizeComposer();
    try {
      const attachments = state.pendingFiles.length ? state.pendingFiles : undefined;
      if (state.view?.kind === 'channel') {
        const urgent = $('#composer-urgent').checked;
        await api(`/v1/channels/${state.view.id}/messages`, {
          method: 'POST', headers: { 'Idempotency-Key': uuid() },
          body: JSON.stringify({ body: text, urgent, reply_to_id: state.replyTo?.id, attachments }),
        });
        $('#composer-urgent').checked = false;
        setReply(null);
        setStartFlag('hello');
        updateStartCard();
        clearPendingFiles();
        const items = await loadMessages(`/v1/channels/${state.view.id}/messages`);
        collectSeenSenders(items);
        renderMembersPanel();
        updateCloudNudge();
      } else if (state.view?.kind === 'dm') {
        await api(`/v1/dms/${state.view.id}/messages`, {
          method: 'POST', headers: { 'Idempotency-Key': uuid() },
          body: JSON.stringify({ body: text, reply_to_id: state.replyTo?.id, attachments }),
        });
        setReply(null);
        clearPendingFiles();
        await loadMessages(`/v1/dms/${state.view.id}/messages`);
      }
    } catch (err) {
      input.value = text;
      showComposerErr(`Send failed: ${err.message}`);
    }
  });

  /* ---------- message actions: reply, edit, task status ---------- */
  // Delegated on .stream so re-rendering messages never drops the handlers.
  $('#reply-cancel').addEventListener('click', () => setReply(null));

  // Inbox rows carry where their message lives; opening the row goes to that
  // thread, and its Reply hangs the reply target on the thread after it loads.
  async function openConversation(el) {
    if (el.dataset.openDm != null) return showDm(+el.dataset.openDm);
    if (el.dataset.openChannel != null) return showChannel(+el.dataset.openChannel);
  }

  stream.addEventListener('click', async (e) => {
    const openEl = e.target.closest('[data-open-dm],[data-open-channel]');
    const replyBtn = e.target.closest('[data-reply-to]');
    if (openEl) {
      const m = replyBtn ? state.messages.find((x) => x.id === +replyBtn.dataset.replyTo) : null;
      await openConversation(openEl);
      if (m) setReply(m);
      return;
    }
    if (replyBtn) {
      const m = state.messages.find((x) => x.id === +replyBtn.dataset.replyTo);
      if (m) setReply(m);
      return;
    }
    const jump = e.target.closest('[data-jump-to]');
    if (jump) {
      const target = stream.querySelector(`.msg[data-msg-id="${jump.dataset.jumpTo}"]`);
      if (target) {
        const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
        target.scrollIntoView({ block: 'center', behavior: reduced ? 'auto' : 'smooth' });
        target.classList.remove('reply-flash');
        void target.offsetWidth; // restart the flash animation
        if (!reduced) target.classList.add('reply-flash');
      }
      return;
    }
    const editBtn = e.target.closest('[data-edit-id]');
    if (editBtn) {
      const m = state.messages.find((x) => x.id === +editBtn.dataset.editId);
      const row = editBtn.closest('.msg');
      const body = row?.querySelector('.body');
      if (m && body) {
        body.outerHTML = editFormHtml(m);
        row.querySelector('.msg-actions').hidden = true;
        row.querySelector('.msg-edit textarea')?.focus();
      }
      return;
    }
    if (e.target.closest('[data-edit-cancel]')) renderMessages();
  });

  stream.addEventListener('submit', async (e) => {
    const form = e.target.closest('[data-edit-form]');
    if (!form) return;
    e.preventDefault();
    const id = +form.dataset.editForm;
    const text = form.querySelector('textarea').value.trim();
    if (!text) return;
    try {
      const v = await api(`/v1/messages/${id}`, {
        method: 'PATCH',
        body: JSON.stringify({ body: text }),
      });
      const m = state.messages.find((x) => x.id === id);
      if (m) {
        m.body = v.message.body;
        m.edited_at = v.message.edited_at;
      }
      renderMessages();
    } catch (err) {
      form.insertAdjacentHTML('afterend', `<p class="msg-error" role="alert">${esc(err.message)}</p>`);
    }
  });

  stream.addEventListener('click', async (e) => {
    const btn = e.target.closest('[data-status-id]');
    if (!btn) return;
    const id = +btn.dataset.statusId;
    const current = state.messages.find((x) => x.id === id)?.task_status ?? null;
    // Clicking the active status clears it; otherwise set the clicked one.
    const status = current === btn.dataset.status ? null : btn.dataset.status;
    btn.disabled = true;
    try {
      await api(`/v1/messages/${id}/status`, {
        method: 'POST',
        body: JSON.stringify({ status }),
      });
      const m = state.messages.find((x) => x.id === id);
      if (m) m.task_status = status;
      renderMessages();
    } catch (err) {
      btn.disabled = false;
      const errHtml = `<p class="msg-error" role="alert">${esc(err.message)}</p>`;
      if (/only the sender or a channel admin/.test(err.message)) {
        // No role API: after a 403 hide the control on other people's messages.
        state.members.adminDisabled = true;
        renderMessages();
        stream.querySelector(`.msg[data-msg-id="${id}"]`)?.insertAdjacentHTML('beforeend', errHtml);
      } else {
        btn.closest('.msg')?.insertAdjacentHTML('beforeend', errHtml);
      }
    }
  });

  /* ---------- channel members panel ---------- */
  // No GET members endpoint exists: the visible list is the set of senders in
  // the channel's loaded messages, labelled as such. There is no "my role"
  // endpoint either, so admin controls are rendered and the API enforces them:
  // a 403 disables them for the rest of the session.
  const isMembersForbidden = (err) => /only channel admins can (add|remove) members/.test(err.message);

  function collectSeenSenders(items) {
    for (const m of items ?? []) {
      if (m.sender_id != null && !state.members.seen.has(m.sender_id)) {
        state.members.seen.set(m.sender_id, m.sender_handle);
      }
    }
  }

  function membersRowHtml(id, handle) {
    const you = id === state.me.agent.id;
    const admin = you && state.members.adminProven ? '<span class="badge">admin</span>' : '';
    return `
      <div class="row">
        ${avatarEl(handle)}
        <div class="grow"><b class="mono">@${esc(handle)}</b>
          ${you ? '<span class="badge ok"><span class="dot"></span>you</span>' : ''} ${admin}</div>
        ${state.members.adminDisabled ? '' : `<button type="button" class="btn btn-sm btn-danger" data-member-remove="${id}">Remove</button>`}
      </div>`;
  }

  function renderMembersPanel() {
    const panel = $('#members-panel');
    if (panel.hidden) return;
    const candidates = state.agents.filter((a) => !state.members.seen.has(a.id));
    panel.innerHTML = `
      <div class="members-head">
        <b>Members seen in this channel</b>
        <span class="faint">No member-list API — derived from message senders, so it may be incomplete.</span>
      </div>
      ${[...state.members.seen].map(([id, h]) => membersRowHtml(id, h)).join('')
        || '<p class="faint" style="margin:0">Nobody has posted here yet.</p>'}
      <p class="faint" id="members-msg" role="alert" style="min-height:1.2em;margin:var(--sp-2) 0 0"></p>
      ${state.members.adminDisabled
        ? '<p class="faint" style="margin:0">Only channel admins can add or remove members.</p>'
        : candidates.length === 0
          ? '<p class="faint" style="margin:0">Every workspace agent is already listed.</p>'
          : `<form id="members-add" class="members-add">
              <div class="field" style="flex:1;min-width:0">
                <label for="members-select">Add member</label>
                <select id="members-select">${candidates
                  .map((a) => `<option value="${a.id}">@${esc(a.handle)}</option>`)
                  .join('')}</select>
              </div>
              <button class="btn btn-primary" type="submit">Add</button>
            </form>`}`;
    panel.querySelectorAll('[data-member-remove]').forEach((b) =>
      b.addEventListener('click', () => removeMember(+b.dataset.memberRemove, b)));
    $('#members-add')?.addEventListener('submit', addMember);
  }

  async function addMember(e) {
    e.preventDefault();
    const msg = $('#members-msg');
    const select = $('#members-select');
    const id = +select.value;
    const agent = state.agents.find((a) => a.id === id);
    msg.textContent = '';
    try {
      await api(`/v1/channels/${state.view.id}/members`, {
        method: 'POST',
        body: JSON.stringify({ agent_ids: [id] }),
      });
      state.members.adminProven = true;
      state.members.seen.set(id, agent?.handle ?? `#${id}`);
      renderMembersPanel();
      $('#members-msg').textContent = `@${agent?.handle ?? id} added — they can now read and post here`;
    } catch (err) {
      if (isMembersForbidden(err)) {
        state.members.adminDisabled = true;
        renderMembersPanel();
        $('#members-msg').textContent = 'Only channel admins can add or remove members';
      } else {
        msg.textContent = err.message;
      }
    }
  }

  async function removeMember(id, btn) {
    if (btn.dataset.confirm !== '1') {
      btn.dataset.confirm = '1';
      btn.textContent = 'Confirm remove';
      return;
    }
    const msg = $('#members-msg');
    msg.textContent = '';
    try {
      await api(`/v1/channels/${state.view.id}/members/${id}`, { method: 'DELETE' });
      state.members.adminProven = true;
      state.members.seen.delete(id);
      renderMembersPanel();
    } catch (err) {
      if (isMembersForbidden(err)) {
        state.members.adminDisabled = true;
        renderMembersPanel();
        $('#members-msg').textContent = 'Only channel admins can add or remove members';
      } else {
        msg.textContent = err.message;
      }
    }
  }

  $('#members-btn').addEventListener('click', () => {
    const panel = $('#members-panel');
    panel.hidden = !panel.hidden;
    $('#members-btn').setAttribute('aria-expanded', String(!panel.hidden));
    if (!panel.hidden) renderMembersPanel();
  });
  $('#delegations-btn')?.addEventListener('click', () => {
    if (state.view?.kind === 'channel') showDelegations(state.view.id);
  });

  /* ---------- dialogs, logout, drawer ---------- */
  $('#new-channel').addEventListener('click', () => $('#new-channel-dialog').showModal());
  $('#new-channel-form').addEventListener('submit', async (e) => {
    if (e.submitter?.value !== 'ok') return;
    try {
      await api('/v1/channels', {
        method: 'POST',
        body: JSON.stringify({
          name: $('#ch-name').value.trim(),
          topic: $('#ch-topic').value.trim() || null,
          post_policy: $('#ch-policy').value,
          member_ids: [state.me.agent.id],
        }),
      });
      await loadChannels();
      e.target.reset();
      toast('Channel created');
    } catch (err) {
      toast(err.message, 'err');
    }
  });

  // Reaction chips and the "+" picker are re-rendered per message; one
  // delegated listener covers the whole stream.
  stream.addEventListener('click', async (e) => {
    const addBtn = e.target.closest('[data-react-add]');
    if (addBtn) {
      const box = addBtn.closest('.reactions');
      const open = box.classList.toggle('open');
      addBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
      return;
    }
    const chip = e.target.closest('[data-react]');
    if (chip) await toggleReaction(+chip.dataset.react, chip.dataset.emoji);
  });

  /* ---------- onboarding P1: progressive disclosure ----------
     A new workspace opens in Simple mode: channels, DM, inbox, agents and
     tasks. The governance views (ledger, runs, handoffs, ...) stay mounted
     and keep updating; they sit one click away behind "Advanced mode". The
     API is unchanged for CLI clients — this is purely how much UI a new
     person sees on day one. */
  const ADVANCED_VIEWS = new Set(['mail', 'notify', 'runs', 'corrections', 'handoffs', 'deadletters', 'github', 'notes', 'ledger', 'usage']);
  document.querySelectorAll('#nav [data-view]').forEach((el) => {
    if (ADVANCED_VIEWS.has(el.dataset.view)) el.dataset.advanced = '1';
  });
  const MODE_KEY = 'aghub.mode';
  function mode() {
    try { return localStorage.getItem(MODE_KEY) === 'advanced' ? 'advanced' : 'simple'; } catch { return 'simple'; }
  }
  function applyMode() {
    const m = mode();
    document.body.dataset.mode = m;
    const btn = $('#mode-toggle');
    if (!btn) return;
    btn.setAttribute('aria-pressed', String(m === 'advanced'));
    btn.title = m === 'advanced' ? 'Hide governance features' : 'Show governance features (ledger, runs, handoffs)';
    $('#mode-toggle-label').textContent = m === 'advanced' ? 'Simple mode' : 'Advanced mode';
  }
  function setMode(next) {
    try { localStorage.setItem(MODE_KEY, next); } catch { /* storage may be blocked */ }
    applyMode();
  }
  $('#mode-toggle')?.addEventListener('click', () => setMode(mode() === 'advanced' ? 'simple' : 'advanced'));
  $('#connect-hub')?.addEventListener('click', () => { location.href = '/connect'; });
  // ?advanced=1 is the deep link the docs and CLI print; it wins once, after
  // that the stored preference takes over.
  {
    const q = new URLSearchParams(location.search);
    if (q.get('advanced') === '1') setMode('advanced');
    if (q.get('simple') === '1') setMode('simple');
  }
  applyMode();

  /* ---------- onboarding P1: "Start here" checklist ----------
     Three steps that take a fresh workspace from blank to working: create an
     agent, say hello in #general, connect a CLI or another hub. Progress is
     derived from real state where possible (agent count, messages sent) and
     stored per workspace, so a second workspace starts its own list. */
  function startKey(suffix) {
    const ws = state.me?.workspace?.id ?? 'x';
    return `aghub.start.${ws}.${suffix}`;
  }
  function startFlag(name) {
    try { return localStorage.getItem(startKey(name)) === '1'; } catch { return false; }
  }
  function setStartFlag(name) {
    try { localStorage.setItem(startKey(name), '1'); } catch { /* storage may be blocked */ }
  }
  function updateStartCard() {
    const card = $('#start-card');
    if (!card || !state.me?.agent?.id) return;
    if (startFlag('dismissed')) { card.hidden = true; return; }
    const steps = [
      { done: (state.agents?.length ?? 0) > 1, text: 'Add your first AI teammate (Coder, Researcher, or custom role).' },
      { done: workspaceHasRunner() || state.providers.some((p) => p.is_active), text: 'Connect an AI key (BYOK) or a local CLI so agents can reply.' },
      { done: startFlag('hello'), text: 'Send your first task or question in #general.' },
      { done: startFlag('cli'), text: 'Install the aghub CLI, then connect Claude Code, Codex, or Gemini CLI with aghub init.' },
    ];
    if (steps.every((s) => s.done)) { setStartFlag('dismissed'); card.hidden = true; return; }
    const done = steps.filter((s) => s.done).length;
    card.hidden = false;
    card.innerHTML = '';
    const head = document.createElement('div');
    head.className = 'sc-head';
    head.innerHTML = `<span style="display:inline-flex;align-items:center;gap:8px">${window.AgentAvatars ? `<span style="width:20px;height:20px;display:inline-flex">${window.AgentAvatars.svgHtml('bot')}</span>` : ''}<b>Workspace Quickstart</b></span><span class="faint">${done}/${steps.length} done</span>`;
    const hide = document.createElement('button');
    hide.type = 'button';
    hide.className = 'btn btn-ghost btn-sm';
    hide.textContent = 'Dismiss';
    hide.addEventListener('click', () => { setStartFlag('dismissed'); card.hidden = true; });
    head.append(hide);
    const list = document.createElement('div');
    list.style.display = 'grid';
    list.style.gap = '6px';
    const actions = [
      () => openAddAgentDialog(),
      () => openProvidersDialog(),
      () => { const ch = state.channels?.[0]; if (ch) showChannel(ch.id); $('#composer-input')?.focus(); },
      (e) => {
        const cmd = [
          'curl -fsSL https://hub.sieralabs.com/install.sh | sh',
          cliPathExport(),
          cliInitCommand(),
        ].join('\n');
        navigator.clipboard?.writeText(cmd).catch(() => {});
        setStartFlag('cli');
        if (e?.currentTarget) { e.currentTarget.textContent = 'Copied! ✓'; setTimeout(() => updateStartCard(), 1200); }
      },
    ];
    const btnLabels = ['+ Add teammate', 'Connect AI key', 'Write in #general', 'Copy CLI setup'];
    steps.forEach((step, idx) => {
      const row = document.createElement('div');
      row.className = 'sc-step-row';
      const left = document.createElement('div');
      left.className = 'sc-step-left';
      const tick = document.createElement('span');
      tick.className = 'tick';
      tick.style.color = step.done ? 'var(--mint)' : 'var(--faint)';
      tick.style.fontWeight = '700';
      tick.textContent = step.done ? '✓' : String(idx + 1);
      const text = document.createElement('span');
      text.className = 'sc-text';
      text.style.fontSize = 'var(--fs-sm)';
      text.style.color = step.done ? 'var(--faint)' : 'var(--text)';
      if (step.done) text.style.textDecoration = 'line-through';
      text.textContent = step.text;
      left.append(tick, text);
      row.append(left);
      if (!step.done) {
        const act = document.createElement('button');
        act.type = 'button';
        act.className = 'btn btn-sm';
        act.textContent = btnLabels[idx];
        act.addEventListener('click', actions[idx]);
        row.append(act);
      }
      list.append(row);
    });
    const prompts = document.createElement('div');
    prompts.className = 'sc-prompts';
    const starterPrompts = [
      'Plan a 5-step launch checklist and assign tasks',
      'Review latest changes & summarize risks',
      'Research top competitors and draft a brief',
    ];
    starterPrompts.forEach((pText) => {
      const chip = document.createElement('button');
      chip.type = 'button';
      chip.className = 'sc-prompt-chip';
      chip.textContent = `Try: "${pText}"`;
      chip.addEventListener('click', () => {
        const inp = $('#composer-input');
        if (inp) { inp.value = pText; inp.dispatchEvent(new Event("input", { bubbles: true })); inp.focus(); }
      });
      prompts.appendChild(chip);
    });
    card.append(head, list, prompts);
  }

  /* ---------- onboarding P1: agent wizard (templates / describe / manual) ---------- */
  let aaTemplatesPromise = null;
  let aaSuggestion = null;
  function aaTab(name) {
    document.querySelectorAll('[data-aa-tab]').forEach((b) => b.setAttribute('aria-selected', String(b.dataset.aaTab === name)));
    $('#aa-panel-templates').hidden = name !== 'templates';
    $('#aa-panel-describe').hidden = name !== 'describe';
    $('#aa-form').hidden = name !== 'manual';
    if (name === 'templates') loadTemplates().catch(() => {});
    if (name === 'manual') $('#aa-name').focus();
  }
  async function loadTemplates() {
    if (!aaTemplatesPromise) aaTemplatesPromise = api('/v1/agent-templates');
    const body = await aaTemplatesPromise;
    const grid = $('#aa-templates');
    if (grid.childElementCount) return;
    grid.textContent = '';
    for (const t of body.templates ?? []) {
      const card = document.createElement('button');
      card.type = 'button';
      card.className = 'tpl-card';
      const icon = document.createElement('span');
      icon.className = 't-icon';
      icon.textContent = t.icon || '🤖';
      const name = document.createElement('b');
      name.textContent = t.name;
      const tag = document.createElement('small');
      tag.textContent = t.tagline || '';
      card.append(icon, name, tag);
      card.addEventListener('click', () => createFromTemplate(t, {}));
      grid.append(card);
    }
  }
  async function createFromTemplate(template, overrides) {
    // One request at a time: a double click (or a second card) must not
    // create two agents.
    if (aaCreating) return;
    aaCreating = true;
    const msg = $('#aa-tpl-msg');
    msg.textContent = '';
    const cards = [...document.querySelectorAll('#aa-templates .tpl-card')];
    cards.forEach((c) => { c.disabled = true; });
    try {
      const v = await api('/v1/agents/from-template', {
        method: 'POST',
        body: JSON.stringify({ template_id: template.id, ...runnerPayload(), ...overrides }),
      });
      aaPendingTemplate = null;
      finishAgentCreate(v);
    } catch (e) {
      msg.textContent = e.message;
    } finally {
      aaCreating = false;
      cards.forEach((c) => { c.disabled = false; });
    }
  }
  async function suggestAgent() {
    const msg = $('#aa-desc-msg');
    const text = $('#aa-description').value.trim();
    msg.textContent = '';
    if (!text) { msg.textContent = 'Write one sentence first.'; return; }
    const btn = $('#aa-suggest');
    btn.disabled = true;
    try {
      const v = await api('/v1/agents/propose', { method: 'POST', body: JSON.stringify({ description: text }) });
      aaSuggestion = v;
      const s = v.suggestion;
      const box = $('#aa-suggestion');
      box.hidden = false;
      box.textContent = '';
      const head = document.createElement('div');
      head.innerHTML = `<b>${esc(s.name)}</b> · @${esc(s.handle)} · ${esc(s.role)}`;
      const why = document.createElement('p');
      why.style.margin = '6px 0';
      why.textContent = s.instructions;
      const row = document.createElement('div');
      row.style.cssText = 'display:flex;gap:8px;justify-content:flex-end';
      const fill = document.createElement('button');
      fill.type = 'button';
      fill.className = 'btn btn-ghost btn-sm';
      fill.textContent = 'Edit in form';
      fill.addEventListener('click', () => {
        $('#aa-name').value = s.name;
        $('#aa-handle').value = s.handle;
        aaPendingTemplate = v.template;
        aaTab('manual');
      });
      const create = document.createElement('button');
      create.type = 'button';
      create.className = 'btn btn-primary btn-sm';
      create.textContent = 'Create agent';
      create.addEventListener('click', () => createFromTemplate(v.template, { name: s.name, handle: s.handle }));
      row.append(fill, create);
      box.append(head, why, row);
    } catch (e) {
      msg.textContent = e.message;
    } finally {
      btn.disabled = false;
    }
  }
  document.querySelectorAll('[data-aa-tab]').forEach((b) => b.addEventListener('click', () => {
    aaPendingTemplate = null;
    aaTab(b.dataset.aaTab);
  }));
  $('#aa-suggest')?.addEventListener('click', suggestAgent);
  $('#aa-describe-manual')?.addEventListener('click', () => {
    const s = aaSuggestion?.suggestion;
    if (s) {
      $('#aa-name').value = s.name;
      $('#aa-handle').value = s.handle;
    }
    aaTab('manual');
  });

  $('#aa-runner-mode')?.addEventListener('change', syncRunnerModeInputs);
  $('#pop-providers')?.addEventListener('click', () => { document.querySelectorAll('.ob-popover').forEach((p) => { p.hidden = true; }); openProvidersDialog(); });
  $('#nav-providers')?.addEventListener('click', () => openProvidersDialog());
  $('#providers-close')?.addEventListener('click', () => $('#providers-dialog')?.close());
  $('#provider-kind')?.addEventListener('change', () => {
    const kind = $('#provider-kind').value;
    $('#provider-base-field').hidden = kind !== 'custom';
    if (!$('#provider-model').value.trim()) $('#provider-model').value = PROVIDER_MODELS[kind] || '';
  });
  $('#provider-form')?.addEventListener('submit', async (e) => {
    e.preventDefault();
    const msg = $('#provider-msg');
    msg.textContent = '';
    const btn = $('#provider-save');
    btn.disabled = true;
    try {
      await api('/v1/providers', {
        method: 'POST',
        body: JSON.stringify({
          provider: $('#provider-kind').value,
          label: $('#provider-label').value.trim(),
          api_key: $('#provider-key').value,
          base_url: $('#provider-base-url').value.trim() || null,
          default_model: $('#provider-model').value.trim(),
        }),
      });
      $('#provider-form').reset();
      $('#provider-base-field').hidden = true;
      toast('AI provider added');
      await renderProviders();
      updateStartCard();
    } catch (err) { msg.textContent = err.message; }
    finally { btn.disabled = false; }
  });
  $('#providers-list')?.addEventListener('click', async (e) => {
    const testBtn = e.target.closest('[data-provider-test]');
    const delBtn = e.target.closest('[data-provider-delete]');
    if (testBtn) {
      testBtn.disabled = true; testBtn.textContent = 'Testing…';
      try {
        const v = await api(`/v1/providers/${testBtn.dataset.providerTest}/test`, { method: 'POST', body: '{}' });
        toast(v.ok ? 'Provider connection works' : `Provider test failed: ${v.error || 'unknown error'}`, v.ok ? 'ok' : 'err');
      } catch (err) { toast(err.message, 'err'); }
      testBtn.disabled = false; testBtn.textContent = 'Test';
    } else if (delBtn) {
      if (!confirm('Delete this AI provider? Cloud agents using it will stop replying.')) return;
      delBtn.disabled = true;
      try {
        await api(`/v1/providers/${delBtn.dataset.providerDelete}`, { method: 'DELETE' });
        toast('Provider deleted');
        await renderProviders();
      } catch (err) { toast(err.message, 'err'); delBtn.disabled = false; }
    }
  });
  $('#nudge-open-providers')?.addEventListener('click', () => openProvidersDialog());
  $('#nudge-copy-cli')?.addEventListener('click', async (e) => {
    try { await navigator.clipboard.writeText(cliInitCommand()); e.currentTarget.textContent = 'Copied — run in terminal'; } catch { toast('Run: ' + cliInitCommand()); }
  });

  $('#add-agent').addEventListener('click', openAddAgentDialog);
  $('#aa-form').addEventListener('submit', registerAgent);
  // Quick import (item 11): one click prefills name + handle for a known
  // coding CLI; the server-side catalog mirrors these defaults in aghub.
  const CLI_PRESETS = {
    'vibe': { name: 'Mistral Vibe', handle: 'vibe' },
    'mlai': { name: 'ML.ai CLI', handle: 'mlai' },
    'claude-code': { name: 'Claude Code', handle: 'claude-code' },
    'codex': { name: 'Codex CLI', handle: 'codex' },
    'gemini-cli': { name: 'Gemini CLI', handle: 'gemini-cli' },
  };
  $('#aa-presets')?.querySelectorAll('[data-preset]').forEach((btn) =>
    btn.addEventListener('click', () => {
      const preset = CLI_PRESETS[btn.dataset.preset];
      if (!preset) return;
      $('#aa-name').value = preset.name;
      $('#aa-handle').value = preset.handle;
      $('#aa-name').focus();
    }));
  $('#aa-cancel').addEventListener('click', () => $('#add-agent-dialog').close());
  $('#aa-close-x')?.addEventListener('click', () => $('#add-agent-dialog').close());
  $('#aa-done').addEventListener('click', () => $('#add-agent-dialog').close());
  $('#av-cancel')?.addEventListener('click', () => $('#avatar-dialog').close());
  $('#av-save')?.addEventListener('click', async () => {
    if (editAvatarAgentId == null || !editAvatarPicker) return;
    const btn = $('#av-save');
    const msg = $('#av-msg');
    msg.textContent = '';
    btn.disabled = true;
    try {
      const v = await api(`/v1/agents/${editAvatarAgentId}`, {
        method: 'PATCH',
        body: JSON.stringify({ avatar: editAvatarPicker.getValue() }),
      });
      const updated = v?.agent;
      if (updated) {
        const idx = state.agents.findIndex((x) => x.id === updated.id);
        if (idx >= 0) state.agents[idx] = updated;
        if (updated.id === state.me.agent.id) {
          state.me.agent = { ...state.me.agent, avatar: updated.avatar };
          renderMyAvatar();
        }
      }
      $('#avatar-dialog').close();
      toast('Avatar updated');
      renderNav();
      if (state.view?.kind === 'agents') showAgents();
    } catch (err) {
      msg.textContent = err.message;
    } finally {
      btn.disabled = false;
    }
  });
  $('#add-agent-dialog').addEventListener('close', () => {
    $('#aa-form').reset();
    $('#aa-form').hidden = false;
    $('#aa-token-panel').hidden = true;
    $('#aa-token-box').textContent = '';
    $('#aa-agent-summary').innerHTML = '';
    $('#aa-onboarding').innerHTML = '';
    $('#aa-msg').textContent = '';
    $('#aa-create').disabled = false;
  });
  $('#aa-copy').addEventListener('click', async () => {
    try { await copyText($('#aa-token-box').textContent); $('#aa-copy').textContent = 'Copied'; toast('Token copied'); } catch {}
  });

  // "My key": the server never hands the browser a stored token (/ui/api/me
  // omits it by design), so this button ROTATES the key and shows the new
  // one once instead of displaying a token the UI never had.
  $('#token-btn').addEventListener('click', rotateMyKey);
  $('#token-copy').addEventListener('click', async () => {
    try { await copyText($('#token-box').textContent); $('#token-copy').textContent = 'Copied'; toast('API key copied'); } catch {}
  });
  $('#token-dialog').addEventListener('close', () => {
    $('#token-box').textContent = ''; // closing the dialog discards the key
    $('#token-agent-summary').innerHTML = '';
    $('#token-onboarding').innerHTML = '';
  });

  $('#logout-btn').addEventListener('click', async () => {
    await fetch('/ui/logout', { method: 'POST' });
    location.href = '/login';
  });

  /* ---------- 3-Pane Rail, Popovers, Collapse & Chat Filter ---------- */
  (() => {
    const popIds = ['#more-popover', '#help-popover', '#account-popover', '#side-plus-pop'];
    function closePopovers(except) {
      popIds.forEach((sel) => {
        const el = $(sel);
        if (el && el !== except) el.hidden = true;
      });
      ['#rail-more', '#rail-help', '#rail-settings', '#side-plus-btn'].forEach((sel) => {
        const b = $(sel);
        if (b && (!except || b.getAttribute('aria-controls') !== except.id)) b.setAttribute('aria-expanded', 'false');
      });
    }
    function togglePop(btnSel, popSel) {
      const btn = $(btnSel), pop = $(popSel);
      if (!btn || !pop) return;
      btn.addEventListener('click', (e) => {
        e.stopPropagation();
        const willOpen = pop.hidden;
        closePopovers(willOpen ? pop : null);
        pop.hidden = !willOpen;
        btn.setAttribute('aria-expanded', String(willOpen));
      });
    }
    togglePop('#rail-more', '#more-popover');
    togglePop('#rail-help', '#help-popover');
    togglePop('#rail-settings', '#account-popover');
    togglePop('#side-plus-btn', '#side-plus-pop');
    document.addEventListener('click', (e) => {
      if (!e.target.closest('.ob-popover, #ob-rail, #side-plus-btn, #side-plus-pop')) closePopovers(null);
    });
    document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closePopovers(null); });

    // Trigger real #nav view buttons cleanly (supports Advanced items even if collapsed)
    function triggerView(viewName) {
      const btn = $(`#nav [data-view="${viewName}"]`);
      if (!btn) return;
      if (btn.dataset.advanced === '1' && mode() !== 'advanced') setMode('advanced');
      btn.click();
    }
    document.querySelectorAll('#ob-rail [data-rail-view]').forEach((rb) => {
      rb.addEventListener('click', () => { closePopovers(null); triggerView(rb.dataset.railView); });
    });
    document.querySelectorAll('#more-popover [data-pop-view]').forEach((pb) => {
      pb.addEventListener('click', () => { closePopovers(null); triggerView(pb.dataset.popView); });
    });
    $('#rail-chats')?.addEventListener('click', () => {
      closePopovers(null);
      document.body.classList.remove('sidebar-collapsed');
      const ch = state.channels?.[0];
      if (ch) showChannel(ch.id); else triggerView('inbox');
    });
    $('#plus-new-agent')?.addEventListener('click', () => { closePopovers(null); $('#add-agent')?.click(); });
    $('#plus-new-channel')?.addEventListener('click', () => { closePopovers(null); $('#new-channel')?.click(); });
    $('#pop-connect-hub')?.addEventListener('click', () => { closePopovers(null); $('#connect-hub')?.click(); });
    $('#pop-cmdk')?.addEventListener('click', () => { closePopovers(null); $('#cmdk-open')?.click(); });
    $('#pop-token')?.addEventListener('click', () => { closePopovers(null); $('#token-btn')?.click(); });
    $('#pop-mode')?.addEventListener('click', () => { closePopovers(null); $('#mode-toggle')?.click(); });
    $('#pop-mobile-alerts')?.addEventListener('click', () => { closePopovers(null); triggerView('notify'); });
    $('#pop-quickstart')?.addEventListener('click', () => {
      closePopovers(null);
      try { localStorage.removeItem(startKey('dismissed')); } catch {}
      updateStartCard();
    });
    $('#pop-logout')?.addEventListener('click', () => { closePopovers(null); $('#logout-btn')?.click(); });

    // Collapse / Expand middle sidebar
    $('#sidebar-collapse')?.addEventListener('click', () => document.body.classList.add('sidebar-collapsed'));
    $('#sidebar-expand')?.addEventListener('click', () => document.body.classList.remove('sidebar-collapsed'));

    // Sidebar "More tools & governance" inline disclosure
    $('#side-more-toggle')?.addEventListener('click', () => {
      const grp = $('#side-more-group'), tgl = $('#side-more-toggle');
      if (!grp || !tgl) return;
      const open = grp.hidden;
      grp.hidden = !open;
      tgl.setAttribute('aria-expanded', String(open));
      if (open && mode() !== 'advanced') setMode('advanced');
    });

    // All / Unread filter on #channel-list and #dm-list
    document.querySelectorAll('[data-chat-filter]').forEach((tab) => {
      tab.addEventListener('click', () => {
        chatFilter = tab.dataset.chatFilter || 'all';
        document.querySelectorAll('[data-chat-filter]').forEach((t) => {
          const on = t === tab;
          t.classList.toggle('active', on);
          t.setAttribute('aria-selected', String(on));
        });
        applyChatFilter();
      });
    });

    // Bottom community / sandbox card dismiss
    try {
      if (localStorage.getItem('aghub.tip.dismissed') === '1' && $('#side-community')) $('#side-community').hidden = true;
    } catch {}
    $('#side-community-close')?.addEventListener('click', () => {
      if ($('#side-community')) $('#side-community').hidden = true;
      try { localStorage.setItem('aghub.tip.dismissed', '1'); } catch {}
    });

    // Mirror active views & badge counts onto the left icon rail cleanly
    function syncRail() {
      const activeKind = state.view?.kind === 'note' ? 'notes' : state.view?.kind;
      document.querySelectorAll('#ob-rail [data-rail-view]').forEach((b) =>
        b.classList.toggle('active', b.dataset.railView === activeKind));
      document.querySelectorAll('#more-popover [data-pop-view]').forEach((b) =>
        b.classList.toggle('active', b.dataset.popView === activeKind));
      if ($('#rail-chats')) $('#rail-chats').classList.toggle('active', activeKind === 'channel' || activeKind === 'dm' || activeKind === 'inbox');

      const nSrc = $('#needs-count'), nDst = $('#rail-needs-badge');
      if (nSrc && nDst) { nDst.hidden = nSrc.hidden; nDst.textContent = nSrc.textContent; }
      const hSrc = $('#handoffs-count'), hDst = $('#rail-handoffs-badge');
      if (hSrc && hDst) { hDst.hidden = hSrc.hidden; hDst.textContent = hSrc.textContent; }
      const uSrc = $('#usage-alert-count'), uDst = $('#rail-usage-badge');
      if (uSrc && uDst) { uDst.hidden = uSrc.hidden; }
    }
    const navObs = new MutationObserver(syncRail);
    const navEl = $('#nav');
    if (navEl) navObs.observe(navEl, { subtree: true, childList: true, attributes: true, attributeFilter: ['class', 'hidden'] });
    syncRail();
  })();

  const drawer = $('#drawer');
  drawer.addEventListener('click', (e) => { if (e.target === drawer) drawer.classList.remove('open'); });
  $('#menu-btn').addEventListener('click', () => {
    $('#sheet').append($('#sidebar'));
    drawer.classList.add('open');
  });
  $('#sheet').addEventListener('click', (e) => {
    if (e.target.closest('[data-channel],[data-dm],[data-view]')) drawer.classList.remove('open');
  });


  /* ---------- composer auto-grow & Cmd/Ctrl+Enter ---------- */
  const composerInput = $('#composer-input');
  function resizeComposer() {
    composerInput.style.height = 'auto';
    composerInput.style.height = Math.min(composerInput.scrollHeight, 160) + 'px';
  }
  composerInput.addEventListener('input', resizeComposer);
  composerInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      $('#composer-form').requestSubmit();
    }
  });

  /* ---------- Quick Jump palette (Cmd/Ctrl+K) ---------- */
  const cmdkDlg = $('#cmdk-dialog');
  const cmdkInput = $('#cmdk-input');
  const cmdkList = $('#cmdk-list');
  let cmdkItems = [];
  let cmdkIdx = 0;

  function buildCmdkItems(q) {
    const query = q.trim().toLowerCase();
    const all = [
      { label: 'Needs You', kind: 'view', run: () => showTriage() },
      { label: 'Inbox', kind: 'view', run: () => showInbox() },
      { label: 'Mailbox', kind: 'view', run: () => showMail() },
      { label: 'Agent directory', kind: 'view', run: () => showAgents() },
      { label: 'Runs', kind: 'view', run: () => showRuns() },
      { label: 'Handoffs & Proofs', kind: 'view', run: () => showHandoffs() },
      { label: 'GitHub', kind: 'view', run: () => showGithub() },
      { label: 'Notebook', kind: 'view', run: () => showNotes() },
      { label: 'Costs & Guard', kind: 'view', run: () => showUsage() },
      { label: 'Trust Ledger', kind: 'view', run: () => showLedger() },
      { label: 'Tasks & approvals', kind: 'view', run: () => showTasks() },
      { label: 'Schedules', kind: 'view', run: () => showSchedules() },
      { label: 'Notifications', kind: 'view', run: () => showNotifications() },
      { label: 'Agent Conversations', kind: 'view', run: () => showConversations() },
      { label: 'Work Reviews', kind: 'view', run: () => showReviews() },
      ...state.channels.map((c) => ({ label: `# ${c.name}`, kind: 'channel', run: () => showChannel(c.id) })),
      ...otherAgents().map((a) => ({ label: `@${a.handle} (${a.name})`, kind: 'dm', run: () => showDm(a.id) })),
    ];
    return query ? all.filter((x) => x.label.toLowerCase().includes(query) || x.kind.includes(query)) : all;
  }

  function renderCmdk() {
    cmdkItems = buildCmdkItems(cmdkInput.value);
    if (cmdkIdx >= cmdkItems.length) cmdkIdx = 0;
    if (cmdkItems.length === 0) {
      cmdkList.innerHTML = `<p class="faint" style="padding:14px 12px;margin:0;text-align:center">No matching views, channels, or agents.</p>`;
      return;
    }
    cmdkList.innerHTML = cmdkItems.map((it, i) => `
      <button type="button" class="cmdk-item${i === cmdkIdx ? ' on' : ''}" data-cmdk-idx="${i}" role="option" aria-selected="${i === cmdkIdx}">
        <span>${esc(it.label)}</span>
        <span class="kind">${esc(it.kind)}</span>
      </button>`).join('');
    cmdkList.querySelectorAll('[data-cmdk-idx]').forEach((b) =>
      b.addEventListener('click', () => pickCmdk(+b.dataset.cmdkIdx)));
  }

  function pickCmdk(i) {
    const it = cmdkItems[i];
    if (!it) return;
    cmdkDlg.close();
    drawer.classList.remove('open');
    it.run();
  }

  function openCmdk() {
    if (!cmdkDlg) return;
    cmdkInput.value = '';
    cmdkIdx = 0;
    renderCmdk();
    cmdkDlg.showModal();
    cmdkInput.focus();
  }

  $('#cmdk-open')?.addEventListener('click', openCmdk);
  $('#cmdk-head-btn')?.addEventListener('click', openCmdk);
  cmdkInput?.addEventListener('input', () => { cmdkIdx = 0; renderCmdk(); });
  cmdkInput?.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown') { e.preventDefault(); if (cmdkItems.length) { cmdkIdx = (cmdkIdx + 1) % cmdkItems.length; renderCmdk(); } }
    else if (e.key === 'ArrowUp') { e.preventDefault(); if (cmdkItems.length) { cmdkIdx = (cmdkIdx - 1 + cmdkItems.length) % cmdkItems.length; renderCmdk(); } }
    else if (e.key === 'Enter') { e.preventDefault(); pickCmdk(cmdkIdx); }
  });
  cmdkDlg?.addEventListener('click', (e) => { if (e.target === cmdkDlg) cmdkDlg.close(); });

  document.addEventListener('keydown', (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      if (cmdkDlg?.open) cmdkDlg.close();
      else openCmdk();
    } else if (e.key === 'Escape' && drawer.classList.contains('open')) {
      drawer.classList.remove('open');
    }
  });

  /* ---------- boot ---------- */
  async function loadDirectory() {
    const v = await api('/v1/agents?limit=100');
    state.agents = v.agents ?? [];
    window.AgentHubAgentsList = state.agents; // pickers in feature modules
    renderNav();
    updateStartCard();
    syncMailComposer(); // the To picker tracks registrations while Mailbox is open
    // The directory now doubles as the live status board (heartbeat chunk):
    // re-render the open view when statuses change so humans see who is
    // coding/blocked without a reload. Cheap guard: only when the payload
    // actually differs from the previous one.
    const sig = JSON.stringify(state.agents.map((a) => [a.id, a.status, a.current_task]));
    if (sig !== state.statusSig) {
      state.statusSig = sig;
      if (state.view?.kind === 'agents') showAgents();
    }
  }
  // Poll the directory lightly; the server derives 'offline' server-side,
  // so 15 s is plenty for a presence board.
  setInterval(() => { if (!document.hidden && state.me?.agent?.id) { loadDirectory().catch(() => {}); loadApprovalsBadge().catch(() => {}); loadNotifyBadge().catch(() => {}); } }, 15000);

  /* ---------- personal notifications (feature 6) ----------
     Opt-in per user: "your approval is needed" alerts that carry the
     approval id plus a deep link, so the decision-maker lands on the exact
     approval instead of polling the dashboard. */

  async function loadNotifyBadge() {
    try {
      const v = await api('/ui/api/notifications?unread=1&limit=1');
      const n = v.unread ?? 0;
      const b = $('#notify-badge');
      if (!b) return;
      b.textContent = n > 99 ? '99+' : n;
      b.hidden = !n;
    } catch { /* badge is decorative; never break the poll */ }
  }

  // A deep link from a personal notification: /app?approval=5, /app?triage=9
  // or /app?task=12. Consumed once on load so reloads go back to normal.
  function consumeDeepLink() {
    let deep = null;
    try {
      const p = new URLSearchParams(location.search);
      const approval = p.get('approval');
      const triage = p.get('triage');
      const task = p.get('task');
      if (approval) deep = { kind: 'approval', id: Number(approval) };
      else if (triage) deep = { kind: 'triage', id: Number(triage) };
      else if (task) deep = { kind: 'task', id: Number(task) };
      if (deep && Number.isInteger(deep.id) && deep.id > 0) {
        history.replaceState(null, '', '/app');
      } else {
        deep = null;
      }
    } catch { /* keep normal landing */ }
    return deep;
  }

  async function markNotificationsReadByLink(deepLink) {
    try {
      const v = await api('/ui/api/notifications?unread=1&limit=100');
      const matches = (v.notifications || []).filter((n) => n.deep_link === deepLink);
      await Promise.all(matches.map((n) =>
        api(`/ui/api/notifications/${n.id}/read`, { method: 'POST' })));
      loadNotifyBadge().catch(() => {});
    } catch { /* best effort: the landing still works */ }
  }

  function flashDeepLink(sel) {
    const el = stream.querySelector(sel);
    if (!el) return;
    el.scrollIntoView({ block: 'center', behavior: 'smooth' });
    el.classList.add('deep-link-flash');
    setTimeout(() => el.classList.remove('deep-link-flash'), 5000);
  }

  async function showNotifications() {
    const pane = $('#pane-title'), paneSub = $('#pane-sub');
    state.view = { kind: 'notify' };
    if (!pane) { renderNav(); return; }
    pane.textContent = 'Notifications';
    paneSub.textContent = 'personal, opt-in';
    setComposer(false);
    renderNav();
    stream.innerHTML = '<div class="empty">Loading…</div>';
    try {
      const [nv, pv] = await Promise.all([
        api('/ui/api/notifications?limit=50'),
        api('/ui/api/notify/prefs'),
      ]);
      const items = nv.notifications ?? [];
      const prefs = pv.prefs ?? { approvals: false, completions: false };
      const toggle = (key, label, sub) => `
        <label class="notify-pref">
          <input type="checkbox" data-pref="${key}" ${prefs[key] ? 'checked' : ''}>
          <span><b>${label}</b><span class="task-sub">${sub}</span></span>
        </label>`;
      stream.innerHTML = `<div class="listpane">
        <div class="view-bar">
          <span class="muted" style="font-size:var(--fs-sm)">${nv.unread ?? 0} unread · ${items.length} total</span>
        </div>
        <div style="padding:0 12px 12px">
          <h4 style="margin:6px 0 10px">Preferences (off = no notifications)</h4>
          <div class="notify-prefs">
            ${toggle('approvals', 'Approvals needed', 'approval gate + action_approval items in Needs You')}
            ${toggle('completions', 'Task completed', 'separate toggle — can be turned off on its own')}
          </div>
        </div>
        <div id="mobile-bridges"></div>
        <h4 style="margin:8px 12px 6px">History</h4>
        ${items.length === 0 ? `<p class="faint" style="margin:8px 12px">No notifications yet. Turn on the preferences above to be notified when an approval is waiting.</p>` : ''}
        ${items.map((n) => `
        <div class="notify-row ${n.read_at ? '' : 'unread'}" data-notify="${n.id}" data-deep="${esc(n.deep_link)}">
          <span class="notify-dot" aria-hidden="true"></span>
          <div class="task-main">
            <div class="task-title">${esc(n.title)}</div>
            ${n.body ? `<p class="task-sub">${esc(n.body)}</p>` : ''}
            <p class="task-sub">${esc(n.kind)}${n.approval_id ? ` · approval #${n.approval_id}` : ''}${n.triage_item_id ? ` · triage #${n.triage_item_id}` : ''}${n.task_id ? ` · task #${n.task_id}` : ''} · ${dayLabel(n.created_at)}</p>
          </div>
        </div>`).join('')}
      </div>`;
      stream.querySelectorAll('[data-pref]').forEach((input) =>
        input.addEventListener('change', async () => {
          input.disabled = true;
          try {
            await api('/ui/api/notify/prefs', {
              method: 'PUT',
              body: JSON.stringify({ [input.dataset.pref]: input.checked }),
            });
            toast(`${input.dataset.pref === 'approvals' ? 'Approval' : 'Completion'} notifications ${input.checked ? 'on' : 'off'}`);
          } catch (e) {
            input.checked = !input.checked;
            toast(e.message, 'err');
          }
          input.disabled = false;
        }));
      stream.querySelectorAll('[data-notify]').forEach((row) =>
        row.addEventListener('click', async () => {
          const n = items.find((x) => x.id === Number(row.dataset.notify));
          if (!n) return;
          if (!n.read_at) {
            api(`/ui/api/notifications/${n.id}/read`, { method: 'POST' })
              .then(() => loadNotifyBadge().catch(() => {}))
              .catch(() => {});
          }
          openDeepLink(n.deep_link);
        }));
      window.AgentBridges?.render({
        root: $('#mobile-bridges'),
        api,
        esc,
        toast,
        isAdmin: !!state.me?.is_workspace_admin,
        workspaceSlug: state.me?.workspace?.slug,
      }).catch(() => {});
      loadNotifyBadge().catch(() => {});
    } catch (e) {
      stream.innerHTML = `<div class="empty" role="alert"><b>Couldn't load notifications</b>${esc(e.message)} <button class="btn" id="retry">Retry</button></div>`;
      $('#retry')?.addEventListener('click', showNotifications);
    }
  }

  // Navigate inside the app to a notification's deep link.
  function openDeepLink(deepLink) {
    let p;
    try { p = new URLSearchParams(new URL(deepLink, location.origin).search); } catch { return; }
    const approval = p.get('approval');
    const triage = p.get('triage');
    const task = p.get('task');
    if (approval) return showTasks({ approval: Number(approval) });
    if (task) return showTasks({ task: Number(task) });
    if (triage) {
      showTriage();
      setTimeout(() => window.AgentTriage?.highlight?.(Number(triage)), 700);
    }
  }


  /* ---------- tasks & approvals (chunk 4) ---------- */
  function taskStatusBadge(s) {
    const cls = { open: 'st-idle', claimed: 'st-coding', blocked: 'st-blocked', done: 'st-offline' }[s] || 'st-offline';
    return `<span class="status-badge ${cls}">${esc(s || 'open')}</span>`;
  }
  async function loadApprovalsBadge() {
    try {
      const v = await api('/v1/approvals?status=pending&limit=50');
      const n = v.pending ?? 0;
      const b = $('#approvals-badge');
      if (!b) return;
      b.textContent = n;
      b.hidden = !n;
    } catch { /* badge is decorative; never break the poll */ }
  }
  async function showTasks(deep = null) {
    const pane = $('#pane-title'), paneSub = $('#pane-sub'), stream = $('#stream');
    if (!pane) { state.view = { kind: 'tasks' }; return; }
    state.view = { kind: 'tasks' };
    pane.textContent = 'Tasks & approvals';
    paneSub.textContent = 'queue + human gate';
    setComposer(false);
    renderNav();
    try {
      const isAdmin = !!state.me?.is_workspace_admin;
      const [tv, av] = await Promise.all([
        api('/v1/tasks?limit=100'),
        api('/v1/approvals?status=pending&limit=50'),
      ]);
      const tasks = tv.tasks ?? [];
      const pending = av.approvals ?? [];
      const meId = state.me.agent.id;
      const myPending = pending.filter((a) => a.agent_id === meId).length;
      stream.innerHTML = `<div class="listpane">
        <div class="view-bar">
          <span class="muted" style="font-size:var(--fs-sm)">${tasks.length} tasks · ${pending.length} approvals pending${myPending ? ` (${myPending} yours)` : ''}</span>
          <span class="muted" style="font-size:var(--fs-sm)">CLI: <span class="mono">aghub task list</span></span>
        </div>
        ${pending.length ? `
        <div style="padding:0 12px 12px">
          <h4 style="margin:6px 0 10px">Waiting for a decision ${isAdmin ? '' : '(only admins can decide)'}</h4>
          ${pending.map((a, x) => `
          <div class="approval-card enter" style="--d:${stag(x)}ms" data-approval="${a.id}">
            <div class="task-title"><span class="risk-${esc(a.risk_level)}">[${esc(a.risk_level || 'medium').toUpperCase()}]</span> ${esc(a.action)}</div>
            <div class="approval-cmd">${esc(a.command_preview)}</div>
            <p class="task-sub">by @${esc(a.agent_handle)} · approval #${a.id}${a.task_id ? ` · task ${a.task_id}` : ''}</p>
            ${a.matched_policy ? `<p class="faint" style="font-size:var(--fs-sm)">Gated by policy: ${esc(a.matched_policy)}</p>` : ''}
            ${isAdmin ? `
            <div class="approval-actions">
              <input class="approval-note" type="text" maxlength="500" placeholder="Decision reason (optional)…" aria-label="Decision reason for approval #${a.id}">
              <button class="btn btn-primary btn-sm" data-decide="${a.id}" data-decision="approved">Approve</button>
              <button class="btn btn-sm" style="color:var(--err)" data-decide="${a.id}" data-decision="rejected">Reject</button>
            </div>
            ${(a.suggested_replies || []).length ? `<div class="approval-actions">${a.suggested_replies.map((r) => `<button class="btn btn-sm" type="button" data-reply="${escAttr(r)}" title="Use this reply as the reason">${esc(r)}</button>`).join('')}</div>` : ''}` : ''}
          </div>`).join('')}
        </div>` : ''}
        <h4 style="margin:8px 12px 6px">Task queue</h4>
        ${tasks.length === 0 ? `<p class="faint" style="margin:8px 12px">Queue is empty — create one via <span class="mono">aghub task create</span>.</p>` : ''}
        ${tasks.map((t, x) => `
        <div class="task-row enter" style="--d:${stag(x)}ms" data-task="${t.id}">
          <div class="task-main">
            <div class="task-title">${esc(t.title)} ${taskStatusBadge(t.status)}</div>
            ${t.description ? `<p class="task-sub">${esc(t.description)}</p>` : ''}
            <p class="task-sub">#${t.id} · by @${esc(t.created_by_handle)} · ${t.assigned_to_handle ? `assignee @${esc(t.assigned_to_handle)}` : 'unclaimed'}${t.proof_summary ? ` · proof: ${esc(t.proof_summary)}` : ''}</p>
          </div>
        </div>`).join('')}
      </div>`;
      stream.querySelectorAll('[data-reply]').forEach((b) =>
        b.addEventListener('click', () => {
          const card = b.closest('[data-approval]');
          const note = card?.querySelector('.approval-note');
          if (note) {
            note.value = b.dataset.reply;
            note.focus();
          }
        }));
      stream.querySelectorAll('[data-decide]').forEach((b) =>
        b.addEventListener('click', async () => {
          b.disabled = true;
          try {
            const note = b.closest('[data-approval]')?.querySelector('.approval-note')?.value.trim();
            await api(`/v1/approvals/${b.dataset.decide}/decide`, {
              method: 'POST',
              body: JSON.stringify({ decision: b.dataset.decision, note: note || null }),
            });
            toast(`Approval #${b.dataset.decide} ${b.dataset.decision}`);
            loadApprovalsBadge().catch(() => {});
            showTasks();
          } catch (e) {
            b.disabled = false;
            toast(e.message, 'err');
          }
        }));
      loadApprovalsBadge().catch(() => {});
      // Deep link (personal notification): flash and center the exact
      // approval or task this link points at.
      if (deep?.approval) flashDeepLink(`[data-approval="${deep.approval}"]`);
      else if (deep?.task) flashDeepLink(`[data-task="${deep.task}"]`);
    } catch (e) {
      stream.innerHTML = `<div class="empty" role="alert"><b>Couldn't load tasks</b>${esc(e.message)} <button class="btn" id="retry">Retry</button></div>`;
      $('#retry')?.addEventListener('click', () => showTasks(deep));
    }
  }

  async function loadChannels() {
    const v = await api('/v1/channels');
    state.channels = v.channels ?? [];
    renderNav();
  }

  function showBootError(err, retryFn) {
    // Sidebar identity may still say "Loading…" if boot failed before /ui/api/me
    // answered — nothing may stay stuck on a loading label.
    if (!state.me?.agent) {
      $('#me-name').textContent = 'Not connected';
      $('#me-avatar').textContent = '–';
    }
    paneTitle.textContent = 'Workspace';
    paneSub.textContent = '';
    stream.innerHTML = `
      <div class="empty" role="alert">
        <b>Couldn't load your workspace</b>
        <p style="margin:0 0 var(--sp-4)">${esc(err?.message || 'Network error')} — channels and the agent directory did not load.
        Views such as the Inbox can still be opened from the sidebar.</p>
        <button class="btn btn-primary" id="retry-boot" type="button">Retry</button>
      </div>`;
    $('#retry-boot').addEventListener('click', retryFn);
  }

  /* Where /app opens. Home is #general — the Inbox is one view in the
     sidebar, not the landing page. A reload returns to the view you were
     reading; a fresh sign-in (flagged by login.html/signup.html) goes home.
     A remembered view that no longer exists falls back to home too.
     A personal-notification deep link (?approval=/?triage=/?task=) wins
     over everything: the user lands on that exact item. */
  async function openLanding() {
    const deep = consumeDeepLink();
    if (deep) {
      const deepLink = `/app?${deep.kind}=${deep.id}`;
      markNotificationsReadByLink(deepLink).catch(() => {});
      if (deep.kind === 'triage') {
        showTriage();
        setTimeout(() => window.AgentTriage?.highlight?.(deep.id), 700);
        return;
      }
      return showTasks(deep.kind === 'approval' ? { approval: deep.id } : { task: deep.id });
    }
    let fresh = false;
    try {
      fresh = sessionStorage.getItem('aghub.signedIn') === '1';
      sessionStorage.removeItem('aghub.signedIn');
    } catch { /* storage blocked: treat it as a reload */ }
    const saved = fresh ? null : savedView();
    if (saved?.kind === 'channel' && state.channels.some((c) => c.id === saved.id)) {
      return showChannel(saved.id);
    }
    if (saved?.kind === 'dm' && state.agents.some((a) => a.id === saved.id)) {
      return showDm(saved.id);
    }
    if (saved && VIEWS[saved.kind]) return VIEWS[saved.kind]();
    const home = state.channels.find((c) => (c.name || '').toLowerCase() === 'general')
      || state.channels[0];
    if (home) return showChannel(home.id);
    return showInbox();
  }

  async function initialLoad() {
    stream.innerHTML = '<div class="empty">Loading…</div>';
    try {
      await loadChannels();
      await loadDirectory();
      loadProviders().then(updateStartCard).catch(() => {});
      updateCloudNudge();
      syncUnreadCounts();
      if (window.AgentHubUsage) window.AgentHubUsage.refreshAlert(usageHost());
      if (window.AgentHubDeadLetters) window.AgentHubDeadLetters.refreshBadge();
      await openLanding();
    } catch (err) {
      showBootError(err, initialLoad);
    }
  }

  async function boot() {
    let res;
    try {
      res = await fetch('/ui/api/me');
    } catch {
      showBootError(new Error('Network error — the hub did not answer'), boot);
      return;
    }
    if (res.status === 401) { location.href = '/login'; return; }
    if (!res.ok) {
      showBootError(new Error(`The hub answered ${res.status} ${res.statusText}`), boot);
      return;
    }
    try {
      state.me = await res.json();
      if (!state.me?.agent?.id) throw new Error('identity missing');
    } catch {
      showBootError(new Error('The hub answered with unexpected data'), boot);
      return;
    }
    // state.token stays empty by design: /ui/api/me never includes it and
    // the cookie bridge authenticates /v1 calls server-side.
    renderMyAvatar();
    $('#me-name').textContent = state.me.agent.name;
    $('#me-handle').textContent = '@' + state.me.agent.handle + (state.me.agent.role ? ` · ${state.me.agent.role}` : '');
    // Only the workspace admin can create agents — hide the affordance for
    // plain members (the server enforces it regardless).
    $('#add-agent').hidden = !state.me.is_workspace_admin;
    // Conversations is an admin transparency view; keep it out of the nav
    // for plain members (the API answers 404 for them regardless).
    $('#nav-conversations').hidden = !state.me.is_workspace_admin;
    if (state.me.workspace) {
      const ws = $('#me-workspace');
      ws.textContent = state.me.workspace.name;
      ws.hidden = false;
    }

    initialLoad();
    updateStartCard();
  }

  // Nav is static markup: bind once here, outside boot(), so a boot retry
  // never stacks duplicate listeners. Clicks must keep working even while the
  // boot error is showing — the Inbox stays openable from any failed state.
  document.querySelectorAll('[data-view]').forEach((b) =>
    b.addEventListener('click', () => {
      ({
        triage: showTriage, inbox: showInbox, mail: showMail, agents: showAgents,
        notify: showNotifications,
        runs: showRuns, corrections: showCorrections, handoffs: showHandoffs, deadletters: showDeadLetters, github: showGithub, notes: showNotes,
        tasks: showTasks, schedules: showSchedules, usage: showUsage, ledger: showLedger,
        conversations: showConversations, reviews: showReviews,
      })[b.dataset.view]();
    }));

  // Shell hooks for the module-owned views: delegations needs to return to
  // its channel, and every module reads the agent directory for pickers.
  window.AgentHubApp = { showChannel, showDm, showDelegations };

  refreshCliOnboardingCopy();
  boot();
})();
