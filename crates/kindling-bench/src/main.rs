use std::error::Error;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use kindling_bench::cli::utf8_arg;
use kindling_bench::gate;
use kindling_bench::profile::Profile;
use kindling_bench::workloads::{
    self, MeasurementMode, RunOptions, HARNESS_CHILD_FLAG, KEYED_DURABLE_GROUP,
};

/// Exit status when the release gate fails or durability was not measured.
const GATE_FAILED_EXIT: i32 = 2;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    // Text arguments are checked as they are read; `--data-dir` stays an OS
    // string so the filesystem decides whether it can use the path.
    let mut args = std::env::args_os().skip(1);
    let text = |arg: Option<OsString>, flag: &str| -> Result<String, String> {
        let arg = arg.ok_or_else(|| format!("{flag} requires a value"))?;
        utf8_arg(&arg).map(String::from)
    };
    let mut profile_name: Option<String> = None;
    let mut profile_json: Option<String> = None;
    let mut pretty = false;
    let mut only_group: Option<String> = None;
    let mut runs: Option<usize> = None;
    let mut harness_child = false;
    let mut opts = RunOptions::default();
    while let Some(arg) = args.next() {
        match utf8_arg(&arg)? {
            "--profile" => profile_name = Some(text(args.next(), "--profile")?),
            "--profile-json" => profile_json = Some(text(args.next(), "--profile-json")?),
            "--pretty" => pretty = true,
            "--only-group" => only_group = Some(text(args.next(), "--only-group")?),
            // Not in --help: only `run_group_isolated` passes it (GH-608).
            HARNESS_CHILD_FLAG => harness_child = true,
            "--runs" => {
                let value = text(args.next(), "--runs")?;
                runs = Some(
                    value
                        .parse::<usize>()
                        .ok()
                        .filter(|count| *count > 0)
                        .ok_or_else(|| format!("--runs needs a positive count, got '{value}'"))?,
                );
            }
            "--data-dir" => {
                let dir = PathBuf::from(args.next().ok_or("--data-dir requires a value")?);
                if !dir.is_dir() {
                    return Err(
                        format!("--data-dir {}: not an existing directory", dir.display()).into(),
                    );
                }
                opts.data_dir = Some(dir);
            }
            "--isolated-process" => opts.mode = MeasurementMode::IsolatedChild,
            "--measurement-scope" => {
                let scope = text(args.next(), "--measurement-scope")?;
                opts.mode = match scope.as_str() {
                    "in-process" => MeasurementMode::InProcess,
                    "isolated-child" => MeasurementMode::IsolatedChild,
                    other => {
                        return Err(format!(
                            "unknown measurement scope '{other}'; expected in-process|isolated-child"
                        )
                        .into());
                    }
                };
            }
            "--help" | "-h" => {
                eprintln!(
                    "Usage: kindling-bench [--profile smoke|standard|stress] [--pretty]\n\
                     \n\
                     Resource modes:\n\
                       (default)              in-process sampling (groups share one process)\n\
                       --isolated-process     each group runs in a fresh child process\n\
                       --only-group NAME      run one group and emit its JSON; with an\n\
                                              isolated mode the group runs in a fresh child\n\
                       --profile-json JSON    full Profile as JSON for isolated children (not with --profile)\n\
                       --measurement-scope S  in-process|isolated-child (label + mode)\n\
                     \n\
                     Data and the release gate:\n\
                       --data-dir PATH        create each group's temporary home under PATH\n\
                       --runs N               with --only-group keyed-durable: run N times and\n\
                                              evaluate the ext4 gate (exit 2 on fail or tmpfs);\n\
                                              with --isolated-process each run is a fresh child"
                );
                return Ok(());
            }
            unknown => return Err(format!("unknown argument: {unknown}").into()),
        }
    }
    let profile = match (profile_json, profile_name) {
        (Some(_), Some(_)) => {
            return Err("--profile and --profile-json cannot be used together".into());
        }
        (Some(json), None) => serde_json::from_str(&json)?,
        (None, name) => {
            let name = name.unwrap_or_else(|| "smoke".to_string());
            Profile::from_name(&name).ok_or_else(|| format!("unknown profile: {name}"))?
        }
    };

    // The marker means "measure here": it is valid only on the child entry
    // `run_group_isolated` spawns, which is one isolated group without --runs.
    if harness_child
        && (only_group.is_none() || runs.is_some() || opts.mode != MeasurementMode::IsolatedChild)
    {
        return Err(format!(
            "{HARNESS_CHILD_FLAG} is internal: it marks the isolated child the harness \
             spawns, and needs --only-group with isolated measurement and no --runs"
        )
        .into());
    }

    if let Some(runs) = runs {
        if only_group.as_deref() != Some(KEYED_DURABLE_GROUP) {
            return Err(format!("--runs needs --only-group {KEYED_DURABLE_GROUP}").into());
        }
        let mut results = Vec::with_capacity(runs);
        for _ in 0..runs {
            // Isolated samples must come from a fresh process per repetition,
            // not from this one (GH-506).
            results.push(match opts.mode {
                MeasurementMode::InProcess => {
                    workloads::run_group_with(profile.clone(), KEYED_DURABLE_GROUP, &opts).await?
                }
                MeasurementMode::IsolatedChild => {
                    workloads::run_group_isolated(&profile, KEYED_DURABLE_GROUP, &opts)?
                }
            });
        }
        let verdict = gate::evaluate(&results)?;
        let report = serde_json::json!({
            "schemaVersion": 1,
            "generatedAtEpochMs": SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
            "profile": profile,
            "system": {
                "os": std::env::consts::OS,
                "architecture": std::env::consts::ARCH,
                "logicalCpus": std::thread::available_parallelism()
                    .map_or(1, std::num::NonZeroUsize::get),
                "releaseBuild": !cfg!(debug_assertions),
            },
            "runs": results,
            "gate": verdict,
        });
        print_json(&report, pretty)?;
        eprintln!(
            "keyed-durable gate: {:?}: {}",
            verdict.outcome, verdict.reason
        );
        if !verdict.outcome.exit_ok() {
            std::io::stdout().flush()?;
            std::process::exit(GATE_FAILED_EXIT);
        }
        return Ok(());
    }

    if let Some(group) = only_group {
        // An isolated sample must come from a fresh process, not from one
        // started by hand: spawn the child unless this is that child (GH-608).
        let report = match opts.mode {
            MeasurementMode::IsolatedChild if !harness_child => {
                workloads::run_group_isolated(&profile, &group, &opts)?
            }
            MeasurementMode::InProcess | MeasurementMode::IsolatedChild => {
                workloads::run_group_with(profile, &group, &opts).await?
            }
        };
        return print_json(&report, pretty);
    }

    let report = workloads::run_with_options(profile, &opts).await?;
    print_json(&report, pretty)
}

fn print_json<T: serde::Serialize>(
    value: &T,
    pretty: bool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    if pretty {
        println!("{}", serde_json::to_string_pretty(value)?);
    } else {
        println!("{}", serde_json::to_string(value)?);
    }
    Ok(())
}
