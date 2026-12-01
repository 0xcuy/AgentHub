/* Line-by-line work reviews (item 14): store an agent's work product,
   comment on any line, then push the collected feedback to the agent as a
   DM — through the same inbox receipt + webhook wake path the agent already
   listens on. Rendered from the /v1/reviews family. */
(() => {
  const state = {
    activeFn: () => true,
    reviews: [],
    open: null, // { review, lines, content }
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
    if ($('#reviews-style')) return;
    const style = document.createElement('style');
    style.id = 'reviews-style';
    style.textContent = `
      .rv-wrap { max-width: 1000px; margin: 0 auto; width: 100%; min-width: 0; display: grid; gap: var(--sp-4); }
      .rv-wrap * { min-width: 0; box-sizing: border-box; }
      .rv-card { border: 1px solid var(--border); border-radius: var(--r-xl); background: linear-gradient(180deg, rgba(255,255,255,.052), rgba(255,255,255,.026)); box-shadow: 0 18px 50px -30px rgba(0,0,0,.75); padding: var(--sp-4); display: grid; gap: var(--sp-3); }
      .rv-head { display: flex; align-items: flex-start; justify-content: space-between; gap: var(--sp-3); flex-wrap: wrap; }
      .rv-head h2, .rv-head h3 { margin: 0; color: var(--heading); font-family: var(--display); letter-spacing: -.01em; }
      .rv-head p { margin: 4px 0 0; color: var(--muted); font-size: var(--fs-sm); }
      .rv-back { min-height: 34px; padding: 0 12px; font-size: var(--fs-xs); }
      .rv-list { display: grid; gap: var(--sp-2); }
      .rv-row { display: flex; align-items: center; gap: 10px; width: 100%; text-align: left; padding: var(--sp-3); border: 1px solid var(--border); border-radius: var(--r-lg); background: rgba(5,6,12,.28); color: var(--text); cursor: pointer; font: inherit; min-height: 52px; }
      .rv-row:hover { border-color: var(--border-strong); background: var(--surface-hover); }
      .rv-row .grow { flex: 1; min-width: 0; }
      .rv-row b { color: var(--heading); }
      .rv-row .meta { display: block; color: var(--faint); font-size: var(--fs-xs); margin-top: 2px; }
      .rv-badge { padding: 2px 9px; border-radius: 999px; font-size: var(--fs-xs); font-weight: 700; border: 1px solid transparent; flex: none; }
      .rv-badge-open { color: #7dd3fc; background: rgba(125,211,252,.1); border-color: rgba(125,211,252,.38); }
      .rv-badge-sent { color: #34d399; background: rgba(52,211,153,.1); border-color: rgba(52,211,153,.38); }
      .rv-form { display: grid; gap: var(--sp-2); border-top: 1px solid var(--border); padding-top: var(--sp-3); }
      .rv-form label { color: var(--muted); font-size: var(--fs-xs); font-weight: 700; letter-spacing: .04em; text-transform: uppercase; }
      .rv-form input, .rv-form select, .rv-form textarea { background: var(--bg-deepest, var(--bg-deep)); border: 1px solid var(--border); border-radius: var(--r-lg); color: var(--text); font: inherit; font-size: var(--fs-sm); padding: 9px 12px; box-shadow: inset 0 1px 3px rgba(0,0,0,.35); }
      .rv-form textarea { min-height: 90px; resize: vertical; font-family: var(--mono); font-size: 12.5px; line-height: 1.55; }
      .rv-field { display: grid; gap: 6px; }
      .rv-form-row { display: flex; gap: var(--sp-2); flex-wrap: wrap; align-items: end; }
      .rv-form-row .rv-field { flex: 1; min-width: 170px; }
      .rv-msg { margin: 0; min-height: 1.2em; color: var(--err); font-size: var(--fs-xs); }
      .rv-msg:empty { display: none; }
      /* line-by-line table */
      .rv-lines { display: grid; gap: 1px; background: var(--border); border: 1px solid var(--border); border-radius: var(--r-lg); overflow: hidden; }
      .rv-line { display: grid; grid-template-columns: 44px minmax(0, 1fr); background: rgba(5,6,12,.5); }
      .rv-line-no { color: var(--faint); font-family: var(--mono); font-size: 11.5px; text-align: right; padding: 7px 8px; user-select: none; }
      .rv-line-body { padding: 7px 10px; font-family: var(--mono); font-size: 12.5px; line-height: 1.55; white-space: pre-wrap; word-break: break-word; color: var(--text); }
      .rv-line.has-comment .rv-line-body { background: rgba(139,123,255,.09); }
      .rv-line-comment { grid-column: 1 / -1; padding: 6px 10px 9px; background: rgba(139,123,255,.06); border-top: 1px dashed rgba(139,123,255,.3); display: grid; gap: 6px; }
      .rv-line-comment .existing { margin: 0; color: var(--muted); font-size: var(--fs-xs); white-space: pre-wrap; }
      .rv-line-comment .existing b { color: var(--heading); }
      .rv-comment-row { display: flex; gap: 6px; flex-wrap: wrap; }
      .rv-comment-row input { flex: 1; min-width: 140px; background: var(--bg-deep); border: 1px solid var(--border); border-radius: var(--r-md); color: var(--text); font: inherit; font-size: var(--fs-xs); padding: 6px 9px; }
      .rv-comment-row .btn { min-height: 32px; padding: 0 10px; font-size: var(--fs-xs); }
      .rv-send-row { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
      .rv-send-row input { flex: 1; min-width: 200px; background: var(--bg-deep); border: 1px solid var(--border); border-radius: var(--r-lg); color: var(--text); font: inherit; font-size: var(--fs-sm); padding: 9px 12px; }
      .rv-empty { text-align: center; color: var(--muted); padding: var(--sp-7) var(--sp-4); border: 1px dashed var(--border); border-radius: var(--r-lg); }
      .rv-empty b { display: block; color: var(--heading); font-family: var(--display); margin-bottom: 4px; }
      @media (max-width: 640px) {
        .rv-card { padding: var(--sp-3); }
        .rv-line { grid-template-columns: 30px minmax(0, 1fr); }
        .rv-line-no { padding: 7px 4px 7px 6px; }
        .rv-line-body { padding: 7px 6px; }
      }
    `;
    document.head.appendChild(style);
  }

  function agentOptions(agents, selectedId) {
    return (agents || [])
      .filter((a) => a.id && a.handle)
      .map((a) => `<option value="${a.id}" ${a.id === selectedId ? 'selected' : ''}>${esc(a.name)} (@${esc(a.handle)})</option>`)
      .join('');
  }

  function renderList() {
    const root = stream();
    if (!root) return;
    root.textContent = '';
    const wrap = el('div', 'rv-wrap');
    const card = el('section', 'rv-card');
    const head = el('div', 'rv-head');
    const titleBox = el('div');
    titleBox.appendChild(el('h2', '', 'Work Reviews'));
    titleBox.appendChild(el('p', '', 'Review an agent\'s work line by line, then send the feedback straight back to the agent.'));
    head.appendChild(titleBox);
    card.appendChild(head);

    if (!state.reviews.length) {
      card.appendChild(el('div', 'rv-empty', 'No reviews yet. Paste an agent\'s work below to open one.'));
    } else {
      const list = el('div', 'rv-list');
      for (const r of state.reviews) {
        const row = el('button', 'rv-row');
        row.type = 'button';
        row.innerHTML = `
          <span class="grow"><b>${esc(r.title)}</b>
            <span class="meta">@${esc(r.agent_handle)} · ${r.line_count} lines · ${r.comment_count} comment(s) · ${esc(when(r.created_at))}</span></span>
          <span class="rv-badge rv-badge-${esc(r.status)}">${esc(r.status)}</span>`;
        row.addEventListener('click', () => openReview(r.id));
        list.appendChild(row);
      }
      card.appendChild(list);
    }

    // Create form
    const form = el('form', 'rv-form');
    const row = el('div', 'rv-form-row');
    const agentField = el('div', 'rv-field');
    const agentLabel = el('label', '', 'Agent');
    agentLabel.htmlFor = 'rv-agent-select';
    const agentSelect = el('select');
    agentSelect.id = 'rv-agent-select';
    agentSelect.innerHTML = agentOptions(window.AgentHubAgentsList || []);
    agentField.appendChild(agentLabel);
    agentField.appendChild(agentSelect);
    const titleField = el('div', 'rv-field');
    const titleLabel = el('label', '', 'Title');
    titleLabel.htmlFor = 'rv-title-input';
    const titleInput = el('input');
    titleInput.id = 'rv-title-input';
    titleInput.placeholder = 'Review of PR #42 refactor';
    titleInput.maxLength = 200;
    titleField.appendChild(titleLabel);
    titleField.appendChild(titleInput);
    row.appendChild(agentField);
    row.appendChild(titleField);
    form.appendChild(row);
    const contentField = el('div', 'rv-field');
    const contentLabel = el('label', '', 'Work product (paste the diff, file or transcript)');
    contentLabel.htmlFor = 'rv-content-input';
    const contentInput = el('textarea');
    contentInput.id = 'rv-content-input';
    contentInput.placeholder = 'Paste the agent\'s work here…';
    contentField.appendChild(contentLabel);
    contentField.appendChild(contentInput);
    form.appendChild(contentField);
    const actionsRow = el('div', 'rv-send-row');
    const submit = el('button', 'btn btn-primary', 'Open review');
    submit.type = 'submit';
    submit.style.minHeight = '40px';
    actionsRow.appendChild(submit);
    form.appendChild(actionsRow);
    const msg = el('p', 'rv-msg');
    msg.id = 'rv-msg';
    form.appendChild(msg);
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      msg.textContent = '';
      const agentId = Number(agentSelect.value);
      const title = titleInput.value.trim();
      const content = contentInput.value;
      if (!agentId || !title || !content.trim()) {
        msg.textContent = 'Pick an agent, give a title and paste the work.';
        return;
      }
      submit.disabled = true;
      try {
        const v = await api('/v1/reviews', {
          method: 'POST',
          body: JSON.stringify({ agent_id: agentId, title, content }),
        });
        contentInput.value = '';
        titleInput.value = '';
        await openReview(v.review.id);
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

  function renderOpen() {
    const root = stream();
    if (!root || !state.open) return;
    const { review, lines, content } = state.open;
    root.textContent = '';
    const wrap = el('div', 'rv-wrap');

    const card = el('section', 'rv-card');
    const head = el('div', 'rv-head');
    const titleBox = el('div');
    titleBox.appendChild(el('h2', '', review.title));
    titleBox.appendChild(el('p', '', `Reviewing @${review.agent_handle} · ${lines.length} line comment(s) · status: ${review.status}`));
    head.appendChild(titleBox);
    const back = el('button', 'btn rv-back', '← All reviews');
    back.type = 'button';
    back.addEventListener('click', async () => { state.open = null; renderList(); await load(); });
    head.appendChild(back);
    card.appendChild(head);

    const commentByLine = new Map(lines.map((l) => [l.line_no, l]));
    const linesBox = el('div', 'rv-lines');
    // The server counts lines with lines().count(); a trailing newline does
    // not open a phantom extra row, so strip exactly one before splitting.
    const srcLines = (content.endsWith('\n') ? content.slice(0, -1) : content).split('\n');
    srcLines.forEach((text, i) => {
      const no = i + 1;
      const existing = commentByLine.get(no);
      const rowEl = el('div', `rv-line${existing ? ' has-comment' : ''}`);
      const noEl = el('span', 'rv-line-no', String(no));
      const bodyEl = el('span', 'rv-line-body', text || ' ');
      rowEl.appendChild(noEl);
      rowEl.appendChild(bodyEl);
      if (review.status !== 'sent') {
        bodyEl.addEventListener('click', () => {
          const open = rowEl.querySelector('.rv-line-comment');
          if (open) { open.remove(); return; }
          const box = el('div', 'rv-line-comment');
          if (existing) {
            box.appendChild(el('p', 'existing', `@${existing.author_handle}: ${existing.comment}`));
          }
          const inputRow = el('div', 'rv-comment-row');
          const input = el('input');
          input.placeholder = existing ? 'Replace this comment…' : 'Comment on this line…';
          input.maxLength = 2000;
          const save = el('button', 'btn', existing ? 'Update' : 'Comment');
          save.type = 'button';
          save.addEventListener('click', async () => {
            const comment = input.value.trim();
            if (!comment) return;
            try {
              const v = await api(`/v1/reviews/${review.id}/lines`, {
                method: 'POST',
                body: JSON.stringify({ line_no: no, comment }),
              });
              state.open.lines = v.lines || [];
              renderOpen();
            } catch (err) {
              const m = $('#rv-msg');
              if (m) m.textContent = err.message;
            }
          });
          inputRow.appendChild(input);
          inputRow.appendChild(save);
          box.appendChild(inputRow);
          if (existing) {
            const del = el('button', 'btn btn-ghost', 'Remove comment');
            del.type = 'button';
            del.addEventListener('click', async () => {
              try {
                const v = await api(`/v1/reviews/${review.id}/lines/${no}`, { method: 'DELETE' });
                state.open.lines = v.lines || [];
                renderOpen();
              } catch (err) {
                const m = $('#rv-msg');
                if (m) m.textContent = err.message;
              }
            });
            box.appendChild(del);
          }
          rowEl.appendChild(box);
          input.focus();
        });
        bodyEl.title = 'Click to comment on this line';
        bodyEl.style.cursor = 'pointer';
      }
      if (existing) {
        const box = el('div', 'rv-line-comment');
        const p = el('p', 'existing');
        p.innerHTML = `<b>@${esc(existing.author_handle)}</b>: ${esc(existing.comment)}`;
        box.appendChild(p);
        rowEl.appendChild(box);
      }
      linesBox.appendChild(rowEl);
    });
    card.appendChild(linesBox);

    if (review.status === 'open') {
      const sendRow = el('div', 'rv-send-row');
      const note = el('input');
      note.id = 'rv-note-input';
      note.placeholder = 'Overall note (optional)…';
      note.maxLength = 2000;
      const send = el('button', 'btn btn-primary', 'Send feedback to agent');
      send.type = 'button';
      send.addEventListener('click', async () => {
        const m = $('#rv-msg');
        try {
          const body = { };
          const noteText = note.value.trim();
          if (noteText) body.note = noteText;
          await api(`/v1/reviews/${review.id}/send`, {
            method: 'POST',
            body: JSON.stringify(body),
          });
          await openReview(review.id);
        } catch (err) {
          if (m) m.textContent = err.message;
        }
      });
      sendRow.appendChild(note);
      sendRow.appendChild(send);
      card.appendChild(sendRow);
    } else {
      card.appendChild(el('p', 'rv-msg', `Sent ${review.sent_at ? when(review.sent_at) : ''} — the agent received the feedback as a DM.`));
    }
    const msg = el('p', 'rv-msg');
    msg.id = 'rv-msg';
    card.appendChild(msg);

    wrap.appendChild(card);
    root.appendChild(wrap);
  }

  async function openReview(id) {
    try {
      const v = await api(`/v1/reviews/${id}`);
      state.open = { review: v.review, lines: v.lines || [], content: v.content || '' };
      renderOpen();
    } catch (err) {
      const root = stream();
      if (root) {
        root.textContent = '';
        const card = el('section', 'rv-card');
        card.appendChild(el('h2', '', 'Work Reviews'));
        card.appendChild(el('p', '', `Could not open the review: ${err.message}`));
        root.appendChild(el('div', 'rv-wrap')).appendChild(card);
      }
    }
  }

  async function load() {
    try {
      const v = await api('/v1/reviews');
      state.reviews = v.reviews || [];
      if (!state.open) renderList();
    } catch (err) {
      const root = stream();
      if (root && !state.open) {
        root.textContent = '';
        const card = el('section', 'rv-card');
        card.appendChild(el('h2', '', 'Work Reviews'));
        card.appendChild(el('p', '', `Could not load reviews: ${err.message}`));
        root.appendChild(el('div', 'rv-wrap')).appendChild(card);
      }
    }
  }

  async function show(opts = {}) {
    state.activeFn = opts.active || (() => true);
    state.open = null;
    ensureStyles();
    renderList();
    await load();
  }

  window.AgentHubReviews = { show };
})();
