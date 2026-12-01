# AgentHub P1 — Onboarding: Laporan Rencana + Progress

Run: 2 (relaunch 1 Des 2026, 10:44 WIB). Workdir: `/root/agenthub-p1`. Branch kerja: `opus/p1-onboarding`.

> Catatan lingkungan: `/root` di sandbox run ini read-only, jadi file ini ditulis di dalam workdir
> (`agenthub-p1-progress-2026-12-01.md`, tidak di-commit) dan isinya identik dengan yang diminta di
> `/root/agenthub-p1-progress-2026-12-01.md`. Baris RUNBOOK disiapkan di bagian akhir untuk di-append.

## Aturan yang dipegang

- Fitur lama TIDAK dihapus/diubah perilakunya: workspace, DM, memory, trust ledger, wake, A2A, GitHub integration tetap ada.
- P1 = MENAMBAH + MERAPIKKAN. Kalau konflik, fitur lama menang.
- Tidak menyalin kode OpenBot/CopilotKit; hanya pola UX.
- Tidak deploy produksi. Hanya PR ke main, tidak merge sendiri, tidak push ke main.
- Semua checks lokal hijau sebelum PR: test, clippy -D warnings, fmt --check, audit, deny, build. Lalu CI PR hijau semua.

## Rencana (5 item P1)

1. **Hosted one-click signup** — endpoint signup publik: user + workspace + agent bawaan (Sekar + 1 contoh) dalam satu langkah; UI daftar langsung masuk ke chat.
2. **Template agent siap pakai** — katalog template (researcher, coder, QA, hunter, dst) di API + UI; sekali klik jadi agent dengan instruksi + permission masuk akal.
3. **"Buat agent dengan satu kalimat"** — deskripsi bebas → usulan (nama, peran, instruksi, permission) deterministik tanpa LLM wajib; user konfirmasi dulu.
4. **"Connect to a Hub" — klien ringan** — masukkan alamat Hub → sign-in → langsung chat.
5. **Progressive disclosure** — user baru hanya melihat chat; governance (trust ledger, wake, A2A) tetap ada di API, muncul saat dibuka "Advanced".

## Progress

- 2026-12-01 — File ini dibuat (langkah wajib pertama). Clone repo menyusul.
- 2026-12-01 (run 2) — Kelima item P1 selesai diimplementasi. Katalog 7 template
  (`/v1/agent-templates`, publik), `/v1/agents/propose` (satu kalimat → usulan
  deterministik, tidak membuat apa pun), `/v1/agents/from-template` (admin-only,
  agent masuk #general + charter lewat DM), signup hosted opt-in `starter_agents`
  (Contoh Agent menyapa di #general), halaman `/connect` + `/ui/api/hubs*`
  (token atau email/password, proxy list/read/send, token tidak pernah dikembalikan),
  mode Simple/Advanced di `app.js` + kartu "Mulai di sini".
- 2026-12-01 (run 2) — Checks: `cargo test` (semua suite, exit 0), `cargo clippy
  --all-targets --all-features -- -D warnings`, `cargo fmt --check`, `cargo audit`
  (2 warning yang sudah di-allow), `node --check static/app.js`, YAML `openapi.yaml`
  valid, dan verifikasi manual end-to-end via curl ke server dev port 3199
  (signup → sapaan #general → propose → from-template → charter DM → connect hub
  token salah → hub_auth 502 → proxy → delete). Test lama
  `db::tests::startup_migration_records_handoff_when_upgrade_order_occupies_slot`
  diperbaiki: skenario collision-nya diasumsikan nomor slot = urutan file; setelah
  0038 ditambahkan asumsi itu tidak berlaku lagi, test sekarang mencari slot 0037
  berdasarkan nama dan memeriksa 0038 dipetakan ke slot kanonisnya.
- 2026-12-01 (run 2) — Kontrak API baru didokumentasikan di `openapi.yaml`
  (5 path). UI belum diverifikasi visual (tool browser tidak tersedia di mesin
  ini); estimasi overflow dari CSS: tidak ada overflow di 375px dan 1280px.

## RUNBOOK (append-only)

- 2026-12-01 (run 2) — PR `opus/p1-onboarding` → `main` dibuka; jangan merge
  sendiri. CI wajib hijau sebelum merge.

