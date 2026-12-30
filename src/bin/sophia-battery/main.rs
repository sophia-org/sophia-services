//! The battery binary has no system sampler and requests only battery demand.
use sophia_service_client::{
    Demand, Error, Outcome, Session,
    protocol::{BatteryFacts, BatteryFlow as Flow, Service, State},
};
use sophia_system::provider::{self, Provider};

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod host;

type Reading = State<BatteryFacts>;

#[derive(Default)]
struct Battery {
    generation: Option<u64>,
    last: Option<(Reading, u64)>,
}

impl Battery {
    fn due(&self, state: Reading, now: u64) -> bool {
        // Leave room for SDK and scheduling delays before the ten-second limit.
        self.last
            .is_none_or(|(previous, sent)| previous != state || now.saturating_sub(sent) >= 8_000)
    }
}

impl Provider for Battery {
    const SERVICE: Service = Service::Battery;

    fn demand(&mut self, demand: Option<Demand>) {
        let active = demand.filter(|d| d.active).map(|d| d.generation);
        if self.generation != active {
            self.last = None;
            self.generation = active;
        }
    }

    fn sample(&mut self, session: &mut Session, now: u64) -> Result<(), Error> {
        let Some(generation) = self.generation else {
            return Ok(());
        };
        let state = host::read().unwrap_or(State::Waiting);
        if self.due(state, now) || session.outcome() != Some(Outcome::Accepted) {
            session.publish_battery(generation, state, now)?;
            self.last = Some((state, now));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Pack {
    // A pair of comparable amounts, in the same energy units across packs.
    energy: Option<(u128, u128)>,
    // A percentage or charge ratio is useful for one pack only.
    fraction: Option<u16>,
    flow: Option<Flow>,
    seconds: Option<u32>,
}

fn fraction((left, full): (u128, u128)) -> Option<u16> {
    let value = left
        .checked_mul(1000)?
        .checked_add(full / 2)?
        .checked_div(full)?;
    Some(value.min(1000) as u16)
}

fn combine(packs: &[Pack], external_power: Option<bool>) -> Reading {
    let Some(first) = packs.first() else {
        return State::Unsupported;
    };
    let total = packs.iter().try_fold((0u128, 0u128), |(now, full), pack| {
        let (n, f) = pack.energy?;
        (f != 0).then_some((now.checked_add(n)?, full.checked_add(f)?))
    });
    let charge_permille = total
        .and_then(fraction)
        .or(first.fraction.filter(|_| packs.len() == 1));
    // One laptop may charge one pack while another rests. Report no
    // direction for mixed charging and discharging without a net reading.
    let all_known = packs.iter().all(|pack| pack.flow.is_some());
    let has = |flow| packs.iter().any(|pack| pack.flow == Some(flow));
    let flow = if !all_known {
        None
    } else {
        match (has(Flow::Charging), has(Flow::Discharging)) {
            (true, true) => None,
            (false, true) => Some(Flow::Discharging),
            (true, false) => Some(Flow::Charging),
            (false, false) if has(Flow::Holding) => Some(Flow::Holding),
            _ => Some(Flow::Full),
        }
    };
    let time_left_seconds =
        if packs.len() == 1 && matches!(flow, Some(Flow::Charging | Flow::Discharging)) {
            first.seconds.filter(|s| *s > 0)
        } else {
            None
        };
    let facts = BatteryFacts {
        charge_permille,
        flow,
        external_power,
        time_left_seconds,
    };
    if facts == BatteryFacts::default() {
        State::Waiting
    } else {
        State::Available(facts)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    provider::run(Battery::default())
}

#[cfg(test)]
mod tests;
