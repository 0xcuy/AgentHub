use rusqlite::Connection;
use std::sync::{Arc, Mutex};

const MIGRATIONS: &[(&str, &str)] = &[
    ("0001_init", include_str!("../migrations/0001_init.sql")),
    (
        "0002_hardening",
        include_str!("../migrations/0002_hardening.sql"),
    ),
    (
        "0003_ui_auth",
        include_str!("../migrations/0003_ui_auth.sql"),
    ),
    ("0004_memory", include_str!("../migrations/0004_memory.sql")),
    ("0005_github", include_str!("../migrations/0005_github.sql")),
    (
        "0006_workspaces",
        include_str!("../migrations/0006_workspaces.sql"),
    ),
    ("0007_notes", include_str!("../migrations/0007_notes.sql")),
    (
        "0008_workspace_invites",
        include_str!("../migrations/0008_workspace_invites.sql"),
    ),
    (
        "0009_waitlist",
        include_str!("../migrations/0009_waitlist.sql"),
    ),
    (
        "0010_personalization",
        include_str!("../migrations/0010_personalization.sql"),
    ),
    (
        "0011_urgent_flag",
        include_str!("../migrations/0011_urgent_flag.sql"),
    ),
    (
        "0012_msg_features",
        include_str!("../migrations/0012_msg_features.sql"),
    ),
    (
        "0013_reactions",
        include_str!("../migrations/0013_reactions.sql"),
    ),
    (
        "0014_agent_create_admin",
        include_str!("../migrations/0014_agent_create_admin.sql"),
    ),
    (
        "0015_agent_avatar",
        include_str!("../migrations/0015_agent_avatar.sql"),
    ),
    (
        "0016_agent_heartbeat",
        include_str!("../migrations/0016_agent_heartbeat.sql"),
    ),
    (
        "0017_file_locks",
        include_str!("../migrations/0017_file_locks.sql"),
    ),
    (
        "0018_tasks_approvals",
        include_str!("../migrations/0018_tasks_approvals.sql"),
    ),
    (
        "0019_handoffs_proofs",
        include_str!("../migrations/0019_handoffs_proofs.sql"),
    ),
    (
        "0020_usage_circuit_breaker",
        include_str!("../migrations/0020_usage_circuit_breaker.sql"),
    ),
    (
        "0021_triage_watchdog",
        include_str!("../migrations/0021_triage_watchdog.sql"),
    ),
    (
        "0022_wake_cursors",
        include_str!("../migrations/0022_wake_cursors.sql"),
    ),
    // No 0023: that number was consumed by a migration that was reverted
    // before release, so the next shipped migration kept its 0024 name.
    // Names are authoritative in schema_migration_names, not the numbers.
    (
        "0024_task_briefs_traces",
        include_str!("../migrations/0024_task_briefs_traces.sql"),
    ),
    (
        "0025_a2a_bridge",
        include_str!("../migrations/0025_a2a_bridge.sql"),
    ),
    (
        "0026_trust_ledger",
        include_str!("../migrations/0026_trust_ledger.sql"),
    ),
    (
        "0027_ledger_heads",
        include_str!("../migrations/0027_ledger_heads.sql"),
    ),
    (
        "0028_event_bus_seq",
        include_str!("../migrations/0028_event_bus_seq.sql"),
    ),
    (
        "0029_a2a_push_delivery",
        include_str!("../migrations/0029_a2a_push_delivery.sql"),
    ),
    (
        "0030_a2a_push_outcome",
        include_str!("../migrations/0030_a2a_push_outcome.sql"),
    ),
    (
        "0031_a2a_push_outcome_backfill",
        include_str!("../migrations/0031_a2a_push_outcome_backfill.sql"),
    ),
    (
        "0032_a2a_push_config_version",
        include_str!("../migrations/0032_a2a_push_config_version.sql"),
    ),
    (
        "0033_personal_notifications",
        include_str!("../migrations/0033_personal_notifications.sql"),
    ),
    (
        "0034_reply_dead_letters",
        include_str!("../migrations/0034_reply_dead_letters.sql"),
    ),
    (
        "0035_run_step_receipts",
        include_str!("../migrations/0035_run_step_receipts.sql"),
    ),
    (
        "0036_run_corrections",
        include_str!("../migrations/0036_run_corrections.sql"),
    ),
    (
        "0037_handoff_items",
        include_str!("../migrations/0037_handoff_items.sql"),
    ),
    (
        "0038_hub_connections",
        include_str!("../migrations/0038_hub_connections.sql"),
    ),
    (
        "0038_transparency",
        include_str!("../migrations/0038_transparency.sql"),
    ),
    (
        "0038_p3_features",
        include_str!("../migrations/0038_p3_features.sql"),
    ),
    (
        "0041_oauth_password_reset",
        include_str!("../migrations/0041_oauth_password_reset.sql"),
    ),
    (
        "0039_byok_runners",
        include_str!("../migrations/0039_byok_runners.sql"),
    ),
    (
        "0042_agent_schedules",
        include_str!("../migrations/0042_agent_schedules.sql"),
    ),
    (
        "0040_mobile_bridges_push",
        include_str!("../migrations/0040_mobile_bridges_push.sql"),
    ),
    (
        "0043_shared_memory",
        include_str!("../migrations/0043_shared_memory.sql"),
    ),
];

const MIGRATION_ALIASES: &[(&str, &str)] = &[("0009_waitlist", "0008_waitlist")];

// Parallel branches can occupy the same legacy numeric slot. Names are
// authoritative, so rebuild the legacy ledger in canonical order while
// preserving unknown rows from newer schemas.
fn reconcile_legacy_migration_ledger(conn: &mut Connection) -> rusqlite::Result<()> {
    use std::collections::HashSet;

    let applied: HashSet<String> = {
        let mut stmt = conn.prepare("SELECT name FROM schema_migration_names")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    let legacy_rows: Vec<(i64, String)> = {
        let mut stmt =
            conn.prepare("SELECT version, name FROM schema_migrations ORDER BY version, rowid")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };

    let mut entries: Vec<(i64, String)> = Vec::new();
    for (i, (name, _)) in MIGRATIONS.iter().enumerate() {
        if applied.contains(*name) {
            entries.push(((i + 1) as i64, (*name).to_string()));
        }
    }

    let canonical_versions: HashSet<i64> = entries.iter().map(|(version, _)| *version).collect();
    let mut unknown_rows = Vec::new();
    let mut unknown_seen = HashSet::new();
    for (version, name) in legacy_rows {
        let is_canonical = MIGRATIONS
            .iter()
            .any(|(migration_name, _)| *migration_name == name);
        let is_superseded_alias = MIGRATION_ALIASES
            .iter()
            .any(|(canonical, legacy)| *legacy == name && applied.contains(*canonical));
        if is_canonical || is_superseded_alias || !unknown_seen.insert(name.clone()) {
            continue;
        }
        unknown_rows.push((version, name));
    }

    let mut reserved_versions = canonical_versions.clone();
    let mut preserved_rows = Vec::new();
    let mut colliding_rows = Vec::new();
    for (version, name) in unknown_rows {
        if canonical_versions.contains(&version) {
            colliding_rows.push((version, name));
        } else {
            reserved_versions.insert(version);
            preserved_rows.push((version, name));
        }
    }
    entries.extend(preserved_rows);

    let mut next_version = MIGRATIONS.len() as i64 + 1;
    for (_, name) in colliding_rows {
        while reserved_versions.contains(&next_version) {
            next_version += 1;
        }
        reserved_versions.insert(next_version);
        entries.push((next_version, name));
    }

    let tx = conn.transaction()?;
    tx.execute("DELETE FROM schema_migrations", [])?;
    for (version, name) in entries {
        tx.execute(
            "INSERT INTO schema_migrations (version, name) VALUES (?1, ?2)",
            rusqlite::params![version, name],
        )?;
    }
    tx.commit()
}

fn insert_migration_ledger_entry(
    conn: &Connection,
    version: i64,
    name: &str,
) -> rusqlite::Result<()> {
    let occupied: i64 = conn.query_row(
        "SELECT COUNT(*) FROM schema_migrations WHERE version = ?1",
        [version],
        |r| r.get(0),
    )?;
    let ledger_version = if occupied == 0 {
        version
    } else {
        conn.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM schema_migrations",
            [],
            |r| r.get(0),
        )?
    };
    conn.execute(
        "INSERT INTO schema_migrations (version, name) VALUES (?1, ?2)",
        rusqlite::params![ledger_version, name],
    )?;
    Ok(())
}

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

impl Db {
    pub fn open(path: &str) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    pub fn migrate(&self) -> rusqlite::Result<()> {
        let mut conn = self.0.lock().unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                name TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS schema_migration_names (
                name TEXT PRIMARY KEY
            );",
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migration_names (name)
             SELECT name FROM schema_migrations",
            [],
        )?;
        for (name, legacy_name) in MIGRATION_ALIASES {
            conn.execute(
                "INSERT OR IGNORE INTO schema_migration_names (name)
                 SELECT ?1 WHERE EXISTS (
                     SELECT 1 FROM schema_migration_names WHERE name = ?2
                 )",
                rusqlite::params![name, legacy_name],
            )?;
        }
        for (i, (name, sql)) in MIGRATIONS.iter().enumerate() {
            let version = (i + 1) as i64;
            let applied: i64 = conn.query_row(
                "SELECT COUNT(*) FROM schema_migration_names WHERE name = ?1",
                [name],
                |r| r.get(0),
            )?;
            if applied == 0 {
                conn.execute_batch(sql)?;
                conn.execute(
                    "INSERT INTO schema_migration_names (name) VALUES (?1)",
                    [name],
                )?;
                insert_migration_ledger_entry(&conn, version, name)?;
            }
        }
        reconcile_legacy_migration_ledger(&mut conn)?;
        Ok(())
    }

    pub fn with<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let mut conn = self.0.lock().unwrap();
        f(&mut conn)
    }

    pub fn try_with<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, crate::error::ApiError>,
    ) -> Result<T, crate::error::ApiError> {
        let mut conn = self.0.lock().unwrap();
        f(&mut conn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_steering_slot_collision_reconciles_legacy_ledger_once() {
        let db = Db::open(":memory:").expect("open migration fixture");
        db.with(|c| {
            c.execute_batch(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL);",
            )?;
            for (i, (name, sql)) in MIGRATIONS.iter().enumerate() {
                if *name == "0033_personal_notifications" {
                    break;
                }
                c.execute_batch(sql)?;
                c.execute(
                    "INSERT INTO schema_migrations (version, name) VALUES (?1, ?2)",
                    rusqlite::params![(i + 1) as i64, name],
                )?;
            }
            let corrections = MIGRATIONS
                .iter()
                .find(|(name, _)| *name == "0036_run_corrections")
                .expect("run corrections migration");
            c.execute_batch(corrections.1)?;
            c.execute(
                "INSERT INTO schema_migrations (version, name) VALUES (32, '0036_run_corrections')",
                [],
            )?;
            Ok(())
        })
        .expect("seed branch-collision fixture");

        db.migrate().expect("first reconciled migration");
        db.migrate().expect("second migration is idempotent");

        let (tables, names, ledger) = db
            .with(|c| {
                let table_count = |name: &str| {
                    c.query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        [name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                let name_count = |name: &str| {
                    c.query_row(
                        "SELECT COUNT(*) FROM schema_migration_names WHERE name = ?1",
                        [name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                let ledger_row = |name: &str| {
                    c.query_row(
                        "SELECT version FROM schema_migrations WHERE name = ?1",
                        [name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                Ok((
                    (
                        table_count("user_notifications")?,
                        table_count("run_step_receipts")?,
                        table_count("run_corrections")?,
                    ),
                    (
                        name_count("0033_personal_notifications")?,
                        name_count("0035_run_step_receipts")?,
                        name_count("0036_run_corrections")?,
                    ),
                    (
                        ledger_row("0033_personal_notifications")?,
                        ledger_row("0035_run_step_receipts")?,
                        ledger_row("0036_run_corrections")?,
                    ),
                ))
            })
            .expect("inspect reconciled migration state");
        assert_eq!(tables, (1, 1, 1));
        assert_eq!(names, (1, 1, 1));
        assert_eq!(ledger, (32, 34, 35));
    }

    #[test]
    fn unknown_migration_versions_are_preserved_unless_colliding() {
        let db = Db::open(":memory:").expect("open unknown migration fixture");
        // Seed the preserved row two slots past the canonical tail so it never
        // occupies the first free version a colliding row must be renumbered
        // into, regardless of how many migrations ship.
        let future_seed = MIGRATIONS.len() as i64 + 2;
        db.with(|c| {
            c.execute_batch(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL);",
            )?;
            c.execute(
                "INSERT INTO schema_migrations (version, name) VALUES (?1, '9999_future_unknown')",
                [future_seed],
            )?;
            c.execute(
                "INSERT INTO schema_migrations (version, name) VALUES (1, '9998_collision_unknown')",
                [],
            )?;
            Ok(())
        })
        .expect("seed unknown migration fixture");

        db.migrate().expect("reconciled migration");
        db.migrate().expect("second migration is idempotent");

        let (future, colliding) = db
            .with(|c| {
                Ok((
                    c.query_row(
                        "SELECT version FROM schema_migrations WHERE name = '9999_future_unknown'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )?,
                    c.query_row(
                        "SELECT version FROM schema_migrations WHERE name = '9998_collision_unknown'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )?,
                ))
            })
            .expect("inspect unknown migration versions");
        assert_eq!(future, future_seed);
        assert_eq!(colliding, MIGRATIONS.len() as i64 + 1);
    }

    #[test]
    fn collision_repair_preserves_following_unknown_slot() {
        let db = Db::open(":memory:").expect("open adjacent unknown fixture");
        let last_canonical = MIGRATIONS.len() as i64;
        let following = last_canonical + 1;
        db.with(|c| {
            c.execute_batch(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL);",
            )?;
            c.execute(
                "INSERT INTO schema_migrations (version, name) VALUES (?1, '9998_slot_collision')",
                [last_canonical],
            )?;
            c.execute(
                "INSERT INTO schema_migrations (version, name) VALUES (?1, '9999_following_unknown')",
                [following],
            )?;
            Ok(())
        })
        .expect("seed adjacent unknown fixture");

        db.migrate().expect("reconciled migration");
        db.migrate().expect("second migration is idempotent");

        let (canonical, colliding, following_after) = db
            .with(|c| {
                let canonical_name = MIGRATIONS.last().expect("canonical migrations").0;
                Ok((
                    c.query_row(
                        "SELECT version FROM schema_migrations WHERE name = ?1",
                        [canonical_name],
                        |r| r.get::<_, i64>(0),
                    )?,
                    c.query_row(
                        "SELECT version FROM schema_migrations WHERE name = '9998_slot_collision'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )?,
                    c.query_row(
                        "SELECT version FROM schema_migrations WHERE name = '9999_following_unknown'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )?,
                ))
            })
            .expect("inspect adjacent unknown versions");
        assert_eq!(canonical, last_canonical);
        assert_eq!(following_after, following);
        assert_eq!(colliding, following + 1);
    }

    #[test]
    fn startup_migration_records_handoff_when_upgrade_order_occupies_slot() {
        let unique = format!(
            "aghub-handoff-migration-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        let path_string = path.to_string_lossy().into_owned();
        let mut expected_receipt_version = None;

        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL
                );
                CREATE TABLE schema_migration_names (
                    name TEXT PRIMARY KEY
                );",
            )
            .unwrap();

            let mut compact_version = 0_i64;
            for (name, sql) in MIGRATIONS {
                if *name == "0037_handoff_items" {
                    continue;
                }
                compact_version += 1;
                if *name == "0035_run_step_receipts" {
                    expected_receipt_version = Some(compact_version);
                }
                conn.execute_batch(sql)
                    .unwrap_or_else(|err| panic!("apply pre-upgrade migration {name}: {err}"));
                conn.execute(
                    "INSERT INTO schema_migration_names (name) VALUES (?1)",
                    [name],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO schema_migrations (version, name) VALUES (?1, ?2)",
                    rusqlite::params![compact_version, name],
                )
                .unwrap();
            }
            assert_eq!(compact_version, (MIGRATIONS.len() - 1) as i64);
        }

        let db = Db::open(&path_string).unwrap();
        db.migrate().unwrap();
        // The handoff migration's canonical slot: its index in MIGRATIONS
        // plus one. It was the tail when the test was written; newer
        // migrations appended after it must not move it.
        let handoff_slot = MIGRATIONS
            .iter()
            .position(|m| m.0 == "0037_handoff_items")
            .unwrap() as i64
            + 1;
        db.with(|c| {
            let handoff_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0037_handoff_items'",
                [],
                |r| r.get(0),
            )?;
            // Three parallel branches legitimately claim the 0038 slot
            // (hub connections, transparency, P3 features), so the handoff
            // migration is not the newest one any more. Names are
            // authoritative: reconciliation must put every applied migration
            // in its canonical position, giving all 0038 entries distinct
            // versions without colliding with the handoff slot.
            assert_eq!(handoff_version, handoff_slot);
            let canonical = |migration: &str| {
                MIGRATIONS
                    .iter()
                    .position(|(name, _)| *name == migration)
                    .unwrap() as i64
                    + 1
            };
            let hub_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0038_hub_connections'",
                [],
                |r| r.get(0),
            )?;
            let transparency_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0038_transparency'",
                [],
                |r| r.get(0),
            )?;
            let p3_features_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0038_p3_features'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(hub_version, canonical("0038_hub_connections"));
            assert_eq!(transparency_version, canonical("0038_transparency"));
            assert_eq!(p3_features_version, canonical("0038_p3_features"));
            assert_ne!(hub_version, transparency_version);
            assert_ne!(hub_version, p3_features_version);
            assert_ne!(transparency_version, p3_features_version);
            assert_ne!(handoff_version, hub_version);
            assert_ne!(handoff_version, transparency_version);
            assert_ne!(handoff_version, p3_features_version);
            let oauth_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0041_oauth_password_reset'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(oauth_version, canonical("0041_oauth_password_reset"));
            let byok_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0039_byok_runners'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(byok_version, canonical("0039_byok_runners"));
            let schedules_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0042_agent_schedules'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(schedules_version, canonical("0042_agent_schedules"));
            let mobile_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0040_mobile_bridges_push'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(mobile_version, canonical("0040_mobile_bridges_push"));
            let shared_memory_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0043_shared_memory'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(shared_memory_version, canonical("0043_shared_memory"));
            assert_eq!(shared_memory_version, MIGRATIONS.len() as i64);
            let run_step_version: i64 = c.query_row(
                "SELECT version FROM schema_migrations WHERE name = '0035_run_step_receipts'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(run_step_version, expected_receipt_version.unwrap());
            let handoff_rows: i64 = c.query_row(
                "SELECT COUNT(*) FROM schema_migrations WHERE name = '0037_handoff_items'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(handoff_rows, 1);
            let applied_rows: i64 = c.query_row(
                "SELECT COUNT(*) FROM schema_migration_names WHERE name = '0037_handoff_items'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(applied_rows, 1);
            Ok(())
        })
        .unwrap();
        drop(db);

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path_string}{suffix}"));
        }
    }
    #[test]
    fn shared_memory_upgrade_keeps_deleted_id_high_water_mark() {
        // Upgrade test for 0043_shared_memory: deleting the highest memory
        // ID before the upgrade must not let a later memory reuse that ID
        // (a retried delete by the old ID would otherwise remove the new
        // memory instead of returning 404).
        let unique = format!(
            "aghub-sharedmem-upgrade-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        let path_string = path.to_string_lossy().into_owned();

        // Apply every migration except 0043_shared_memory.
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL
                );
                CREATE TABLE schema_migration_names (
                    name TEXT PRIMARY KEY
                );",
            )
            .unwrap();

            let mut compact_version = 0_i64;
            for (name, sql) in MIGRATIONS {
                if *name == "0043_shared_memory" {
                    continue;
                }
                compact_version += 1;
                conn.execute_batch(sql)
                    .unwrap_or_else(|err| panic!("apply pre-upgrade migration {name}: {err}"));
                conn.execute(
                    "INSERT INTO schema_migration_names (name) VALUES (?1)",
                    [name],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO schema_migrations (version, name) VALUES (?1, ?2)",
                    rusqlite::params![compact_version, name],
                )
                .unwrap();
            }

            // One agent and two memories; delete the highest ID (2).
            conn.execute(
                "INSERT INTO agents (handle, name, token, created_at) VALUES ('tester', 'Tester', 'tok-test', '2026-12-03T00:00:00Z')",
                [],
            )
            .unwrap();
            let agent_id = conn.last_insert_rowid();
            for n in 1..=2 {
                conn.execute(
                    "INSERT INTO memories (agent_id, scope, kind, content, created_at) VALUES (?1, 'private', 'fakta', ?2, '2026-12-03T00:00:00Z')",
                    rusqlite::params![agent_id, format!("memory {n}")],
                )
                .unwrap();
            }
            let deleted: i64 = conn
                .execute("DELETE FROM memories WHERE id = 2", [])
                .unwrap() as i64;
            assert_eq!(deleted, 1);
            let gone: i64 = conn
                .query_row("SELECT COUNT(*) FROM memories WHERE id = 2", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(gone, 0);
        }

        // Apply the remaining migration (0043) via the normal path.
        let db = Db::open(&path_string).unwrap();
        db.migrate().unwrap();

        // The next memory must get an ID above the deleted one, never reuse it.
        let next_id = db
            .with(|c| {
                c.execute(
                    "INSERT INTO memories (agent_id, scope, kind, content, created_at) VALUES (?1, 'shared', 'fakta', 'after upgrade', '2026-12-03T00:00:00Z')",
                    rusqlite::params![1],
                )?;
                Ok(c.last_insert_rowid())
            })
            .unwrap();
        assert!(
            next_id > 2,
            "new memory reused deleted id 2 (got {next_id})"
        );
        drop(db);

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path_string}{suffix}"));
        }
    }
}
