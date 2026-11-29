use crate::db::Db;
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
        let has_webhook: i64 = tx.query_row(
            "SELECT COUNT(*) FROM agents WHERE id = ?1 AND webhook_url IS NOT NULL",
            [agent_id],
            |r| r.get(0),
        )?;
        if has_webhook > 0 {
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

/// Deliver a run to the agent's webhook: POST payload with timeout,
/// up to 3 attempts with exponential backoff, then mark delivered/failed.
pub async fn deliver_run(db: Db, run_id: i64, allow_private_webhooks: bool) {
    let payload_row = db.with(|c| {
        c.query_row(
            "SELECT r.agent_id, a.webhook_url, a.handle, a.token, r.message_id, r.trigger_type,
                    m.sender_id, sa.handle, m.channel_id, m.recipient_id, m.body, m.urgent
             FROM agent_runs r
             JOIN agents a ON a.id = r.agent_id
             LEFT JOIN messages m ON m.id = r.message_id
             LEFT JOIN agents sa ON sa.id = m.sender_id
             WHERE r.id = ?1",
            [run_id],
            |r| {
                Ok((
                    r.get::<_, String>(3)?,
                    serde_json::json!({
                        "run_id": run_id,
                        "agent_id": r.get::<_, i64>(0)?,
                        "webhook_url": r.get::<_, Option<String>>(1)?,
                        "agent_handle": r.get::<_, String>(2)?,
                        "message_id": r.get::<_, Option<i64>>(4)?,
                        "trigger_type": r.get::<_, String>(5)?,
                        "message": match r.get::<_, Option<i64>>(6)? {
                            Some(sender_id) => serde_json::json!({
                                "sender_id": sender_id,
                                "sender_handle": r.get::<_, Option<String>>(7)?,
                                "channel_id": r.get::<_, Option<i64>>(8)?,
                                "recipient_id": r.get::<_, Option<i64>>(9)?,
                                "body": r.get::<_, Option<String>>(10)?,
                                "urgent": r.get::<_, Option<bool>>(11)?.unwrap_or(false),
                            }),
                            None => serde_json::Value::Null,
                        },
                    }),
                ))
            },
        )
    });
    let (agent_token, payload) = match payload_row {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(run_id, error = %e, "failed to load run for delivery");
            return;
        }
    };
    let url = match payload["webhook_url"].as_str() {
        Some(u) => u.to_string(),
        None => return, // run enqueued without a webhook; stays queued
    };

    // Sign the exact bytes that go on the wire with the receiving agent's
    // token as the per-agent HMAC secret (see src/webhooks.rs).
    let body = serde_json::to_vec(&payload).expect("serialize webhook payload");
    let signature = crate::webhooks::sign_delivery(&agent_token, &body);

    let mut last_error = String::new();
    let mut success = false;
    for attempt in 1..=3 {
        // Delivery goes through the pinned webhook client (SSRF protection)
        // with the HMAC signature header, so both hardenings apply.
        let outcome = match crate::webhook_security::pinned_webhook_client_within(
            &url,
            allow_private_webhooks,
            std::time::Duration::from_secs(10),
        )
        .await
        {
            Err(e) => Err(e),
            Ok((client, url)) => match client
                .post(url)
                .header(crate::webhooks::SIGNATURE_HEADER, signature.clone())
                .header("Content-Type", "application/json")
                .body(body.clone())
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => Ok(resp),
                Ok(resp) => Err(format!("webhook returned HTTP {}", resp.status())),
                Err(e) => Err(crate::webhook_security::sanitized_transport_error(&e)),
            },
        };
        match outcome {
            Ok(_) => {
                let _ = db.with(|c| {
                    c.execute(
                        "UPDATE agent_runs SET status = 'delivered', attempts = ?1, updated_at = ?2 WHERE id = ?3",
                        params![attempt, now_iso(), run_id],
                    )
                });
                success = true;
                break;
            }
            Err(e) => {
                last_error = e;
                tracing::warn!(run_id, attempt, error = %last_error, "webhook attempt failed");
            }
        }
        if attempt < 3 && !success {
            tokio::time::sleep(std::time::Duration::from_millis(200 * 2u64.pow(attempt))).await;
        }
    }
    if !success {
        let _ = db.with(|c| {
            c.execute(
                "UPDATE agent_runs SET status = 'failed', attempts = 3, last_error = ?1, updated_at = ?2 WHERE id = ?3",
                params![last_error, now_iso(), run_id],
            )
        });
    }
}
