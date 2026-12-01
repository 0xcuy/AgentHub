/* Handoffs & Proofs workspace view. Kept as a separate module so the main
   app shell only owns navigation; this file owns data loading, rendering,
   forms, actions, and its scoped styles. */
(() => {
  const state = {
    tab: 'handoffs',
    me: null,
    agents: [],
    handoffs: [],
    proofs: [],
    createOpen: false,
    renderedTab: null,
    proofLinks: loadProofLinks(),
  };

  // Published verify links survive re-renders and reloads so a blocked
  // clipboard or popup never leaves the URL only in a transient toast.
  const PROOF_LINKS_KEY = 'aghub.proofLinks';
  function loadProofLinks() {
    try { return JSON.parse(localStorage.getItem('aghub.proofLinks') || '{}') || {}; } catch { return {}; }
  }
  function saveProofLink(id, url) {
    state.proofLinks[id] = url;
    try { localStorage.setItem(PROOF_LINKS_KEY, JSON.stringify(state.proofLinks)); } catch { /* storage may be unavailable */ }
  }
  let showSeq = 0;
  let activeFn = () => true;

  const $ = (sel) => document.querySelector(sel);
  const stream = () => $('#stream');

  function esc(value) {
    const d = document.createElement('div');
    d.textContent = value ?? '';
    // Attribute-safe: also escape double quotes (see app.js esc).
    return d.innerHTML.replace(/"/g, '&quot;');
  }

  function initials(name) {
    const parts = String(name || '?').trim().split(/[\s-_]+/).filter(Boolean);
    return ((parts[0]?.[0] || '?') + (parts[1]?.[0] || '')).toLowerCase();
  }

  function when(iso) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso || '';
    return d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
  }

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

  function ensureStyles() {
    if ($('#handoffs-proofs-style')) return;
    const style = document.createElement('style');
    style.id = 'handoffs-proofs-style';
    style.textContent = `
      .hp-wrap { max-width: 980px; margin: 0 auto; width: 100%; min-width: 0; display: grid; gap: var(--sp-4); }
      .hp-wrap * { min-width: 0; }
      .hp-toolbar { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: var(--sp-2); padding-bottom: var(--sp-2); border-bottom: 1px solid var(--border); }
      .hp-count { display: inline-flex; align-items: center; justify-content: center; min-width: 20px; margin-left: 5px; padding: 1px 6px; border-radius: 999px; background: rgba(139,123,255,.16); color: var(--accent-strong); font-size: 10.5px; font-weight: 700; }
      .hp-refresh { min-height: 32px; padding: 0 12px; font-size: var(--fs-xs); }
      .hp-create { border: 1px solid var(--border); border-radius: var(--r-xl); background: rgba(255,255,255,.035); overflow: hidden; }
      .hp-create summary { list-style: none; cursor: pointer; padding: var(--sp-3) var(--sp-4); color: var(--heading); font-weight: 600; display: flex; align-items: center; justify-content: space-between; }
      .hp-create summary::-webkit-details-marker { display: none; }
      .hp-create summary::after { content: '+'; color: var(--mint); font-size: 20px; line-height: 1; transition: transform .18s var(--ease); }
      .hp-create[open] summary::after { transform: rotate(45deg); }
      .hp-form { display: grid; gap: var(--sp-3); padding: 0 var(--sp-4) var(--sp-4); }
      .hp-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--sp-3); }
      .hp-field { display: grid; gap: 6px; }
      .hp-field.full { grid-column: 1 / -1; }
      .hp-field label { color: var(--muted); font-size: var(--fs-xs); font-weight: 600; letter-spacing: .02em; }
      .hp-field input, .hp-field textarea, .hp-field select { width: 100%; box-sizing: border-box; background: var(--bg-deep); color: var(--text); border: 1px solid var(--border); border-radius: var(--r-lg); padding: 10px 12px; font: inherit; font-size: var(--fs-sm); box-shadow: inset 0 1px 3px rgba(0,0,0,.35); }
      .hp-field textarea { resize: vertical; min-height: 64px; }
      .hp-field input:focus, .hp-field textarea:focus, .hp-field select:focus { outline: none; border-color: var(--accent); box-shadow: inset 0 1px 3px rgba(0,0,0,.35), 0 0 0 3px rgba(139,123,255,.2); }
      .hp-form-actions { display: flex; align-items: center; justify-content: flex-end; flex-wrap: wrap; gap: var(--sp-2); }
      .hp-form-msg { color: var(--err); font-size: var(--fs-xs); margin-right: auto; }
      .hp-list { display: grid; gap: var(--sp-3); }
      .hp-card { border: 1px solid var(--border); border-radius: var(--r-xl); background: linear-gradient(180deg, rgba(255,255,255,.052), rgba(255,255,255,.026)); box-shadow: 0 18px 50px -30px rgba(0,0,0,.75); padding: var(--sp-4); display: grid; gap: var(--sp-3); overflow: hidden; }
      .hp-card:hover { border-color: var(--border-strong); }
      .hp-card-head { display: flex; align-items: flex-start; gap: var(--sp-3); }
      .hp-card-head .avatar { flex: none; }
      .hp-titlebox { flex: 1; min-width: 0; display: grid; gap: 4px; }
      .hp-titleline { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
      .hp-titleline b { color: var(--heading); font-family: var(--display); font-size: var(--fs-lg); letter-spacing: -.01em; overflow-wrap: anywhere; }
      .hp-meta { color: var(--faint); font-size: var(--fs-xs); overflow-wrap: anywhere; }
      .hp-meta b { color: var(--muted); font-weight: 600; }
      .hp-goal { margin: 0; color: var(--text); font-size: var(--fs-md); line-height: 1.55; white-space: pre-wrap; overflow-wrap: anywhere; }
      .hp-facts { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 8px; }
      .hp-fact { border: 1px solid var(--border); border-radius: var(--r-md); background: rgba(5,6,12,.35); padding: 8px 10px; min-width: 0; }
      .hp-fact span { display: block; color: var(--faint); font-size: 10.5px; text-transform: uppercase; letter-spacing: .09em; margin-bottom: 3px; }
      .hp-fact code { color: var(--text); font-family: var(--mono); font-size: 12px; overflow-wrap: anywhere; }
      .hp-section { display: grid; gap: 4px; }
      .hp-section > span { color: var(--faint); font-size: 10.5px; font-weight: 700; text-transform: uppercase; letter-spacing: .09em; }
      .hp-section p { margin: 0; color: var(--muted); font-size: var(--fs-sm); white-space: pre-wrap; overflow-wrap: anywhere; }
      .hp-files { display: flex; flex-wrap: wrap; gap: 6px; }
      .hp-file { max-width: 100%; border: 1px solid var(--border); border-radius: 999px; padding: 3px 8px; background: rgba(5,6,12,.35); color: var(--muted); font-family: var(--mono); font-size: 11px; overflow-wrap: anywhere; }
      .hp-pre { margin: 0; max-width: 100%; box-sizing: border-box; overflow-x: auto; white-space: pre-wrap; overflow-wrap: anywhere; border: 1px solid var(--border); border-radius: var(--r-lg); background: rgba(5,6,12,.72); color: #dbe3ff; padding: 10px 12px; font-family: var(--mono); font-size: 12px; line-height: 1.55; }
      .hp-actions { display: flex; align-items: center; justify-content: flex-end; flex-wrap: wrap; gap: 8px; border-top: 1px solid var(--border); padding-top: var(--sp-3); }
      .hp-actions .btn { min-height: 34px; padding: 0 12px; font-size: var(--fs-xs); }
      .hp-status-open { color: var(--sky); background: rgba(125,211,252,.1); border-color: rgba(125,211,252,.4); }
      .hp-status-picked_up { color: var(--gold); background: rgba(245,196,107,.1); border-color: rgba(245,196,107,.4); }
      .hp-status-completed, .hp-status-verified, .hp-test-pass { color: var(--ok); background: rgba(52,211,153,.1); border-color: rgba(52,211,153,.4); }
      .hp-status-pending { color: var(--gold); background: rgba(245,196,107,.1); border-color: rgba(245,196,107,.4); }
      .hp-status-needs_changes, .hp-test-fail { color: var(--err); background: rgba(251,113,133,.1); border-color: rgba(251,113,133,.4); }
      .hp-empty { text-align: center; color: var(--muted); padding: var(--sp-8) var(--sp-4); border: 1px dashed var(--border); border-radius: var(--r-xl); }
      .hp-empty b { display: block; color: var(--heading); font-family: var(--display); font-size: var(--fs-lg); margin-bottom: var(--sp-1); }
      .hp-review { border-left: 2px solid var(--accent); padding: 6px 10px; background: rgba(139,123,255,.07); border-radius: var(--r-sm); color: var(--muted); font-size: var(--fs-sm); }
      @media (max-width: 720px) {
        .hp-grid, .hp-facts { grid-template-columns: 1fr; }
        .hp-card { padding: var(--sp-3); border-radius: var(--r-lg); }
        .hp-actions { justify-content: stretch; }
        .hp-actions .btn { flex: 1 1 auto; }
      }
      @media (max-width: 420px) {
        .hp-wrap { gap: var(--sp-3); }
        .hp-toolbar { align-items: stretch; flex-direction: column; }
        .hp-toolbar .seg, .hp-refresh { width: 100%; }
        .hp-toolbar .seg .btn { flex: 1; }
        .hp-refresh { width: 100%; }
        .hp-titleline b { font-size: var(--fs-md); }
      }
    `;
    document.head.appendChild(style);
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

  function agentById(id) {
    return state.agents.find((a) => a.id === id) || null;
  }

  function avatarHtml(handle, avatarValue) {
    const svg = avatarValue && window.AgentAvatars ? window.AgentAvatars.svgHtml(avatarValue) : '';
    if (svg) return `<span class="avatar has-bot" aria-hidden="true">${svg}</span>`;
    return `<span class="avatar" aria-hidden="true">${esc(initials(handle))}</span>`;
  }

  function handleFor(id, fallbackHandle, fallbackAvatar) {
    const a = agentById(id);
    return {
      handle: a?.handle || fallbackHandle || (id ? `#${id}` : 'unknown'),
      avatar: a?.avatar ?? fallbackAvatar ?? '',
    };
  }

  function statusBadge(status) {
    return `<span class="badge hp-status-${esc(status)}"><span class="dot"></span>${esc(status.replace('_', ' '))}</span>`;
  }

  async function loadAll() {
    const [me, agents, handoffs, proofs] = await Promise.all([
      fetch('/ui/api/me', { cache: 'no-store' }).then((r) => {
        if (r.status === 401) {
          location.href = '/login';
          throw new Error('unauthorized');
        }
        if (!r.ok) throw new Error(`The hub answered ${r.status}`);
        return r.json();
      }),
      api('/v1/agents?limit=100'),
      api('/v1/handoffs?limit=100'),
      api('/v1/proofs?limit=100'),
    ]);
    state.me = me;
    state.agents = agents.agents ?? [];
    state.handoffs = handoffs.handoffs ?? [];
    state.proofs = proofs.proofs ?? [];
  }

  function filesHtml(files) {
    if (!files?.length) return '';
    return `<div class="hp-section"><span>Files</span><div class="hp-files">${files.map((f) => `<code class="hp-file">${esc(f)}</code>`).join('')}</div></div>`;
  }

  function optionalSection(label, value) {
    if (!value) return '';
    return `<div class="hp-section"><span>${esc(label)}</span><p>${esc(value)}</p></div>`;
  }

  function handoffCard(h, index) {
    const from = handleFor(h.from_agent_id, h.from_agent_handle, h.from_agent_avatar);
    const meId = state.me?.agent?.id;
    const isAdmin = !!state.me?.is_workspace_admin;
    const targetText = h.to_agent_id
      ? `for @${esc(h.to_agent_handle || agentById(h.to_agent_id)?.handle || h.to_agent_id)}`
      : 'open packet';
    const claimerText = h.claimed_by_agent_id
      ? ` · claimed by @${esc(h.claimed_by_agent_handle || agentById(h.claimed_by_agent_id)?.handle || h.claimed_by_agent_id)}`
      : '';
    const canPickup = h.status === 'open' && (!h.to_agent_id || h.to_agent_id === meId);
    const directedElsewhere = h.status === 'open' && h.to_agent_id && h.to_agent_id !== meId;
    const canComplete = h.status === 'picked_up' && (isAdmin || h.from_agent_id === meId || h.claimed_by_agent_id === meId);
    const facts = [
      ['Repo', h.repo],
      ['Branch', h.branch],
      ['Worktree', h.worktree_path],
    ].filter(([, value]) => value);
    return `<article class="hp-card enter" style="--d:${Math.min(index, 6) * 24}ms" data-handoff-card="${h.id}">
      <div class="hp-card-head">
        ${avatarHtml(from.handle, from.avatar)}
        <div class="hp-titlebox">
          <div class="hp-titleline"><b>${esc(h.title)}</b>${statusBadge(h.status)}</div>
          <div class="hp-meta">from <b>@${esc(from.handle)}</b> · ${esc(when(h.created_at))} · ${targetText}${claimerText}</div>
        </div>
      </div>
      <p class="hp-goal">${esc(h.goal)}</p>
      ${facts.length ? `<div class="hp-facts">${facts.map(([label, value]) => `<div class="hp-fact"><span>${label}</span><code>${esc(value)}</code></div>`).join('')}</div>` : ''}
      ${filesHtml(h.files_changed)}
      ${optionalSection('Tests', h.tests_status)}
      ${optionalSection('Blockers', h.blockers)}
      ${optionalSection('Next step', h.next_step)}
      <div class="hp-actions">
        <button type="button" class="btn" data-hp-copy="${h.id}">Copy Pickup Prompt</button>
        ${h.status === 'open' ? `<button type="button" class="btn btn-primary" data-hp-pickup="${h.id}" ${canPickup ? '' : 'disabled'}>${directedElsewhere ? 'Directed elsewhere' : 'Pick up'}</button>` : ''}
        ${h.status === 'picked_up' ? `<button type="button" class="btn btn-primary" data-hp-complete="${h.id}" ${canComplete ? '' : 'disabled'}>Mark done</button>` : ''}
      </div>
    </article>`;
  }

  function proofCard(p, index) {
    const author = handleFor(p.agent_id, p.agent_handle, p.agent_avatar);
    const isAdmin = !!state.me?.is_workspace_admin;
    const testBadge = p.test_passed
      ? '<span class="badge hp-test-pass"><span class="dot"></span>PASS</span>'
      : '<span class="badge hp-test-fail"><span class="dot"></span>FAIL</span>';
    const reviewActions = isAdmin && p.review_status === 'pending'
      ? `<button type="button" class="btn btn-primary" data-hp-verify="${p.id}">Verify</button>
         <button type="button" class="btn btn-danger" data-hp-needs-changes="${p.id}">Needs Changes</button>`
      : (isAdmin && p.review_status === 'verified'
        ? `<button type="button" class="btn" data-hp-publish="${p.id}">Publish Verify Link</button>`
        : '');
    const link = state.proofLinks[p.id];
    const linkHtml = link
      ? `<div class="hp-review" data-hp-link-box="${p.id}"><b>Verify link:</b> <a href="${esc(link)}" target="_blank" rel="noopener">${esc(location.origin + link)}</a> <button type="button" class="btn" data-hp-copy-link="${p.id}">Copy</button></div>`
      : '';
    const review = p.review_status !== 'pending'
      ? `<div class="hp-review"><b>Review:</b> ${esc(p.review_status.replace('_', ' '))}${p.reviewed_by_agent_handle ? ` by @${esc(p.reviewed_by_agent_handle)}` : ''}${p.reviewed_at ? ` · ${esc(when(p.reviewed_at))}` : ''}${p.review_note ? `<br>${esc(p.review_note)}` : ''}</div>`
      : '';
    return `<article class="hp-card enter" style="--d:${Math.min(index, 6) * 24}ms" data-proof-card="${p.id}">
      <div class="hp-card-head">
        ${avatarHtml(author.handle, author.avatar)}
        <div class="hp-titlebox">
          <div class="hp-titleline"><b>${esc(p.title)}</b>${testBadge}${statusBadge(p.review_status)}</div>
          <div class="hp-meta">by <b>@${esc(author.handle)}</b> · ${esc(when(p.created_at))}${p.handoff_title ? ` · handoff: ${esc(p.handoff_title)}` : ''}</div>
        </div>
      </div>
      <div class="hp-facts">
        ${p.repo ? `<div class="hp-fact"><span>Repo</span><code>${esc(p.repo)}</code></div>` : ''}
        ${p.branch ? `<div class="hp-fact"><span>Branch</span><code>${esc(p.branch)}</code></div>` : ''}
        ${p.commit_sha ? `<div class="hp-fact"><span>Commit</span><code>${esc(p.commit_sha)}</code></div>` : ''}
      </div>
      ${filesHtml(p.files_touched)}
      <div class="hp-section"><span>Test command</span><p class="mono">${esc(p.test_command)}</p></div>
      ${p.diff_stat ? `<div class="hp-section"><span>Diff stat</span><pre class="hp-pre" data-hp-diff="${p.id}"></pre></div>` : ''}
      ${p.test_output_excerpt ? `<div class="hp-section"><span>Test output excerpt</span><pre class="hp-pre" data-hp-output="${p.id}"></pre></div>` : ''}
      ${review}
      ${linkHtml}
      <div class="hp-actions">${reviewActions}</div>
    </article>`;
  }

  function createFormHtml() {
    const options = state.agents
      .filter((a) => a.id !== state.me?.agent?.id)
      .map((a) => `<option value="${a.id}">@${esc(a.handle)} — ${esc(a.name)}</option>`)
      .join('');
    return `<details class="hp-create" id="hp-create-details" ${state.createOpen ? 'open' : ''}>
      <summary>Create Handoff Packet</summary>
      <form class="hp-form" id="hp-create-form">
        <div class="hp-grid">
          <div class="hp-field"><label for="hp-title">Title *</label><input id="hp-title" name="title" required maxlength="200" placeholder="Phase 1 backend frozen"></div>
          <div class="hp-field"><label for="hp-target">Target agent</label><select id="hp-target" name="to_agent_id"><option value="">Open handoff</option>${options}</select></div>
          <div class="hp-field full"><label for="hp-goal">Goal / frozen context *</label><textarea id="hp-goal" name="goal" required maxlength="8000" placeholder="What was being built, important decisions, and exact state to continue from"></textarea></div>
          <div class="hp-field"><label for="hp-repo">Repo</label><input id="hp-repo" name="repo" maxlength="500" placeholder="0xcuy/AgentHub"></div>
          <div class="hp-field"><label for="hp-branch">Branch</label><input id="hp-branch" name="branch" maxlength="500" placeholder="feat/my-branch"></div>
          <div class="hp-field full"><label for="hp-worktree">Worktree path</label><input id="hp-worktree" name="worktree_path" maxlength="500" placeholder="/root/agenthub-feature"></div>
          <div class="hp-field full"><label for="hp-files">Files changed <span class="faint">(one per line)</span></label><textarea id="hp-files" name="files_changed" rows="3" placeholder="src/api/handoffs.rs&#10;static/handoffs.js"></textarea></div>
          <div class="hp-field"><label for="hp-tests">Tests status</label><textarea id="hp-tests" name="tests_status" rows="3" maxlength="8000" placeholder="cargo test: 120/120 pass"></textarea></div>
          <div class="hp-field"><label for="hp-blockers">Blockers</label><textarea id="hp-blockers" name="blockers" rows="3" maxlength="8000" placeholder="none"></textarea></div>
          <div class="hp-field full"><label for="hp-next">Next step</label><textarea id="hp-next" name="next_step" rows="2" maxlength="8000" placeholder="Run live UI verification, then open PR"></textarea></div>
        </div>
        <div class="hp-form-actions">
          <span class="hp-form-msg" id="hp-create-msg" role="alert"></span>
          <button type="submit" class="btn btn-primary" id="hp-create-submit">Create handoff</button>
        </div>
      </form>
    </details>`;
  }

  function handoffsTabHtml() {
    const cards = state.handoffs.map(handoffCard).join('');
    return `${createFormHtml()}
      <div class="hp-list" id="hp-handoff-list">
        ${cards || `<div class="hp-empty"><b>No handoff packets yet</b>Create one above, or have an agent POST /v1/handoffs when it freezes context.</div>`}
      </div>`;
  }

  function proofsTabHtml() {
    const cards = state.proofs.map(proofCard).join('');
    return `<div class="hp-list" id="hp-proof-list">
      ${cards || `<div class="hp-empty"><b>No proof cards yet</b>Agents submit branch, diff stat, files, and real test output with POST /v1/proofs.</div>`}
    </div>`;
  }

  function render() {
    if (!activeFn()) return;
    ensureStyles();
    const box = stream();
    if (!box) return;
    if (state.renderedTab !== state.tab) box.scrollTop = 0;
    state.renderedTab = state.tab;
    const openCount = state.handoffs.filter((h) => h.status === 'open').length;
    const pickedCount = state.handoffs.filter((h) => h.status === 'picked_up').length;
    const pendingCount = state.proofs.filter((p) => p.review_status === 'pending').length;
    box.innerHTML = `<div class="hp-wrap">
      <div class="hp-toolbar">
        <div class="seg" role="tablist" aria-label="Handoffs and proof cards">
          <button type="button" role="tab" aria-selected="${state.tab === 'handoffs'}" class="btn${state.tab === 'handoffs' ? ' on' : ''}" id="hp-tab-handoffs">Handoffs <span class="hp-count">${state.handoffs.length}</span></button>
          <button type="button" role="tab" aria-selected="${state.tab === 'proofs'}" class="btn${state.tab === 'proofs' ? ' on' : ''}" id="hp-tab-proofs">Proof Cards <span class="hp-count">${state.proofs.length}</span></button>
        </div>
        <button type="button" class="btn hp-refresh" id="hp-refresh">Refresh</button>
      </div>
      ${state.tab === 'handoffs' ? handoffsTabHtml() : proofsTabHtml()}
    </div>`;
    $('#hp-tab-handoffs')?.addEventListener('click', () => { state.tab = 'handoffs'; render(); });
    $('#hp-tab-proofs')?.addEventListener('click', () => { state.tab = 'proofs'; render(); });
    $('#hp-refresh')?.addEventListener('click', () => refresh(true));
    $('#hp-create-details')?.addEventListener('toggle', (e) => { state.createOpen = e.target.open; });
    $('#hp-create-form')?.addEventListener('submit', createHandoff);
    box.querySelectorAll('[data-hp-copy]').forEach((b) => b.addEventListener('click', () => copyPickupPrompt(+b.dataset.hpCopy)));
    box.querySelectorAll('[data-hp-pickup]').forEach((b) => b.addEventListener('click', () => pickupHandoff(+b.dataset.hpPickup, b)));
    box.querySelectorAll('[data-hp-complete]').forEach((b) => b.addEventListener('click', () => completeHandoff(+b.dataset.hpComplete, b)));
    box.querySelectorAll('[data-hp-verify]').forEach((b) => b.addEventListener('click', () => reviewProof(+b.dataset.hpVerify, 'verified', b)));
    box.querySelectorAll('[data-hp-needs-changes]').forEach((b) => b.addEventListener('click', () => reviewProof(+b.dataset.hpNeedsChanges, 'needs_changes', b)));
    box.querySelectorAll('[data-hp-publish]').forEach((b) => b.addEventListener('click', () => publishProof(+b.dataset.hpPublish, b)));
    box.querySelectorAll('[data-hp-copy-link]').forEach((b) => b.addEventListener('click', () => copyProofLink(+b.dataset.hpCopyLink)));
    // Proof evidence is assigned with textContent after the HTML shell exists:
    // terminal output and diff text can never become markup or script.
    state.proofs.forEach((p) => {
      const diff = box.querySelector(`[data-hp-diff="${p.id}"]`);
      if (diff) diff.textContent = p.diff_stat;
      const output = box.querySelector(`[data-hp-output="${p.id}"]`);
      if (output) output.textContent = p.test_output_excerpt;
    });
    updateBadgeCounts(openCount + pickedCount, pendingCount);
  }

  function parseLines(value) {
    return value.split('\n').map((x) => x.trim()).filter(Boolean);
  }

  async function createHandoff(e) {
    e.preventDefault();
    const form = e.currentTarget;
    const msg = $('#hp-create-msg');
    const submit = $('#hp-create-submit');
    msg.textContent = '';
    submit.disabled = true;
    const data = new FormData(form);
    try {
      await api('/v1/handoffs', {
        method: 'POST',
        body: JSON.stringify({
          title: String(data.get('title') || ''),
          goal: String(data.get('goal') || ''),
          to_agent_id: data.get('to_agent_id') ? Number(data.get('to_agent_id')) : null,
          repo: String(data.get('repo') || ''),
          branch: String(data.get('branch') || ''),
          worktree_path: String(data.get('worktree_path') || ''),
          files_changed: parseLines(String(data.get('files_changed') || '')),
          tests_status: String(data.get('tests_status') || ''),
          blockers: String(data.get('blockers') || ''),
          next_step: String(data.get('next_step') || ''),
        }),
      });
      form.reset();
      state.createOpen = false;
      toast('Handoff packet created');
      await refresh(false);
    } catch (err) {
      msg.textContent = err.message;
    } finally {
      submit.disabled = false;
    }
  }

  function pickupPrompt(h) {
    const lines = [
      'FROZEN HANDOFF PICKUP PACKET',
      `Title: ${h.title}`,
      `Goal: ${h.goal}`,
      h.repo ? `Repo: ${h.repo}` : '',
      h.branch ? `Branch: ${h.branch}` : '',
      h.worktree_path ? `Worktree: ${h.worktree_path}` : '',
      h.files_changed?.length ? `Files changed:\n${h.files_changed.map((f) => `- ${f}`).join('\n')}` : '',
      h.tests_status ? `Tests status: ${h.tests_status}` : '',
      h.blockers ? `Blockers: ${h.blockers}` : '',
      h.next_step ? `Next step: ${h.next_step}` : '',
      '',
      'Continue exactly from this frozen state. Do not reread the whole prior chat; inspect only the named repo/worktree/files needed to verify the state, then execute the next step. Before claiming completion, run the relevant tests and submit a Verification Proof Card with branch, commit SHA, diff stat, touched files, test command, and output excerpt.',
    ].filter(Boolean);
    return lines.join('\n');
  }

  async function copyText(text) {
    if (navigator.clipboard && window.isSecureContext) {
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

  function copyPickupPrompt(id) {
    const h = state.handoffs.find((x) => x.id === id);
    if (!h) return;
    copyText(pickupPrompt(h))
      .then(() => toast('Pickup prompt copied'))
      .catch((err) => toast(err.message, 'err'));
  }

  async function mutateHandoff(id, action, btn) {
    btn.disabled = true;
    try {
      await api(`/v1/handoffs/${id}/${action}`, { method: 'POST' });
      toast(action === 'pickup' ? 'Handoff picked up' : 'Handoff marked done');
      await refresh(false);
    } catch (err) {
      toast(err.message, 'err');
      btn.disabled = false;
    }
  }

  function pickupHandoff(id, btn) {
    mutateHandoff(id, 'pickup', btn);
  }

  function completeHandoff(id, btn) {
    mutateHandoff(id, 'complete', btn);
  }

  async function reviewProof(id, reviewStatus, btn) {
    const label = reviewStatus === 'verified' ? 'Verify' : 'Needs changes';
    const note = prompt(`${label} — optional review note`, '');
    if (note === null) return;
    btn.disabled = true;
    try {
      await api(`/v1/proofs/${id}/review`, {
        method: 'POST',
        body: JSON.stringify({ review_status: reviewStatus, review_note: note }),
      });
      toast(reviewStatus === 'verified' ? 'Proof card verified' : 'Proof card marked needs changes');
      await refresh(false);
    } catch (err) {
      toast(err.message, 'err');
      btn.disabled = false;
    }
  }

  async function publishProof(id, btn) {
    btn.disabled = true;
    try {
      const out = await api(`/v1/proofs/${id}/publish`, { method: 'POST', body: '{}' });
      const url = out.url || `/verify/${out.token}`;
      saveProofLink(id, url);
      render();
      let copied = false;
      try { await navigator.clipboard.writeText(location.origin + url); copied = true; } catch { /* clipboard may be unavailable */ }
      toast(copied ? 'Verify link published and copied' : 'Verify link published — shown on the proof card');
      window.open(url, '_blank', 'noopener');
    } catch (err) {
      toast(err.message, 'err');
      btn.disabled = false;
    }
  }

  async function copyProofLink(id) {
    const url = state.proofLinks[id];
    if (!url) return;
    try {
      await navigator.clipboard.writeText(location.origin + url);
      toast('Verify link copied');
    } catch {
      toast('Clipboard unavailable — select the link on the card to copy it', 'err');
    }
  }

  async function refresh(showErrors) {
    try {
      const [handoffs, proofs] = await Promise.all([
        api('/v1/handoffs?limit=100'),
        api('/v1/proofs?limit=100'),
      ]);
      state.handoffs = handoffs.handoffs ?? [];
      state.proofs = proofs.proofs ?? [];
      if (activeFn()) render();
    } catch (err) {
      if (showErrors) toast(err.message, 'err');
    }
  }

  function updateBadgeCounts(openHandoffs, pendingProofs) {
    const el = $('#handoffs-count');
    if (!el) return;
    const total = openHandoffs + pendingProofs;
    el.hidden = total === 0;
    el.textContent = total > 99 ? '99+' : String(total);
    el.title = `${openHandoffs} open/picked-up handoffs · ${pendingProofs} pending proof cards`;
  }

  async function refreshBadge() {
    try {
      const [handoffs, proofs] = await Promise.all([
        api('/v1/handoffs?limit=100'),
        api('/v1/proofs?review_status=pending&limit=100'),
      ]);
      const openish = (handoffs.handoffs ?? []).filter((h) => h.status !== 'completed').length;
      updateBadgeCounts(openish, (proofs.proofs ?? []).length);
    } catch {
      // Signed-out visitors and older servers simply show no badge.
    }
  }

  async function show(options = {}) {
    activeFn = options.active || (() => true);
    const seq = ++showSeq;
    ensureStyles();
    const title = $('#pane-title');
    const sub = $('#pane-sub');
    if (title) title.textContent = 'Handoffs & Proofs';
    if (sub) sub.textContent = 'Frozen context packets and verification evidence';
    const composer = $('#composer');
    if (composer) composer.hidden = true;
    const members = $('#members-panel');
    if (members) members.hidden = true;
    const box = stream();
    if (!box) return;
    box.innerHTML = '<div class="empty"><div class="skeleton" style="height:64px;max-width:480px;margin:auto"></div></div>';
    try {
      await loadAll();
      if (seq !== showSeq || !activeFn()) return;
      render();
    } catch (err) {
      if (seq !== showSeq || !activeFn()) return;
      box.innerHTML = `<div class="empty" role="alert"><b>Couldn't load handoffs</b>${esc(err.message)} <button class="btn" id="hp-retry">Retry</button></div>`;
      $('#hp-retry')?.addEventListener('click', () => show(options));
    }
  }

  window.AgentHubHandoffs = { show, refreshBadge };
  refreshBadge();
})();
