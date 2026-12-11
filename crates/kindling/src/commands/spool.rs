//! `spool` — inspect durable-emit spool status from an on-disk NDJSON file.

use std::path::PathBuf;

use kindling_client::spool::{SpoolLossCounters, SpoolStatus, SpooledClient};
use serde::Serialize;

use crate::cli::SpoolStatusArgs;
use crate::hook::capture_spool::hook_spool_path_for_client;
use crate::output::format_json;
use crate::{current_project_root, CliError, CliResult};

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
    let spool_path = resolve_spool_path(&args.spool_path)?;
    let status = SpooledClient::spool_status_from_path(&spool_path)?;
    let loss = SpooledClient::loss_counters_from_path(&spool_path);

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
        println!("Dropped count:    {}", status.dropped_count);
        println!("Lost:             {}", loss.lost);
        println!("Quarantined:      {}", loss.quarantined);
        println!("Dead-lettered:    {}", loss.dead_lettered);
        println!();
    }
    Ok(())
}

/// The spool to inspect: `--spool-path` when given, else the Claude Code
/// hook spool of the current project (the root the hooks route by).
fn resolve_spool_path(explicit: &str) -> Result<PathBuf, CliError> {
    if !explicit.is_empty() {
        return Ok(PathBuf::from(explicit));
    }
    // Mirror the capture hooks' client config (including the KINDLING_SOCK
    // override) so the default resolves to the destination-qualified spool the
    // hooks actually write, not the historic default filename.
    let mut config = kindling_client::ClientConfig::defaults()?;
    config.project_root = current_project_root()?;
    if let Some(sock) = std::env::var_os("KINDLING_SOCK") {
        config.socket_path = sock.into();
    }
    hook_spool_path_for_client(&config).ok_or_else(|| {
        CliError::Invalid(
            "could not find the hook spool: no --spool-path and no home directory \
             (HOME/USERPROFILE)"
                .to_string(),
        )
    })
}
