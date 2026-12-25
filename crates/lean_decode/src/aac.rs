//! AAC, packet by packet: for sound that does not come as a file, as in Media
//! Source Extensions. Its process is there as long as the [`Decoder`], as what
//! the next packets build on is only there.

use std::time::{Duration, Instant};

use lean_ipc::media::{News, Order};
use lean_sys::aac::{Config, MAX_CONFIG, MAX_PACKET};
use lean_sys::Decodes;

use crate::client::{Live, CROWDED};

const OPEN: Duration = Duration::from_secs(10);
/// Time for one packet.
const PATIENCE: Duration = Duration::from_secs(5);

// What is sent is what is read there.
const _: () = assert!(MAX_CONFIG == lean_ipc::media::MAX_CONFIG && MAX_PACKET == lean_ipc::media::MAX_PACKET);

/// Decodes the packets of one description in their order.
pub struct Decoder {
    /// `None` once it is lost. There is no second one.
    live: Option<Live>,
    /// Samples of a packet, for all channels.
    whole: usize,
}

impl Decoder {
    /// `None` if the system does not take it, or there is no process.
    pub fn open(config: &Config) -> Option<Decoder> {
        let mut live = Live::start(Decodes::Sound, CROWDED).ok()?;
        let end = Instant::now() + OPEN;
        live.ask();
        live.send(end, Order::Packets(config.raw().to_vec()))?;
        match live.next(end)? {
            News::Done => {}
            _ => return None,
        }
        let whole = config.frames().checked_mul(config.channels() as usize)?;
        Some(Decoder { live: Some(live), whole })
    }

    /// Number of the process that decodes it, unless it is lost.
    pub fn process(&self) -> Option<u32> {
        self.live.as_ref().map(Live::id)
    }

    /// Whether its process has crashed, or was killed for what it did.
    pub fn is_lost(&self) -> bool {
        self.live.is_none()
    }

    /// Adds the samples of the next packet to `out`: always as many as a packet
    /// has, so that times stay right. For damage, and once it is lost, that is
    /// silence. `false` then.
    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<i16>) -> bool {
        let fits = (1..=MAX_PACKET).contains(&packet.len());
        let mut made = None;
        if let Some(live) = self.live.as_mut().filter(|_| fits) {
            match one(live, packet, self.whole) {
                Some(bytes) => made = bytes,
                // Killed here.
                None => self.live = None,
            }
        }
        match &made {
            Some(bytes) => out.extend(bytes.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b))),
            None => out.resize(out.len().saturating_add(self.whole), 0),
        }
        made.is_some()
    }
}

/// `Some(None)` for a damaged packet.
fn one(live: &mut Live, packet: &[u8], whole: usize) -> Option<Option<Vec<u8>>> {
    let end = Instant::now() + PATIENCE;
    live.ask();
    live.send(end, Order::Packet(packet.to_vec()))?;
    match live.next(end)? {
        News::Samples(bytes) if bytes.len() == whole * 2 => Some(Some(bytes)),
        News::Nothing => Some(None),
        _ => None,
    }
}
