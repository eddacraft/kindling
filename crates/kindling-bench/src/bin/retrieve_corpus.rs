//! Time `KindlingService::retrieve_at` against an existing database.
//!
//! ```text
//! retrieve_corpus <db> <now_ms> <scope|-> <max_candidates> <reps> <query>...
//! ```
//!
//! `scope` is `session=<id>`, `repo=<id>`, a bare repo id, or `-` for none.
//! `EXCLUDE_SESSIONS=a,b` (optional) sets `excludeSessionIds`.
//!
//! Prints one JSON line per query with p50, min and max in milliseconds, the
//! candidate count and the ordered candidate ids, so two builds can be
//! compared for both speed and identical results. p50 uses the shared
//! nearest-rank semantics (`LatencySummary`). The first rep of each query is
//! a warm-up and is not timed. The open is timed separately on stderr,
//! because a writable open runs any pending schema migration.
//!
//! The database is opened writable: point it at a copy you are happy to
//! migrate.
use std::error::Error;
use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

use kindling_bench::cli::utf8_arg;
use kindling_bench::statistics::LatencySummary;
use kindling_service::KindlingService;
use kindling_types::{RetrieveOptions, RetrievedEntity, ScopeIds};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.len() < 7 {
        return Err(
            "usage: retrieve_corpus <db> <now_ms> <session=ID|repo=ID|-> <max_candidates> <reps> <query>..."
                .into(),
        );
    }
    // The database path stays an OS string: the store decides whether it can
    // open it. Every other argument is text.
    let db = Path::new(&args[1]);
    let text = |i: usize| utf8_arg(&args[i]);
    let now: i64 = text(2)?.parse()?;
    let scope = match text(3)? {
        "-" => ScopeIds::default(),
        s => match s.split_once('=') {
            Some(("session", id)) => ScopeIds {
                session_id: Some(id.to_string()),
                ..ScopeIds::default()
            },
            Some(("repo", id)) => ScopeIds {
                repo_id: Some(id.to_string()),
                ..ScopeIds::default()
            },
            _ => ScopeIds {
                repo_id: Some(s.to_string()),
                ..ScopeIds::default()
            },
        },
    };
    let exclude_session_ids: Vec<String> = std::env::var("EXCLUDE_SESSIONS")
        .unwrap_or_default()
        .split(',')
        .filter(|id| !id.is_empty())
        .map(String::from)
        .collect();
    let max: u32 = text(4)?.parse()?;
    let reps: usize = text(5)?.parse()?;
    if reps == 0 {
        return Err("reps must be at least 1".into());
    }
    let queries = args[6..]
        .iter()
        .map(|query| utf8_arg(query))
        .collect::<Result<Vec<_>, _>>()?;

    let started = Instant::now();
    let service = KindlingService::open(db)?;
    eprintln!("open_ms={:.1}", started.elapsed().as_secs_f64() * 1e3);

    for query in queries {
        let options = RetrieveOptions {
            query: query.to_string(),
            scope_ids: scope.clone(),
            token_budget: None,
            max_candidates: Some(max),
            include_redacted: Some(false),
            query_mode: None,
            exclude_session_ids: exclude_session_ids.clone(),
        };
        let mut ids = Vec::new();
        let mut times = Vec::with_capacity(reps);
        for rep in 0..=reps {
            let opts = options.clone();
            let started = Instant::now();
            let result = service.retrieve_at(opts, now)?;
            if rep == 0 {
                ids = result
                    .candidates
                    .iter()
                    .map(|c| match &c.entity {
                        RetrievedEntity::Observation(o) => o.id.clone(),
                        RetrievedEntity::Summary(s) => s.id.clone(),
                    })
                    .collect();
            } else {
                times.push(started.elapsed());
            }
        }
        times.sort();
        println!(
            "{}",
            serde_json::json!({
                "query": query,
                "p50_ms": p50_ms(&times),
                "min_ms": times[0].as_secs_f64() * 1e3,
                "max_ms": times[times.len() - 1].as_secs_f64() * 1e3,
                "candidates": ids.len(),
                "ids": ids,
            })
        );
    }
    Ok(())
}

fn p50_ms(samples: &[Duration]) -> f64 {
    LatencySummary::from_samples(samples, Duration::ZERO).p50_us / 1e3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p50_uses_nearest_rank_for_even_sample_counts() {
        let samples = [
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(3),
            Duration::from_millis(4),
        ];

        let p50 = p50_ms(&samples);

        assert!((p50 - 2.0).abs() < 1e-9, "p50 was {p50}");
    }
}
