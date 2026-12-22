//! Giving memory back when it runs short.
//!
//! The browser watches the pressure (`lean_mem::PressureController`) and calls
//! [`relieve`] on the thread of each page, and once with the network client.

use lean_mem::MemoryPressure;
use lean_net::Client;

use crate::session::PageSession;

/// What was asked to give memory back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reliever {
    /// Idle connections, the DNS cache and, if memory is critical, responses
    /// that are kept in memory.
    Network,
    /// Rasterised glyphs and font files.
    Fonts,
    /// Decoded pictures.
    Images,
    /// Shaped text and what is kept for updating styles and layout. If memory
    /// is critical or the page hidden, the style sheets too.
    Layout,
    /// The heap of the scripts.
    Scripts,
    /// Free pages of the allocator.
    Allocator,
}

/// What [`relieve`] has done.
#[derive(Clone, Debug, Default)]
pub struct Relief {
    /// Every step with the bytes that it freed by its own account. Font files
    /// are mapped, so they count here but not in the footprint. Connections
    /// are counted, not measured, and the allocator does not say. Parsed style
    /// sheets are not measured either.
    pub steps: Vec<(Reliever, usize)>,
    /// Connections that were closed.
    pub connections: usize,
    /// Footprint of the process before, if the system tells.
    pub before: Option<u64>,
    /// The same afterwards.
    pub after: Option<u64>,
}

/// Has everything that is given trim its caches, then returns free pages to
/// the system. All of it is made again when it is needed, and pages notice
/// nothing. Does nothing without pressure.
///
/// Whether a hidden page should be frozen as well is up to the caller, see
/// [`Command::Freeze`](crate::session::Command::Freeze).
pub fn relieve(pressure: MemoryPressure, client: Option<&Client>, session: Option<&mut PageSession>) -> Relief {
    relieve_with(pressure, client, session, |_| ())
}

/// [`relieve`] that calls `after` behind every step.
pub fn relieve_with(
    pressure: MemoryPressure,
    client: Option<&Client>,
    session: Option<&mut PageSession>,
    mut after: impl FnMut(Reliever),
) -> Relief {
    let mut relief = Relief::default();
    if pressure == MemoryPressure::None {
        return relief;
    }
    relief.before = lean_sys::memory().footprint_bytes;
    let mut done = |step, freed| {
        // Behind every step: what the next one needs is taken from the system
        // again, instead of from pages that nobody else could use.
        lean_sys::release_free_memory();
        relief.steps.push((step, freed));
        after(step);
    };
    if let Some(client) = client {
        relief.connections = client.trim_idle(pressure);
        let held = client.memory_usage();
        if pressure == MemoryPressure::Critical {
            // Only what is kept in memory; the files of a profile stay.
            client.clear_cache();
        }
        done(Reliever::Network, held - client.memory_usage().min(held));
    }
    if let Some(session) = session {
        for step in [Reliever::Fonts, Reliever::Images, Reliever::Layout, Reliever::Scripts] {
            let freed = session.trim(pressure, step);
            done(step, freed);
        }
    }
    done(Reliever::Allocator, 0);
    relief.after = lean_sys::memory().footprint_bytes;
    relief
}
