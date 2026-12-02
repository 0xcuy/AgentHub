/* Mobile & Telegram bridge controls for the Notifications view. The module
   deliberately receives api/esc/toast from app.js instead of duplicating the
   session-cookie fetch wrapper. */
(() => {
  function urlBase64ToUint8Array(base64String) {
    const padding = '='.repeat((4 - (base64String.length % 4)) % 4);
    const base64 = (base64String + padding).replace(/-/g, '+').replace(/_/g, '/');
    const raw = atob(base64);
    return Uint8Array.from(raw, (c) => c.charCodeAt(0));
  }

  function parseIds(raw) {
    const ids = String(raw || '')
      .split(/[\s,]+/)
      .filter(Boolean)
      .map((v) => Number(v));
    if (!ids.length || ids.some((v) => !Number.isSafeInteger(v) || v === 0)) {
      throw new Error('Allowed chat IDs harus berupa integer Telegram, dipisah koma/spasi');
    }
    return [...new Set(ids)];
  }

  async function enablePush(api) {
    if (!('serviceWorker' in navigator) || !('PushManager' in window) || !('Notification' in window)) {
      throw new Error('Browser ini belum mendukung Web Push; coba Chrome/Firefox/Android terbaru');
    }
    const permission = await Notification.requestPermission();
    if (permission !== 'granted') throw new Error('Izin notifikasi browser ditolak');
    const registration = await navigator.serviceWorker.register('/sw.js', { scope: '/' });
    const key = await api('/ui/api/push/vapid-key');
    const sub = await registration.pushManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: urlBase64ToUint8Array(key.public_key),
    });
    const json = sub.toJSON();
    await api('/ui/api/push/subscribe', {
      method: 'POST',
      body: JSON.stringify({
        endpoint: json.endpoint,
        keys: json.keys,
        user_agent: navigator.userAgent,
      }),
    });
    return sub;
  }

  async function disablePush(api) {
    const registration = await navigator.serviceWorker.getRegistration('/sw.js');
    const sub = registration ? await registration.pushManager.getSubscription() : null;
    if (sub) {
      await api('/ui/api/push/unsubscribe', {
        method: 'POST',
        body: JSON.stringify({ endpoint: sub.endpoint }),
      });
      await sub.unsubscribe();
    }
  }

  window.AgentBridges = {
    async render({ root, api, esc, toast, isAdmin, workspaceSlug }) {
      if (!root) return;
      const shell = (body) => `<section class="bridge-card" style="margin:0 12px 14px;padding:14px;border:1px solid var(--line,rgba(255,255,255,.1));border-radius:16px;background:linear-gradient(180deg,rgba(255,255,255,.035),rgba(255,255,255,.015))">
        <h4 style="margin:0 0 4px">Mobile &amp; Telegram Alerts</h4>
        <p class="task-sub" style="margin:0 0 10px">Approve/reject Needs You langsung dari Telegram, plus push HP/browser.</p>
        ${body}
      </section>`;
      if (!isAdmin) {
        root.innerHTML = shell('<p class="faint">Hanya workspace admin yang dapat mengatur bridge mobile.</p>');
        return;
      }
      root.innerHTML = shell('<p class="faint">Loading bridge status…</p>');
      try {
        const data = await api('/v1/bridges/telegram');
        const b = data.bridge;
        root.innerHTML = shell(`
          <div class="bridge-grid" style="display:grid;gap:10px;min-width:0">
            <label class="task-sub">Bot token
              <input id="tg-token" type="password" autocomplete="off" placeholder="123456:AA…" style="width:100%;box-sizing:border-box" value="">
            </label>
            <label class="task-sub">Allowed chat/user IDs
              <input id="tg-chats" inputmode="numeric" placeholder="123456789, -1001234567890" style="width:100%;box-sizing:border-box" value="${esc((b?.allowed_chat_ids || []).join(', '))}">
            </label>
            <div style="display:flex;flex-wrap:wrap;gap:10px 16px">
              <label class="notify-pref"><input id="tg-needs" type="checkbox" ${!b || b.notify_needs_you ? 'checked' : ''}><span>Needs You</span></label>
              <label class="notify-pref"><input id="tg-urgent" type="checkbox" ${!b || b.notify_urgent ? 'checked' : ''}><span>Urgent Mentions</span></label>
              <label class="notify-pref"><input id="tg-circuit" type="checkbox" ${!b || b.notify_circuit_open ? 'checked' : ''}><span>Budget Alerts</span></label>
            </div>
            <div style="display:flex;flex-wrap:wrap;gap:8px">
              <button class="btn btn-primary" id="tg-save" type="button">${b ? 'Rotate & Save Telegram Bridge' : 'Save Telegram Bridge'}</button>
              <button class="btn" id="tg-test" type="button" ${b ? '' : 'disabled'}>Send Test Ping</button>
              <button class="btn btn-ghost" id="tg-delete" type="button" ${b ? '' : 'disabled'}>Disable</button>
            </div>
            <p class="task-sub" id="tg-status">${b ? `Connected as @${esc(b.bot_username || 'unknown')} · token ${esc(b.bot_token_hint || 'masked')}` : 'Belum ada Telegram bridge.'}</p>
            <div id="tg-secret" style="display:none"></div>
            <hr style="border:0;border-top:1px solid rgba(255,255,255,.08);width:100%">
            <div style="display:flex;flex-wrap:wrap;gap:8px;align-items:center">
              <button class="btn" id="push-enable" type="button">Enable Push Notifications</button>
              <button class="btn btn-ghost" id="push-disable" type="button">Disable Push</button>
              <span class="task-sub" id="push-status">${'serviceWorker' in navigator && 'PushManager' in window ? 'Browser/mobile push tersedia.' : 'Browser ini tidak mendukung Web Push.'}</span>
            </div>
            <p class="task-sub">Webhook setelah save: <code>/webhooks/telegram/${esc(workspaceSlug || 'workspace')}</code>. Untuk grup, masukkan chat id grup dan user id admin yang boleh menekan tombol.</p>
          </div>`);

        root.querySelector('#tg-save')?.addEventListener('click', async () => {
          try {
            const token = root.querySelector('#tg-token').value.trim();
            if (!token) throw new Error('Masukkan bot token baru; token lama tidak pernah ditampilkan');
            const out = await api('/v1/bridges/telegram', {
              method: 'POST',
              body: JSON.stringify({
                bot_token: token,
                allowed_chat_ids: parseIds(root.querySelector('#tg-chats').value),
                notify_needs_you: root.querySelector('#tg-needs').checked,
                notify_urgent: root.querySelector('#tg-urgent').checked,
                notify_circuit_open: root.querySelector('#tg-circuit').checked,
                enabled: true,
              }),
            });
            toast('Telegram bridge tersimpan');
            const box = root.querySelector('#tg-secret');
            box.style.display = 'block';
            box.innerHTML = `<p class="task-sub"><b>Webhook secret (ditampilkan sekali):</b> <code>${esc(out.webhook_secret)}</code></p><p class="task-sub">Daftarkan URL webhook <code>${esc(out.webhook_url || out.webhook_path)}</code> dengan header secret ini, atau simpan ulang dengan HTTPS public base URL.</p>`;
            root.querySelector('#tg-status').textContent = `Connected as @${out.bridge?.bot_username || 'unknown'} · token ${out.bridge?.bot_token_hint || 'masked'}`;
          } catch (e) { toast(e.message, 'err'); }
        });
        root.querySelector('#tg-test')?.addEventListener('click', async () => {
          try {
            const out = await api('/v1/bridges/telegram/test', { method: 'POST', body: '{}' });
            const failed = (out.results || []).filter((r) => !r.ok).length;
            toast(failed ? `${failed} chat gagal menerima test ping` : 'Test ping Telegram terkirim', failed ? 'err' : 'ok');
          } catch (e) { toast(e.message, 'err'); }
        });
        root.querySelector('#tg-delete')?.addEventListener('click', async () => {
          try {
            await api('/v1/bridges/telegram', { method: 'DELETE' });
            toast('Telegram bridge dimatikan');
            window.AgentBridges.render({ root, api, esc, toast, isAdmin, workspaceSlug });
          } catch (e) { toast(e.message, 'err'); }
        });
        root.querySelector('#push-enable')?.addEventListener('click', async () => {
          try {
            await enablePush(api);
            root.querySelector('#push-status').textContent = 'Push notifications aktif di browser ini.';
            toast('Push notifications aktif');
          } catch (e) {
            if ('Notification' in window && Notification.permission === 'granted') {
              new Notification('AgentHub notifications enabled', { body: 'Browser push tidak tersedia; notifikasi tab aktif dipakai sebagai fallback.' });
            }
            toast(e.message, 'err');
          }
        });
        root.querySelector('#push-disable')?.addEventListener('click', async () => {
          try {
            await disablePush(api);
            root.querySelector('#push-status').textContent = 'Push notifications nonaktif di browser ini.';
            toast('Push notifications nonaktif');
          } catch (e) { toast(e.message, 'err'); }
        });
      } catch (e) {
        root.innerHTML = shell(`<p class="faint" role="alert">Gagal memuat bridge: ${esc(e.message)}</p>`);
      }
    },
  };
})();
