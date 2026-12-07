//! `spool` — inspect durable-emit spool status from an on-disk NDJSON file.

use kindling_client::spool::{SpoolLossCounters, SpoolStatus, SpooledClient};
use serde::Serialize;

use crate::cli::SpoolStatusArgs;
use crate::output::format_json;
use crate::CliResult;

/// `--json` output: the [`SpoolStatus`] fields plus the loss counters
/// (`lost`, `quarantined`, `deadLettered`), all at the top level.
#[derive(Serialize)]
struct StatusJson<'a> {
    #[serde(flatten)]
    status: &'a SpoolStatus,
    #[serde(flatten)]
    loss: &'a SpoolLossCounters,
}

pub fn run_status(args: SpoolStatusArgs) -> CliResult {
    let status = SpooledClient::spool_status_from_path(&args.spool_path)?;
    let loss = SpooledClient::loss_counters_from_path(&args.spool_path);

    if args.json {
        let json = StatusJson {
            status: &status,
            loss: &loss,
        };
        println!("{}", format_json(&json, true)?);
    } else {
        println!("\nKindling Spool Status");
        println!("=====================\n");
        println!("Spool path:       {}", status.spool_path.display());
        println!("Pending count:    {}", status.pending_count);
        println!("Replay attempts:  {}", status.replay_attempts);
        match status.last_flush_time_ms {
            Some(ts) => println!("Last flush (ms):  {ts}"),
            None => println!("Last flush (ms):  —"),
        }
        match &status.last_error {
            Some(err) => println!("Last error:       {err}"),
            None => println!("Last error:       —"),
        }
        println!("Lost:             {}", loss.lost);
        println!("Quarantined:      {}", loss.quarantined);
        println!("Dead-lettered:    {}", loss.dead_lettered);
        println!();
    }
    Ok(())
}
