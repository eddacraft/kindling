//! In-process kindling orchestration.
//!
//! [`KindlingService`] exposes capsule lifecycle, observation append,
//! retrieval, and pin management over the already-ported store, provider, and
//! filter crates. Consumed in-process by the daemon (`kindling-server`), by the
//! CLI, and directly by Rust integrators (e.g. anvil headless flows).
//!
//! Ports `KindlingService` from
//! `packages/kindling-core/src/service/kindling-service.ts`. Two deliberate
//! deviations from the TS service:
//!
//! 1. **Result-typed errors.** Every method returns [`ServiceResult`] instead
//!    of throwing; validation failures and lifecycle violations are structured
//!    [`ServiceError`] variants.
//! 2. **Service-boundary secret masking.** [`KindlingService::append_observation`]
//!    runs observation content through `kindling_filter::mask_secrets` before
//!    storing, so non-Rust consumers cannot bypass secret filtering. (Masking
//!    only — content truncation stays a hook-layer concern.)
//!
//! Export/import/bundle methods (deferred from PORT-006) are implemented here
//! by PORT-012; see [`export`]. They are byte-compatible with the TS bundle
//! format so exports round-trip across the two implementations.

mod context;
mod digest;
mod error;
mod export;
pub mod filter;
#[doc(hidden)]
pub mod generic_event;
mod keyed;
mod recovery;
mod service;
mod validation;

pub use context::{PreCompactContext, ResolvedPin, SessionStartContext};
pub use error::{ServiceError, ServiceResult};
pub use export::{
    ExportBundle, ExportBundleOptions, ExportDataset, ExportStats, ExportedGenericEvent,
    GenericPayload, ImportOptions, ImportResult, BUNDLE_VERSION, BUNDLE_VERSION_GENERIC,
};
// Keyed generic-event internals for the daemon routes (KINTEG-015c); not a
// semver-covered embedded API.
#[doc(hidden)]
pub use keyed::{
    validate_key_request, validate_keyed_append, FreeSpaceProbe, GenericEventPreparer,
    GenericEventServiceSettings, KeyedAppend, KeyedError, LookupFailure, PreparedGenericEvent,
    StatvfsProbe, DEFAULT_KEYED_BUSY_TIMEOUT, DEFAULT_LOW_DISK_FLOOR_BYTES,
};
// Crash-suite failpoints (KINTEG-015d), test builds only.
#[cfg(feature = "test-failpoints")]
#[doc(hidden)]
pub use keyed::FAILPOINT_EXIT_CODE;
/// Retrieval errors carried by [`ServiceError::Provider`].
pub use kindling_provider::ProviderError;
// Statistics types are defined by the store; re-exported so service consumers
// (CLI `stats`, the planned TUI) need not depend on `kindling-store` directly.
pub use kindling_store::{CapsuleStats, MemoryStats, ObservationStats, PinStats};
pub use recovery::RECOVERY_CLOSE_SOURCE_EVENT;
pub use service::{
    AppendObservationOptions, AppendOutcome, CloseCapsuleOptions, CreatePinOptions,
    KindlingService, OpenCapsuleOptions,
};
