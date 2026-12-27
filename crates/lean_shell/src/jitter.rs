//! Puts the packets of a voice in order and at the pace of a clock, whenever they come: a little is
//! held back, more of it if some have come too late, and less again after a while. Times are in samples,
//! 48000 a second. Pure logic: the clock is that of whoever asks.

use std::collections::BTreeMap;

/// Samples of 20 ms: what is asked for at once.
pub(crate) const STEP: u64 = 960;
/// Steps that are held back: at least, and at most.
const LEAST: u64 = 2;
const MOST: u64 = 15;
/// More than what is held back by so many steps is too late to be waited for.
const SLACK: u64 = 4;
/// After so many steps without anything it is silent.
const GONE: u32 = 6;
/// Without a late packet for so many steps, less is held back: 10 s.
const CALM: u32 = 500;
/// Most packets that wait.
const PACKETS: usize = 200;

/// What is to be heard next.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// This packet, of so many samples.
    Packet(Vec<u8>, u64),
    /// One step is missing.
    Lost,
    /// Nobody speaks, or not enough is there to begin.
    Nothing,
}

pub(crate) struct Jitter {
    packets: BTreeMap<u64, (Vec<u8>, u64)>,
    /// The time of what comes next, once it has begun.
    next: Option<u64>,
    /// Steps that are held back.
    held: u64,
    /// Steps since the first packet has come, before it begins.
    waited: u64,
    lost: u32,
    calm: u32,
    /// Steps to wait longer.
    owed: u32,
}

impl Default for Jitter {
    fn default() -> Jitter {
        Jitter { packets: BTreeMap::new(), next: None, held: LEAST, waited: 0, lost: 0, calm: 0, owed: 0 }
    }
}

impl Jitter {
    /// A packet has come, of so many samples.
    pub fn put(&mut self, time: u64, bytes: Vec<u8>, samples: u64) {
        if self.next.is_some_and(|next| time < next) {
            // Too late.
            if self.held < MOST && self.owed == 0 {
                self.held += 1;
                self.owed = 1;
            }
            self.calm = 0;
            // The other side has begun anew.
            if self.next.is_some_and(|next| next - time > 100 * STEP) {
                self.packets.clear();
                self.next = None;
            } else {
                return;
            }
        }
        if self.packets.len() >= PACKETS {
            self.packets.pop_first();
        }
        self.packets.insert(time, (bytes, samples.clamp(1, 6 * STEP)));
    }

    /// Nothing is there, and nothing is missed.
    pub fn is_idle(&self) -> bool {
        self.next.is_none() && self.packets.is_empty()
    }

    fn span(&self) -> u64 {
        let ends = self.packets.first_key_value().zip(self.packets.last_key_value());
        ends.map_or(0, |(first, last)| last.0.saturating_sub(*first.0).saturating_add(last.1 .1))
    }

    /// What comes next. Asked for whenever a step is needed.
    pub fn next(&mut self) -> Next {
        let Some(&first) = self.packets.keys().next() else {
            if self.next.is_none() {
                return Next::Nothing;
            }
            return self.miss();
        };
        let next = match self.next {
            Some(next) => next,
            None => {
                self.waited += 1;
                if self.span() < self.held * STEP && self.waited <= self.held {
                    return Next::Nothing;
                }
                first
            }
        };
        self.waited = 0;
        self.calm += 1;
        if self.calm >= CALM {
            self.calm = 0;
            self.held = (self.held - 1).max(LEAST);
        }
        if std::mem::take(&mut self.owed) > 0 {
            self.next = Some(next);
            return Next::Lost;
        }
        if first > next {
            // A gap in one's speech is no loss.
            if first - next > u64::from(GONE) * STEP {
                self.next = Some(first);
            } else {
                return self.miss();
            }
        }
        if self.span() > (self.held + SLACK) * STEP {
            // One is left out, so that it does not stay late.
            self.packets.pop_first();
        }
        self.lost = 0;
        match self.packets.pop_first() {
            Some((time, (bytes, samples))) => {
                self.next = Some(time.saturating_add(samples));
                Next::Packet(bytes, samples)
            }
            None => Next::Nothing,
        }
    }

    fn miss(&mut self) -> Next {
        self.lost += 1;
        if self.lost > GONE {
            (self.next, self.lost) = (None, 0);
            return Next::Nothing;
        }
        // The next packet may begin in the middle of the step.
        let next = self.next.unwrap_or(0).saturating_add(STEP);
        self.next = Some(self.packets.keys().next().map_or(next, |first| next.min(*first)));
        Next::Lost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(j: &mut Jitter, n: u64) {
        j.put(1000 + n * STEP, vec![n as u8], STEP);
    }

    fn packet(n: u8) -> Next {
        Next::Packet(vec![n], STEP)
    }

    #[test]
    fn order_and_loss() {
        let mut j = Jitter::default();
        assert_eq!(j.next(), Next::Nothing);
        assert!(j.is_idle());
        put(&mut j, 1);
        assert_eq!(j.next(), Next::Nothing, "too little to begin with");
        put(&mut j, 0);
        assert_eq!(j.next(), packet(0));
        put(&mut j, 3);
        assert_eq!(j.next(), packet(1));
        assert_eq!(j.next(), Next::Lost);
        assert_eq!(j.next(), packet(3));
        // Too late for that one: a step more is held back.
        put(&mut j, 2);
        put(&mut j, 4);
        assert_eq!(j.next(), Next::Lost);
        assert_eq!(j.next(), packet(4));
        for _ in 0..GONE {
            assert_eq!(j.next(), Next::Lost);
        }
        assert_eq!(j.next(), Next::Nothing);
        assert!(j.is_idle());
        // One alone is heard as well.
        put(&mut j, 90);
        let all: Vec<Next> = (0..4).map(|_| j.next()).collect();
        assert!(all.contains(&packet(90)), "{all:?}");
    }

    #[test]
    fn it_does_not_stay_late() {
        let mut j = Jitter::default();
        (0..30).for_each(|n| put(&mut j, n));
        let mut steps = 0;
        while !j.is_idle() && steps < 100 {
            j.next();
            steps += 1;
        }
        assert!(steps < 30, "{steps}");
        // Nothing that comes breaks it.
        let mut n = 1u64;
        for _ in 0..5000 {
            n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            j.put(if n & 3 == 0 { n } else { u64::MAX - (n >> 60) }, vec![0], n >> 5);
            if n & 8 == 0 {
                j.next();
            }
            assert!(j.packets.len() <= PACKETS);
        }
    }
}
