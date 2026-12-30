//! The PulseAudio socket, which PipeWire also serves. One connection asks and
//! changes. The other only hears that something changed, so that a notice never
//! arrives in place of a reply.
use super::{ActionOutcome, Change, Direction, Found, Side, Sound};
use pulseaudio::protocol::{
    self, AuthParams, AuthReply, ChannelVolume, Command, CommandReply, Prop, Props, ProtocolError,
    ServerInfo, SetClientNameReply, SetDeviceMuteParams, SetDeviceVolumeParams, SinkInfoList,
    SourceInfoList, SubscriptionMask, Volume,
};
use std::{
    ffi::{CStr, CString},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    path::PathBuf,
    time::Duration,
};

/// How often to try a sound server that is away.
const RETRY_MS: u64 = 1_000;
/// Three requests make a reading, and Session's connection must not wait long.
const REPLY: Duration = Duration::from_millis(500);
/// Far more than any list of devices.
const MAX_REPLY: usize = 4 << 20;
const HEADER: usize = 20;
const COOKIE: usize = 256;
/// The normal maximum, `Volume::NORM`.
const NORMAL: u64 = 0x10000;
/// What the server offers when it has no device at all.
const NO_DEVICE: &CStr = c"auto_null";

pub enum Absent {
    /// The server or its devices are away, and may come back.
    Waiting,
}

struct Connection {
    stream: UnixStream,
    version: u16,
    sequence: u32,
}

impl Connection {
    fn open(path: &PathBuf) -> Result<Self, ProtocolError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(REPLY))?;
        stream.set_write_timeout(Some(REPLY))?;
        let mut connection = Self {
            stream,
            version: protocol::MAX_VERSION,
            sequence: 0,
        };
        // The server knows the user from the socket, but wants a cookie of this size.
        let auth: AuthReply = connection.ask(&Command::Auth(AuthParams {
            version: protocol::MAX_VERSION,
            supports_shm: false,
            supports_memfd: false,
            cookie: vec![0; COOKIE],
        }))?;
        connection.version = auth.version.min(protocol::MAX_VERSION);
        let mut props = Props::new();
        props.set(Prop::ApplicationName, c"Sophia volume");
        connection.ask::<SetClientNameReply>(&Command::SetClientName(props))?;
        Ok(connection)
    }

    /// One whole reply, whatever part of it this program understands.
    fn exchange(&mut self, command: &Command) -> Result<Vec<u8>, ProtocolError> {
        self.sequence += 1;
        let mut request = Vec::new();
        protocol::write_command_message(&mut request, self.sequence, command, self.version)?;
        self.stream.write_all(&request)?;
        let mut reply = vec![0; HEADER];
        self.stream.read_exact(&mut reply)?;
        let length = u32::from_be_bytes([reply[0], reply[1], reply[2], reply[3]]) as usize;
        if length > MAX_REPLY {
            return Err(ProtocolError::Invalid("oversized reply".into()));
        }
        reply.resize(HEADER + length, 0);
        self.stream.read_exact(&mut reply[HEADER..])?;
        Ok(reply)
    }

    fn answered(&self, sequence: u32) -> Result<(), ProtocolError> {
        if sequence == self.sequence {
            Ok(())
        } else {
            Err(ProtocolError::Invalid("reply out of order".into()))
        }
    }

    fn ask<T: CommandReply>(&mut self, command: &Command) -> Result<T, ProtocolError> {
        let reply = self.exchange(command)?;
        let (sequence, value) = protocol::read_reply_message(&mut &reply[..], self.version)?;
        self.answered(sequence)?;
        Ok(value)
    }

    fn tell(&mut self, command: &Command) -> Result<(), ProtocolError> {
        let reply = self.exchange(command)?;
        let sequence = protocol::read_ack_message(&mut &reply[..])?;
        self.answered(sequence)
    }
}

struct Server {
    requests: Connection,
    notices: UnixStream,
}

impl Server {
    fn open(path: &PathBuf) -> Result<Self, ProtocolError> {
        let mut notices = Connection::open(path)?;
        notices.tell(&Command::Subscribe(
            SubscriptionMask::SINK | SubscriptionMask::SOURCE | SubscriptionMask::SERVER,
        ))?;
        notices.stream.set_nonblocking(true)?;
        Ok(Self {
            requests: Connection::open(path)?,
            notices: notices.stream,
        })
    }

    fn devices(&mut self, direction: Direction) -> Result<Vec<Known>, ProtocolError> {
        Ok(match direction {
            Direction::Output => {
                let sinks: SinkInfoList = self.requests.ask(&Command::GetSinkInfoList)?;
                sinks
                    .into_iter()
                    .filter(|sink| sink.name.as_c_str() != NO_DEVICE)
                    .map(|sink| Known {
                        index: sink.index,
                        name: sink.name,
                        description: sink.description,
                        volume: sink.cvolume,
                        muted: sink.muted,
                    })
                    .collect()
            }
            Direction::Input => {
                let sources: SourceInfoList = self.requests.ask(&Command::GetSourceInfoList)?;
                sources
                    .into_iter()
                    // A monitor records what an output plays.
                    .filter(|source| source.monitor_of_sink_index.is_none())
                    .map(|source| Known {
                        index: source.index,
                        name: source.name,
                        description: source.description,
                        volume: source.cvolume,
                        muted: source.muted,
                    })
                    .collect()
            }
        })
    }

    fn read(&mut self) -> Result<Sound, ProtocolError> {
        let info: ServerInfo = self.requests.ask(&Command::GetServerInfo)?;
        Ok(Sound {
            linked: false,
            output: side(self.devices(Direction::Output)?, info.default_sink_name),
            input: side(self.devices(Direction::Input)?, info.default_source_name),
        })
    }

    fn apply(
        &mut self,
        direction: Direction,
        key: &str,
        change: Change,
    ) -> Result<ActionOutcome, ProtocolError> {
        let devices = self.devices(direction)?;
        let Some(device) = devices.into_iter().find(|device| device.key() == key) else {
            return Ok(ActionOutcome::Refused);
        };
        let output = direction == Direction::Output;
        let command = match change {
            Change::Level(permille) => {
                let params = SetDeviceVolumeParams {
                    device_index: Some(device.index),
                    device_name: None,
                    volume: scaled(&device.volume, permille),
                };
                if output {
                    Command::SetSinkVolume(params)
                } else {
                    Command::SetSourceVolume(params)
                }
            }
            Change::Mute(mute) => {
                let params = SetDeviceMuteParams {
                    device_index: Some(device.index),
                    device_name: None,
                    mute,
                };
                if output {
                    Command::SetSinkMute(params)
                } else {
                    Command::SetSourceMute(params)
                }
            }
            Change::Default if output => Command::SetDefaultSink(device.name),
            Change::Default => Command::SetDefaultSource(device.name),
        };
        self.requests.tell(&command)?;
        Ok(ActionOutcome::Done)
    }
}

/// A sink or a source.
struct Known {
    index: u32,
    name: CString,
    description: Option<CString>,
    volume: ChannelVolume,
    muted: bool,
}

impl Known {
    fn key(&self) -> String {
        self.name.to_string_lossy().into_owned()
    }
}

fn loudest(volume: &ChannelVolume) -> u64 {
    let channels = volume.channels().iter();
    channels.map(|v| u64::from(v.as_u32())).max().unwrap_or(0)
}

fn permille(volume: &ChannelVolume) -> u16 {
    ((loudest(volume) * 1000 + NORMAL / 2) / NORMAL).min(1000) as u16
}

/// The loudest channel takes the new level, and the others keep their share.
fn scaled(volume: &ChannelVolume, permille: u16) -> ChannelVolume {
    let (level, loudest) = (NORMAL * u64::from(permille) / 1000, loudest(volume));
    let mut scaled = ChannelVolume::empty();
    for channel in volume.channels() {
        let share = (u64::from(channel.as_u32()) * level + loudest / 2)
            .checked_div(loudest)
            .unwrap_or(level);
        scaled.push(Volume::from_u32_clamped(share as u32));
    }
    scaled
}

fn side(devices: Vec<Known>, default: Option<CString>) -> Side {
    let chosen = devices
        .iter()
        .find(|device| Some(&device.name) == default.as_ref());
    Side {
        default: chosen.map(Known::key),
        level_permille: chosen.map(|device| permille(&device.volume)),
        muted: chosen.map(|device| device.muted),
        can_set_level: true,
        can_set_mute: true,
        can_set_default: true,
        devices: devices
            .iter()
            .map(|device| Found {
                key: device.key(),
                name: device
                    .description
                    .as_ref()
                    .map(|text| text.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            })
            .collect(),
    }
}

pub struct Host {
    path: PathBuf,
    server: Option<Server>,
}

impl Host {
    /// Session names the one socket that this provider may use.
    pub fn new() -> io::Result<Self> {
        let missing = || io::Error::new(io::ErrorKind::InvalidInput, "PULSE_SERVER");
        let server = std::env::var("PULSE_SERVER").map_err(|_| missing())?;
        let path = server.strip_prefix("unix:").ok_or_else(missing)?;
        Ok(Self {
            path: path.into(),
            server: None,
        })
    }

    fn server(&mut self) -> Result<&mut Server, ProtocolError> {
        if self.server.is_none() {
            self.server = Some(Server::open(&self.path)?);
        }
        self.server
            .as_mut()
            .ok_or(ProtocolError::Invalid("no server".into()))
    }

    pub fn read(&mut self) -> Result<Sound, Absent> {
        self.server().and_then(Server::read).map_err(|_| {
            self.server = None;
            Absent::Waiting
        })
    }

    /// The server announces changes, but not its own return.
    pub fn compare_ms(&self) -> Option<u64> {
        self.server.is_none().then_some(RETRY_MS)
    }

    pub fn changes(&self) -> Option<BorrowedFd<'_>> {
        self.server.as_ref().map(|server| server.notices.as_fd())
    }

    /// What changed does not matter: the next reading takes everything.
    pub fn changed(&mut self) {
        let Some(server) = &mut self.server else {
            return;
        };
        loop {
            match server.notices.read(&mut [0; 4096]) {
                Ok(1..) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                _ => break,
            }
        }
        self.server = None;
    }

    pub fn apply(&mut self, direction: Direction, key: &str, change: Change) -> ActionOutcome {
        match self
            .server()
            .and_then(|server| server.apply(direction, key, change))
        {
            Ok(outcome) => outcome,
            Err(ProtocolError::ServerError(_)) => ActionOutcome::Failed,
            // It may have happened. The next connection starts afresh.
            Err(_) => {
                self.server = None;
                ActionOutcome::Failed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(channels: &[u32]) -> ChannelVolume {
        let mut volume = ChannelVolume::empty();
        for channel in channels {
            volume.push(Volume::from_u32_clamped(*channel));
        }
        volume
    }

    #[test]
    fn a_new_level_keeps_the_balance() {
        let before = volume(&[0x8000, 0x4000]);
        assert_eq!(permille(&before), 500);
        assert_eq!(scaled(&before, 1000), volume(&[0x10000, 0x8000]));
        assert_eq!(scaled(&before, 0), volume(&[0, 0]));
        assert_eq!(scaled(&volume(&[0, 0]), 500), volume(&[0x8000, 0x8000]));
        // Amplified sound reads as full, and a new level never amplifies.
        assert_eq!(permille(&volume(&[0x18000])), 1000);
        assert_eq!(scaled(&volume(&[0x18000]), 1000), volume(&[0x10000]));
    }

    #[test]
    fn every_level_reads_back_as_it_was_set() {
        for level in 0..=1000 {
            assert_eq!(permille(&scaled(&volume(&[0x10000, 77]), level)), level);
        }
    }
}
