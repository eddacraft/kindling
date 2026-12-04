//! Recovery of abandoned `session` capsules.
//!
//! A Claude Code session that ends without a `SessionEnd` hook (a crash, a
//! killed process, a hook that ran out of time) leaves its session capsule
//! open. The daemon runs [`KindlingService::recover_abandoned_capsules_at`]
//! (or its two halves) to close capsules that have been idle for longer than a
//! threshold. Idle time is the only criterion: a capsule is never closed
//! because another session started, so concurrent live sessions are safe.
//!
//! Only capsules opened by the Claude Code hooks are eligible (intent
//! [`kindling_types::CLAUDE_CODE_SESSION_INTENT`]). Editor, SDK and CLI
//! capsules are held by a client that may come back to them, so recovery never
//! closes them, however long they are idle.

use kindling_store::StoreError;
use kindling_types::{Id, ObservationInput, ObservationKind, Timestamp};
use serde_json::{Map, Value};

use crate::error::ServiceResult;
use crate::service::KindlingService;
use crate::validation;

/// Provenance `sourceEvent` of the note appended to a capsule closed by
/// recovery. Session-start recent activity skips observations carrying it.
pub const RECOVERY_CLOSE_SOURCE_EVENT: &str = "recovery-close";

const MS_PER_HOUR: i64 = 3_600_000;

impl KindlingService {
    /// Close every open hook `session` capsule idle for longer than `idle_ms` as of
    /// `now`, oldest first, at most `limit` per call. Returns the closed ids.
    ///
    /// A capsule's idle time runs from its last activity: the newest of its
    /// `opened_at`, the newest observation in its session, and the newest
    /// observation attached to it. Each capsule is closed in its own
    /// transaction by [`Self::recover_abandoned_capsule_at`]; a call that
    /// finds nothing to do writes nothing.
    pub fn recover_abandoned_capsules_at(
        &self,
        now: Timestamp,
        idle_ms: i64,
        limit: u32,
    ) -> ServiceResult<Vec<Id>> {
        let mut closed = Vec::new();
        for id in self.abandoned_session_capsules_at(now, idle_ms, limit)? {
            if self.recover_abandoned_capsule_at(&id, now, idle_ms)? {
                closed.push(id);
            }
        }
        Ok(closed)
    }

    /// Ids of open hook `session` capsules idle for longer than `idle_ms` as of `now`,
    /// oldest activity first, at most `limit`. Read-only.
    pub fn abandoned_session_capsules_at(
        &self,
        now: Timestamp,
        idle_ms: i64,
        limit: u32,
    ) -> ServiceResult<Vec<Id>> {
        let cutoff = idle_cutoff(now, idle_ms);
        Ok(self
            .store
            .abandoned_session_capsules(cutoff, limit)?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    }

    /// Close one capsule if it is still an open hook `session` capsule idle for
    /// longer than `idle_ms` as of `now`. Returns whether it was closed.
    ///
    /// In one transaction: re-check the capsule (another writer may have
    /// added activity since it was listed), append a `message` observation
    /// scoped like the capsule with provenance
    /// `{"sourceEvent":"recovery-close","evidence":"inferred",...}`, attach it
    /// to the capsule, and close the capsule at `now` without a summary.
    pub fn recover_abandoned_capsule_at(
        &self,
        capsule_id: &str,
        now: Timestamp,
        idle_ms: i64,
    ) -> ServiceResult<bool> {
        let cutoff = idle_cutoff(now, idle_ms);
        let outcome = self.store.transaction(|store| {
            let Some(last_activity) = store.open_session_capsule_last_activity(capsule_id)? else {
                return Ok(false);
            };
            if last_activity >= cutoff {
                return Ok(false);
            }
            let Some(capsule) = store.get_capsule(capsule_id)? else {
                return Ok(false);
            };

            let mut provenance = Map::new();
            provenance.insert(
                "sourceEvent".to_string(),
                Value::from(RECOVERY_CLOSE_SOURCE_EVENT),
            );
            provenance.insert("evidence".to_string(), Value::from("inferred"));
            provenance.insert("lastActivityAt".to_string(), Value::from(last_activity));
            provenance.insert("idleThresholdHours".to_string(), hours_value(idle_ms));
            let content = format!(
                "Session capsule closed by kindling recovery: no activity since {} (threshold {} h).",
                format_rfc3339_utc(last_activity),
                hours_value(idle_ms),
            );
            let note = validation::normalize_observation(
                ObservationInput {
                    id: None,
                    kind: ObservationKind::Message,
                    content,
                    provenance: Some(provenance),
                    ts: Some(now),
                    scope_ids: capsule.scope_ids.clone(),
                    redacted: None,
                },
                now,
            );

            store.insert_observation(&note)?;
            store.attach_observation_to_capsule(capsule_id, &note.id)?;
            store.close_capsule(capsule_id, Some(now), None)?;
            Ok(true)
        });
        match outcome {
            Ok(closed) => Ok(closed),
            // Closed by another writer after the re-check: the note is rolled
            // back with the transaction and the pass carries on.
            Err(StoreError::CapsuleNotOpen(_)) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }
}

/// Activity strictly before this time is idle for longer than `idle_ms`.
fn idle_cutoff(now: Timestamp, idle_ms: i64) -> Timestamp {
    now.saturating_sub(idle_ms.max(0))
}

/// The threshold in hours: an integer when it is a whole number of hours.
fn hours_value(idle_ms: i64) -> Value {
    if idle_ms % MS_PER_HOUR == 0 {
        Value::from(idle_ms / MS_PER_HOUR)
    } else {
        Value::from(idle_ms as f64 / MS_PER_HOUR as f64)
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` for an epoch-millisecond timestamp.
fn format_rfc3339_utc(ts: Timestamp) -> String {
    let secs = ts.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian `(year, month, day)`
/// (Howard Hinnant's `civil_from_days`).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(format_rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_rfc3339_utc(1_709_210_096_789),
            "2024-02-29T12:34:56Z"
        );
    }

    #[test]
    fn threshold_hours_are_integers_when_whole() {
        assert_eq!(hours_value(24 * MS_PER_HOUR), Value::from(24));
        assert_eq!(hours_value(MS_PER_HOUR / 2), Value::from(0.5));
    }

    #[test]
    fn cutoff_requires_idle_longer_than_the_threshold() {
        // Activity more than `idle_ms` ago is idle; exactly `idle_ms` is not.
        let cutoff = idle_cutoff(10_000, 1_000);
        assert!(8_999 < cutoff);
        assert!(9_000 >= cutoff);
    }
}
