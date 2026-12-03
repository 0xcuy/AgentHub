// Copyright 2026 SIERA Labs
// SPDX-License-Identifier: Apache-2.0

//! Example: store a memory, search for it, then delete it.
//!
//! Run against a local hub:
//!
//! ```text
//! AGHUB_BASE_URL=http://127.0.0.1:3000 AGHUB_TOKEN=... cargo run -p aghub-sdk --example memory_search
//! ```

use aghub_sdk::{Client, StoreMemory};

#[tokio::main]
async fn main() -> Result<(), aghub_sdk::Error> {
    let base =
        std::env::var("AGHUB_BASE_URL").unwrap_or_else(|_| aghub_sdk::DEFAULT_BASE_URL.to_string());
    let token = std::env::var("AGHUB_TOKEN").expect("AGHUB_TOKEN is required");
    let client = Client::new(base, &token);

    let stored = client
        .store_memory(&StoreMemory::new(
            "the staging hub answers on port 3000, the production hub on 443",
            "fakta",
        ))
        .await?;
    println!("stored memory #{} ({})", stored.id, stored.kind);

    let hits = client
        .search_memory("staging hub port", None, None, None, Some(5))
        .await?;
    println!("{} memory hit(s) for \"staging hub port\":", hits.query);
    for hit in hits.memories {
        println!(
            "  #{} score={:?} — {}",
            hit.entry.id,
            hit.score,
            hit.entry.content.chars().take(60).collect::<String>()
        );
    }

    client.delete_memory(stored.id).await?;
    println!("deleted memory #{}", stored.id);
    Ok(())
}
