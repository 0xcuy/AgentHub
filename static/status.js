(() => {
  'use strict';

  const banner = document.getElementById('overall-banner');
  const overallStatus = document.getElementById('overall-status');
  const lastChecked = document.getElementById('last-checked');
  const refreshButton = document.getElementById('refresh-check');
  const uptimeValue = document.getElementById('uptime-value');
  const latencyValue = document.getElementById('latency-value');
  const versionValue = document.getElementById('version-value');

  function formatUptime(totalSeconds) {
    const seconds = Math.max(0, Math.floor(Number(totalSeconds) || 0));
    const days = Math.floor(seconds / 86400);
    const hours = Math.floor((seconds % 86400) / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    const secs = seconds % 60;
    return `${days}d ${hours}h ${minutes}m ${secs}s`;
  }

  function setBanner(kind, title) {
    banner.classList.remove('degraded', 'down');
    if (kind !== 'operational') banner.classList.add(kind);
    overallStatus.textContent = title;
  }

  function renderBadge(element, state) {
    const normalized = state === 'operational' ? 'operational' : 'degraded';
    element.classList.remove('degraded', 'down');
    if (normalized !== 'operational') element.classList.add('degraded');
    element.textContent = normalized === 'operational' ? 'Operational' : 'Degraded';
  }

  function render(data, httpStatus) {
    const operational = data.status === 'operational';
    setBanner(operational ? 'operational' : 'degraded', operational ? 'All Systems Operational' : 'System Degraded');

    const checkedAt = data.checked_at ? new Date(data.checked_at) : new Date();
    const checkedText = Number.isNaN(checkedAt.getTime()) ? String(data.checked_at || 'just now') : checkedAt.toLocaleString();
    lastChecked.textContent = `Last checked ${checkedText} · HTTP ${httpStatus}`;

    uptimeValue.textContent = formatUptime(data.uptime_seconds);
    const latency = Number(data.db_latency_ms);
    latencyValue.textContent = `${Number.isFinite(latency) ? latency.toFixed(2) : '0.00'} ms`;
    versionValue.textContent = `v${String(data.version || 'unknown')}`;

    const components = data.components && typeof data.components === 'object' ? data.components : {};
    document.querySelectorAll('[data-component-badge]').forEach((element) => {
      renderBadge(element, components[element.getAttribute('data-component-badge')]);
    });
  }

  function renderNotChecked(title, detail, severity) {
    setBanner(severity, title);
    lastChecked.textContent = `Last checked ${new Date().toLocaleString()} · ${detail}`;
    uptimeValue.textContent = 'Not checked';
    latencyValue.textContent = 'Not checked';
    versionValue.textContent = 'Not checked';
    document.querySelectorAll('[data-component-badge]').forEach((element) => {
      element.classList.remove('down');
      element.classList.add('degraded');
      element.textContent = 'Not checked';
    });
  }

  function renderFailure() {
    renderNotChecked('Status endpoint unreachable', 'request failed', 'down');
  }

  async function refresh() {
    refreshButton.disabled = true;
    try {
      const response = await fetch('/status.json', { cache: 'no-store', headers: { Accept: 'application/json' } });
      if (response.status === 429) {
        renderNotChecked('Status checks temporarily rate limited', 'HTTP 429 · no health probe ran', 'degraded');
        return;
      }
      if (!response.ok && response.status !== 503) {
        renderNotChecked('Status endpoint unavailable', `HTTP ${response.status} · no health probe ran`, 'down');
        return;
      }
      const data = await response.json();
      render(data, response.status);
    } catch (_) {
      renderFailure();
    } finally {
      refreshButton.disabled = false;
    }
  }

  refreshButton.addEventListener('click', refresh);
  refresh();
  window.setInterval(refresh, 30000);
})();
