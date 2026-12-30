//! Collect a new system sample only for an active demand generation.
use sophia_service_client::{
    Demand,
    protocol::{State, SystemFacts, Usage},
};

pub mod provider;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod host;

fn usage(total_bytes: u64, available: u64) -> Option<Usage> {
    Some(Usage {
        total_bytes,
        used_bytes: total_bytes.checked_sub(available)?,
    })
}

#[derive(Default)]
pub struct Sampler {
    generation: Option<u64>,
    previous: Option<host::Ticks>,
}

impl Sampler {
    /// Inactive demand discards the old baseline even if the next reading
    /// is only moments away. A skipped generation also starts from scratch.
    pub fn demand(&mut self, demand: Option<Demand>) {
        let active = demand.filter(|d| d.active).map(|d| d.generation);
        if self.generation != active {
            self.previous = None;
            self.generation = active;
        }
    }

    /// Return no candidate if only CPU ticks were available and a second
    /// reading is needed. Transient read failures can recover next interval.
    pub fn sample(&mut self) -> Option<(u64, State)> {
        let generation = self.generation?;
        let (mut facts, ticks) = host::read();
        let previous = self.previous.take();
        self.previous = ticks;
        if let (Some(old), Some(new)) = (previous, self.previous) {
            facts.cpu_busy_permille = new.delta(old).and_then(|(busy, idle)| {
                let total = busy.checked_add(idle)?;
                let numerator = u128::from(busy) * 1000 + u128::from(total / 2);
                Some(numerator.checked_div(u128::from(total))? as u16)
            });
        }
        let state = if facts != SystemFacts::default() {
            State::Available(facts)
        } else if ticks.is_some() && previous.is_none() {
            return None;
        } else {
            State::Waiting
        };
        Some((generation, state))
    }
}

impl provider::Provider for Sampler {
    const SERVICE: sophia_service_client::protocol::Service =
        sophia_service_client::protocol::Service::System;

    fn demand(&mut self, demand: Option<Demand>) {
        self.demand(demand);
    }

    fn sample(
        &mut self,
        session: &mut sophia_service_client::Session,
        now: u64,
    ) -> Result<(), sophia_service_client::Error> {
        if let Some((generation, state)) = self.sample() {
            session.publish(generation, state, now)?;
        }
        Ok(())
    }
}
