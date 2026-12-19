//! `spine` command-line interface for the degraded-turn alert outbox and the
//! nullable-cost usage ledger.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::alert_machine::DEFAULT_MAX_SENDS;
use crate::ledger::{UsageCall, UsageLedger};
use crate::sender::{flush_pending, DeliveryTarget, HttpAlertClient};
use crate::store::SpineStore;

#[derive(Debug, Parser)]
#[command(
    name = "spine",
    about = "Sage event spine: degraded-turn alerts and usage ledger",
    version,
    subcommand_required = true
)]
pub struct Cli {
    /// Path to the SQLite database.
    #[arg(
        long,
        global = true,
        env = "SAGE_SPINE_DB",
        default_value_os_t = default_db_path()
    )]
    pub db: PathBuf,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Open a degraded incident and enqueue an alert.
    AlertOpen {
        #[arg(long)]
        channel: String,
        #[arg(long)]
        summary: String,
        #[arg(long, default_value_t = DEFAULT_MAX_SENDS)]
        max_sends: u32,
    },
    /// Mark the channel healthy without clearing an owed alert.
    AlertHealthy {
        #[arg(long)]
        channel: String,
    },
    /// Recover interrupted `sent` / `arrived` rows after a restart.
    AlertRecover,
    /// Deliver every pending alert to an HTTP endpoint.
    AlertFlush {
        #[arg(long)]
        endpoint: String,
        #[arg(long)]
        chat_id: String,
        #[arg(long)]
        bot_token: Option<String>,
    },
    /// List every alert outbox row.
    AlertList,
    /// Record one model call in the usage ledger.
    LedgerRecordCall {
        #[arg(long)]
        trace_id: String,
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        model: String,
        #[arg(long)]
        provider: String,
        #[arg(long)]
        input_tokens: i64,
        #[arg(long)]
        output_tokens: i64,
        #[arg(long, allow_hyphen_values = true, value_parser = parse_cost_usd)]
        cost_usd: Option<f64>,
    },
    /// Roll up usage calls, optionally for one agent.
    LedgerRollup {
        #[arg(long)]
        agent_id: Option<String>,
    },
    /// List usage calls, optionally for one agent.
    LedgerList {
        #[arg(long)]
        agent_id: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    ensure_parent_dir(&cli.db)?;
    dispatch(&cli.db, cli.command).await
}

async fn dispatch(db: &Path, command: Command) -> Result<()> {
    match &command {
        Command::LedgerRecordCall { .. }
        | Command::LedgerRollup { .. }
        | Command::LedgerList { .. } => dispatch_ledger(db, command),
        _ => dispatch_alert(db, command).await,
    }
}

async fn dispatch_alert(db: &Path, command: Command) -> Result<()> {
    match command {
        Command::AlertOpen {
            channel,
            summary,
            max_sends,
        } => {
            let store = SpineStore::open(db)?;
            let row = store.open_degraded_incident(&channel, &summary, max_sends, now_millis())?;
            print_json(&row)
        }
        Command::AlertHealthy { channel } => {
            let store = SpineStore::open(db)?;
            store.mark_healthy(&channel, now_millis())?;
            print_json(&serde_json::json!({
                "channel": channel,
                "status": "healthy",
            }))
        }
        Command::AlertRecover => {
            let store = SpineStore::open(db)?;
            let recovered = store.recover_after_restart(now_millis())?;
            print_json(&serde_json::json!({ "recovered": recovered }))
        }
        Command::AlertFlush {
            endpoint,
            chat_id,
            bot_token,
        } => {
            let store = SpineStore::open(db)?;
            let client = HttpAlertClient::new(DeliveryTarget {
                endpoint_url: endpoint,
                bot_token,
                chat_id,
            });
            let delivered = flush_pending(&store, &client, now_millis()).await?;
            print_json(&serde_json::json!({ "delivered": delivered }))
        }
        Command::AlertList => {
            let store = SpineStore::open(db)?;
            let rows = store.list_all()?;
            print_json(&rows)
        }
        _ => Err(anyhow::anyhow!("ledger command routed to alert dispatch")),
    }
}

fn dispatch_ledger(db: &Path, command: Command) -> Result<()> {
    match command {
        Command::LedgerRecordCall {
            trace_id,
            agent_id,
            model,
            provider,
            input_tokens,
            output_tokens,
            cost_usd,
        } => {
            let ledger = UsageLedger::open(db)?;
            let call = UsageCall {
                id: uuid::Uuid::now_v7().to_string(),
                trace_id,
                agent_id,
                model,
                provider,
                input_tokens,
                output_tokens,
                cost_usd,
                created_at: now_millis(),
            };
            ledger.record_call(&call)?;
            print_json(&call)
        }
        Command::LedgerRollup { agent_id } => {
            let ledger = UsageLedger::open(db)?;
            let rollup = ledger.rollup(agent_id.as_deref())?;
            print_json(&rollup)
        }
        Command::LedgerList { agent_id, limit } => {
            let ledger = UsageLedger::open(db)?;
            let calls = ledger.list_calls(agent_id.as_deref(), limit)?;
            print_json(&calls)
        }
        _ => Err(anyhow::anyhow!("alert command routed to ledger dispatch")),
    }
}

fn parse_cost_usd(raw: &str) -> std::result::Result<f64, String> {
    let parsed: f64 = raw
        .parse()
        .map_err(|_| format!("invalid cost_usd '{raw}'"))?;
    crate::ledger::validate_cost_usd(parsed).map_err(|err| err.to_string())
}

fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create database directory {}", parent.display()))?;
        }
    }
    Ok(())
}

fn default_db_path() -> PathBuf {
    match dirs::home_dir() {
        Some(home) => home.join(".sage").join("spine").join("spine.db"),
        None => PathBuf::from(".sage/spine/spine.db"),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Cli, Command};

    fn parse(args: &[&str]) -> Cli {
        match Cli::try_parse_from(args) {
            Ok(cli) => cli,
            Err(error) => panic!("cli parses: {error}"),
        }
    }

    #[test]
    fn parses_alert_open_with_defaults() {
        let cli = parse(&[
            "spine",
            "--db",
            "~/.cache/spine/spine.db",
            "alert-open",
            "--channel",
            "chan-a",
            "--summary",
            "degraded",
        ]);
        assert_eq!(cli.db, std::path::PathBuf::from("~/.cache/spine/spine.db"));
        match cli.command {
            Command::AlertOpen {
                channel,
                summary,
                max_sends,
            } => {
                assert_eq!(channel, "chan-a");
                assert_eq!(summary, "degraded");
                assert_eq!(max_sends, 3);
            }
            other => panic!("expected alert-open, got {other:?}"),
        }
    }

    #[test]
    fn parses_alert_open_with_explicit_max_sends() {
        let cli = parse(&[
            "spine",
            "alert-open",
            "--channel",
            "chan-a",
            "--summary",
            "degraded",
            "--max-sends",
            "5",
        ]);
        match cli.command {
            Command::AlertOpen { max_sends, .. } => assert_eq!(max_sends, 5),
            other => panic!("expected alert-open, got {other:?}"),
        }
    }

    #[test]
    fn parses_alert_healthy() {
        let cli = parse(&["spine", "alert-healthy", "--channel", "chan-b"]);
        match cli.command {
            Command::AlertHealthy { channel } => assert_eq!(channel, "chan-b"),
            other => panic!("expected alert-healthy, got {other:?}"),
        }
    }

    #[test]
    fn parses_alert_recover() {
        let cli = parse(&["spine", "alert-recover"]);
        assert!(matches!(cli.command, Command::AlertRecover));
    }

    #[test]
    fn parses_alert_flush() {
        let cli = parse(&[
            "spine",
            "alert-flush",
            "--endpoint",
            "http://127.0.0.1:8080/sendMessage",
            "--chat-id",
            "424242",
            "--bot-token",
            "token",
        ]);
        match cli.command {
            Command::AlertFlush {
                endpoint,
                chat_id,
                bot_token,
            } => {
                assert_eq!(endpoint, "http://127.0.0.1:8080/sendMessage");
                assert_eq!(chat_id, "424242");
                assert_eq!(bot_token.as_deref(), Some("token"));
            }
            other => panic!("expected alert-flush, got {other:?}"),
        }
    }

    #[test]
    fn parses_alert_list() {
        let cli = parse(&["spine", "alert-list"]);
        assert!(matches!(cli.command, Command::AlertList));
    }

    #[test]
    fn parses_ledger_record_call() {
        let cli = parse(&[
            "spine",
            "ledger-record-call",
            "--trace-id",
            "trace-1",
            "--agent-id",
            "agent-1",
            "--model",
            "gpt-4o",
            "--provider",
            "openai",
            "--input-tokens",
            "120",
            "--output-tokens",
            "30",
            "--cost-usd",
            "0.042",
        ]);
        match cli.command {
            Command::LedgerRecordCall {
                trace_id,
                agent_id,
                model,
                provider,
                input_tokens,
                output_tokens,
                cost_usd,
            } => {
                assert_eq!(trace_id, "trace-1");
                assert_eq!(agent_id, "agent-1");
                assert_eq!(model, "gpt-4o");
                assert_eq!(provider, "openai");
                assert_eq!(input_tokens, 120);
                assert_eq!(output_tokens, 30);
                assert_eq!(cost_usd, Some(0.042));
            }
            other => panic!("expected ledger-record-call, got {other:?}"),
        }
    }

    #[test]
    fn parses_ledger_record_call_without_cost() {
        let cli = parse(&[
            "spine",
            "ledger-record-call",
            "--trace-id",
            "trace-1",
            "--agent-id",
            "agent-1",
            "--model",
            "gpt-4o",
            "--provider",
            "openai",
            "--input-tokens",
            "1",
            "--output-tokens",
            "2",
        ]);
        match cli.command {
            Command::LedgerRecordCall { cost_usd, .. } => assert_eq!(cost_usd, None),
            other => panic!("expected ledger-record-call, got {other:?}"),
        }
    }

    #[test]
    fn parses_ledger_rollup() {
        let cli = parse(&["spine", "ledger-rollup", "--agent-id", "agent-1"]);
        match cli.command {
            Command::LedgerRollup { agent_id } => {
                assert_eq!(agent_id.as_deref(), Some("agent-1"));
            }
            other => panic!("expected ledger-rollup, got {other:?}"),
        }
    }

    #[test]
    fn parses_ledger_list_with_defaults() {
        let cli = parse(&["spine", "ledger-list"]);
        match cli.command {
            Command::LedgerList { agent_id, limit } => {
                assert_eq!(agent_id, None);
                assert_eq!(limit, 50);
            }
            other => panic!("expected ledger-list, got {other:?}"),
        }
    }

    #[test]
    fn parses_ledger_list_with_filters() {
        let cli = parse(&[
            "spine",
            "ledger-list",
            "--agent-id",
            "agent-1",
            "--limit",
            "10",
        ]);
        match cli.command {
            Command::LedgerList { agent_id, limit } => {
                assert_eq!(agent_id.as_deref(), Some("agent-1"));
                assert_eq!(limit, 10);
            }
            other => panic!("expected ledger-list, got {other:?}"),
        }
    }

    #[test]
    fn rejects_non_finite_and_negative_cost_usd_args() {
        for raw in ["inf", "-inf", "NaN", "-0.01"] {
            let err = Cli::try_parse_from([
                "spine",
                "ledger-record-call",
                "--trace-id",
                "trace-1",
                "--agent-id",
                "agent-1",
                "--model",
                "gpt-4o",
                "--provider",
                "openai",
                "--input-tokens",
                "1",
                "--output-tokens",
                "2",
                "--cost-usd",
                raw,
            ])
            .expect_err("invalid cost_usd must fail CLI parsing");
            assert_eq!(err.kind(), clap::error::ErrorKind::ValueValidation);
        }
    }
}
