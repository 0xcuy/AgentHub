/* Task Brief & Work Trace drawer. Standalone module: it observes the task
   and handoff lists, adds actions without editing those renderers, and uses
   textContent for every user-controlled value. */
(() => {
  const state = {
    mode: null,
    taskId: null,
    handoffId: null,
    brief: null,
    scanTimer: null,
  };

  function esc(value) {
    const d = document.createElement('div');
    d.textContent = value ?? '';
    // Attribute-safe: also escape double quotes (see app.js esc).
    return d.innerHTML.replace(/"/g, '&quot;');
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

  function injectCss() {
    if (document.getElementById('btr-css')) return;
    const style = document.createElement('style');
    style.id = 'btr-css';
    style.textContent = `
      .btr-row-actions{display:flex;flex-wrap:wrap;gap:8px;margin-top:8px}.btr-open{min-height:32px;padding:0 11px;font-size:var(--fs-xs)}
      .btr-overlay{position:fixed;inset:0;z-index:70;display:grid;place-items:end center;background:rgba(3,5,12,.64);backdrop-filter:blur(10px);padding:18px}.btr-overlay[hidden]{display:none}
      .btr-panel{width:min(920px,100%);max-height:min(88vh,920px);overflow:auto;border:1px solid rgba(255,255,255,.13);border-radius:24px;background:linear-gradient(180deg,rgba(19,23,38,.96),rgba(8,11,20,.97));box-shadow:0 30px 90px rgba(0,0,0,.65);color:var(--text)}
      .btr-head{position:sticky;top:0;z-index:2;display:flex;align-items:flex-start;justify-content:space-between;gap:14px;padding:18px 20px 14px;border-bottom:1px solid var(--border);background:rgba(11,14,25,.9);backdrop-filter:blur(16px)}
      .btr-head h3{margin:0;color:var(--heading);font-family:var(--display);font-size:clamp(20px,3vw,28px);letter-spacing:-.02em;overflow-wrap:anywhere}.btr-head p{margin:4px 0 0;color:var(--muted);font-size:var(--fs-sm)}
      .btr-head-actions{display:flex;gap:8px;flex:none}.btr-body{display:grid;gap:14px;padding:18px 20px 22px}.btr-grid{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:12px}
      .btr-card{border:1px solid rgba(255,255,255,.09);border-radius:16px;background:rgba(255,255,255,.035);padding:13px;min-width:0}.btr-card h4{margin:0 0 9px;color:var(--heading);font-size:var(--fs-sm);letter-spacing:.02em}.btr-kv{display:grid;gap:7px;color:var(--muted);font-size:var(--fs-sm)}.btr-kv b{color:var(--text)}
      .btr-list{display:grid;gap:8px}.btr-item{padding:9px 10px;border:1px solid rgba(255,255,255,.065);border-radius:12px;background:rgba(0,0,0,.15);overflow-wrap:anywhere}.btr-item small{display:block;color:var(--faint);margin-top:3px}.btr-empty{color:var(--faint);font-size:var(--fs-sm)}
      .btr-trace{border:1px solid rgba(255,255,255,.09);border-radius:15px;padding:12px;background:rgba(255,255,255,.028);display:grid;gap:9px}.btr-trace-head{display:flex;justify-content:space-between;gap:8px;color:var(--muted);font-size:var(--fs-xs)}.btr-summary{margin:0;color:var(--text);overflow-wrap:anywhere}.btr-pre{margin:0;white-space:pre-wrap;overflow-wrap:anywhere;color:var(--muted);font-size:var(--fs-xs);max-height:150px;overflow:auto}.btr-chips{display:flex;flex-wrap:wrap;gap:6px}.btr-chip{max-width:100%;padding:4px 8px;border-radius:999px;border:1px solid rgba(255,255,255,.09);background:rgba(255,255,255,.045);color:var(--muted);font-size:11px;overflow-wrap:anywhere}
      .btr-form{display:grid;gap:10px}.btr-form-grid{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:10px}.btr-field{display:grid;gap:5px}.btr-field label{color:var(--muted);font-size:var(--fs-xs)}.btr-field textarea,.btr-field input{width:100%;box-sizing:border-box;border:1px solid var(--border);border-radius:11px;background:rgba(0,0,0,.2);color:var(--text);padding:9px 10px;font:inherit;min-width:0}.btr-field textarea{min-height:70px;resize:vertical}.btr-error{min-height:1.2em;margin:0;color:var(--err);font-size:var(--fs-sm)}
      @media(max-width:680px){.btr-overlay{padding:0;place-items:end stretch}.btr-panel{width:100%;max-height:94vh;border-radius:20px 20px 0 0;border-left:0;border-right:0}.btr-grid,.btr-form-grid{grid-template-columns:1fr}.btr-head{padding:14px 14px 12px}.btr-body{padding:14px}.btr-head-actions{flex-wrap:wrap;justify-content:flex-end}}
    `;
    document.head.appendChild(style);
  }

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function ensurePanel() {
    let overlay = document.getElementById('btr-overlay');
    if (overlay) return overlay;
    overlay = document.createElement('div');
    overlay.id = 'btr-overlay';
    overlay.className = 'btr-overlay';
    overlay.hidden = true;
    overlay.innerHTML = `
      <section class="btr-panel" role="dialog" aria-modal="true" aria-labelledby="btr-title">
        <div class="btr-head">
          <div style="min-width:0"><h3 id="btr-title">Brief & Work Trace</h3><p id="btr-subtitle"></p></div>
          <div class="btr-head-actions"><button type="button" class="btn" id="btr-copy">Copy Full Brief</button><button type="button" class="btn btn-ghost" id="btr-close">Close</button></div>
        </div>
        <div class="btr-body">
          <div class="btr-grid">
            <section class="btr-card"><h4>Task summary</h4><div class="btr-kv" id="btr-task"></div></section>
            <section class="btr-card"><h4>Budget & guard</h4><div class="btr-kv" id="btr-budget"></div></section>
          </div>
          <div class="btr-grid">
            <section class="btr-card"><h4>Active file locks</h4><div class="btr-list" id="btr-locks"></div></section>
            <section class="btr-card"><h4>Related memories</h4><div class="btr-list" id="btr-memories"></div></section>
          </div>
          <div class="btr-grid">
            <section class="btr-card"><h4>Recent thread</h4><div class="btr-list" id="btr-thread"></div></section>
            <section class="btr-card"><h4>Approvals & handoffs</h4><div class="btr-list" id="btr-related"></div></section>
          </div>
          <section class="btr-card"><h4>Work Trace timeline</h4><div class="btr-list" id="btr-traces"></div></section>
          <section class="btr-card"><h4>Attach Work Trace</h4>
            <form class="btr-form" id="btr-form">
              <div class="btr-field"><label for="btr-summary">Summary *</label><textarea id="btr-summary" required maxlength="4000" placeholder="What was done, what is true now?"></textarea></div>
              <div class="btr-form-grid">
                <div class="btr-field"><label for="btr-files">Files read — one per line</label><textarea id="btr-files" placeholder="src/api/briefs.rs"></textarea></div>
                <div class="btr-field"><label for="btr-commands">Commands — cmd | exit | note</label><textarea id="btr-commands" placeholder="cargo test | 0 | all passed"></textarea></div>
                <div class="btr-field"><label for="btr-decisions">Decisions — one per line</label><textarea id="btr-decisions"></textarea></div>
                <div class="btr-field"><label for="btr-failed">Failed attempts — one per line</label><textarea id="btr-failed"></textarea></div>
              </div>
              <div class="btr-field"><label for="btr-next">Next hypothesis</label><input id="btr-next" maxlength="2000"></div>
              <p class="btr-error" id="btr-error" role="alert"></p>
              <div style="display:flex;justify-content:flex-end"><button class="btn btn-primary" type="submit" id="btr-submit">Attach Work Trace</button></div>
            </form>
          </section>
        </div>
      </section>`;
    document.body.appendChild(overlay);
    overlay.querySelector('#btr-close').addEventListener('click', closePanel);
    overlay.addEventListener('click', (event) => { if (event.target === overlay) closePanel(); });
    overlay.querySelector('#btr-copy').addEventListener('click', copyBrief);
    overlay.querySelector('#btr-form').addEventListener('submit', submitTrace);
    return overlay;
  }

  function closePanel() {
    const overlay = document.getElementById('btr-overlay');
    if (overlay) overlay.hidden = true;
  }

  function setKv(box, rows) {
    box.replaceChildren();
    rows.forEach(([label, value]) => {
      const row = el('div');
      row.append(el('span', '', `${label}: `));
      row.append(el('b', '', value ?? '—'));
      box.appendChild(row);
    });
  }

  function fillSimpleList(box, items, render) {
    box.replaceChildren();
    if (!items.length) {
      box.appendChild(el('div', 'btr-empty', 'No data.'));
      return;
    }
    items.forEach((item) => render(box, item));
  }

  function simpleItem(box, title, meta) {
    const item = el('div', 'btr-item');
    item.appendChild(el('div', '', title));
    if (meta) item.appendChild(el('small', '', meta));
    box.appendChild(item);
  }

  function fmtMoney(value) {
    return typeof value === 'number' ? `$${value.toFixed(4)}` : '—';
  }

  function renderTraces(box, traces) {
    box.replaceChildren();
    if (!traces.length) {
      box.appendChild(el('div', 'btr-empty', 'No work traces yet.'));
      return;
    }
    traces.forEach((trace) => {
      const card = el('article', 'btr-trace');
      const head = el('div', 'btr-trace-head');
      head.appendChild(el('span', '', `@${trace.agent_handle || trace.agent_id}`));
      head.appendChild(el('time', '', trace.created_at ? new Date(trace.created_at * 1000).toLocaleString() : ''));
      card.appendChild(head);
      card.appendChild(el('p', 'btr-summary', trace.summary || ''));
      const files = Array.isArray(trace.files_read) ? trace.files_read : [];
      if (files.length) {
        const label = el('small', '', 'Files read');
        const chips = el('div', 'btr-chips');
        files.forEach((file) => chips.appendChild(el('span', 'btr-chip', file)));
        card.append(label, chips);
      }
      const commands = Array.isArray(trace.commands_run) ? trace.commands_run : [];
      if (commands.length) {
        card.appendChild(el('small', '', 'Commands run'));
        card.appendChild(el('pre', 'btr-pre', commands.map((cmd) => `$ ${cmd.cmd}\nexit ${cmd.exit_code}${cmd.note ? ` — ${cmd.note}` : ''}`).join('\n\n')));
      }
      [['decisions', 'Decisions'], ['failed_attempts', 'Failed attempts']].forEach(([key, labelText]) => {
        const values = Array.isArray(trace[key]) ? trace[key] : [];
        if (!values.length) return;
        card.appendChild(el('small', '', labelText));
        const list = el('ul');
        values.forEach((value) => list.appendChild(el('li', '', value)));
        card.appendChild(list);
      });
      if (trace.next_hypothesis) {
        card.appendChild(el('small', '', 'Next hypothesis'));
        card.appendChild(el('p', 'btr-summary', trace.next_hypothesis));
      }
      box.appendChild(card);
    });
  }

  function renderTaskBrief(brief) {
    state.brief = brief;
    const overlay = ensurePanel();
    overlay.querySelector('#btr-title').textContent = 'Task Brief & Work Trace';
    overlay.querySelector('#btr-subtitle').textContent = brief.task?.title || `Task #${state.taskId}`;
    setKv(overlay.querySelector('#btr-task'), [
      ['Task', `#${brief.task?.id ?? state.taskId}`],
      ['Status', brief.task?.status],
      ['Assignee', brief.task?.assigned_to_handle ? `@${brief.task.assigned_to_handle}` : 'unassigned'],
      ['Created by', brief.task?.created_by_handle ? `@${brief.task.created_by_handle}` : '—'],
      ['Proof', brief.task?.proof_summary || '—'],
      ['Description', brief.task?.description || '—'],
    ]);
    const budget = brief.budget || {};
    setKv(overlay.querySelector('#btr-budget'), [
      ['Agent', budget.agent_handle ? `@${budget.agent_handle}` : '—'],
      ['Circuit', budget.circuit_state || 'closed'],
      ['24h cost', fmtMoney(budget.cost_24h_usd)],
      ['Today cost', fmtMoney(budget.today_cost_usd)],
      ['Remaining', fmtMoney(budget.remaining_budget_usd)],
      ['Daily budget', fmtMoney(budget.daily_budget_usd)],
    ]);
    fillSimpleList(overlay.querySelector('#btr-locks'), brief.active_locks || [], (box, lock) =>
      simpleItem(box, `${lock.repo}:${lock.path_pattern}`, `@${lock.agent_handle} · expires ${lock.expires_at}${lock.reason ? ` · ${lock.reason}` : ''}`));
    fillSimpleList(overlay.querySelector('#btr-memories'), brief.related_memories || [], (box, memory) =>
      simpleItem(box, memory.content || memory.summary || 'memory', `${memory.kind || 'memory'} · @${memory.agent_handle || memory.agent_id || 'agent'}`));
    fillSimpleList(overlay.querySelector('#btr-thread'), brief.recent_thread || [], (box, message) =>
      simpleItem(box, message.body || '', `#${message.channel_name || message.channel_id} · @${message.sender_handle}`));
    const relatedBox = overlay.querySelector('#btr-related');
    relatedBox.replaceChildren();
    const approvals = brief.approvals?.approvals || [];
    const triage = brief.approvals?.triage_items || [];
    const handoffs = brief.handoffs || [];
    const proofs = brief.proofs || [];
    if (!approvals.length && !triage.length && !handoffs.length && !proofs.length) relatedBox.appendChild(el('div', 'btr-empty', 'No related records.'));
    approvals.forEach((item) => simpleItem(relatedBox, `[approval] ${item.action}`, `${item.status} · ${item.risk_level} · @${item.agent_handle}`));
    triage.forEach((item) => simpleItem(relatedBox, `[triage] ${item.title}`, `${item.status} · ${item.risk_level} · @${item.agent_handle}`));
    handoffs.forEach((item) => simpleItem(relatedBox, `[handoff] ${item.title}`, `${item.status} · ${item.branch || item.repo || ''}`));
    proofs.forEach((item) => simpleItem(relatedBox, `[proof] ${item.title}`, `${item.review_status} · ${item.branch || item.repo || ''}`));
    renderTraces(overlay.querySelector('#btr-traces'), brief.traces || []);
  }

  async function renderHandoffTrace(id) {
    const [handoffValue, traceValue] = await Promise.all([
      api(`/v1/handoffs/${id}`).catch(() => null),
      api(`/v1/handoffs/${id}/trace`),
    ]);
    const handoff = handoffValue?.handoff || handoffValue || {};
    const traces = traceValue?.traces || [];
    state.brief = { handoff, traces };
    const overlay = ensurePanel();
    overlay.querySelector('#btr-title').textContent = 'Handoff Work Trace';
    overlay.querySelector('#btr-subtitle').textContent = handoff.title || `Handoff #${id}`;
    setKv(overlay.querySelector('#btr-task'), [
      ['Handoff', `#${id}`],
      ['Status', handoff.status || '—'],
      ['Repo', handoff.repo || '—'],
      ['Branch', handoff.branch || '—'],
      ['Goal', handoff.goal || '—'],
      ['Next step', handoff.next_step || '—'],
    ]);
    setKv(overlay.querySelector('#btr-budget'), [['Scope', 'Handoff traces'], ['Budget', 'Open the owning task brief for budget details']]);
    fillSimpleList(overlay.querySelector('#btr-locks'), [], () => {});
    fillSimpleList(overlay.querySelector('#btr-memories'), [], () => {});
    fillSimpleList(overlay.querySelector('#btr-thread'), [], () => {});
    fillSimpleList(overlay.querySelector('#btr-related'), [], () => {});
    renderTraces(overlay.querySelector('#btr-traces'), traces);
  }

  async function openTaskBrief(id) {
    state.mode = 'task';
    state.taskId = Number(id);
    state.handoffId = null;
    const overlay = ensurePanel();
    overlay.hidden = false;
    overlay.querySelector('#btr-title').textContent = 'Loading brief…';
    try {
      renderTaskBrief(await api(`/v1/tasks/${state.taskId}/brief`));
    } catch (error) {
      overlay.querySelector('#btr-subtitle').textContent = error.message;
    }
  }

  async function openHandoffTrace(id) {
    state.mode = 'handoff';
    state.handoffId = Number(id);
    state.taskId = null;
    const overlay = ensurePanel();
    overlay.hidden = false;
    overlay.querySelector('#btr-title').textContent = 'Loading handoff trace…';
    try {
      await renderHandoffTrace(state.handoffId);
    } catch (error) {
      overlay.querySelector('#btr-subtitle').textContent = error.message;
    }
  }

  function lines(id) {
    return (document.getElementById(id)?.value || '').split('\n').map((line) => line.trim()).filter(Boolean);
  }

  function parseCommands() {
    return lines('btr-commands').map((line) => {
      const parts = line.split('|').map((part) => part.trim());
      const exit = Number.parseInt(parts[1] || '0', 10);
      return { cmd: parts[0] || '', exit_code: Number.isFinite(exit) ? exit : 0, note: parts.slice(2).join(' | ') || '' };
    }).filter((cmd) => cmd.cmd);
  }

  async function submitTrace(event) {
    event.preventDefault();
    const button = document.getElementById('btr-submit');
    const error = document.getElementById('btr-error');
    error.textContent = '';
    const payload = {
      summary: document.getElementById('btr-summary').value,
      files_read: lines('btr-files'),
      commands_run: parseCommands(),
      decisions: lines('btr-decisions'),
      failed_attempts: lines('btr-failed'),
      next_hypothesis: document.getElementById('btr-next').value,
    };
    const path = state.mode === 'handoff'
      ? `/v1/handoffs/${state.handoffId}/trace`
      : `/v1/tasks/${state.taskId}/traces`;
    button.disabled = true;
    try {
      await api(path, { method: 'POST', body: JSON.stringify(payload) });
      event.target.reset();
      if (state.mode === 'handoff') await renderHandoffTrace(state.handoffId);
      else renderTaskBrief(await api(`/v1/tasks/${state.taskId}/brief`));
    } catch (err) {
      error.textContent = err.message;
    } finally {
      button.disabled = false;
    }
  }

  async function copyBrief() {
    const button = document.getElementById('btr-copy');
    const text = JSON.stringify(state.brief || {}, null, 2);
    try {
      await navigator.clipboard.writeText(text);
      button.textContent = 'Copied';
      setTimeout(() => { button.textContent = 'Copy Full Brief'; }, 1200);
    } catch {
      button.textContent = 'Copy failed';
      setTimeout(() => { button.textContent = 'Copy Full Brief'; }, 1200);
    }
  }

  function taskIdFromRow(row) {
    const subs = Array.from(row.querySelectorAll('.task-sub'));
    for (const sub of subs) {
      const match = (sub.textContent || '').match(/#(\d+)/);
      if (match) return Number(match[1]);
    }
    return null;
  }

  function addTaskButtons() {
    document.querySelectorAll('.task-row').forEach((row) => {
      if (row.querySelector('[data-btr-task]')) return;
      const id = taskIdFromRow(row);
      const main = row.querySelector('.task-main') || row;
      if (!id) return;
      const holder = el('div', 'btr-row-actions');
      const button = el('button', 'btn btr-open', 'View Brief & Trace');
      button.type = 'button';
      button.dataset.btrTask = String(id);
      button.addEventListener('click', () => openTaskBrief(id));
      holder.appendChild(button);
      main.appendChild(holder);
    });
  }

  function addHandoffButtons() {
    document.querySelectorAll('[data-handoff-card]').forEach((card) => {
      if (card.querySelector('[data-btr-handoff]')) return;
      const id = Number(card.dataset.handoffCard);
      const actions = card.querySelector('.hp-actions');
      if (!id || !actions) return;
      const button = el('button', 'btn', 'View Brief & Trace');
      button.type = 'button';
      button.dataset.btrHandoff = String(id);
      button.addEventListener('click', () => openHandoffTrace(id));
      actions.prepend(button);
    });
  }

  function scan() {
    if (!document.body) return;
    injectCss();
    addTaskButtons();
    addHandoffButtons();
  }

  function boot() {
    scan();
    const observer = new MutationObserver(() => {
      clearTimeout(state.scanTimer);
      state.scanTimer = setTimeout(scan, 80);
    });
    observer.observe(document.body, { childList: true, subtree: true });
  }

  window.AgentHubBriefs = { scan, openTaskBrief, openHandoffTrace };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot, { once: true });
  else boot();
})();
