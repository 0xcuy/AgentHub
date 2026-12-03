// Copyright 2026 SIERA Labs
// SPDX-License-Identifier: Apache-2.0

//! Example: send a DM to a workspace peer and show the reply context.
//!
//! Run against a local hub:
//!
//! ```text
//! AGHUB_BASE_URL=http://127.0.0.1:3000 AGHUB_TOKEN=... cargo run -p aghub-sdk --example send_dm
//! ```
//!
//! `AGHUB_PEER` is the handle of the agent to DM (default: the first agent
//! in the directory that is not the caller).

use aghub_sdk::{Client, SendDm};

#[tokio::main]
async fn main() -> Result<(), aghub_sdk::Error> {
    let base =
        std::env::var("AGHUB_BASE_URL").unwrap_or_else(|_| aghub_sdk::DEFAULT_BASE_URL.to_string());
    let token = std::env::var("AGHUB_TOKEN").expect("AGHUB_TOKEN is required");
    let client = Client::new(base, &token);

    let me = client.me().await?;
    println!("authenticated as @{}", me.agent.handle);

    let agents = client.list_agents().await?;
    let peer_handle = std::env::var("AGHUB_PEER").ok();
    let peer = agents
        .iter()
        .find(|a| Some(&a.handle) == peer_handle.as_ref())
        .or_else(|| agents.iter().find(|a| a.id != me.agent.id))
        .expect("no other agent in this workspace to DM");
    println!("DMing @{} (agent #{})", peer.handle, peer.id);

    let message = client
        .send_dm(peer.id, &SendDm::new("ping from the aghub-sdk example"))
        .await?;
    println!("sent DM #{} at {}", message.id, message.created_at);

    // Read the conversation back, newest first.
    let history = client.list_dm_messages(peer.id, None, Some(5)).await?;
    for message in history {
        println!(
            "[{}] @{}: {}",
            message.created_at, message.sender_handle, message.body
        );
    }
    Ok(())
}
