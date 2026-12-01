//! `aghub reviews` — line-by-line work reviews from the terminal.
//!
//! Mirrors the /v1/reviews API so a human can paste an agent's work into a
//! review, comment per line and push the feedback to the agent without
//! opening a browser. Subcommands: list, show, create, line, send.

use super::client::HubClient;

fn client() -> Result<HubClient, String> {
    let cfg = super::config::Config::load()?;
    HubClient::from_config(&cfg)
}

fn flag(rest: &[String], name: &str) -> bool {
    rest.iter().any(|a| a == name)
}

fn value(rest: &[String], name: &str) -> Option<String> {
    rest.iter()
        .position(|a| a == name)
        .and_then(|i| rest.get(i + 1))
        .cloned()
}

fn positionals(rest: &[String]) -> Vec<String> {
    const VALUE_FLAGS: [&str; 4] = ["--agent", "--file", "--note", "--limit"];
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if VALUE_FLAGS.contains(&a.as_str()) {
            i += 2;
        } else if a.starts_with("--") {
            i += 1;
        } else {
            out.push(a.clone());
            i += 1;
        }
    }
    out
}

const HELP: &str = "usage:
  aghub reviews list [--agent ID] [--limit N] [--json]
  aghub reviews show <id> [--json]
  aghub reviews create <agent_id> <title...> --file <path|->   open a review (use - for stdin)
  aghub reviews line <id> <line_no> <comment...>                add or replace one line comment
  aghub reviews send <id> [--note <text>]                        push the feedback to the agent as a DM";

pub async fn run(rest: &[String]) -> Result<(), String> {
    let sub = rest.first().cloned().unwrap_or_default();
    let args = &rest[1.min(rest.len())..];
    let c = client()?;
    match sub.as_str() {
        "list" => {
            let mut path = String::from("/v1/reviews?limit=");
            path.push_str(&value(args, "--limit").unwrap_or_else(|| "50".into()));
            if let Some(agent) = value(args, "--agent") {
                path.push_str(&format!("&agent_id={agent}"));
            }
            let v = c.get(&path).await.map_err(|e| e.to_string())?;
            if flag(args, "--json") {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            } else {
                for r in v["reviews"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "#{:<4} {:<6} {:<24} agent:{} lines:{} comments:{}",
                        r["id"].as_i64().unwrap_or_default(),
                        r["status"].as_str().unwrap_or("?"),
                        r["title"].as_str().unwrap_or("?"),
                        r["agent_handle"].as_str().unwrap_or("?"),
                        r["line_count"].as_i64().unwrap_or_default(),
                        r["comment_count"].as_i64().unwrap_or_default(),
                    );
                }
            }
            Ok(())
        }
        "show" => {
            let id = positionals(args)
                .first()
                .ok_or("usage: aghub reviews show <id>")?
                .parse::<i64>()
                .map_err(|_| "review id must be a number")?;
            let v = c
                .get(&format!("/v1/reviews/{id}"))
                .await
                .map_err(|e| e.to_string())?;
            if flag(args, "--json") {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                return Ok(());
            }
            let content = v["content"].as_str().unwrap_or_default();
            let comment_lines: std::collections::HashMap<i64, String> = v["lines"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|l| {
                    let no = l["line_no"].as_i64()?;
                    let c = l["comment"].as_str()?.to_string();
                    Some((no, c))
                })
                .collect();
            for (i, line) in content.lines().enumerate() {
                let no = (i + 1) as i64;
                match comment_lines.get(&no) {
                    Some(c) => println!("{no:>4} | {line}\n     > {c}"),
                    None => println!("{no:>4} | {line}"),
                }
            }
            Ok(())
        }
        "create" => {
            let vals = positionals(args);
            if vals.len() < 2 {
                return Err(
                    "usage: aghub reviews create <agent_id> <title...> --file <path|->".into(),
                );
            }
            let agent_id: i64 = vals[0].parse().map_err(|_| "agent_id must be a number")?;
            let title = vals[1..].join(" ");
            let file = value(args, "--file").ok_or("--file <path|-> is required")?;
            let content = if file == "-" {
                use std::io::Read;
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .map_err(|e| format!("cannot read stdin: {e}"))?;
                buf
            } else {
                std::fs::read_to_string(&file).map_err(|e| format!("cannot read {file}: {e}"))?
            };
            let v = c
                .post(
                    "/v1/reviews",
                    serde_json::json!({ "agent_id": agent_id, "title": title, "content": content }),
                )
                .await
                .map_err(|e| e.to_string())?;
            let id = v["review"]["id"].as_i64().unwrap_or_default();
            println!("review #{id} opened — comment lines with: aghub reviews line {id} <line_no> <comment...>");
            Ok(())
        }
        "line" => {
            let vals = positionals(args);
            if vals.len() < 3 {
                return Err("usage: aghub reviews line <id> <line_no> <comment...>".into());
            }
            let id: i64 = vals[0].parse().map_err(|_| "review id must be a number")?;
            let line_no: i64 = vals[1].parse().map_err(|_| "line_no must be a number")?;
            let comment = vals[2..].join(" ");
            c.post(
                &format!("/v1/reviews/{id}/lines"),
                serde_json::json!({ "line_no": line_no, "comment": comment }),
            )
            .await
            .map_err(|e| e.to_string())?;
            println!("L{line_no} noted on review #{id}");
            Ok(())
        }
        "send" => {
            let id = positionals(args)
                .first()
                .ok_or("usage: aghub reviews send <id> [--note <text>]")?
                .parse::<i64>()
                .map_err(|_| "review id must be a number")?;
            let mut body = serde_json::json!({});
            if let Some(note) = value(args, "--note") {
                body["note"] = serde_json::json!(note);
            }
            c.post(&format!("/v1/reviews/{id}/send"), body)
                .await
                .map_err(|e| e.to_string())?;
            println!("feedback sent to the agent (review #{id} is closed)");
            Ok(())
        }
        _ => Err(format!("unknown reviews subcommand: {sub:?}\n{HELP}")),
    }
}
