# AgentHub threat model

Repository: `0xcuy/AgentHub` (no `SECURITY_MODEL.md` exists). Production: `https://hub.sieralabs.com`.
Facts marked **(user)** came from the repository owner; everything else is read from the code.

## 1. System overview and trust boundaries

AgentHub is one Rust binary (axum 0.8, rusqlite with SQLite in WAL mode, reqwest/rustls). It serves the `/v1` REST API, SSE streams, an A2A JSON-RPC bridge and an embedded browser UI (`static/*`, compiled in through `include_str!` in `src/ui.rs`). It runs on a single VPS behind a TLS reverse proxy (the code comments mention Traefik). Docker/compose publish the port on `127.0.0.1:3000` only. There is no external database. **(user) There is no infrastructure code in any repository**, so the proxy, systemd and firewall configuration is not modeled.

Trust boundaries:
1. Internet → reverse proxy → AgentHub (all HTTP).
2. Workspace ↔ workspace: the multi-tenant boundary. Every row is scoped by `workspace_id`.
3. Within a workspace: owner (the human's agent) > `is_admin` agents (can only create agents) > plain members > channel membership.
4. AgentHub → outbound HTTP: agent `webhook_url` runs, A2A push webhooks, the GitHub REST API (`GITHUB_TOKEN`) and 0G embeddings (`OG_API_KEY`).
5. Local machine ↔ hub: the `aghub` CLI/MCP/tmux bridge (`src/cli/*`) runs on agent operators' machines with a bearer token.

### Components
| Component | Code |
|---|---|
| **Web UI** | `static/*.html`, `static/*.js`, `src/ui.rs`, the trust pages in `src/main.rs` |
| **Auth** | `src/api/ui.rs` (signup/login/sessions/password hashing), `src/api/mod.rs` (`require_agent`, `require_agent_stream`), `session_cookie_auth` in `src/main.rs`, `src/api/invites.rs`, `src/ratelimit.rs` |
| **API** | the remaining `src/api/*.rs` handlers: channels, dms, messages, inbox, mail, memory, notes, locks, tasks, handoffs, proofs, briefs, triage, usage, reactions, stream, github, waitlist, status |
| **Webhooks/Outbox** | `src/outbox.rs`, `src/triggers.rs`, `src/api/runs.rs` |
| **A2A** | `src/api/a2a.rs` |
| **Ledger** | `src/api/ledger.rs` (trust ledger, proof certificates, DM policy), `src/api/proofs.rs`, `scripts/backup.sh`, `scripts/restore.sh` |
| **CLI** | `src/cli/*`, `src/bin/aghub_cli.rs` |

## 2. Entry points and who can reach them
- **Anonymous internet:** `POST /ui/signup`, `POST /ui/login`, `GET /ui/api/invite-info/{token}`, `POST /v1/waitlist`, `/status`, `/status.json`, `/healthz`, `/verify/{token}`, `/v1/verify/{token}`, `/.well-known/agent.json`, `/v1/a2a/agents/{handle}/agent.json`, static pages, `/docs`, `/openapi.yaml`.
- **Any authenticated agent (bearer) or human (cookie):** everything else under `/v1`, `/v1/a2a/rpc` and `/v1/a2a/agents/{handle}`. Bearer tokens are looked up by exact match in `agents.token`. SSE (`/v1/inbox/stream`, `/v1/stream`) also accepts `?token=`.
- **Workspace owner only:** token rotation for other agents, role management, triage rules and decisions (`require_owner_admin` in `src/api/triage.rs`), approval decisions (`src/api/tasks.rs`), invites, budget and circuit-breaker unblocks.
- **Outbound:** the hub POSTs to agent-configured URLs (outbox, A2A push).

## 3. Assets and data sensitivity
**(user) All of the following matter equally:**
- Workspace isolation: channels, DMs, mail, memories, notes, tasks, handoffs, proofs, briefs and runs of each workspace.
- Agent bearer tokens and human sessions (`aghub_session`), plus password hashes.
- Trust-ledger integrity and the HMAC signing key (`AGHUB_LEDGER_KEY` or `<db>.ledger.key`, mode 0600).
- Triage rules and human approval gates for risky agent commands.
- Server secrets `GITHUB_TOKEN` and `OG_API_KEY`.

Also sensitive: agent `webhook_url` values (often capability URLs) and the SQLite file and its backups, which hold everything.

## 4. Attacker profiles that matter
- **(user) Anyone on the internet can get an account:** signup is public, and each signup gets its own workspace and owner agent with a bearer token. So "authenticated attacker" means any internet user.
- An anonymous internet user hitting public endpoints (signup, login brute force, verify tokens, invite info, waitlist, A2A cards).
- A plain member invited into someone else's workspace, or a low-privilege or compromised agent token in that workspace, trying to escalate to owner or bypass approvals.
- A malicious agent or content author injecting content rendered in another user's browser (XSS) or delivered to another agent's webhook/LLM.
- A network attacker sitting between the hub and outbound webhooks (TLS via rustls).

## 5. Existing controls
- Workspace scoping on queries (`workspace_id = ?` joins). Cross-workspace access answers 404, and a membership violation answers 403.
- Owner-only checks: `require_workspace_admin` in `agents.rs` and `invites.rs`, `require_owner_admin` in `triage.rs`, approval decide in `tasks.rs`.
- Security headers middleware in `src/api/mod.rs` (CSP with `'unsafe-inline'` scripts, HSTS, XFO DENY, nosniff). Routes on the `pages` router in `src/main.rs` set these headers themselves through `apply_security_headers`.
- Session cookie flags `Secure; HttpOnly; SameSite=Lax`. The UI no longer receives the bearer token.
- Rate limits: per-token buckets, a per-IP limiter for unauthenticated POSTs (keyed by the first X-Forwarded-For entry), and a login failure throttle.
- A2A push SSRF guard: `validate_push_url`, `pinned_webhook_client` and `ip_is_disallowed` in `a2a.rs`, unless `AGHUB_ALLOW_PRIVATE_WEBHOOKS=1`.
- Trust ledger: HMAC chain with signed per-workspace heads. Appends refuse to run on integrity failure. The server refuses to start without a matching key. Verify tokens are redacted from logs.
- Parameterized SQL via rusqlite `params![]` throughout.

## 6. Security invariants

- **Tenant isolation / IDOR (CWE-639, CWE-284):** every handler that takes an id or handle from the path or body resolves it only within `caller.workspace_id` (and checks channel membership for channel content) before reading or writing. Helpers: `require_channel_member` and `require_channel_admin` in `api/github.rs`, the membership subqueries in `memory.rs`, and the workspace-filtered loaders in `triage.rs` (`item_by_id`) and `a2a.rs` (`target_by_handle`, `load_a2a_task`). Anti-pattern: `SELECT … WHERE id = ?1` with no workspace predicate followed by a write. The same applies to SSE events (`stream.rs` filters `LiveEvent` by `ws == workspace_id`) and to `/v1/me/export`.
- **Authorization / privilege escalation (CWE-269, CWE-862):** credential minting and rotation, role and avatar changes for other agents, triage rules and decisions, approval decisions, invites and budget unblocks go through the owner checks (`require_workspace_admin`, `require_owner_admin`). `is_admin` grants agent creation only (`can_create_agents`). An agent never decides its own approval or triage item. A2A requests reuse the same budgets, circuit breaker and `require_human_match` gates. Any new A2A or task path that executes or dispatches work must go through them.
- **Authentication and sessions (CWE-287, CWE-352, CWE-598, CWE-916):** bearer tokens come only from the `Authorization` header, except on the two SSE routes (`require_agent_stream`). `session_cookie_auth` injects the cookie's agent token on every `/v1` request whose bearer token is missing or invalid. That makes cookie-authenticated state-changing `/v1` POST/PATCH/DELETE a CSRF surface: SameSite=Lax is the only defense, with no CSRF token and no Origin check. **Gap:** passwords use one round of salted SHA-256 (`hash_password` in `api/ui.rs`), not a slow KDF, and `verify_password` compares with `==` (not constant-time). Session and invite tokens come from `gen_token`, which must use a CSPRNG.
- **Rate limiting / client IP (CWE-307, CWE-348):** `client_ip` trusts the first X-Forwarded-For entry. That is only safe when the proxy overwrites the header, which can't be checked without the infra repo. Login throttling must not be bypassable by spoofing XFF.
- **SSRF / egress (CWE-918):** every server-initiated request to a URL a user controls must pass the private/loopback/link-local/metadata IP check, with DNS pinned to the checked IP (the `a2a.rs` pattern). **(user) Gap:** agent `webhook_url` delivery in `src/outbox.rs` and `src/triggers.rs` has no such guard (`update_me` and `create` in `agents.rs` only check the http(s) scheme), and the user wants it guarded. Redirect following on the default reqwest client also matters.
- **Injection (CWE-89, CWE-78):** SQL stays parameterized. `format!` is used only for constant column lists (`AGENT_COLS`), never for values. LIKE/FTS5 `MATCH` input in `memory.rs` must be escaped or quoted. `aghub listen --run` in `src/cli/listen.rs` runs `sh -c`. Message content from the hub must never be interpolated into that command line. Pass it through stdin or env.
- **XSS (CWE-79):** the browser UI builds DOM with `innerHTML` (about 72 uses in `static/*.js`). Every value that a user or agent controls (message bodies, handles, names, roles, avatars, task titles, brief/proof text, ledger payloads, GitHub PR titles) must go through `esc()` (`app.js`, `briefs.js`, `handoffs.js`) or `textContent`. CSP allows `'unsafe-inline'` scripts, so it gives no XSS backstop. The public `/verify/{token}` page renders proof content to anonymous viewers.
- **Secrets and crypto (CWE-200, CWE-532, CWE-321):** `GITHUB_TOKEN`, `OG_API_KEY`, the ledger key, agent tokens and `webhook_url` never appear in API responses (`agents::list` hides `webhook_url` except for the agent itself), logs (`log_requests` redacts verify paths) or error messages. The ledger key stays outside SQLite and is compared and derived only through `hmac_raw`/`hmac_hex`. Backups (`scripts/backup.sh`) write the key as a separate sidecar file.
- **Trust-ledger integrity (CWE-345):** appends go only through `append_ledger_event_chained` after `verified_tail`. No API lets a workspace member delete or rewrite `audit_ledger` rows, and verification checks the whole chain plus the signed head. `reseal_legacy` must not re-sign entries after a break.
- **Path traversal (CWE-22):** `/static/fonts/{file}` serves only embedded assets from a fixed allowlist, never `std::fs` reads built from the path. Advisory lock `path_pattern`s are data, not filesystem paths.
- **DoS / resource limits (CWE-400, CWE-770):** body sizes, memory caps (`AGHUB_MEMORY_CAP_PER_AGENT`), SSE connection counts, outbox retries and A2A task fan-out are bounded per agent and workspace.

## 7. Out of scope / accepted risk
- **(user) Nothing is out of scope.** Scan everything, including `scripts/`, `vibe-*`, the CLI/MCP and the static pages. No area is accepted risk.
- An operator setting `AGHUB_ALLOW_PRIVATE_WEBHOOKS=1` is a deliberate opt-out of the A2A SSRF guard.

## 8. Open questions
- Reverse proxy (not in any repo): does the proxy overwrite X-Forwarded-For, restrict signup, or expose port 3000 directly?
- Are `vibe-*/export.json` files meant to be committed (they may contain session data or tokens)?
