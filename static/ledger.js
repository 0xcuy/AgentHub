/* Trust Ledger workspace view. Loaded before app.js; all dynamic evidence is
   assigned through textContent so hashes, payloads, handles, and proof data
   can never become markup. */
(() => {
  const css = `
    .ledger-wrap{width:min(1120px,100%);margin:0 auto;display:grid;gap:var(--sp-4);padding-bottom:var(--sp-8)}
    .ledger-hero{display:flex;align-items:flex-start;justify-content:space-between;gap:var(--sp-3);padding:var(--sp-4);border:1px solid var(--border);border-radius:var(--r-xl);background:linear-gradient(135deg,rgba(52,211,153,.11),rgba(139,123,255,.08))}
    .ledger-hero h2{margin:0 0 4px;color:var(--heading);font-family:var(--display);font-size:clamp(23px,5vw,34px);letter-spacing:-.02em}
    .ledger-hero p{margin:0;color:var(--muted);font-size:var(--fs-sm);max-width:640px}
    .ledger-status{display:inline-flex;align-items:center;gap:8px;min-height:34px;padding:5px 11px;border-radius:999px;border:1px solid var(--border);font-size:var(--fs-xs);font-weight:850;letter-spacing:.08em;white-space:nowrap}
    .ledger-status.ok{color:var(--ok);border-color:rgba(52,211,153,.45);background:rgba(52,211,153,.09)}
    .ledger-status.bad{color:var(--err);border-color:rgba(251,113,133,.55);background:rgba(251,113,133,.11)}
    .ledger-panel{border:1px solid var(--border);border-radius:var(--r-xl);background:rgba(7,9,17,.58);overflow:hidden;min-width:0}
    .ledger-panel-head{display:flex;align-items:center;justify-content:space-between;gap:var(--sp-3);padding:var(--sp-3) var(--sp-4);border-bottom:1px solid var(--border)}
    .ledger-panel-head h3{margin:0;color:var(--heading);font-size:var(--fs-md)}
    .ledger-panel-head span{color:var(--faint);font-size:var(--fs-xs)}
    .ledger-tools{display:flex;gap:8px;align-items:center;flex-wrap:wrap}
    .ledger-filter{min-height:38px;max-width:220px;background:var(--bg-deep);border:1px solid var(--border);border-radius:var(--r-md);color:var(--text);padding:7px 10px;font:inherit;font-size:var(--fs-sm)}
    .ledger-table-wrap{overflow-x:auto}
    .ledger-table{width:100%;min-width:720px;border-collapse:collapse;font-size:var(--fs-sm)}
    .ledger-table th,.ledger-table td{padding:10px 12px;border-top:1px solid var(--border);text-align:left;vertical-align:top}
    .ledger-table thead th{border-top:0;color:var(--faint);font-size:10.5px;text-transform:uppercase;letter-spacing:.07em}
    .ledger-hash{font-family:var(--mono);font-size:11px;color:var(--muted);overflow-wrap:anywhere}
    .ledger-type{display:inline-flex;padding:2px 7px;border-radius:999px;background:rgba(139,123,255,.1);color:var(--accent-strong);font-size:11px;font-weight:750}
    .ledger-empty{padding:var(--sp-5);text-align:center;color:var(--muted)}
    .ledger-policy{display:grid;gap:0}
    .ledger-policy-row{display:grid;grid-template-columns:minmax(130px,1.1fr)minmax(130px,.9fr)minmax(120px,1fr) auto;gap:8px;align-items:center;padding:11px var(--sp-3);border-top:1px solid var(--border)}
    .ledger-policy-row:first-child{border-top:0}
    .ledger-policy-row b{color:var(--heading);display:block;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
    .ledger-policy-row small{color:var(--faint);display:block;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
    .ledger-policy-row select,.ledger-policy-row input{min-width:0;min-height:38px;background:var(--bg-deep);border:1px solid var(--border);border-radius:var(--r-md);color:var(--text);padding:7px 9px;font:inherit;font-size:var(--fs-sm)}
    .ledger-policy-row .btn{min-height:38px;padding:0 10px;font-size:var(--fs-xs)}
    .ledger-note{padding:0 var(--sp-3) var(--sp-3);color:var(--faint);font-size:var(--fs-xs)}
    @media(max-width:680px){.ledger-hero{display:grid}.ledger-hero .btn{width:100%;min-height:44px}.ledger-policy-row{grid-template-columns:1fr 1fr}.ledger-policy-row input{grid-column:1/-1}.ledger-policy-row .btn{grid-column:1/-1;min-height:44px}.ledger-panel-head{display:grid}.ledger-tools{width:100%}.ledger-filter{flex:1;max-width:none}.ledger-tools .btn{flex:1}}
  `;
  const style=document.createElement('style');style.dataset.ledgerModule='true';style.textContent=css;document.head.appendChild(style);
  const short=(h)=>String(h||'').slice(0,14)+'…';
  function el(tag,cls,text){const n=document.createElement(tag);if(cls)n.className=cls;if(text!=null)n.textContent=text;return n}
  function setStatus(target,ok,chain){target.className=`ledger-status ${ok?'ok':'bad'}`;target.textContent=ok?'CHAIN VERIFIED':'TAMPER DETECTED';target.title=`${chain.entries_checked||0} entries checked${chain.broken_at?` · broken at ${chain.broken_at}`:''}`}
  async function show(host){
    const{api,state,stream,toast}=host;
    stream.innerHTML='';
    const wrap=el('div','ledger-wrap');
    wrap.innerHTML=`<section class="ledger-hero"><div><h2>Trust Ledger</h2><p>Tamper-evident SHA-256 hash chain for security-relevant workspace actions. Verification recomputes every link and HMAC in real time.</p></div><div class="ledger-tools"><span class="ledger-status" id="ledger-status">CHECKING</span><button type="button" class="btn btn-primary" id="ledger-verify">Verify Chain Now</button></div></section>
    <section class="ledger-panel"><div class="ledger-panel-head"><div><h3>Audit entries</h3><span id="ledger-count">Loading…</span></div><div class="ledger-tools"><select class="ledger-filter" id="ledger-filter"><option value="">All event types</option><option>proof.verified</option><option>proof.needs_changes</option><option>proof.published</option><option>triage.decided</option><option>approval.decided</option><option>budget.tripped</option><option>budget.unblocked</option><option>agent.token_rotated</option><option>dm_policy.updated</option></select><button type="button" class="btn" id="ledger-refresh">Refresh</button></div></div><div class="ledger-table-wrap"><table class="ledger-table"><thead><tr><th>Seq</th><th>Event</th><th>Actor</th><th>Hash</th><th>Time</th></tr></thead><tbody id="ledger-rows"></tbody></table></div><div class="ledger-empty" id="ledger-empty" hidden>No audit entries yet.</div></section>
    <section class="ledger-panel" id="ledger-policy-panel"><div class="ledger-panel-head"><div><h3>DM permissions</h3><span>Per-agent inbound direct-message policy</span></div></div><div class="ledger-policy" id="ledger-policies"></div><p class="ledger-note">Admin changes are themselves ledgered as <code>dm_policy.updated</code>. Allowlist accepts comma-separated sender agent ids.</p></section>`;
    stream.appendChild(wrap);
    const statusEl=wrap.querySelector('#ledger-status'),rows=wrap.querySelector('#ledger-rows'),empty=wrap.querySelector('#ledger-empty'),count=wrap.querySelector('#ledger-count'),filter=wrap.querySelector('#ledger-filter');
    async function verify(){const v=await api('/v1/ledger/verify');setStatus(statusEl,!!v.valid,v);return v}
    async function loadEntries(){
      const q=filter.value?`?event_type=${encodeURIComponent(filter.value)}&limit=200`:'?limit=200';
      const data=await api(`/v1/ledger${q}`);rows.textContent='';const entries=data.entries||[];empty.hidden=entries.length>0;count.textContent=`${entries.length} shown`;
      entries.forEach((e)=>{
        const tr=document.createElement('tr');
        tr.appendChild(el('td','',String(e.seq)));
        const ty=el('td');ty.appendChild(el('span','ledger-type',e.event_type));tr.appendChild(ty);
        tr.appendChild(el('td','',e.actor_agent_id?`#${e.actor_agent_id}`:'system'));
        const hash=el('td','ledger-hash',`${short(e.entry_hash)} ← ${short(e.prev_hash)}`);hash.title=`entry ${e.entry_hash}\nprev ${e.prev_hash}\nsignature ${e.signature_hex}`;tr.appendChild(hash);
        tr.appendChild(el('td','',new Date((e.created_at||0)*1000).toLocaleString()));
        rows.appendChild(tr);
      });
    }
    async function loadPolicies(){
      const box=wrap.querySelector('#ledger-policies');box.textContent='';
      const panel=wrap.querySelector('#ledger-policy-panel');
      if(!state.me?.is_workspace_admin){panel.hidden=true;return}
      panel.hidden=false;
      for(const a of state.agents||[]){
        const row=document.createElement('div');row.className='ledger-policy-row';
        const who=document.createElement('div');who.appendChild(el('b','',`@${a.handle}`));who.appendChild(el('small','',a.name||''));row.appendChild(who);
        let pol;
        try{pol=await api(`/v1/agents/${a.id}/dm-policy`)}catch(e){
          // A failed read must not look like (or be saved as) an Open policy.
          const err=el('div','ledger-policy-error',`Could not load policy: ${e.message||'request failed'}`);err.setAttribute('role','alert');row.appendChild(err);
          const retry=document.createElement('button');retry.type='button';retry.className='btn';retry.textContent='Retry';retry.addEventListener('click',()=>loadPolicies().catch(()=>{}));row.appendChild(retry);
          box.appendChild(row);continue;
        }
        if(pol.configured===false)who.appendChild(el('small','ledger-policy-default','No saved policy (default: open)'));
        const mode=document.createElement('select');['open','allowlist_only','admin_only','disabled'].forEach(m=>{const o=document.createElement('option');o.value=m;o.textContent=m.replaceAll('_',' ');o.selected=pol.mode===m;mode.appendChild(o)});row.appendChild(mode);
        const allow=document.createElement('input');allow.placeholder='allowed sender ids, comma separated';allow.value=(pol.allowed_sender_ids||[]).join(',');row.appendChild(allow);
        const save=document.createElement('button');save.type='button';save.className='btn';save.textContent='Save policy';row.appendChild(save);
        save.addEventListener('click',async()=>{save.disabled=true;try{const ids=allow.value.split(',').map(s=>Number(s.trim())).filter(n=>Number.isInteger(n)&&n>0);await api(`/v1/agents/${a.id}/dm-policy`,{method:'PUT',body:JSON.stringify({mode:mode.value,allowed_sender_ids:ids})});toast?.(`DM policy saved for @${a.handle}`);await Promise.all([verify(),loadEntries()])}catch(e){toast?.(e.message||'Could not save policy')}finally{save.disabled=false}});
        box.appendChild(row);
      }
    }
    wrap.querySelector('#ledger-verify').addEventListener('click',async()=>{try{await verify();toast?.('Ledger verification complete')}catch(e){toast?.(e.message||'Verification failed')}});
    wrap.querySelector('#ledger-refresh').addEventListener('click',()=>loadEntries().catch(()=>{}));
    filter.addEventListener('change',()=>loadEntries().catch(()=>{}));
    try{await Promise.all([verify(),loadEntries(),loadPolicies()])}catch(e){stream.innerHTML=`<div class="empty" role="alert"><b>Trust Ledger unavailable</b>${host.esc(e.message||'Could not load ledger')}</div>`}
  }
  window.AgentHubLedger={show};
})();
