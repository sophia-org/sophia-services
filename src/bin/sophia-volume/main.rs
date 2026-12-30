//! The volume binary reports the host's sound devices and performs the changes
//! that Session passes on. It keeps no audio and opens no stream.
use sophia_service_client::{
    Demand, Error, Outcome, Session,
    protocol::{
        ActionOutcome, Change, Device, Direction, Endpoint, Service, State, VOLUME_DEVICES,
        VOLUME_NAME_BYTES, VolumeFacts,
    },
};
use sophia_system::provider::{self, Provider};
use std::os::fd::BorrowedFd;

#[cfg(target_os = "freebsd")]
#[path = "freebsd.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod host;

/// A device as the host names it. `key` finds the same device again.
#[derive(Clone, Debug, Default)]
struct Found {
    key: String,
    name: String,
}

/// One direction, as the host has it now.
#[derive(Clone, Debug, Default)]
struct Side {
    devices: Vec<Found>,
    default: Option<String>,
    level_permille: Option<u16>,
    muted: Option<bool>,
    can_set_level: bool,
    can_set_mute: bool,
    can_set_default: bool,
}

#[derive(Clone, Debug, Default)]
struct Sound {
    linked: bool,
    output: Side,
    input: Side,
}

/// The identifiers given out on this connection. One is never given to another
/// device, even after its own has gone.
#[derive(Default)]
struct Identifiers(Vec<(Direction, String)>);

impl Identifiers {
    fn of(&mut self, direction: Direction, key: &str) -> u32 {
        let known = |(at, known): &(Direction, String)| *at == direction && known == key;
        let index = self.0.iter().position(known).unwrap_or_else(|| {
            self.0.push((direction, key.to_owned()));
            self.0.len() - 1
        });
        index as u32 + 1
    }

    fn key(&self, direction: Direction, id: u32) -> Option<&str> {
        let (at, key) = self.0.get(usize::try_from(id).ok()?.checked_sub(1)?)?;
        (*at == direction).then_some(key.as_str())
    }
}

fn shorten(name: &str, limit: usize) -> &str {
    &name[..name.floor_char_boundary(limit)]
}

/// A name the contract accepts, unlike any in `taken`.
fn label(name: &str, taken: &[Device]) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).collect();
    let clean = match clean.trim() {
        "" => "Sound device",
        clean => clean,
    };
    let free = |label: &str| taken.iter().all(|device| device.name != label);
    let first = shorten(clean, VOLUME_NAME_BYTES).trim_end().to_owned();
    if free(&first) {
        return first;
    }
    (2..)
        .map(|n| {
            let suffix = format!(" ({n})");
            let room = VOLUME_NAME_BYTES - suffix.len();
            format!("{}{suffix}", shorten(clean, room).trim_end())
        })
        .find(|label| free(label))
        .unwrap_or(first)
}

fn endpoint(side: &Side, direction: Direction, ids: &mut Identifiers) -> Endpoint {
    let is_default = |found: &Found| Some(&found.key) == side.default.as_ref();
    let default = side.devices.iter().find(|found| is_default(found));
    // The default always has a place, wherever the host lists it.
    let mut others = VOLUME_DEVICES - usize::from(default.is_some());
    let mut devices: Vec<Device> = Vec::new();
    for found in &side.devices {
        if !is_default(found) {
            if others == 0 {
                continue;
            }
            others -= 1;
        }
        devices.push(Device {
            id: ids.of(direction, &found.key),
            name: label(&found.name, &devices),
        });
    }
    let known = default.is_some();
    let level_permille = side
        .level_permille
        .filter(|_| known)
        .map(|level| level.min(1000));
    let muted = side.muted.filter(|_| known);
    Endpoint {
        default: default.map(|found| ids.of(direction, &found.key)),
        level_permille,
        muted,
        can_set_level: side.can_set_level && level_permille.is_some(),
        can_set_mute: side.can_set_mute && muted.is_some(),
        can_set_default: side.can_set_default && !devices.is_empty(),
        devices,
    }
}

/// With one default for both directions, a device has one identifier too.
fn facts(found: &Sound, ids: &mut Identifiers) -> State<VolumeFacts> {
    let input = if found.linked {
        Direction::Output
    } else {
        Direction::Input
    };
    let facts = VolumeFacts {
        linked: found.linked,
        output: endpoint(&found.output, Direction::Output, ids),
        input: endpoint(&found.input, input, ids),
    };
    if facts.output.devices.is_empty() && facts.input.devices.is_empty() {
        State::Waiting
    } else {
        State::Available(facts)
    }
}

struct Volume {
    host: host::Host,
    ids: Identifiers,
    linked: bool,
    generation: Option<u64>,
    last: Option<(State<VolumeFacts>, u64)>,
    /// Performed, but not yet answered. It is never performed again.
    performed: Option<(u64, ActionOutcome)>,
}

/// Leaves room for delays before the ten-second limit.
const REFRESH_MS: u64 = 8_000;

impl Provider for Volume {
    const SERVICE: Service = Service::Volume;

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
        let state = match self.host.read() {
            Ok(found) => {
                self.linked = found.linked;
                facts(&found, &mut self.ids)
            }
            Err(host::Absent::Waiting) => State::Waiting,
        };
        let due = self
            .last
            .as_ref()
            .is_none_or(|(last, sent)| *last != state || now.saturating_sub(*sent) >= REFRESH_MS);
        if due || session.outcome() != Some(Outcome::Accepted) {
            session.publish_volume(generation, &state, now)?;
            self.last = Some((state, now));
        }
        Ok(())
    }

    fn next_sample(&self, now: u64) -> u64 {
        let refresh = self.last.as_ref().map_or(now, |(_, sent)| *sent) + REFRESH_MS;
        self.host
            .compare_ms()
            .map_or(refresh, |every| refresh.min(now + every))
    }

    fn changes(&self) -> Option<BorrowedFd<'_>> {
        self.host.changes()
    }

    fn changed(&mut self) {
        self.host.changed();
    }

    fn act(&mut self, session: &mut Session, now: u64) -> Result<bool, Error> {
        let mut acted = false;
        if self.performed.is_none()
            && let Some(perform) = session.perform()
        {
            let action = perform.action;
            let direction = if self.linked {
                Direction::Output
            } else {
                action.direction
            };
            let outcome = match self.ids.key(direction, action.device) {
                Some(key) => self.host.apply(action.direction, key, action.change),
                None => ActionOutcome::Refused,
            };
            self.performed = Some((perform.id, outcome));
            acted = true;
        }
        if let Some((id, outcome)) = self.performed {
            match session.answer(id, outcome, now) {
                // A candidate is still on its way. Answer after it.
                Err(Error::Busy) => {}
                // Session stopped waiting, and has asked for something else.
                Ok(()) | Err(Error::Stale) => self.performed = None,
                Err(error) => return Err(error),
            }
        }
        Ok(acted)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    provider::run(Volume {
        host: host::Host::new()?,
        ids: Identifiers::default(),
        linked: false,
        generation: None,
        last: None,
        performed: None,
    })
}

#[cfg(test)]
mod tests;
