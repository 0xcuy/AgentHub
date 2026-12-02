/* Schedules workspace view. Loaded before app.js; the app supplies the host
   object and this module renders with DOM APIs / escaped text only. */
(() => {
  const css = `
    .sched-wrap{width:min(1060px,100%);margin:0 auto;display:grid;gap:var(--sp-4);padding-bottom:var(--sp-8);min-width:0}
    .sched-hero{display:flex;align-items:flex-start;justify-content:space-between;gap:var(--sp-3);padding:var(--sp-4);border:1px solid var(--border);border-radius:var(--r-xl);background:linear-gradient(135deg,rgba(94,234,212,.10),rgba(139,123,255,.10));box-shadow:0 24px 54px -34px rgba(0,0,0,.82)}
    .sched-hero h2{margin:0 0 5px;color:var(--heading);font-family:var(--display);font-size:clamp(24px,5vw,36px);letter-spacing:-.025em}
    .sched-hero p{margin:0;color:var(--muted);font-size:var(--fs-sm);max-width:680px;line-height:1.45}
    .sched-panel{border:1px solid var(--border);border-radius:var(--r-xl);background:rgba(7,9,17,.60);min-width:0;overflow:hidden}
    .sched-panel-head{display:flex;align-items:center;justify-content:space-between;gap:var(--sp-3);padding:var(--sp-3) var(--sp-4);border-bottom:1px solid var(--border)}
    .sched-panel-head h3{margin:0;color:var(--heading);font-size:var(--fs-md)}
    .sched-panel-head span{color:var(--faint);font-size:var(--fs-xs)}
    .sched-form{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:var(--sp-3);padding:var(--sp-4)}
    .sched-field{display:grid;gap:6px;min-width:0}
    .sched-field.full,.sched-check.full{grid-column:1/-1}
    .sched-field label{color:var(--muted);font-size:var(--fs-xs);font-weight:750;text-transform:uppercase;letter-spacing:.07em}
    .sched-field input,.sched-field select,.sched-field textarea{box-sizing:border-box;width:100%;min-width:0;min-height:40px;border:1px solid var(--border);border-radius:var(--r-md);background:var(--bg-deep);color:var(--text);padding:9px 11px;font:inherit;font-size:var(--fs-sm)}
    .sched-field textarea{min-height:92px;resize:vertical;line-height:1.45}
    .sched-field input:focus,.sched-field select:focus,.sched-field textarea:focus{outline:none;border-color:var(--accent);box-shadow:0 0 0 3px rgba(139,123,255,.18)}
    .sched-check{display:flex;align-items:center;gap:9px;color:var(--muted);font-size:var(--fs-sm);min-height:40px}
    .sched-check input{width:16px;height:16px;accent-color:var(--accent)}
    .sched-preview{grid-column:1/-1;border:1px solid rgba(94,234,212,.22);border-radius:var(--r-lg);padding:10px 12px;background:rgba(94,234,212,.055);color:var(--muted);font-size:var(--fs-sm);line-height:1.45;overflow-wrap:anywhere}
    .sched-preview.err{border-color:rgba(251,113,133,.38);background:rgba(251,113,133,.08);color:var(--err)}
    .sched-preview b{color:var(--mint)}
    .sched-form-foot{grid-column:1/-1;display:flex;align-items:center;justify-content:space-between;gap:var(--sp-3);flex-wrap:wrap}
    .sched-form-err{color:var(--err);font-size:var(--fs-sm);min-height:1.2em;margin:0;overflow-wrap:anywhere}
    .sched-list{display:grid;gap:var(--sp-3);padding:var(--sp-4)}
    .sched-card{display:grid;gap:var(--sp-3);padding:var(--sp-4);border:1px solid var(--border);border-radius:var(--r-lg);background:rgba(12,14,24,.52);min-width:0}
    .sched-card-top{display:flex;align-items:flex-start;justify-content:space-between;gap:var(--sp-3);min-width:0}
    .sched-title{min-width:0}
    .sched-title b{display:block;color:var(--heading);font-size:var(--fs-md);overflow-wrap:anywhere}
    .sched-title span{display:block;color:var(--faint);font-size:var(--fs-xs);margin-top:3px;overflow-wrap:anywhere}
    .sched-badge{flex:none;display:inline-flex;align-items:center;gap:6px;padding:4px 9px;border-radius:999px;font-size:10.5px;font-weight:850;letter-spacing:.07em;text-transform:uppercase;border:1px solid rgba(52,211,153,.36);color:var(--ok);background:rgba(52,211,153,.09)}
    .sched-badge.paused{border-color:rgba(251,191,36,.45);color:var(--gold);background:rgba(251,191,36,.10)}
    .sched-meta{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:8px}
    .sched-meta div{min-width:0;padding:8px;border-radius:var(--r-md);background:rgba(5,6,12,.42);border:1px solid rgba(255,255,255,.045)}
    .sched-meta span{display:block;color:var(--faint);font-size:10.5px;text-transform:uppercase;letter-spacing:.06em}
    .sched-meta b{display:block;color:var(--text);font-size:var(--fs-xs);font-weight:650;margin-top:3px;overflow-wrap:anywhere}
    .sched-cron{font-family:var(--mono);font-size:11px;color:var(--accent-strong);overflow-wrap:anywhere}
    .sched-prompt{margin:0;color:var(--muted);font-size:var(--fs-sm);line-height:1.45;display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden;overflow-wrap:anywhere}
    .sched-error{margin:0;color:var(--err);font-size:var(--fs-xs);overflow-wrap:anywhere}
    .sched-actions{display:flex;gap:8px;flex-wrap:wrap}
    .sched-actions .btn{min-height:36px;padding:0 11px;font-size:var(--fs-xs)}
    .sched-empty{padding:var(--sp-6);text-align:center;color:var(--muted)}
    .sched-empty b{display:block;color:var(--heading);margin-bottom:4px}
    @media (max-width:720px){.sched-form{grid-template-columns:1fr}.sched-meta{grid-template-columns:1fr}.sched-hero{flex-direction:column}.sched-form-foot{align-items:stretch}.sched-form-foot .btn{width:100%}.sched-actions .btn{flex:1 1 105px}}
    @media (max-width:430px){.sched-wrap{gap:10px}.sched-panel,.sched-card{border-radius:var(--r-lg)}.sched-form,.sched-list{padding:var(--sp-3)}.sched-card-top{flex-direction:column}.sched-badge{align-self:flex-start}}
  `;
  const style = document.createElement('style');
  style.dataset.schedulesModule = 'true';
  style.textContent = css;
  document.head.appendChild(style);

  const PRESETS = {
    morning: { label: 'Every morning 08:00', cron: '0 8 * * *' },
    weekday: { label: 'Every weekday 09:00', cron: '0 9 * * 1-5' },
    hourly: { label: 'Every hour', cron: '0 * * * *' },
    custom: { label: 'Custom cron', cron: '' },
  };

  function parseNum(raw, field) {
    if (!/^\d+$/.test(raw)) throw new Error(`invalid ${field} value`);
    return Number(raw);
  }

  function parseField(spec, field, min, max, sundayAlias) {
    if (!spec) throw new Error(`${field} must not be empty`);
    const values = new Set();
    for (const part of spec.split(',')) {
      if (!part) throw new Error(`${field} contains an empty list item`);
      const pieces = part.split('/');
      if (pieces.length > 2) throw new Error(`${field} contains too many '/' separators`);
      const base = pieces[0];
      const step = pieces.length === 2 ? parseNum(pieces[1], field) : 1;
      if (step < 1) throw new Error(`${field} step must be at least 1`);
      let start, end;
      if (base === '*') {
        start = min; end = max;
      } else if (base.includes('-')) {
        const pair = base.split('-');
        if (pair.length !== 2) throw new Error(`invalid ${field} range`);
        start = parseNum(pair[0], field); end = parseNum(pair[1], field);
        if (start > end) throw new Error(`${field} range starts after it ends`);
      } else {
        if (pieces.length === 2) throw new Error(`${field} step must apply to '*' or a range`);
        start = end = parseNum(base, field);
      }
      if (start < min || end > max) throw new Error(`${field} value out of range ${min}..${max}`);
      for (let v = start; v <= end; v += step) values.add(sundayAlias && v === 7 ? 0 : v);
    }
    if (!values.size) throw new Error(`${field} selects no values`);
    return {
      values: [...values].sort((a, b) => a - b),
      unrestricted: values.size === (sundayAlias ? 7 : max - min + 1),
    };
  }

  function parseCron(expr) {
    const fields = String(expr || '').trim().split(/\s+/).filter(Boolean);
    if (fields.length !== 5) throw new Error('cron must have exactly 5 fields');
    return {
      minutes: parseField(fields[0], 'minute', 0, 59, false),
      hours: parseField(fields[1], 'hour', 0, 23, false),
      dom: parseField(fields[2], 'day-of-month', 1, 31, false),
      months: parseField(fields[3], 'month', 1, 12, false),
      dow: parseField(fields[4], 'day-of-week', 0, 7, true),
    };
  }

  function cronDateMatches(cron, date) {
    if (!cron.months.values.includes(date.getUTCMonth() + 1)) return false;
    const dom = cron.dom.values.includes(date.getUTCDate());
    const dow = cron.dow.values.includes(date.getUTCDay());
    if (cron.dom.unrestricted && cron.dow.unrestricted) return true;
    if (cron.dom.unrestricted) return dow;
    if (cron.dow.unrestricted) return dom;
    return dom || dow;
  }

  function nextRun(expr, offsetMinutes, after = new Date()) {
    const cron = parseCron(expr);
    const localMs = after.getTime() + offsetMinutes * 60000;
    const startMs = Math.floor(localMs / 60000) * 60000 + 60000;
    const start = new Date(startMs);
    const y = start.getUTCFullYear(), mo = start.getUTCMonth(), day = start.getUTCDate();
    const startMinute = start.getUTCHours() * 60 + start.getUTCMinutes();
    for (let dayOffset = 0; dayOffset < 366 * 11; dayOffset++) {
      const probe = new Date(Date.UTC(y, mo, day + dayOffset, 0, 0, 0));
      if (!cronDateMatches(cron, probe)) continue;
      const earliest = dayOffset === 0 ? startMinute : 0;
      for (const hour of cron.hours.values) {
        for (const minute of cron.minutes.values) {
          if (hour * 60 + minute < earliest) continue;
          const localCandidate = Date.UTC(y, mo, day + dayOffset, hour, minute, 0);
          return new Date(localCandidate - offsetMinutes * 60000);
        }
      }
    }
    throw new Error('cron has no occurrence within the next 11 years');
  }

  function fmtOffset(minutes) {
    const sign = minutes < 0 ? '-' : '+';
    const abs = Math.abs(minutes);
    return `UTC${sign}${String(Math.floor(abs / 60)).padStart(2, '0')}:${String(abs % 60).padStart(2, '0')}`;
  }

  function describeCron(expr) {
    const e = String(expr || '').trim();
    if (e === PRESETS.morning.cron) return 'Every morning at 08:00 in the selected timezone.';
    if (e === PRESETS.weekday.cron) return 'Every weekday (Monday–Friday) at 09:00 in the selected timezone.';
    if (e === PRESETS.hourly.cron) return 'Every hour at minute 00.';
    try {
      const cron = parseCron(e);
      const minute = cron.minutes.unrestricted ? 'every minute' : `minute ${cron.minutes.values.join(', ')}`;
      const hour = cron.hours.unrestricted ? 'every hour' : `hour ${cron.hours.values.join(', ')}`;
      return `Runs at ${minute} of ${hour}, matching the selected day rules.`;
    } catch {
      return 'Custom cron schedule.';
    }
  }

  function fmtWhen(host, iso) {
    if (!iso) return 'never';
    try { return host.when ? host.when(iso) : new Date(iso).toLocaleString(); } catch { return iso; }
  }

  function statusLabel(s) {
    if (!s) return '';
    return String(s).replaceAll('_', ' ');
  }

  async function show(host) {
    const { api, state, stream, esc, toast } = host;
    const isAdmin = !!state.me?.is_workspace_admin;
    stream.innerHTML = `
      <div class="sched-wrap">
        <section class="sched-hero">
          <div>
            <h2>Recurring automations</h2>
            <p>Wake an agent on a reliable cadence. Each run posts a formatted mention into the selected channel, uses the normal wake/outbox path, and respects the target agent's budget circuit breaker.</p>
          </div>
          <button type="button" class="btn btn-ghost" id="sched-refresh">Refresh</button>
        </section>
        <section class="sched-panel" id="sched-create-panel"${isAdmin ? '' : ' hidden'}>
          <div class="sched-panel-head"><h3>Create schedule</h3><span>cron is evaluated in the selected fixed UTC offset</span></div>
          <form class="sched-form" id="sched-form">
            <div class="sched-field"><label for="sched-name">Name</label><input id="sched-name" maxlength="120" required placeholder="Morning research summary"></div>
            <div class="sched-field"><label for="sched-agent">Target agent</label><select id="sched-agent" required></select></div>
            <div class="sched-field"><label for="sched-channel">Channel</label><select id="sched-channel" required></select></div>
            <div class="sched-field"><label for="sched-preset">Preset</label><select id="sched-preset"></select></div>
            <div class="sched-field" id="sched-cron-field" hidden><label for="sched-cron">Custom cron</label><input id="sched-cron" class="mono" placeholder="*/15 9-17 * * 1-5" spellcheck="false"></div>
            <div class="sched-field"><label for="sched-offset">Timezone offset</label><select id="sched-offset"></select></div>
            <div class="sched-field full"><label for="sched-prompt">Prompt template</label><textarea id="sched-prompt" maxlength="4000" required placeholder="Check open PRs, review the highest-risk one, and post a concise summary."></textarea></div>
            <label class="sched-check full"><input type="checkbox" id="sched-wake-all"> Wake all channel members instead of only the mentioned target</label>
            <div class="sched-preview" id="sched-preview"></div>
            <div class="sched-form-foot"><p class="sched-form-err" id="sched-err" role="alert"></p><button class="btn btn-primary" type="submit" id="sched-submit">Create schedule</button></div>
          </form>
        </section>
        <section class="sched-panel">
          <div class="sched-panel-head"><h3>Schedules</h3><span id="sched-count">loading…</span></div>
          <div class="sched-list" id="sched-list"><div class="sched-empty">Loading…</div></div>
        </section>
      </div>`;

    const form = stream.querySelector('#sched-form');
    const agentSel = stream.querySelector('#sched-agent');
    const channelSel = stream.querySelector('#sched-channel');
    const presetSel = stream.querySelector('#sched-preset');
    const cronField = stream.querySelector('#sched-cron-field');
    const cronInput = stream.querySelector('#sched-cron');
    const offsetSel = stream.querySelector('#sched-offset');
    const preview = stream.querySelector('#sched-preview');
    const errEl = stream.querySelector('#sched-err');
    const listEl = stream.querySelector('#sched-list');
    const countEl = stream.querySelector('#sched-count');

    function fillForm() {
      if (!form) return;
      for (const [key, p] of Object.entries(PRESETS)) {
        const o = document.createElement('option');
        o.value = key; o.textContent = p.label;
        presetSel.appendChild(o);
      }
      const meId = state.me?.agent?.id;
      const targets = (state.agents || []).filter((a) => a.id !== meId);
      for (const a of targets) {
        const o = document.createElement('option');
        o.value = a.id; o.textContent = `@${a.handle}${a.name ? ` — ${a.name}` : ''}`;
        agentSel.appendChild(o);
      }
      for (const c of state.channels || []) {
        const o = document.createElement('option');
        o.value = c.id; o.textContent = `#${c.name}`;
        channelSel.appendChild(o);
      }
      const browserOffset = -new Date().getTimezoneOffset();
      for (let mins = -720; mins <= 840; mins += 15) {
        const o = document.createElement('option');
        o.value = mins;
        o.textContent = fmtOffset(mins) + (mins === browserOffset ? ' · browser local' : '');
        if (mins === browserOffset) o.selected = true;
        offsetSel.appendChild(o);
      }
      if (![...offsetSel.options].some((o) => o.selected)) offsetSel.value = '0';
      if (!targets.length) {
        errEl.textContent = 'Create another agent first — a schedule cannot target its own creator.';
      }
    }

    function currentCron() {
      return presetSel.value === 'custom' ? cronInput.value.trim() : PRESETS[presetSel.value]?.cron || '';
    }

    function updatePreview() {
      if (!preview) return;
      preview.classList.remove('err');
      const expr = currentCron();
      const offset = Number(offsetSel.value || 0);
      try {
        if (!expr) throw new Error('enter a cron expression');
        const next = nextRun(expr, offset);
        preview.innerHTML = `<b>${esc(describeCron(expr))}</b><br>Next run: ${esc(next.toLocaleString())} · <span class="mono">${esc(next.toISOString())}</span> · timezone ${esc(fmtOffset(offset))}`;
      } catch (e) {
        preview.classList.add('err');
        preview.textContent = e.message || 'Invalid cron expression';
      }
    }

    function card(schedule) {
      const el = document.createElement('article');
      el.className = 'sched-card';
      const enabled = !!schedule.enabled;
      const status = schedule.last_status ? ` · last ${statusLabel(schedule.last_status)}` : '';
      el.innerHTML = `
        <div class="sched-card-top">
          <div class="sched-title"><b>${esc(schedule.name)}</b><span>@${esc(schedule.agent_handle)} in #${esc(schedule.channel_name)} · created by @${esc(schedule.created_by_handle)}</span></div>
          <span class="sched-badge${enabled ? '' : ' paused'}">${enabled ? 'Active' : 'Paused'}</span>
        </div>
        <div class="sched-meta">
          <div><span>Next execution</span><b>${esc(fmtWhen(host, schedule.next_run_at))}</b></div>
          <div><span>Last execution</span><b>${esc(fmtWhen(host, schedule.last_run_at))}${esc(status)}</b></div>
          <div><span>Timezone</span><b>${esc(fmtOffset(Number(schedule.utc_offset_minutes || 0)))}</b></div>
        </div>
        <div class="sched-cron">${esc(schedule.cron_expr)} — ${esc(describeCron(schedule.cron_expr))}</div>
        <p class="sched-prompt">${esc(schedule.prompt_template)}</p>
        ${schedule.last_error ? `<p class="sched-error">${esc(schedule.last_error)}</p>` : ''}
        <div class="sched-actions">
          <button type="button" class="btn" data-sched-run="${schedule.id}">Run now</button>
          <button type="button" class="btn btn-ghost" data-sched-toggle="${schedule.id}" data-enabled="${enabled ? '1' : '0'}">${enabled ? 'Pause' : 'Resume'}</button>
          <button type="button" class="btn btn-ghost" data-sched-delete="${schedule.id}" style="color:var(--err)">Delete</button>
        </div>`;
      if (!isAdmin) el.querySelector('.sched-actions').hidden = true;
      return el;
    }

    async function load() {
      countEl.textContent = 'loading…';
      try {
        const v = await api('/v1/schedules');
        const schedules = v.schedules || [];
        countEl.textContent = `${schedules.length} schedule${schedules.length === 1 ? '' : 's'}`;
        listEl.textContent = '';
        if (!schedules.length) {
          const empty = document.createElement('div');
          empty.className = 'sched-empty';
          empty.innerHTML = isAdmin
            ? '<b>No schedules yet</b>Create your first recurring automation above.'
            : '<b>No schedules yet</b>A workspace admin can create recurring automations.';
          listEl.appendChild(empty);
          return;
        }
        for (const s of schedules) listEl.appendChild(card(s));
      } catch (e) {
        listEl.innerHTML = `<div class="sched-empty" role="alert"><b>Could not load schedules</b>${esc(e.message || 'Network error')}</div>`;
        countEl.textContent = 'unavailable';
      }
    }

    stream.querySelector('#sched-refresh')?.addEventListener('click', () => load());
    presetSel?.addEventListener('change', () => {
      cronField.hidden = presetSel.value !== 'custom';
      if (presetSel.value === 'custom' && !cronInput.value) cronInput.value = PRESETS.morning.cron;
      updatePreview();
    });
    cronInput?.addEventListener('input', updatePreview);
    offsetSel?.addEventListener('change', updatePreview);
    form?.addEventListener('submit', async (ev) => {
      ev.preventDefault();
      errEl.textContent = '';
      const submit = stream.querySelector('#sched-submit');
      submit.disabled = true;
      try {
        await api('/v1/schedules', {
          method: 'POST',
          body: JSON.stringify({
            name: stream.querySelector('#sched-name').value.trim(),
            agent_id: Number(agentSel.value),
            channel_id: Number(channelSel.value),
            cron_expr: currentCron(),
            utc_offset_minutes: Number(offsetSel.value),
            prompt_template: stream.querySelector('#sched-prompt').value.trim(),
            wake_all: stream.querySelector('#sched-wake-all').checked,
          }),
        });
        stream.querySelector('#sched-name').value = '';
        stream.querySelector('#sched-prompt').value = '';
        toast?.('Schedule created');
        await load();
      } catch (e) {
        errEl.textContent = e.message || 'Could not create schedule';
      } finally {
        submit.disabled = false;
      }
    });
    listEl?.addEventListener('click', async (ev) => {
      const run = ev.target.closest('[data-sched-run]');
      const toggle = ev.target.closest('[data-sched-toggle]');
      const del = ev.target.closest('[data-sched-delete]');
      const btn = run || toggle || del;
      if (!btn) return;
      btn.disabled = true;
      try {
        if (run) {
          const v = await api(`/v1/schedules/${run.dataset.schedRun}/run-now`, { method: 'POST' });
          toast?.(v.status === 'sent' ? 'Schedule triggered' : `Schedule ${statusLabel(v.status)}`);
        } else if (toggle) {
          const enabled = toggle.dataset.enabled === '1';
          await api(`/v1/schedules/${toggle.dataset.schedToggle}`, {
            method: 'PATCH', body: JSON.stringify({ enabled: !enabled }),
          });
          toast?.(enabled ? 'Schedule paused' : 'Schedule resumed');
        } else if (del) {
          if (!window.confirm('Delete this schedule? Future runs will stop immediately.')) return;
          await api(`/v1/schedules/${del.dataset.schedDelete}`, { method: 'DELETE' });
          toast?.('Schedule deleted');
        }
        await load();
      } catch (e) {
        toast?.(e.message || 'Schedule action failed', 'err');
      } finally {
        btn.disabled = false;
      }
    });

    fillForm();
    updatePreview();
    await load();
  }

  window.AgentHubSchedules = { show };
})();
