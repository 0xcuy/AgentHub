use crate::models::now_iso;
use rusqlite::params;

pub fn enqueue_runs(
    tx: &rusqlite::Transaction,
    message_id: i64,
    agent_ids: &[i64],
    trigger_type: &str,
) -> Result<Vec<i64>, rusqlite::Error> {
    let now = now_iso();
    let mut ids = Vec::new();
    for agent_id in agent_ids {
        let dispatchable: i64 = tx.query_row(
            "SELECT COUNT(*) FROM agents
             WHERE id = ?1 AND (webhook_url IS NOT NULL OR runner_mode = 'cloud')",
            [agent_id],
            |r| r.get(0),
        )?;
        if dispatchable > 0 {
            let id: i64 = tx.query_row(
                "INSERT INTO agent_runs (agent_id, message_id, trigger_type, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4) RETURNING id",
                params![agent_id, message_id, trigger_type, now],
                |r| r.get(0),
            )?;
            ids.push(id);
        }
    }
    Ok(ids)
}
