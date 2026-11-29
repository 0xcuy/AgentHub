/* Costs & Guard dashboard. Loaded before app.js; app.js supplies the host
   object (api helper, session state, escaping and toast primitives) whenever
   the view opens so this module never needs bearer tokens or globals. */
(() => {
  const css = `
    .usage-wrap { width: min(1080px, 100%); margin: 0 auto; padding-bottom: var(--sp-6); }
    .usage-kpis { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: var(--sp-3); margin-bottom: var(--sp-4); }
    .usage-kpi, .usage-card, .usage-models { min-width: 0; border: 1px solid var(--border); border-radius: var(--r-xl); background: rgba(12, 14, 24, .46); box-shadow: 0 18px 44px -28px rgba(0,0,0,.75); }
    .usage-kpi { padding: var(--sp-4); }
    .usage-kpi span { display: block; color: var(--faint); font-size: var(--fs-xs); text-transform: uppercase; letter-spacing: .09em; margin-bottom: 6px; }
    .usage-kpi b { color: var(--heading); font-family: var(--display); font-size: clamp(22px, 3vw, 31px); letter-spacing: -.02em; overflow-wrap: anywhere; }
    .usage-kpi small { display: block; color: var(--muted); margin-top: 4px; font-size: var(--fs-xs); }
    .usage-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--sp-3); }
    .usage-card { padding: var(--sp-4); overflow: hidden; }
    .usage-agent-head { display: flex; align-items: center; gap: var(--sp-3); min-width: 0; }
    .usage-agent-head .grow { flex: 1; min-width: 0; }
    .usage-agent-head b { display: block; color: var(--heading); font-size: var(--fs-md); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
    .usage-agent-head span.sub { display: block; color: var(--faint); font-size: var(--fs-xs); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
    .usage-status { flex: none; display: inline-flex; align-items: center; gap: 5px; padding: 3px 8px; border-radius: 999px; font-size: 10.5px; font-weight: 800; letter-spacing: .06em; text-transform: uppercase; border: 1px solid rgba(52,211,153,.35); color: var(--ok); background: rgba(52,211,153,.09); }
    .usage-status.open { border-color: rgba(251,113,133,.55); color: var(--err); background: rgba(251,113,133,.12); }
    .usage-metrics { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 8px; margin: var(--sp-3) 0; }
    .usage-metrics div { min-width: 0; padding: 8px; border-radius: var(--r-md); background: rgba(5,6,12,.38); border: 1px solid rgba(255,255,255,.045); }
    .usage-metrics span { display: block; color: var(--faint); font-size: 10.5px; }
    .usage-metrics b { display: block; color: var(--text); font-size: var(--fs-sm); margin-top: 2px; overflow-wrap: anywhere; }
    .usage-progress-head { display: flex; justify-content: space-between; gap: var(--sp-2); color: var(--muted); font-size: var(--fs-xs); margin-bottom: 6px; }
    .usage-progress { height: 9px; overflow: hidden; border-radius: 999px; background: rgba(255,255,255,.07); border: 1px solid rgba(255,255,255,.055); }
    .usage-progress i { display: block; height: 100%; width: 0; max-width: 100%; border-radius: inherit; background: linear-gradient(90deg, var(--mint), var(--ok)); transition: width .35s var(--ease); }
    .usage-progress.warn i { background: linear-gradient(90deg, var(--gold), #f59e0b); }
    .usage-progress.full i { background: linear-gradient(90deg, var(--err), #fb7185); }
    .usage-reason { margin: 8px 0 0; color: var(--err); font-size: var(--fs-xs); overflow-wrap: anywhere; }
    .usage-controls { display: grid; grid-template-columns: minmax(90px, 1fr) minmax(82px, .8fr) auto; gap: 8px; align-items: end; margin-top: var(--sp-3); }
    .usage-controls label { display: grid; gap: 4px; min-width: 0; color: var(--faint); font-size: 10.5px; text-transform: uppercase; letter-spacing: .06em; }
    .usage-controls input { width: 100%; min-width: 0; min-height: 38px; box-sizing: border-box; background: var(--bg-deep); color: var(--text); border: 1px solid var(--border); border-radius: var(--r-md); padding: 8px 10px; font: inherit; font-size: var(--fs-sm); }
    .usage-controls input:focus { outline: none; border-color: var(--accent); box-shadow: 0 0 0 3px rgba(139,123,255,.18); }
    .usage-actions { display: flex; gap: 8px; flex-wrap: wrap; }
    .usage-actions .btn { min-height: 38px; padding: 0 11px; font-size: var(--fs-xs); white-space: nowrap; }
    .usage-member-note { margin: var(--sp-3) 0 0; color: var(--faint); font-size: var(--fs-xs); }
    .usage-models { margin-top: var(--sp-4); padding: var(--sp-4); overflow-x: auto; }
    .usage-models h3 { margin: 0 0 var(--sp-3); color: var(--heading); font-size: var(--fs-lg); }
    .usage-models table { width: 100%; min-width: 560px; border-collapse: collapse; font-size: var(--fs-sm); }
    .usage-models th, .usage-models td { padding: 9px 8px; border-top: 1px solid var(--border); text-align: right; }
    .usage-models th:first-child, .usage-models td:first-child { text-align: left; }
    .usage-models thead th { border-top: 0; color: var(--faint); font-size: 10.5px; text-transform: uppercase; letter-spacing: .07em; }
    .usage-refresh-row { display: flex; align-items: center; justify-content: space-between; gap: var(--sp-2); margin-bottom: var(--sp-3); }
    .usage-refresh-row p { margin: 0; color: var(--faint); font-size: var(--fs-sm); }
    .usage-alert-dot.nav-circuit { margin-left: auto; background: var(--err); color: #fff; font-size: var(--fs-xs); font-weight: 800; border-radius: 999px; padding: 1px 7px; font-variant-numeric: tabular-nums; }
    @media (max-width: 900px) {
      .usage-grid { grid-template-columns: 1fr; }
    }
    @media (max-width: 520px) {
      .usage-wrap { width: 100%; }
      .usage-kpis { grid-template-columns: 1fr; gap: 8px; }
      .usage-kpi, .usage-card, .usage-models { border-radius: var(--r-lg); }
      .usage-metrics { grid-template-columns: 1fr; }
      .usage-controls { grid-template-columns: 1fr 1fr; }
      .usage-controls .usage-actions { grid-column: 1 / -1; }
      .usage-actions .btn { flex: 1 1 120px; }
      .usage-models { overflow-x: auto; }
    }
  `;
  const style = document.createElement('style');
  style.dataset.usageModule = 'true';
  style.textContent = css;
  document.head.appendChild(style);

  const money = (n) => `$${Number(n || 0).toFixed(Number(n || 0) >= 100 ? 0 : 2)}`;
  const num = (n) => new Intl.NumberFormat(undefined, { maximumFractionDigits: 0 }).format(Number(n || 0));
  const pctText = (pct, budget) => {
    if (budget == null) return 'No daily cap';
    return `${Math.min(Number(pct || 0), 999).toFixed(Number(pct || 0) >= 100 ? 0 : 1)}% of ${money(budget)}`;
  };
  const progressClass = (pct, budget) => {
    if (budget == null) return '';
    if (Number(pct || 0) >= 100) return 'full';
    if (Number(pct || 0) > 80) return 'warn';
    return '';
  };

  function updateAlert(count) {
    const el = document.querySelector('#usage-alert-count');
    if (!el) return;
    el.textContent = String(count || '');
    el.hidden = !count;
  }

  async function refreshAlert(host) {
    try {
      const v = await host.api('/v1/usage/summary');
      updateAlert(v?.totals?.open_breakers || 0);
    } catch {
      // The navigation badge is advisory; the dashboard itself surfaces errors.
    }
  }

  function modelRows(host, models) {
    if (!models.length) {
      return '<p class="faint" style="margin:0">No model usage reported in the last 7 days.</p>';
    }
    return `<table aria-label="Cost by model">
      <thead><tr><th>Model</th><th>Cost</th><th>Input</th><th>Output</th><th>Cached</th><th>Events</th></tr></thead>
      <tbody>${models.map((m) => `<tr>
        <td>${host.esc(m.model)}</td><td class="num">${money(m.cost_usd)}</td><td class="num">${num(m.input_tokens)}</td>
        <td class="num">${num(m.output_tokens)}</td><td class="num">${num(m.cached_tokens)}</td><td class="num">${num(m.events)}</td>
      </tr>`).join('')}</tbody>
    </table>`;
  }

  function agentCard(host, a, isAdmin) {
    const open = a.circuit_state === 'open';
    const budget = a.daily_budget_usd;
    const pct = a.budget_used_pct == null ? 0 : Number(a.budget_used_pct);
    const width = budget == null ? 0 : Math.min(Math.max(pct, 0), 100);
    const reason = open && a.tripped_reason
      ? `<p class="usage-reason">CIRCUIT OPEN: ${host.esc(a.tripped_reason)}${a.tripped_at ? ` · ${host.esc(new Date(a.tripped_at).toLocaleString())}` : ''}</p>`
      : '';
    const controls = isAdmin ? `<form class="usage-controls" data-budget-form="${a.agent_id}">
        <label>Daily budget USD
          <input type="number" min="0" step="0.01" inputmode="decimal" data-budget-value placeholder="No cap" value="${budget == null ? '' : Number(budget)}">
        </label>
        <label>Max loop errors
          <input type="number" min="1" max="100" step="1" inputmode="numeric" data-max-errors value="${Number(a.max_repeated_errors || 3)}">
        </label>
        <span class="usage-actions">
          <button class="btn" type="submit">Set budget</button>
          ${open ? `<button class="btn btn-primary" type="button" data-unblock="${a.agent_id}">Unblock Breaker</button>` : ''}
        </span>
      </form>` : '<p class="usage-member-note">Only the workspace owner can change budgets or reset breakers.</p>';
    return `<article class="usage-card enter" data-agent-card="${a.agent_id}">
      <div class="usage-agent-head">
        ${host.avatarEl(a.handle)}
        <div class="grow"><b>${host.esc(a.name)}</b><span class="sub">@${host.esc(a.handle)} · ${host.esc(a.last_model || 'no model reported')}</span></div>
        <span class="usage-status${open ? ' open' : ''}">${open ? 'Circuit open' : 'Healthy'}</span>
      </div>
      <div class="usage-metrics">
        <div><span>24h cost</span><b>${money(a.cost_24h_usd)}</b></div>
        <div><span>24h tokens</span><b class="num">${num(a.tokens_24h)}</b></div>
        <div><span>7d cost</span><b>${money(a.cost_7d_usd)}</b></div>
      </div>
      <div class="usage-progress-head"><span>${pctText(pct, budget)}</span><span class="num">${money(a.cost_24h_usd)}</span></div>
      <div class="usage-progress ${progressClass(pct, budget)}" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${width}" aria-label="Daily budget used"><i style="width:${width}%"></i></div>
      ${reason}
      ${controls}
    </article>`;
  }

  function bindControls(host) {
    host.stream.querySelectorAll('[data-budget-form]').forEach((form) => {
      form.addEventListener('submit', async (ev) => {
        ev.preventDefault();
        const id = form.dataset.budgetForm;
        const budgetRaw = form.querySelector('[data-budget-value]').value.trim();
        const maxRaw = form.querySelector('[data-max-errors]').value.trim();
        const budget = budgetRaw === '' ? null : Number(budgetRaw);
        const maxErrors = Number(maxRaw);
        if (budget != null && (!Number.isFinite(budget) || budget < 0)) {
          host.toast('Budget must be empty or a non-negative number', 'err');
          return;
        }
        if (!Number.isInteger(maxErrors) || maxErrors < 1 || maxErrors > 100) {
          host.toast('Max loop errors must be an integer from 1 to 100', 'err');
          return;
        }
        try {
          await host.api(`/v1/agents/${id}/budget`, {
            method: 'PUT',
            body: JSON.stringify({ daily_budget_usd: budget, max_repeated_errors: maxErrors }),
          });
          host.toast('Guard policy updated');
          await show(host);
        } catch (err) {
          host.toast(err.message, 'err');
        }
      });
    });
    host.stream.querySelectorAll('[data-unblock]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        btn.disabled = true;
        try {
          await host.api(`/v1/agents/${btn.dataset.unblock}/unblock`, { method: 'POST', body: '{}' });
          host.toast('Circuit breaker reset');
          await show(host);
        } catch (err) {
          btn.disabled = false;
          host.toast(err.message, 'err');
        }
      });
    });
    host.stream.querySelector('#usage-refresh')?.addEventListener('click', () => show(host));
  }

  async function show(host) {
    host.stream.innerHTML = '<div class="empty"><div class="skeleton" style="height:64px;max-width:480px;margin:auto"></div></div>';
    try {
      const v = await host.api('/v1/usage/summary');
      if (host.state.view?.kind !== 'usage') return; // user navigated away while loading
      updateAlert(v.totals?.open_breakers || 0);
      const agents = v.agents ?? [];
      const isAdmin = !!host.state.me?.is_workspace_admin;
      host.stream.innerHTML = `<div class="usage-wrap">
        <div class="usage-refresh-row">
          <p>Per-agent cost metering and runaway-loop protection. Breaker state is enforced by <span class="mono">/v1/usage/check</span>.</p>
          <button type="button" class="btn" id="usage-refresh">Refresh</button>
        </div>
        <section class="usage-kpis" aria-label="Workspace cost summary">
          <div class="usage-kpi"><span>Cost · 24h</span><b>${money(v.totals?.cost_24h_usd)}</b><small>${money(v.totals?.cost_7d_usd)} in 7 days</small></div>
          <div class="usage-kpi"><span>Tokens · 24h</span><b class="num">${num(v.totals?.tokens_24h)}</b><small class="num">${num(v.totals?.tokens_7d)} in 7 days</small></div>
          <div class="usage-kpi"><span>Open breakers</span><b class="num">${num(v.totals?.open_breakers)}</b><small>${num(agents.length)} agents monitored</small></div>
        </section>
        ${agents.length ? `<section class="usage-grid">${agents.map((a) => agentCard(host, a, isAdmin)).join('')}</section>` : '<div class="empty"><b>No agents yet</b>Register an agent before metering usage.</div>'}
        <section class="usage-models"><h3>Cost by model · 7 days</h3>${modelRows(host, v.models ?? [])}</section>
      </div>`;
      bindControls(host);
    } catch (err) {
      host.stream.innerHTML = `<div class="empty" role="alert"><b>Couldn't load Costs & Guard</b>${host.esc(err.message)} <button class="btn" id="usage-retry">Retry</button></div>`;
      host.stream.querySelector('#usage-retry')?.addEventListener('click', () => show(host));
    }
  }

  window.AgentHubUsage = { show, refreshAlert, updateAlert };
})();
