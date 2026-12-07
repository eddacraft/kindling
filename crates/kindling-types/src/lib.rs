//! Canonical kindling domain types.
//!
//! This crate is the source of truth for the wire-format shapes shared between
//! the Rust implementation and TypeScript consumers. Each public type
//! round-trips through the JSON encoding produced by the existing TypeScript
//! definitions in `packages/kindling-core/src/types/`.
//!
//! Enable the `ts-rs` feature to derive the TypeScript projection — running
//! `cargo test -p kindling-types --features ts-rs` writes the corresponding
//! `.ts` files into `crates/kindling-types/bindings/`.

pub mod capability;
pub mod capsule;
pub mod common;
pub mod generic_event;
pub mod list;
pub mod observation;
pub mod pin;
pub mod redaction;
pub mod retrieval;
pub mod summary;

pub use capability::{
    build_capability, kind_registry, supported_kind_names, Capability, CapabilityFeature,
    KindRegistryEntry, DAEMON_INSTANCE_HEADER, OBSERVATION_REQUIRED_FIELDS,
};
pub use capsule::{Capsule, CapsuleInput, CapsuleStatus, CapsuleType, CLAUDE_CODE_SESSION_INTENT};
pub use common::{Id, ScopeIds, Timestamp, ValidationError};
pub use generic_event::{
    validate_event_key, validate_generic_event_envelope, validate_generic_event_scope_ids,
    validate_schema_name, validate_scope_value, CommitFailure, ConflictKind, GenericEvent,
    GenericEventForget, GenericEventLimits, GenericEventLookup, GenericEventReceipt,
    GenericEventScope, RejectReason, GENERIC_EVENT_ENVELOPE_VERSION, GENERIC_EVENT_FEATURE_NAME,
    GENERIC_EVENT_FEATURE_VERSION, GENERIC_EVENT_MAX_KEY_BYTES, GENERIC_EVENT_MAX_PAYLOAD_BYTES,
    GENERIC_EVENT_MAX_SCHEMA_NAME_BYTES, GENERIC_EVENT_MAX_SCOPE_VALUE_BYTES,
};
pub use list::{ListObservationsRequest, ListObservationsResult};
pub use observation::{Observation, ObservationInput, ObservationKind};
pub use pin::{is_pin_active, Pin, PinInput, PinTargetType};
pub use redaction::RedactionEvidence;
pub use retrieval::{
    CandidateResult, PinResult, ProviderSearchOptions, ProviderSearchResult, QueryMode,
    RetrieveOptions, RetrieveProvenance, RetrieveResult, RetrievedEntity,
};
pub use summary::{is_valid_confidence, Summary, SummaryInput};
