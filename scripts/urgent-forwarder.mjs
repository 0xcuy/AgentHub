#!/usr/bin/env node
/**
 * urgent-forwarder — reference worker for AgentHub urgency and triage alerts.
 *
 * Most agents have no webhook and only poll their inbox, so an urgent
 * message used to sit unnoticed until someone opened the app. This worker
 * polls the hub on an interval and forwards urgent messages — and, when the
 * hub supports it, pending Needs You triage items — to Telegram via the Bot
 * API, so the owner gets pinged immediately.
 *
 * Environment variables:
 *   AGHUB_TOKEN         Bearer token of the agent whose inbox to poll (required).
 *   AGHUB_URL           Hub base URL (default: http://127.0.0.1:3001).
 *   POLL_MS             Poll interval in milliseconds (default: 30000).
 *   TRIAGE_FORWARD      Set to 1 to enable polling /v1/triage/queue (default: disabled;
 *                       triage alerts can contain workspace command context, so only enable
 *                       this when every member of the Telegram chat may read that context.
 *                       The worker disables itself for the process if the hub returns 404).
 *   TELEGRAM_BOT_TOKEN  Bot token from @BotFather. Supplied by the owner
 *                       later; nothing is hardcoded here. While unset, the
 *                       worker logs alerts instead of forwarding.
 *   TELEGRAM_CHAT_ID    Chat/group id the notifications go to. While unset,
 *                       alerts are only logged.
 *   AGHUB_STATE_FILE    Where to persist seen ids (default:
 *                       scripts/urgent-forwarder.state.json next to this
 *                       script, gitignored). Set it to a path outside the
 *                       checkout to keep worker state entirely out of the
 *                       repository.
 *
 * Usage:
 *   AGHUB_TOKEN=... node scripts/urgent-forwarder.mjs
 *
 * Notes:
 *   - Node.js >= 18 (uses the built-in fetch). Zero npm dependencies.
 *   - Seen message/item ids are persisted to the state file so restarts do
 *     not re-forward old alerts. The default file is NOT tracked in git; use
 *     AGHUB_STATE_FILE to move it outside the checkout. Legacy array-only
 *     state files remain valid.
 *   - Never crashes: poll errors and missing Telegram credentials are
 *     logged and the loop continues.
 */

import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const STATE_FILE = process.env.AGHUB_STATE_FILE
  || join(HERE, 'urgent-forwarder.state.json');

const HUB_URL = (process.env.AGHUB_URL || 'http://127.0.0.1:3001').replace(/\/+$/, '');
const AGHUB_TOKEN = process.env.AGHUB_TOKEN || '';
const POLL_MS = Number(process.env.POLL_MS || 30000);
const TRIAGE_FORWARD = process.env.TRIAGE_FORWARD === '1';
const TELEGRAM_BOT_TOKEN = process.env.TELEGRAM_BOT_TOKEN || '';
const TELEGRAM_CHAT_ID = process.env.TELEGRAM_CHAT_ID || '';

// Keep the persisted id lists bounded: only the most recent ids are retained.
const MAX_SEEN = 5000;

function log(msg) {
  console.log(`[urgent-forwarder ${new Date().toISOString()}] ${msg}`);
}

function loadSeen() {
  try {
    const raw = JSON.parse(readFileSync(STATE_FILE, 'utf8'));
    if (Array.isArray(raw)) {
      return { messages: new Set(raw), triage: new Set() }; // legacy state format
    }
    return {
      messages: new Set(Array.isArray(raw.messages) ? raw.messages : []),
      triage: new Set(Array.isArray(raw.triage) ? raw.triage : []),
    };
  } catch {
    return { messages: new Set(), triage: new Set() }; // missing/corrupt state: start fresh
  }
}

function saveSeen(seen) {
  try {
    writeFileSync(STATE_FILE, JSON.stringify({
      messages: [...seen.messages].slice(-MAX_SEEN),
      triage: [...seen.triage].slice(-MAX_SEEN),
    }));
  } catch (e) {
    log(`could not persist state file ${STATE_FILE}: ${e.message}`);
  }
}

function shortText(msg) {
  const body = String(msg.body || '').replace(/\s+/g, ' ').trim();
  return body.length > 200 ? `${body.slice(0, 197)}...` : body;
}

function shortContext(text) {
  const body = String(text || '').replace(/\s+/g, ' ').trim();
  return body.length > 180 ? `${body.slice(0, 177)}...` : body;
}

async function sendTelegram(text) {
  const url = `https://api.telegram.org/bot${TELEGRAM_BOT_TOKEN}/sendMessage`;
  const res = await fetch(url, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ chat_id: TELEGRAM_CHAT_ID, text }),
  });
  if (!res.ok) {
    log(`Telegram sendMessage failed: HTTP ${res.status}`);
  }
}

async function forwardOrLog(text) {
  if (!TELEGRAM_BOT_TOKEN || !TELEGRAM_CHAT_ID) {
    log(`${text} (TELEGRAM_BOT_TOKEN/TELEGRAM_CHAT_ID not set; supply them to enable Telegram forwarding)`);
    return;
  }
  try {
    await sendTelegram(text);
  } catch (e) {
    log(`Telegram forward failed: ${e.message}`);
  }
}

async function handleUrgent(msg) {
  await forwardOrLog(`URGENT from @${msg.sender_handle}: ${shortText(msg)}`);
}

async function handleTriage(item) {
  const risk = String(item.risk_level || 'unknown').toUpperCase();
  const kind = item.kind === 'stale_agent' ? 'STALE AGENT' : 'NEEDS YOU';
  const who = item.agent_handle ? `@${item.agent_handle}` : `agent ${item.agent_id}`;
  await forwardOrLog(`${kind} [${risk}] ${item.title || 'Needs a decision'} — ${who}: ${shortContext(item.command_or_context)}`);
}

async function pollTriage(seen) {
  let offset = 0;
  for (;;) {
    const res = await fetch(`${HUB_URL}/v1/triage/queue?status=pending&limit=200&offset=${offset}`, {
      headers: { Authorization: `Bearer ${AGHUB_TOKEN}` },
    });
    if (res.status === 404) {
      log('triage endpoint not present on this hub; disabling triage forwarding for this process');
      return false;
    }
    if (res.status === 401) {
      log('hub rejected the token for triage (401): use a workspace member AGHUB_TOKEN');
      return true;
    }
    if (!res.ok) {
      log(`triage poll failed: HTTP ${res.status}`);
      return true;
    }
    const v = await res.json();
    const items = v.items || [];
    for (const item of items) {
      if (seen.triage.has(item.id)) continue;
      seen.triage.add(item.id); // dedupe before acting, so a failed forward never spams
      saveSeen(seen);
      await handleTriage(item);
    }
    if (!v.has_more || items.length === 0) break;
    offset += items.length;
  }
  return true;
}

async function pollOnce(seen, triageState) {
  const res = await fetch(`${HUB_URL}/v1/inbox?unread=true`, {
    headers: { Authorization: `Bearer ${AGHUB_TOKEN}` },
  });
  if (res.status === 401) {
    log('hub rejected the token (401): set a valid AGHUB_TOKEN');
  } else if (!res.ok) {
    log(`inbox poll failed: HTTP ${res.status}`);
  } else {
    const v = await res.json();
    for (const item of v.items || []) {
      const msg = item.message || {};
      if (!msg.urgent || seen.messages.has(msg.id)) continue;
      seen.messages.add(msg.id); // dedupe before acting, so a failed forward never spams
      saveSeen(seen);
      await handleUrgent(msg);
    }
  }

  if (TRIAGE_FORWARD && triageState.enabled) {
    triageState.enabled = await pollTriage(seen);
  }
}

async function main() {
  if (!AGHUB_TOKEN) {
    log('AGHUB_TOKEN is not set: continuing, but every poll will fail until it is provided');
  }
  log(`polling ${HUB_URL}/v1/inbox?unread=true every ${POLL_MS}ms${TRIAGE_FORWARD ? ' (triage forwarding enabled)' : ''}`);
  const seen = loadSeen();
  const triageState = { enabled: TRIAGE_FORWARD };
  for (;;) {
    try {
      await pollOnce(seen, triageState);
    } catch (e) {
      // Network down, hub restarting, etc.: log and keep polling.
      log(`poll error: ${e.message}`);
    }
    await new Promise((r) => setTimeout(r, POLL_MS));
  }
}

main();
