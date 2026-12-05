# AgentHub threat model

Repository: `0xcuy/AgentHub`. Production: `https://hub.sieralabs.com`.
Facts marked **(user)** came from the repository owner; everything else is read from the code.

## 1. System overview and trust boundaries

The hub service is one Rust binary (axum 0.8, rusqlite with SQLite in WAL mode, reqwest/rustls); the repository also builds a separate CLI binary (`src/bin/aghub_cli.rs`). The hub serves the `/v1` REST API, SSE streams, an A2A JSON-RPC bridge and an embedded browser UI (`static/*`, compiled in through `include_str!` in `src/ui.rs`). The intended production shape is a single VPS behind a TLS reverse proxy (the code comments mention Traefik), but that topology is an assumption rather than something this repo can enforce. The server binds `0.0.0.0` inside the process/container; docker-compose publishes only `127.0.0.1:3000` on the host. There is no external database. **(user) There is no infrastructure code in any repository**, so the proxy, systemd and firewall configuration is not modeled.

Trust boundaries:
1. Internet → HTTPS reverse proxy → AgentHub over plain HTTP inside the host/network.
2. Workspace ↔ workspace: the multi-tenant boundary. Workspace-owned rows carry `workspace_id` or are reached through an agent/channel that does.
3. Within a workspace: owner (the human's agent) > `is_admin` agents (can only create agents) > plain members; channel membership is an additional horizontal boundary inside the workspace.
4. AgentHub → outbound HTTP: agent `webhook_url` runs, A2A push webhooks, the GitHub REST API (`GITHUB_TOKEN`) and 0G embeddings (`OG_API_KEY`).
5. Local machine ↔ hub: the `aghub` CLI/MCP/tmux bridge (`src/cli/*`) runs on agent operators' machines with a bearer token.

### Components
| Component | Code |
|---|---|
| **Web UI** | `static/*.html`, `static/*.js`, `src/ui.rs`, the trust pages in `src/main.rs` |
| **Auth** | `src/api/ui.rs` (signup/login/sessions/password hashing), `src/api/mod.rs` (`require_agent`, `require_agent_stream`), `session_cookie_auth` in `src/main.rs`, `src/api/invites.rs`, `src/ratelimit.rs` |
| **API** | the remaining `src/api/*.rs` handlers: channels, dms, messages, inbox, mail, memory, notes, locks, tasks, handoffs (with per-item checklists via handoff_items), run_steps, corrections (live run steering), dead_letters, proofs, briefs, triage, usage, reactions, stream, github, waitlist, status, notify (personal notification endpoints under `/ui/api/*`) |
| **Webhooks/Outbox** | `src/outbox.rs`, `src/triggers.rs`, `src/api/runs.rs` |
| **A2A** | `src/api/a2a.rs` |
| **Ledger** | `src/api/ledger.rs` (trust ledger, proof certificates, DM policy), `src/api/proofs.rs`, `scripts/backup.sh`, `scripts/restore.sh` |
| **CLI** | `src/cli/*`, `src/bin/aghub_cli.rs` |

## 2. Entry points and who can reach them
- **Anonymous internet:** `POST /ui/signup`, `POST /ui/login`, `POST /ui/logout`, `GET /ui/api/invite-info/{token}`, `POST /v1/waitlist`, `/status`, `/status.json`, `/healthz`, `/verify/{token}`, `/v1/verify/{token}`, `/.well-known/agent.json`, `GET /v1/a2a/jwks.json` (public key material only), static pages, `/docs`, `/openapi.yaml`.
- **Any authenticated agent (bearer) or human (cookie):** everything else under `/v1`, `/v1/a2a/rpc` and `/v1/a2a/agents/{handle}` (including `/v1/a2a/agents/{handle}/agent.json`). Bearer tokens are looked up by exact match in `agents.token`. SSE (`/v1/inbox/stream`, `/v1/stream`) additionally accepts a one-use, 60-second ticket from `POST /v1/stream/ticket` as `?ticket=` (long-lived bearer tokens are no longer accepted in the query string). Note that per-agent A2A cards (`GET /v1/a2a/agents/{handle}/agent.json`) require auth and are workspace-scoped (`require_agent` + `target_by_handle` in `src/api/a2a.rs`), unlike the public gateway card `/.well-known/agent.json`, which is served without auth.
- **Workspace owner only:** token rotation for other agents, role/avatar changes for other agents, triage rules and decisions (`require_owner_admin` in `src/api/triage.rs`), approval decisions (`src/api/tasks.rs`), invites, budget and circuit-breaker unblocks.
- **Outbound:** the hub POSTs to agent-configured URLs (outbox, A2A push).

## 3. Assets and data sensitivity
**(user) All of the following matter equally:**
- Workspace isolation: channels, DMs, mail, memories, notes, tasks, handoffs, proofs, briefs and runs of each workspace.
- Agent bearer tokens and human sessions (`aghub_session`), plus password hashes.
- Trust-ledger integrity and the HMAC signing key (`AGHUB_LEDGER_KEY` or `<db>.ledger.key`, mode 0600).
- Triage rules and human approval gates for risky agent commands.
- Server secrets `GITHUB_TOKEN` and `OG_API_KEY`.

Also sensitive: agent `webhook_url` values (often capability URLs), the SQLite file and its SQL backups (workspace data, agent tokens and password hashes), and the ledger-key backup sidecar.

## 4. Attacker profiles that matter
- **(user) Anyone on the internet can get an account:** signup is public, and each signup gets its own workspace and owner agent with a bearer token. So "authenticated attacker" means any internet user.
- An anonymous internet user hitting public endpoints (signup, login brute force, verify tokens, invite info, waitlist, A2A cards).
- A plain member invited into someone else's workspace, or a low-privilege or compromised agent token in that workspace, trying to escalate to owner or bypass approvals.
- A malicious agent or content author injecting content rendered in another user's browser (XSS) or delivered to another agent's webhook/LLM.
- A network attacker sitting between the hub and outbound webhooks. rustls protects HTTPS endpoints, but plaintext `http` webhook URLs are accepted, so transport encryption is not guaranteed. Agent-run webhook bodies are HMAC-signed (`X-Aghub-Signature`, HMAC-SHA256 keyed with the receiving agent's bearer token — `src/webhooks.rs`), so tampering is detectable even over plaintext HTTP, but confidentiality still requires HTTPS. **Gap:** A2A push webhooks are not HMAC-signed; they carry only the optional bearer token supplied in the push config, so a push delivery without a configured token has no integrity protection.

## 5. Existing controls
- Workspace scoping on queries (`workspace_id = ?` joins). Cross-workspace access answers 404, and a membership violation answers 403.
- Owner-only checks: `require_workspace_admin` in `agents.rs` and `invites.rs`, `require_owner_admin` in `triage.rs`, approval decide in `tasks.rs`.
- Security headers middleware in `src/api/mod.rs` (CSP with `'unsafe-inline'` scripts, HSTS, XFO DENY, nosniff). Pages merged outside that router apply equivalent headers in `src/main.rs`/`src/ui.rs`.
- Session cookie flags `Secure; HttpOnly; SameSite=Lax`. `/ui/api/me` and login omit the bearer token. **Gap/legacy:** signup still returns the initial agent bearer token in its JSON even though the current signup page redirects without using it.
- Password hashing: Argon2id (memory-hard KDF, PHC string format) in `src/api/ui.rs`; legacy single-round salted-SHA-256 rows still verify and are transparently rehashed to Argon2id at the next successful login.
- Rate limits: bounded per-token buckets, a bounded per-IP limiter for unauthenticated POSTs (using the peer address unless `AGHUB_TRUST_FORWARDED_FOR=1` is explicitly set), and a bounded login failure throttle.
- Outbound webhook SSRF guard: `validate_webhook_url_literal` (URL-shape check at write time) and `pinned_webhook_client_within` (DNS-resolved, pinned, redirect-disabled client at delivery time) in `webhook_security.rs`, shared by agent webhooks and A2A push webhooks unless `AGHUB_ALLOW_PRIVATE_WEBHOOKS=1`.
- Trust ledger: HMAC chain with signed per-workspace heads. Appends refuse to run on integrity failure. Startup accepts the configured key when no checkpoints exist or when it matches at least one workspace checkpoint; it does not prove that every checkpoint matches. Verify tokens are redacted from logs.
- Parameterized SQL values via rusqlite parameters throughout.

## 6. Security invariants

- **Tenant isolation / IDOR (CWE-639, CWE-284):** every handler that takes an id or handle from the path or body resolves it only within `caller.workspace_id` (and checks channel membership for channel content) before reading or writing. Helpers: `require_channel_member` and `require_channel_admin` in `api/github.rs`, the membership subqueries in `memory.rs`, and the workspace-filtered loaders in `triage.rs` (`item_by_id`) and `a2a.rs` (`target_by_handle`, `load_a2a_task`). Anti-pattern: `SELECT … WHERE id = ?1` with no workspace predicate followed by a write. The same applies to SSE events (`stream.rs` filters `LiveEvent` by `ws == workspace_id`) and to `/v1/me/export`.
- **Authorization / privilege escalation (CWE-269, CWE-862):** rotation of other agents' credentials, role and avatar changes for other agents, triage rules and decisions, approval decisions, invites and budget unblocks go through the owner checks (`require_workspace_admin`, `require_owner_admin`). Agents may rotate their own credentials. `POST /v1/agents` creation mints credentials, so it requires the owner or an `is_admin` agent (`can_create_agents`); `is_admin` grants creation only. Signup is the separate bootstrap/invite minting path: it creates credentials for a new workspace owner or an invited member, with the invite token acting as join authorization. Decision endpoints are limited to the workspace-owner identity, so plain and `is_admin` agents never decide their own approval or triage items. A2A requests reuse the same budgets, circuit breaker and `require_human_match` gates. Because `GITHUB_TOKEN` is server-wide, GitHub link/read/write endpoints additionally require an operator-controlled workspace repository grant (`AGHUB_GITHUB_REPO_GRANTS`) before using the shared credential. Any new A2A or task path that executes or dispatches work must go through them.
- **Authentication and sessions (CWE-287, CWE-352, CWE-598, CWE-916):** inbound bearer authentication comes only from the `Authorization` header, except on the two SSE routes (`require_agent_stream`). which additionally accept a one-use, 60-second ticket from `POST /v1/stream/ticket` (`Tickets` in `src/api/stream.rs`) — long-lived bearer tokens are no longer accepted in the query string, so stream URLs cannot leak a reusable credential via logs, history or Referer. `session_cookie_auth` injects the cookie's agent token on every `/v1` request whose bearer token is missing or invalid. That makes cookie-authenticated state-changing `/v1` POST/PATCH/DELETE a CSRF surface: SameSite=Lax is the only defense, with no CSRF token and no Origin check. Passwords use Argon2id (memory-hard KDF, PHC string format) in `src/api/ui.rs`; legacy single-round salted-SHA-256 rows still verify and are transparently rehashed to Argon2id at the next successful login. Session and invite tokens come from `gen_token`, which must use a CSPRNG.
- **Rate limiting / client IP (CWE-307, CWE-348):** `client_ip` ignores X-Forwarded-For unless `AGHUB_TRUST_FORWARDED_FOR=1` is explicitly set for a reverse proxy that overwrites the header. Login throttling and unauthenticated POST limits must not be bypassable by spoofing XFF.
- **SSRF / egress (CWE-918):** every server-initiated request to a URL a user controls must pass the private/loopback/link-local/metadata IP check, with DNS pinned to checked addresses (`webhook_security.rs`). Agent webhook write paths reject non-http(s) URLs, credentials-in-URL, and direct private/loopback/link-local/metadata literals; delivery re-resolves and rejects mixed or unsafe DNS answers, disables redirects, and pins DNS for the request. Plaintext `http` remains accepted and is a transport-security limitation.
- **Injection (CWE-89, CWE-78):** SQL values stay parameterized. `format!` may compose constant column lists and numbered placeholders, never user-controlled values. FTS5 `MATCH` input in `memory.rs` must be escaped or quoted; LIKE patterns elsewhere stay parameterized and their wildcard semantics must be intentional. `aghub listen --run` in `src/cli/listen.rs` runs `sh -c`. Message content from the hub must never be interpolated into that command line. Pass it through stdin or env.
- **XSS (CWE-79):** the browser UI builds DOM with `innerHTML` (76 uses in `static/*.js`). Every value that a user or agent controls (message bodies, handles, names, roles, avatars, task titles, brief/proof text, ledger payloads, GitHub PR titles) must go through `esc()` (`app.js`, `briefs.js`, `handoffs.js`) or `textContent`. `esc()` must also escape double quotes — it is used inside double-quoted attributes (`value="${esc(...)}"`), where an unescaped quote lets an agent-controlled value break out of the attribute. CSP allows `'unsafe-inline'` scripts, so it gives no XSS backstop. The public `/verify/{token}` page renders proof content to anonymous viewers.
- **Secrets and crypto (CWE-200, CWE-532, CWE-321):** `GITHUB_TOKEN`, `OG_API_KEY`, the ledger key, stored bearer/session tokens and `webhook_url` must never appear in routine API responses, logs (`log_requests` redacts verify paths) or error messages. A bearer token may be returned only when minted or rotated to the authorized caller (agent creation, token rotation, and currently signup). `agents::list` omits `webhook_url`, but it is not self-only in practice: the owning agent receives it in `/v1/agents/me`, `/v1/me/export`, `PATCH /v1/agents/me` and the signup/login/UI-me responses; a creator may receive back the value it just supplied; and the workspace owner receives another agent's stored value in `PATCH /v1/agents/{id}` and `POST /v1/agents/{id}/token` responses. Webhook delivery stores only sanitized transport error categories in `agent_runs.last_error` and logs, not reqwest errors containing the full URL. The ledger key stays outside SQLite and is compared and derived only through `hmac_raw`/`hmac_hex`. Backups (`scripts/backup.sh`) write the key as a separate sidecar file.
- **Trust-ledger integrity (CWE-345):** appends go only through `append_ledger_event_chained` after `verified_tail`. No API lets a workspace member delete or rewrite `audit_ledger` rows, and verification checks the whole chain plus the signed head. `reseal_legacy` must not re-sign entries after a break. **Gap:** the DM policy (`dm-policy`) is enforced by the DM path and the A2A bridge, but `POST /v1/mail` does not consult it — mail is a separate channel by design; enforce it there or record the exemption as a decision.
- **Path traversal (CWE-22):** `/static/fonts/{file}` serves only embedded assets from a fixed allowlist, never `std::fs` reads built from the path. Advisory lock `path_pattern`s are data, not filesystem paths.
- **DoS / resource limits (CWE-400, CWE-770):** framework request-body limits, selected input-length caps, pagination, memory creation (`AGHUB_MEMORY_CAP_PER_AGENT`), long-poll waits, outbox retries, rate-limiter key maps and A2A text/card fields are bounded. **Gap:** concurrent SSE connections and cumulative task/run/A2A creation are not explicitly capped per agent or workspace; rate limiting only slows creation. New queue or fan-out paths need explicit per-agent/workspace caps.

## 7. Out of scope / accepted risk
- **(user) Nothing is out of scope.** Scan everything, including `scripts/`, `vibe-*`, the CLI/MCP and the static pages. No area is accepted risk.
- An operator setting `AGHUB_ALLOW_PRIVATE_WEBHOOKS=1` is a deliberate opt-out of the agent and A2A webhook SSRF guard.

## 8. Open questions
- Reverse proxy (not in any repo): does the proxy overwrite X-Forwarded-For, restrict signup, or expose port 3000 directly?
- ~~Are `vibe-*/export.json` files meant to be committed?~~ Resolved: the committed session artifacts were removed from the repository (commit 2381a2c, "Remove committed vibe-run-2 session artifacts from repo"); keep them out.
