/* Handoff per-item checklist augmentation. This module intentionally observes
   the Handoffs view instead of editing handoffs.js: each rendered packet gets
   a checklist panel fetched from /v1/handoffs/{id}/items. All server-provided
   strings are assigned with textContent, never interpreted as markup. */
(() => {
  const panels = new Map();
  const addItemDrafts = new Map();
  const copyPromptEpochs = new Map();
  let pendingHandoffDraftSnapshot = null;
  let mePromise = null;
  let realtimeStarted = false;
  let visibilityObserver = null;

  const $ = (sel, root = document) => root.querySelector(sel);

  function node(tag, className, text) {
    const el = document.createElement(tag);
    if (className) el.className = className;
    if (text !== undefined) el.textContent = text ?? '';
    return el;
  }

  function button(className, text) {
    const el = node('button', className, text);
    el.type = 'button';
    return el;
  }

  function ensureStyles() {
    if ($('#handoff-items-style')) return;
    const style = document.createElement('style');
    style.id = 'handoff-items-style';
    style.textContent = `
      .hi-panel { border: 1px solid var(--border); border-radius: var(--r-lg); background: rgba(5,6,12,.28); padding: var(--sp-3); display: grid; gap: var(--sp-3); overflow: hidden; }
      .hi-panel * { min-width: 0; box-sizing: border-box; }
      .hi-head { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 8px; }
      .hi-title { color: var(--heading); font-weight: 700; font-size: var(--fs-sm); }
      .hi-badge { display: inline-flex; align-items: center; min-height: 24px; padding: 2px 9px; border-radius: 999px; border: 1px solid rgba(245,196,107,.42); background: rgba(245,196,107,.1); color: var(--gold); font-size: 11px; font-weight: 800; font-variant-numeric: tabular-nums; }
      .hi-badge.complete { border-color: rgba(52,211,153,.42); background: rgba(52,211,153,.1); color: var(--ok); }
      .hi-meter { height: 8px; border-radius: 999px; overflow: hidden; background: rgba(148,163,184,.16); border: 1px solid var(--border); }
      .hi-meter-fill { height: 100%; max-width: 100%; border-radius: inherit; background: linear-gradient(90deg, var(--gold), var(--mint)); transition: width .25s var(--ease); }
      .hi-summary { color: var(--muted); font-size: var(--fs-xs); overflow-wrap: anywhere; }
      .hi-warning { border: 1px solid rgba(245,196,107,.38); background: rgba(245,196,107,.08); color: var(--gold); border-radius: var(--r-md); padding: 8px 10px; font-size: var(--fs-xs); display: none; white-space: pre-wrap; overflow-wrap: anywhere; }
      .hi-warning:not(:empty) { display: block; }
      .hi-list { display: grid; gap: 7px; max-height: 360px; overflow-y: auto; overflow-x: hidden; padding-right: 2px; }
      .hi-item { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 8px; align-items: start; border: 1px solid var(--border); border-radius: var(--r-md); background: rgba(255,255,255,.028); padding: 8px 9px; }
      .hi-item-main { display: grid; gap: 4px; min-width: 0; }
      .hi-item-line { display: flex; align-items: center; flex-wrap: wrap; gap: 7px; min-width: 0; }
      .hi-key { color: var(--faint); font-family: var(--mono); font-size: 11px; overflow-wrap: anywhere; }
      .hi-item-title { color: var(--text); font-size: var(--fs-sm); font-weight: 650; overflow-wrap: anywhere; }
      .hi-ref, .hi-result, .hi-reason { color: var(--muted); font-size: var(--fs-xs); overflow-wrap: anywhere; white-space: pre-wrap; }
      .hi-result b, .hi-reason b { color: var(--faint); font-size: 10px; text-transform: uppercase; letter-spacing: .07em; }
      .hi-pill { display: inline-flex; align-items: center; min-height: 21px; padding: 1px 7px; border-radius: 999px; border: 1px solid var(--border); font-size: 10.5px; font-weight: 800; letter-spacing: .025em; text-transform: uppercase; }
      .hi-pill.pending { color: var(--gold); border-color: rgba(245,196,107,.42); background: rgba(245,196,107,.1); }
      .hi-pill.in_progress { color: var(--sky); border-color: rgba(125,211,252,.42); background: rgba(125,211,252,.1); }
      .hi-pill.done { color: var(--ok); border-color: rgba(52,211,153,.42); background: rgba(52,211,153,.1); }
      .hi-pill.skipped, .hi-pill.failed { color: var(--err); border-color: rgba(251,113,133,.42); background: rgba(251,113,133,.1); }
      .hi-item-actions, .hi-actions { display: flex; justify-content: flex-end; flex-wrap: wrap; gap: 6px; }
      .hi-item-actions .btn, .hi-actions .btn { min-height: 30px; padding: 0 9px; font-size: 11px; }
      .hi-add { display: grid; gap: 8px; border-top: 1px solid var(--border); padding-top: var(--sp-2); }
      .hi-add[hidden] { display: none; }
      .hi-add label { color: var(--muted); font-size: var(--fs-xs); font-weight: 650; }
      .hi-add textarea { width: 100%; min-height: 86px; resize: vertical; background: var(--bg-deep); color: var(--text); border: 1px solid var(--border); border-radius: var(--r-md); padding: 9px 10px; font: inherit; font-size: var(--fs-sm); }
      .hi-add textarea:focus { outline: none; border-color: var(--accent); box-shadow: 0 0 0 3px rgba(139,123,255,.2); }
      .hi-help { color: var(--faint); font-size: 11px; line-height: 1.4; }
      .hi-loading, .hi-error { color: var(--muted); font-size: var(--fs-sm); padding: 6px 0; }
      .hi-error { color: var(--err); }
      @media (max-width: 520px) {
        .hi-panel { padding: var(--sp-2); border-radius: var(--r-md); }
        .hi-head, .hi-actions { align-items: stretch; flex-direction: column; }
        .hi-actions .btn, .hi-item-actions .btn { flex: 1 1 auto; min-height: 36px; }
        .hi-item { grid-template-columns: 1fr; }
        .hi-item-actions { justify-content: stretch; }
        .hi-list { max-height: 300px; }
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
    const value = await res.json().catch(() => ({}));
    if (!res.ok) {
      const err = new Error(value.error?.message || `${res.status} ${res.statusText}`);
      err.status = res.status;
      err.data = value;
      throw err;
    }
    return value;
  }

  async function me() {
    if (!mePromise) {
      mePromise = fetch('/ui/api/me', { cache: 'no-store' }).then((res) => {
        if (!res.ok) throw new Error(`The hub answered ${res.status}`);
        return res.json();
      });
    }
    return mePromise;
  }

  function unresolvedText(data) {
    const missing = data.missing_items || [];
    if (!missing.length) return '';
    const names = missing.slice(0, 5).map((item) => `${item.item_key}: ${item.title}`).join('\n');
    const extra = missing.length > 5 ? `\n…and ${missing.length - 5} more` : '';
    return `${missing.length} item still unresolved:\n${names}${extra}`;
  }

  function parseItemLines(raw, existingKeys = []) {
    const usedKeys = new Set(existingKeys);
    let nextAuto = 1;
    const autoKey = () => {
      let key = `item-${String(nextAuto).padStart(2, '0')}`;
      while (usedKeys.has(key)) {
        nextAuto += 1;
        key = `item-${String(nextAuto).padStart(2, '0')}`;
      }
      usedKeys.add(key);
      nextAuto += 1;
      return key;
    };
    return raw.split('\n').map((line) => line.trim()).filter(Boolean).map((line) => {
      const parts = line.split('|').map((part) => part.trim());
      if (parts.length > 1) {
        const itemKey = parts[0] || autoKey();
        usedKeys.add(itemKey);
        return {
          item_key: itemKey,
          title: parts[1] || parts[0],
          input_ref: parts.slice(2).join(' | '),
        };
      }
      return {
        item_key: autoKey(),
        title: line,
        input_ref: /^https?:\/\//i.test(line) ? line : '',
      };
    });
  }

  function statusPill(status) {
    const safe = ['pending', 'in_progress', 'done', 'skipped', 'failed'].includes(status) ? status : 'pending';
    return node('span', `hi-pill ${safe}`, safe.replace('_', ' '));
  }

  async function reload(handoffId) {
    const [itemsData, handoffData] = await Promise.all([
      api(`/v1/handoffs/${handoffId}/items`),
      api(`/v1/handoffs/${handoffId}`),
    ]);
    return { itemsData, handoff: handoffData.handoff };
  }

  function showWarning(panel, message) {
    const box = $('.hi-warning', panel);
    if (box) box.textContent = message || '';
  }

  function checklistVisibilityObserver() {
    if (!window.IntersectionObserver) return null;
    if (!visibilityObserver) {
      const root = document.getElementById('stream');
      visibilityObserver = new IntersectionObserver((entries) => {
        entries.forEach((entry) => {
          if (!entry.isIntersecting) return;
          const panel = entry.target;
          visibilityObserver.unobserve(panel);
          const handoffId = Number(panel.dataset.handoffItemsFor || 0);
          if (handoffId && panel.isConnected) refreshPanel(handoffId, panel);
        });
      }, { root, rootMargin: '240px 0px' });
    }
    return visibilityObserver;
  }

  async function refreshPanel(handoffId, panel) {
    if (!panel.isConnected) return;
    invalidateCopyPromptState(handoffId);
    try {
      const [{ itemsData, handoff }, who] = await Promise.all([reload(handoffId), me()]);
      if (panel.isConnected) renderChecklist(panel, handoffId, itemsData, handoff, who);
    } catch (err) {
      if (!panel.isConnected) return;
      panel.replaceChildren(node('div', 'hi-error', `Checklist unavailable: ${err.message}`));
    }
  }

  async function updateItem(handoffId, item, status, panel, btn) {
    const isDone = status === 'done';
    const promptText = isDone
      ? `Result summary for ${item.item_key} (required)`
      : `Reason for ${status} ${item.item_key} (required)`;
    const answer = prompt(promptText, '');
    if (answer === null) return;
    if (!answer.trim()) {
      showWarning(panel, `${isDone ? 'Result summary' : 'Reason'} is required.`);
      return;
    }
    btn.disabled = true;
    showWarning(panel, '');
    try {
      await api(`/v1/handoffs/${handoffId}/items/${item.id}`, {
        method: 'PATCH',
        body: JSON.stringify(isDone
          ? { status, result_summary: answer.trim() }
          : { status, skip_reason: answer.trim() }),
      });
      await refreshPanel(handoffId, panel);
    } catch (err) {
      showWarning(panel, err.message);
      btn.disabled = false;
    }
  }

  const HANDOFF_DRAFT_IDS = [
    'hp-title', 'hp-target', 'hp-goal', 'hp-repo', 'hp-branch', 'hp-worktree',
    'hp-files', 'hp-tests', 'hp-blockers', 'hp-next',
  ];

  function snapshotHandoffDrafts() {
    return {
      wrap: document.querySelector('.hp-wrap'),
      fields: HANDOFF_DRAFT_IDS.map((id) => {
        const el = document.getElementById(id);
        return el ? { id, value: el.value } : null;
      }).filter(Boolean),
    };
  }

  function latestHandoffDraftValues(wrap, fields) {
    return fields.map(({ id, value }) => {
      const el = wrap?.querySelector(`#${id}`) || document.getElementById(id);
      return { id, value: el ? el.value : value };
    });
  }

  function restoreHandoffDrafts(fields) {
    fields.forEach(({ id, value }) => {
      const el = document.getElementById(id);
      if (el) el.value = value;
    });
  }

  function refreshOuterHandoffsPreservingDrafts() {
    const refresh = document.getElementById('hp-refresh');
    if (!refresh) return false;
    pendingHandoffDraftSnapshot = snapshotHandoffDrafts();
    refresh.click();
    return true;
  }

  function hideLegacyComplete(panel) {
    const card = panel.closest('[data-handoff-card]');
    const legacy = card?.querySelector('[data-hp-complete]');
    if (!legacy) return;
    legacy.hidden = true;
    legacy.style.display = 'none';
    legacy.disabled = true;
    legacy.title = 'Use Close Handoff (Complete-Checked) so unfinished checklist items cannot be bypassed.';
  }

  async function closeChecked(handoffId, panel, btn) {
    btn.disabled = true;
    showWarning(panel, '');
    try {
      await api(`/v1/handoffs/${handoffId}/complete-checked`, {
        method: 'POST',
        body: '{}',
      });
      showWarning(panel, 'Handoff completed after checklist verification.');
      addItemDrafts.delete(handoffId);
      if (!refreshOuterHandoffsPreservingDrafts()) await refreshPanel(handoffId, panel);
    } catch (err) {
      if (err.status === 409 && err.data?.error?.code === 'incomplete_handoff') {
        showWarning(panel, `Complete-Checked blocked: ${err.data.error.message}\n${unresolvedText(err.data)}`);
      } else {
        showWarning(panel, err.message);
      }
      btn.disabled = false;
    }
  }

  function appendAddItems(panel, handoffId, canAdd, existingItems) {
    if (!canAdd) return;
    const wrap = node('div', 'hi-add');
    wrap.hidden = true;
    const label = node('label', '', 'Paste required items — one per line');
    label.setAttribute('for', `hi-items-${handoffId}`);
    const area = node('textarea');
    area.id = `hi-items-${handoffId}`;
    area.value = addItemDrafts.get(handoffId) || '';
    area.addEventListener('input', () => {
      if (area.value) addItemDrafts.set(handoffId, area.value);
      else addItemDrafts.delete(handoffId);
    });
    area.placeholder = 'art-01 | Article title | https://example.test/1\nor paste plain URLs/titles, one per line';
    const help = node('div', 'hi-help', 'Format: item_key | title | input_ref. Plain lines become items automatically; paste 15 lines to create 15 required items.');
    const row = node('div', 'hi-actions');
    const cancel = button('btn', 'Cancel');
    const submit = button('btn btn-primary', 'Add items');
    row.append(cancel, submit);
    wrap.append(label, area, help, row);
    cancel.addEventListener('click', () => { wrap.hidden = true; });
    submit.addEventListener('click', async () => {
      const parsedItems = parseItemLines(area.value, existingItems.map((item) => item.item_key));
      if (!parsedItems.length) {
        showWarning(panel, 'Paste at least one item first.');
        return;
      }
      submit.disabled = true;
      showWarning(panel, '');
      try {
        await api(`/v1/handoffs/${handoffId}/items`, {
          method: 'POST',
          body: JSON.stringify({ items: parsedItems }),
        });
        area.value = '';
        addItemDrafts.delete(handoffId);
        wrap.hidden = true;
        await refreshPanel(handoffId, panel);
      } catch (err) {
        showWarning(panel, err.message);
      } finally {
        submit.disabled = false;
      }
    });
    panel.appendChild(wrap);
    return wrap;
  }

  function renderChecklist(panel, handoffId, data, handoff, who) {
    syncLegacyHandoffState(panel, handoff);
    panel.replaceChildren();
    const progress = data.progress || {};
    const items = data.items || [];
    const myId = who?.agent?.id;
    const isAdmin = !!who?.is_workspace_admin;
    const canUpdate = isAdmin || handoff.claimed_by_agent_id === myId || handoff.to_agent_id === myId;
    const canAdd = isAdmin || handoff.from_agent_id === myId;
    const canClose = isAdmin || handoff.from_agent_id === myId || handoff.claimed_by_agent_id === myId;
    if (handoff.status === 'picked_up') hideLegacyComplete(panel);

    const head = node('div', 'hi-head');
    head.appendChild(node('div', 'hi-title', 'Handoff Checklist'));
    const badge = node('span', `hi-badge${progress.is_complete ? ' complete' : ''}`, progress.label || '0 items');
    head.appendChild(badge);
    panel.appendChild(head);

    const meter = node('div', 'hi-meter');
    meter.setAttribute('role', 'progressbar');
    meter.setAttribute('aria-valuemin', '0');
    meter.setAttribute('aria-valuemax', '100');
    meter.setAttribute('aria-valuenow', String(progress.completion_pct || 0));
    const fill = node('div', 'hi-meter-fill');
    fill.style.width = `${Math.max(0, Math.min(100, progress.completion_pct || 0))}%`;
    meter.appendChild(fill);
    panel.appendChild(meter);

    const summary = `${progress.done || 0} done · ${progress.pending || 0} pending · ${progress.in_progress || 0} in progress · ${progress.skipped || 0} skipped · ${progress.failed || 0} failed`;
    panel.appendChild(node('div', 'hi-summary', summary));
    panel.appendChild(node('div', 'hi-warning'));

    const list = node('div', 'hi-list');
    if (!items.length) {
      list.appendChild(node('div', 'hi-loading', 'No required checklist items yet.'));
    }
    items.forEach((item) => {
      const row = node('div', 'hi-item');
      const main = node('div', 'hi-item-main');
      const line = node('div', 'hi-item-line');
      line.append(statusPill(item.status), node('span', 'hi-key', item.item_key), node('span', 'hi-item-title', item.title));
      main.appendChild(line);
      if (item.input_ref) main.appendChild(node('div', 'hi-ref', item.input_ref));
      if (item.result_summary) {
        const result = node('div', 'hi-result');
        result.appendChild(node('b', '', 'Result: '));
        result.appendChild(document.createTextNode(item.result_summary));
        main.appendChild(result);
      }
      if (item.skip_reason) {
        const reason = node('div', 'hi-reason');
        reason.appendChild(node('b', '', 'Reason: '));
        reason.appendChild(document.createTextNode(item.skip_reason));
        main.appendChild(reason);
      }
      row.appendChild(main);
      const actions = node('div', 'hi-item-actions');
      if (canUpdate && handoff.status !== 'completed' && ['pending', 'in_progress'].includes(item.status)) {
        const done = button('btn', 'Done');
        done.addEventListener('click', () => updateItem(handoffId, item, 'done', panel, done));
        const skip = button('btn', 'Skip');
        skip.addEventListener('click', () => updateItem(handoffId, item, 'skipped', panel, skip));
        actions.append(done, skip);
      }
      row.appendChild(actions);
      list.appendChild(row);
    });
    panel.appendChild(list);

    const actions = node('div', 'hi-actions');
    let addForm = null;
    if (canAdd && handoff.status !== 'completed') {
      if (addItemDrafts.has(handoffId)) {
        addForm = appendAddItems(panel, handoffId, canAdd, items);
        if (addForm) addForm.hidden = false;
      }
      const add = button('btn', 'Add Required Items');
      add.addEventListener('click', () => {
        if (!addForm) addForm = appendAddItems(panel, handoffId, canAdd, items);
        if (addForm) {
          addForm.hidden = !addForm.hidden;
          if (!addForm.hidden) $('textarea', addForm)?.focus();
        }
      });
      actions.appendChild(add);
    }
    if (canClose && handoff.status === 'picked_up') {
      const close = button('btn btn-primary', 'Close Handoff (Complete-Checked)');
      close.addEventListener('click', () => closeChecked(handoffId, panel, close));
      actions.appendChild(close);
    }
    if (actions.childElementCount) panel.appendChild(actions);
  }

  function notify(message, kind = 'ok') {
    const stack = $('#toast-stack');
    if (!stack) return;
    const toastEl = node('div', `toast${kind === 'err' ? ' err' : ''}`);
    toastEl.setAttribute('role', kind === 'err' ? 'alert' : 'status');
    const dot = node('span', 'toast-dot');
    dot.setAttribute('aria-hidden', 'true');
    toastEl.append(dot, node('span', '', message));
    stack.appendChild(toastEl);
    setTimeout(() => {
      toastEl.classList.add('leaving');
      setTimeout(() => toastEl.remove(), 220);
    }, 3200);
  }

  async function writeClipboard(text) {
    if (navigator.clipboard?.writeText && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return;
    }
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.inset = '0 auto auto 0';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    const ok = document.execCommand('copy');
    area.remove();
    if (!ok) throw new Error('clipboard copy failed');
  }

  function pickupPromptWithChecklist(handoff, itemsData) {
    const items = itemsData?.items || [];
    const progress = itemsData?.progress || {};
    const lines = [
      'FROZEN HANDOFF PICKUP PACKET',
      `Handoff ID: ${handoff.id}`,
      `Title: ${handoff.title}`,
      `Goal: ${handoff.goal}`,
    ];
    if (handoff.repo) lines.push(`Repo: ${handoff.repo}`);
    if (handoff.branch) lines.push(`Branch: ${handoff.branch}`);
    if (handoff.worktree_path) lines.push(`Worktree: ${handoff.worktree_path}`);
    if (handoff.files_changed?.length) {
      lines.push(`Files changed:\n${handoff.files_changed.map((file) => `- ${file}`).join('\n')}`);
    }
    if (handoff.tests_status) lines.push(`Tests status: ${handoff.tests_status}`);
    if (handoff.blockers) lines.push(`Blockers: ${handoff.blockers}`);
    if (handoff.next_step) lines.push(`Next step: ${handoff.next_step}`);
    if (handoff.status === 'open') {
      if (handoff.to_agent_id) {
        lines.push(`This handoff is open and assigned; the assigned recipient or a workspace admin can update checklist items now, and it must be picked up with POST /v1/handoffs/${handoff.id}/pickup before closing it.`);
      } else {
        lines.push(`This handoff is open and unassigned; a workspace admin can update checklist items now, or pick it up with POST /v1/handoffs/${handoff.id}/pickup to claim it before updating items or closing it.`);
      }
    }
    lines.push('', 'REQUIRED HANDOFF CHECKLIST');
    if (items.length) {
      lines.push(`Progress now: ${progress.label || `${items.length} items`}`);
      items.forEach((item) => {
        const ref = item.input_ref ? ` — ${item.input_ref}` : '';
        lines.push(`- [${item.status}] ${item.item_key}: ${item.title}${ref}`);
      });
      lines.push(
        `Update items through PATCH /v1/handoffs/${handoff.id}/items/{item_id} as each one is completed, skipped, or failed.`,
        `Close only through POST /v1/handoffs/${handoff.id}/complete-checked after every required item is resolved.`,
      );
    } else {
      lines.push(`No checklist items are currently recorded. Fetch GET /v1/handoffs/${handoff.id}/items before starting; if required items appear, process every item before closing.`);
    }
    lines.push(
      '',
      'Continue exactly from this frozen state. Do not reread the whole prior chat; inspect only the named repo/worktree/files needed to verify the state, then execute the next step. Before claiming completion, run the relevant tests and submit a Verification Proof Card with branch, commit SHA, diff stat, touched files, test command, and output excerpt.',
    );
    return lines.join('\n');
  }

  function loadPickupPrompt(handoffId) {
    return reload(handoffId).then(({ itemsData, handoff }) => pickupPromptWithChecklist(handoff, itemsData));
  }

  function copyPromptEpoch(handoffId) {
    return copyPromptEpochs.get(handoffId) || 0;
  }

  function invalidateCopyPromptState(handoffId) {
    copyPromptEpochs.set(handoffId, copyPromptEpoch(handoffId) + 1);
    document.querySelectorAll(`[data-hi-ready-copy="${handoffId}"]`).forEach((el) => el.remove());
  }

  function syncLegacyHandoffState(panel, handoff) {
    const card = panel.closest('[data-handoff-card]');
    if (!card) return;
    if (['open', 'picked_up', 'completed'].includes(handoff.status)) {
      const badge = card.querySelector('.hp-titleline .badge[class*="hp-status-"]');
      if (badge) {
        badge.className = `badge hp-status-${handoff.status}`;
        badge.replaceChildren(node('span', 'dot'), document.createTextNode(handoff.status.replace('_', ' ')));
      }
    }
    const pickup = card.querySelector('[data-hp-pickup]');
    if (pickup && handoff.status !== 'open') {
      pickup.disabled = true;
      pickup.textContent = handoff.status === 'picked_up' ? 'Already picked up' : 'Handoff completed';
      pickup.title = 'The latest live handoff state no longer allows pickup.';
    }
  }

  function writeClipboardSyncOrGesture(text) {
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.inset = '0 auto auto 0';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    let ok = false;
    try {
      ok = document.execCommand('copy');
    } catch (_) {
      ok = false;
    }
    area.remove();
    if (ok) return Promise.resolve();
    if (navigator.clipboard?.writeText && window.isSecureContext) {
      return navigator.clipboard.writeText(text);
    }
    return Promise.reject(new Error('clipboard copy failed'));
  }

  function clearReadyCopyAction(btn) {
    const card = btn.closest('[data-handoff-card]');
    card?.querySelectorAll('[data-hi-ready-copy]').forEach((el) => el.remove());
  }

  function showReadyCopyAction(handoffId, text, btn, epoch) {
    if (copyPromptEpoch(handoffId) !== epoch) return false;
    clearReadyCopyAction(btn);
    const readyBtn = button('btn btn-primary', 'Copy ready prompt');
    readyBtn.dataset.hiReadyCopy = String(handoffId);
    readyBtn.dataset.hiCopyEpoch = String(epoch);
    readyBtn.addEventListener('click', () => {
      if (copyPromptEpoch(handoffId) !== epoch) {
        readyBtn.remove();
        notify('The checklist changed before this prompt could be copied. Copy the pickup prompt again.', 'err');
        return;
      }
      readyBtn.disabled = true;
      writeClipboardSyncOrGesture(text)
        .then(() => {
          if (copyPromptEpoch(handoffId) !== epoch) {
            readyBtn.remove();
            prepareFreshReadyCopyAction(handoffId, btn);
            notify('The checklist changed while copying; the copied prompt may be outdated. Use the refreshed copy action.', 'err');
            return;
          }
          readyBtn.remove();
          notify('Pickup prompt copied with checklist');
        })
        .catch((err) => {
          if (copyPromptEpoch(handoffId) !== epoch) {
            readyBtn.remove();
            prepareFreshReadyCopyAction(handoffId, btn);
            notify('The checklist changed while copying. A fresh "Copy ready prompt" action is being prepared.', 'err');
            return;
          }
          readyBtn.disabled = false;
          notify(err?.message || 'clipboard copy failed', 'err');
        });
    });
    const host = btn.parentElement || btn.closest('[data-handoff-card]') || panels.get(handoffId);
    if (!host) return false;
    host.insertBefore(readyBtn, btn.nextSibling);
    const panel = panels.get(handoffId);
    if (panel) showWarning(panel, 'Latest prompt loaded. Click "Copy ready prompt" to copy it.');
    return true;
  }

  function prepareFreshReadyCopyAction(handoffId, btn, attempt = 0) {
    const epoch = copyPromptEpoch(handoffId);
    loadPickupPrompt(handoffId)
      .then((freshText) => {
        if (copyPromptEpoch(handoffId) !== epoch) {
          if (attempt < 2) {
            prepareFreshReadyCopyAction(handoffId, btn, attempt + 1);
            return;
          }
          const panel = panels.get(handoffId);
          if (panel) showWarning(panel, 'The checklist is still changing. Click "Copy Pickup Prompt" again after it settles.');
          return;
        }
        showReadyCopyAction(handoffId, freshText, btn, epoch);
      })
      .catch((err) => {
        const panel = panels.get(handoffId);
        if (panel) showWarning(panel, `Could not prepare the latest prompt: ${err.message}`);
      });
  }

  function copyPickupPromptWithChecklist(handoffId, btn) {
    btn.disabled = true;
    clearReadyCopyAction(btn);
    const copyEpoch = copyPromptEpoch(handoffId);
    const promptPromise = loadPickupPrompt(handoffId);
    promptPromise.then(() => {
    }).catch(() => { /* the visible copy flow reports the failure */ });

    const finish = (promise) => {
      promise
        .then(() => {
          const panel = panels.get(handoffId);
          if (copyPromptEpoch(handoffId) !== copyEpoch) {
            prepareFreshReadyCopyAction(handoffId, btn);
            if (panel) showWarning(panel, 'The checklist changed while copying. A fresh prompt is being prepared.');
            notify('The checklist changed while copying; the copied prompt may be outdated. Use the refreshed copy action.', 'err');
            return;
          }
          if (panel) showWarning(panel, '');
          notify('Pickup prompt copied with checklist');
        })
        .catch((err) => notify(err.message, 'err'))
        .finally(() => { btn.disabled = false; });
    };

    const blockedCopyFallback = (text) => {
      if (copyPromptEpoch(handoffId) !== copyEpoch) {
        prepareFreshReadyCopyAction(handoffId, btn);
        return 'The checklist changed while copying. A fresh "Copy ready prompt" action is being prepared.';
      }
      showReadyCopyAction(handoffId, text, btn, copyEpoch);
      return 'Latest prompt loaded, but the browser blocked clipboard access after fetching. Click "Copy ready prompt" to copy it.';
    };

    const fallbackCopy = () => promptPromise.then(async (text) => {
      if (copyPromptEpoch(handoffId) !== copyEpoch) {
        throw new Error(blockedCopyFallback(text));
      }
      try {
        await writeClipboard(text);
      } catch (_) {
        throw new Error(blockedCopyFallback(text));
      }
    });

    if (window.ClipboardItem && navigator.clipboard?.write) {
      let writePromise = null;
      try {
        const item = new ClipboardItem({
          'text/plain': promptPromise.then((text) => {
            if (copyPromptEpoch(handoffId) !== copyEpoch) {
              throw new Error('The checklist changed while the pickup prompt was loading.');
            }
            return new Blob([text], { type: 'text/plain' });
          }),
        });
        writePromise = navigator.clipboard.write([item]);
      } catch (_) {
        writePromise = null;
      }
      if (writePromise) {
        finish(writePromise.catch(async (err) => {
          const text = await promptPromise.catch(() => null);
          if (text) throw new Error(blockedCopyFallback(text));
          throw err;
        }));
        return;
      }
    }

    finish(fallbackCopy());
  }

  function enhanceCard(card) {
    const handoffId = Number(card.dataset.handoffCard || 0);
    if (!handoffId || card.dataset.handoffItemsEnhanced === '1') return;
    card.dataset.handoffItemsEnhanced = '1';
    ensureStyles();
    const originalCopy = $('[data-hp-copy]', card);
    if (originalCopy) {
      const copy = originalCopy.cloneNode(true);
      originalCopy.replaceWith(copy);
      copy.dataset.handoffItemsCopy = '1';
      copy.addEventListener('click', (event) => {
        event.preventDefault();
        copyPickupPromptWithChecklist(Number(copy.dataset.hpCopy || handoffId), copy);
      });
    }
    const panel = node('section', 'hi-panel');
    panel.setAttribute('aria-label', 'Handoff Checklist');
    panel.dataset.handoffItemsFor = String(handoffId);
    panel.appendChild(node('div', 'hi-loading', 'Loading checklist…'));
    const actions = $('.hp-actions', card);
    if (actions) card.insertBefore(panel, actions);
    else card.appendChild(panel);
    panels.set(handoffId, panel);
    const observer = checklistVisibilityObserver();
    if (observer) observer.observe(panel);
    else refreshPanel(handoffId, panel);
  }

  function scan() {
    if (pendingHandoffDraftSnapshot) {
      const currentWrap = document.querySelector('.hp-wrap');
      if (currentWrap && currentWrap !== pendingHandoffDraftSnapshot.wrap) {
        restoreHandoffDrafts(latestHandoffDraftValues(
          pendingHandoffDraftSnapshot.wrap,
          pendingHandoffDraftSnapshot.fields,
        ));
        pendingHandoffDraftSnapshot = null;
      }
    }
    document.querySelectorAll('[data-handoff-card]').forEach(enhanceCard);
  }

  function startRealtime() {
    if (realtimeStarted || !window.EventSource) return;
    realtimeStarted = true;
    try {
      const events = new EventSource('/v1/inbox/stream');
      events.onmessage = (event) => {
        try {
          const data = JSON.parse(event.data);
          const hid = data.type === 'handoff.item_updated'
            ? Number(data.handoff_id)
            : (data.type === 'handoff' ? Number(data.handoff?.id) : 0);
          if (!hid) return;
          const panel = panels.get(hid);
          if (panel?.isConnected) refreshPanel(hid, panel);
        } catch { /* malformed live events are ignored */ }
      };
    } catch { /* realtime is progressive enhancement; manual refresh still works */ }
  }

  const observer = new MutationObserver(scan);
  observer.observe(document.body, { childList: true, subtree: true });
  scan();
  startRealtime();
})();
