//! Which daemon answered (KINTEG-016).
//!
//! Every daemon response carries an `X-Kindling-Instance` header naming the
//! serve call (one daemon lifetime) that produced it. The client records it
//! when the response head arrives, in one tracker shared by every clone of a
//! [`Client`](crate::Client). The tracker keeps the last instance seen and a
//! generation counter that rises whenever the instance differs from the
//! previous one, and whenever the header is missing or malformed: an unknown
//! identity never equals another. A transport failure with no response records
//! nothing.
//!
//! The generation is the only order the tracker defines. Instance ids are
//! opaque and carry no ordering.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use hyper::HeaderMap;
use kindling_types::DAEMON_INSTANCE_HEADER;

/// Longest instance id the client accepts. The daemon sends 32 characters.
const MAX_INSTANCE_LEN: usize = 64;

/// The id of one daemon lifetime, from a response's `X-Kindling-Instance`
/// header. Opaque: compare two for equality, never for order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DaemonInstance(Arc<str>);

impl DaemonInstance {
    /// The id as the daemon sent it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DaemonInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the client knew about the answering daemon at one response.
///
/// `generation` starts at 0 before any response and rises by one each time a
/// response names a different instance than the one before it, or names none.
/// Two observations with the same generation came from the same known
/// instance. `instance` is `None` before any response and when the latest
/// response had no valid header.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DaemonObservation {
    /// The instance that answered, if its response named one.
    pub instance: Option<DaemonInstance>,
    /// The tracker's generation once this response was recorded.
    pub generation: u64,
}

/// The shared record behind [`Client::daemon_observation`](crate::Client::daemon_observation).
#[derive(Debug, Default)]
pub(crate) struct DaemonTracker {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    instance: Option<DaemonInstance>,
    generation: u64,
}

impl State {
    fn observation(&self) -> DaemonObservation {
        DaemonObservation {
            instance: self.instance.clone(),
            generation: self.generation,
        }
    }
}

impl DaemonTracker {
    /// The latest observation, without recording anything.
    pub(crate) fn current(&self) -> DaemonObservation {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .observation()
    }

    /// Record one response's headers and return the resulting observation.
    pub(crate) fn record(&self, headers: &HeaderMap) -> DaemonObservation {
        let seen = parse_instance(headers);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let same = matches!((&state.instance, &seen), (Some(old), Some(new)) if old == new);
        if !same {
            state.generation = state.generation.wrapping_add(1);
        }
        state.instance = seen;
        state.observation()
    }
}

/// Exactly one header value of 1 to 64 RFC 9110 token characters; anything
/// else is an unknown identity.
fn parse_instance(headers: &HeaderMap) -> Option<DaemonInstance> {
    let mut values = headers.get_all(DAEMON_INSTANCE_HEADER).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_INSTANCE_LEN || !bytes.iter().copied().all(is_tchar) {
        return None;
    }
    // Every token character is ASCII.
    let text = std::str::from_utf8(bytes).ok()?;
    Some(DaemonInstance(Arc::from(text)))
}

fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}
