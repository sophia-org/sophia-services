//! Standalone check compiled in Sophia's launch-authentication test suite.
//! The provider executable must come from the separate public SDK build.
#[path = "../tests/support/agent.rs"]
mod shared;

use sophia_9p::connection::ConnectionId;
use sophia_9p::export::*;
use sophia_9p::{OpenFlags, ReadOutcome};
use sophia_launch_authentication::{LaunchCoordinator, LaunchPolicy, LaunchService};
use sophia_protocol::service_files::*;
use sophia_runtime::ProtectionDomainRole;
use sophia_runtime::authenticated_files::{PreparedFileRoot, ProtectedFiles};
use sophia_runtime::service_files::{
    HostServices, ServiceAccess, ServiceFileExport, ServiceFileNode,
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

fn until(mut tick: impl FnMut(), done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "provider progress deadline");
        tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn check_samples(system: &HostServices, mut tick: impl FnMut()) {
    until(&mut tick, || system.state().system.demand().is_some());
    assert!(!system.state().system.demand().unwrap().active);
    let quiet = || {
        assert_eq!(system.state().system.current().1, ServiceState::Waiting);
        assert!(!system.state().system.demand().unwrap().active);
    };
    quiet();
    system.state().system.set_readers(1, Instant::now());
    for cycle in 0..2 {
        system.state().set_locked(false, Instant::now());
        for cpu in [false, true] {
            until(&mut tick, || {
                matches!(
                    system.state().system.current().1,
                    ServiceState::Available(SystemFacts { cpu_busy_permille, .. })
                        if cpu_busy_permille.is_some() == cpu
                )
            });
            let ServiceState::Available(facts) = system.state().system.current().1 else {
                panic!()
            };
            assert!(facts.logical_cpus.unwrap() > 0);
            assert!(facts.memory.unwrap().total_bytes > 0);
            #[cfg(target_os = "macos")]
            assert_eq!(facts.swap, None);
            #[cfg(target_os = "linux")]
            assert!(facts.swap.is_some());
            println!("cycle {cycle} {facts:?}");
        }
        if cycle == 0 {
            system.state().set_locked(true, Instant::now());
        } else {
            system.state().system.set_readers(0, Instant::now());
        }
        quiet();
        let idle = Instant::now();
        until(&mut tick, || idle.elapsed() > Duration::from_millis(1200));
        quiet();
    }
}

#[cfg(test)]
#[test]
fn system_inside_protection_domain() {
    exercise(provider("SYSTEM_PROVIDER"), ServiceId::System);
}

#[cfg(test)]
#[test]
fn battery_inside_protection_domain() {
    exercise(provider("BATTERY_PROVIDER"), ServiceId::Battery);
}

/// Linux has Sophia's own test, against simulated sound.
#[cfg(all(test, target_os = "macos"))]
#[test]
fn volume_inside_protection_domain() {
    exercise(provider("SOPHIA_VOLUME_PROVIDER"), ServiceId::Volume);
}

#[cfg(test)]
#[test]
fn network_inside_protection_domain() {
    exercise(provider("NETWORK_PROVIDER"), ServiceId::Network);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn only_a_network_provider_reads_the_routes() {
    use sophia_runtime::{
        LaunchChannel, ProcessLaunchSpec, ProcessSupervisor, ProtectionDomainSpec,
        SupervisedProcessKind,
    };
    use std::io::Read;
    let program = provider("ROUTE_PROBE");
    for service in [
        ServiceId::System,
        ServiceId::Battery,
        ServiceId::Volume,
        ServiceId::Network,
    ] {
        let spec = ProcessLaunchSpec::new(&program)
            .process_group()
            .protection_domain(ProtectionDomainSpec::procage_service(service));
        let mut supervisor = ProcessSupervisor::new(SupervisedProcessKind::ServiceProvider, spec);
        let (_owner, channel) = LaunchChannel::reserve(1).unwrap();
        let mut role = supervisor.start_with_private_role(channel).unwrap();
        role.set_nonblocking(false).unwrap();
        role.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut answers = [2; 3];
        let read = role.read_exact(&mut answers);
        supervisor.terminate().unwrap();
        read.unwrap();
        println!("{service:?} may read the interfaces and routes: {answers:?}");
        assert_eq!(answers, [u8::from(service == ServiceId::Network); 3]);
    }
}

/// Needs a computer with a connection. Prints its kind and speeds, never more.
fn check_network(services: &HostServices, mut tick: impl FnMut()) {
    let current = || services.state().network.current().1;
    let active = || services.state().network.demand().is_some_and(|d| d.active);
    until(&mut tick, || services.state().network.demand().is_some());
    assert!(!active());
    services.state().network.set_readers(1, Instant::now());
    for cycle in 0..2 {
        services.state().set_locked(false, Instant::now());
        // The first reading has no speeds, and no false peak.
        for speeds in [false, true] {
            until(&mut tick, || {
                matches!(
                    current(),
                    ServiceState::Available(NetworkFacts { received_bytes_per_second, .. })
                        if received_bytes_per_second.is_some() == speeds
                )
            });
            println!("cycle {cycle} {:?}", current());
        }
        if cycle == 0 {
            services.state().set_locked(true, Instant::now());
        } else {
            services.state().network.set_readers(0, Instant::now());
        }
        let idle = Instant::now();
        until(&mut tick, || idle.elapsed() > Duration::from_millis(1200));
        assert!(!active());
        assert_eq!(current(), ServiceState::Waiting);
    }
}

#[cfg(test)]
fn provider(key: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(key).unwrap())
        .canonicalize()
        .unwrap()
}

fn check_battery(services: &HostServices, mut tick: impl FnMut()) {
    let expected = std::env::var("BATTERY_EXPECT").ok();
    let current = || services.state().battery.current();
    until(&mut tick, || services.state().battery.demand().is_some());
    assert!(!services.state().battery.demand().unwrap().active);
    assert!(services.state().system.demand().is_none());
    let mut revision = current().0;
    services.state().battery.set_readers(1, Instant::now());
    for cycle in 0..2 {
        services.state().set_locked(false, Instant::now());
        until(&mut tick, || current().0 > revision);
        let (seen, state) = current();
        println!("cycle {cycle} battery {state:?}");
        match state {
            ServiceState::Unsupported => {
                assert!(expected.is_none() || expected.as_deref() == Some("unsupported"));
                assert!(!services.state().battery.demand().unwrap().active);
                return;
            }
            ServiceState::Waiting => {
                assert_eq!(expected.as_deref(), Some("waiting"));
                return;
            }
            ServiceState::Available(facts) => {
                assert!(expected.is_none() || expected.as_deref() == Some("available"));
                assert!(facts.charge_permille.is_some_and(|n| n <= 1000));
                assert!(facts.flow.is_some() && facts.external_power.is_some());
                assert_ne!(facts.time_left_seconds, Some(0));
            }
        }
        if cycle == 0 {
            let start = Instant::now();
            until(&mut tick, || current().0 > seen);
            assert!(start.elapsed() < Duration::from_secs(10));
            assert!(matches!(current().1, ServiceState::Available(_)));
            services.state().set_locked(true, Instant::now());
        } else {
            services.state().battery.set_readers(0, Instant::now());
        }
        assert!(!services.state().battery.demand().unwrap().active);
        let idle = Instant::now();
        until(&mut tick, || idle.elapsed() > Duration::from_millis(1200));
        assert_eq!(current().1, ServiceState::Waiting);
        revision = current().0;
    }
}

/// A granted bar, without its process: it reads `volume` and may change it.
struct Reader {
    export: ServiceFileExport,
    epoch: u64,
    offset: u64,
    submission: u64,
}

impl Reader {
    fn new(services: &HostServices) -> Self {
        let access = ServiceAccess::Reader {
            services: vec![ServiceId::Volume],
            actions: vec![ServiceId::Volume],
        };
        let mut export =
            ServiceFileExport::new(&access, ServiceFileLimits::default(), services.clone())
                .unwrap();
        let context = AttachContext {
            connection: ConnectionId(1),
            peer: None,
            uname: b"service",
            aname: b"",
            n_uname: 0,
        };
        export
            .prepare_authenticated_root(&context)
            .unwrap()
            .publish();
        let mut reader = Self {
            export,
            epoch: 0,
            offset: 0,
            submission: 0,
        };
        reader.epoch = reader.object(ServiceFileNode::Limits).0;
        reader.submit(ServiceFileCandidate::Negotiate {
            minimum_revision: 3,
            maximum_revision: 3,
        });
        reader.drain();
        reader
    }

    fn object(&mut self, node: ServiceFileNode) -> (u64, ServiceFileObject) {
        let mut handle = self.export.open(&node, OpenFlags(0)).unwrap();
        let read = self.export.read(&node, &mut handle, 0, 4096).unwrap();
        self.export.release(node, Some(handle));
        let ReadOutcome::Ready(bytes) = read else {
            panic!("{node:?} pending")
        };
        let (header, object) = decode_service_file_object(&bytes).unwrap();
        (header.connection_epoch, object)
    }

    fn write(&mut self, node: ServiceFileNode, bytes: &[u8]) {
        let mut handle = self.export.open(&node, OpenFlags(1)).unwrap();
        self.export.write(&node, &mut handle, 0, bytes).unwrap();
        self.export.release(node, Some(handle));
    }

    fn submit(&mut self, value: ServiceFileCandidate) {
        self.submission += 1;
        let bytes = encode_service_file_candidate(self.epoch, self.submission, value).unwrap();
        let node = ServiceFileNode::Transaction;
        let mut handle = self.export.open(&node, OpenFlags(2)).unwrap();
        self.export.write(&node, &mut handle, 0, &bytes).unwrap();
        let submit = ServiceFileSubmit {
            connection_epoch: self.epoch,
            submission_id: self.submission,
            candidate_bytes: bytes.len() as u32,
        };
        self.write(ServiceFileNode::Submit, &submit.encode().unwrap());
        self.export.release(node, Some(handle));
    }

    /// Read and acknowledge what has arrived. Returns the last action's result.
    fn drain(&mut self) -> Option<ActionOutcome> {
        self.export.advance(Instant::now()).unwrap();
        let node = ServiceFileNode::Events;
        let mut handle = self.export.open(&node, OpenFlags(0)).unwrap();
        let (mut last, mut result) = (None, None);
        while let ReadOutcome::Ready(bytes) = self
            .export
            .read(&node, &mut handle, self.offset, 4096)
            .unwrap()
        {
            let mut rest = &bytes[..];
            while !rest.is_empty() {
                let size = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
                let (header, event) = decode_service_file_event(&rest[..size]).unwrap();
                last = Some(header.sequence);
                if let ServiceFileEvent::ActionResult { outcome, .. } = event {
                    result = Some(outcome);
                }
                rest = &rest[size..];
            }
            self.offset += bytes.len() as u64;
        }
        self.export.release(node, Some(handle));
        if let Some(sequence) = last {
            let connection_epoch = self.epoch;
            let ack = ServiceFileAck {
                connection_epoch,
                sequence,
            };
            self.write(ServiceFileNode::Ack, &ack.encode().unwrap());
        }
        result
    }
}

/// Uses the host's own speakers. The only changes it asks for are the level
/// and the default device that they already have.
fn check_volume(services: &HostServices, mut tick: impl FnMut()) {
    let current = || services.state().volume().current().1;
    let active = || {
        let demand = services.state().demand(ServiceId::Volume);
        demand.is_some_and(|demand| demand.active)
    };
    until(&mut tick, || {
        services.state().demand(ServiceId::Volume).is_some()
    });
    assert!(!active());
    let mut reader = Reader::new(services);
    until(&mut tick, || current() != ServiceState::Waiting);
    let ServiceState::Available(before) = current() else {
        panic!("no sound device is visible from the sandbox");
    };
    println!("volume {before:?}");
    let device = before.output.default_device.unwrap();
    let level = before.output.level_permille.map(VolumeChange::Level);
    for change in level.into_iter().chain([VolumeChange::Default]) {
        let (
            _,
            ServiceFileObject::Volume {
                target_generation, ..
            },
        ) = reader.object(ServiceFileNode::Volume)
        else {
            panic!()
        };
        reader.submit(ServiceFileCandidate::VolumeAction {
            target_generation,
            action: VolumeAction {
                direction: VolumeDirection::Output,
                device,
                change,
            },
        });
        let start = Instant::now();
        let outcome = loop {
            assert!(start.elapsed() < Duration::from_secs(3), "no answer");
            tick();
            if let Some(outcome) = reader.drain() {
                break outcome;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        println!("{change:?} {outcome:?}");
        assert_eq!(outcome, ActionOutcome::Done);
    }
    services.state().set_locked(true, Instant::now());
    assert!(!active());
    let idle = Instant::now();
    until(&mut tick, || idle.elapsed() > Duration::from_millis(1200));
    assert_eq!(current(), ServiceState::Waiting);
    services.state().set_locked(false, Instant::now());
    until(&mut tick, || current() != ServiceState::Waiting);
    assert_eq!(current(), ServiceState::Available(before));
    drop(reader);
    assert!(!active());
}

#[cfg(target_os = "linux")]
#[path = "../../sophia-session/src/live_session/service_provider/battery.rs"]
mod battery;

// The full PureDarwin guest starts the owner as an executable.
#[cfg(not(test))]
fn main() {
    exercise(PathBuf::from("/channel-probe"), ServiceId::System);
    println!("SYSTEM verified");
}

fn exercise(program: PathBuf, service: ServiceId) {
    let check = |services: &HostServices, tick: &mut dyn FnMut()| match service {
        ServiceId::System => check_samples(services, tick),
        ServiceId::Battery => check_battery(services, tick),
        ServiceId::Volume => check_volume(services, tick),
        ServiceId::Network => check_network(services, tick),
        _ => unreachable!("this repository has no provider for it"),
    };
    let publication = LaunchService::default();
    let mut launches = LaunchCoordinator::new(publication.clone(), shared::namespaces());
    let mut agent = shared::Agent::new();
    assert!(publication.publish(Some(agent.ingress.clone())));
    agent.until(&mut launches, LaunchCoordinator::ready);
    let system = HostServices::new(false);
    let policy = LaunchPolicy {
        principal: 11,
        namespace: 1,
        audience: 11,
        role: ProtectionDomainRole::ServiceProvider,
    };

    #[cfg(target_os = "macos")]
    {
        use sophia_launch_authentication::headless::HeadlessSession;
        let mut owner = HeadlessSession::for_service(
            launches,
            system.clone(),
            service,
            program,
            policy,
            Instant::now(),
        )
        .unwrap();
        check(&system, &mut || {
            let now = Instant::now();
            agent.owner.poll(now).unwrap();
            owner.poll(now).unwrap();
        });
        owner.stop().unwrap();
        let start = Instant::now();
        while !owner.stopped() {
            assert!(start.elapsed() < Duration::from_secs(5));
            agent.owner.poll(Instant::now()).unwrap();
            owner.poll(Instant::now()).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    #[cfg(target_os = "linux")]
    {
        use sophia_launch_authentication::Phase;
        use sophia_runtime::{
            ProcessLaunchSpec, ProcessSupervisor, ProtectionDomainSpec, ProtectionPath,
            SOPHIA_SERVICE_9P_SOCKET_ENV, SupervisedProcessKind,
            service_files::{ServiceFileTransport, ServiceTurn},
        };
        let dir = std::env::temp_dir().join(format!("system-check-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let socket = dir.join("provider");
        let mut transport = ServiceFileTransport::bind(
            &socket,
            rustix::process::geteuid().as_raw(),
            ServiceAccess::Provider(service),
            ServiceFileLimits::default(),
            system.clone(),
        )
        .unwrap();
        let domain = ProtectionDomainSpec::linux_namespace([policy.role])
            .unwrap()
            .path(ProtectionPath::read_only(&program))
            .unwrap()
            .path(ProtectionPath::read_only(socket))
            .unwrap();
        let domain = match service {
            ServiceId::Battery => {
                battery::grant(domain, std::path::Path::new(battery::SUPPLIES)).unwrap()
            }
            _ => domain,
        };
        let spec = ProcessLaunchSpec::new(program)
            .env(SOPHIA_SERVICE_9P_SOCKET_ENV, transport.socket_path())
            .protection_domain(domain);
        let mut supervisor = ProcessSupervisor::new(SupervisedProcessKind::ServiceProvider, spec);
        let id = launches.reserve(policy, Instant::now()).unwrap();
        agent.until(&mut launches, |c| c.phase(id) == Some(Phase::Ready));
        let mut channel = launches.take_channel(id, Instant::now()).unwrap();
        if service == ServiceId::Network {
            let socket = sophia_runtime::HostNetwork::open().unwrap();
            channel = socket.attach(channel).unwrap();
        }
        supervisor.start_with_launch_channel(channel).unwrap();
        let start = Instant::now();
        while !launches
            .activate(id, &mut supervisor, Instant::now())
            .unwrap()
        {
            assert!(start.elapsed() < Duration::from_secs(5));
            agent.owner.poll(Instant::now()).unwrap();
            launches.poll(Instant::now()).unwrap();
        }
        let worker = launches
            .worker_authority(id, &mut supervisor, Instant::now())
            .unwrap();
        let factory = launches
            .endpoint()
            .bind(worker, b"service".to_vec(), b"provider".to_vec())
            .unwrap();
        transport
            .authorize(&supervisor, Box::new(factory), Instant::now())
            .unwrap();
        check(&system, &mut || {
            agent.owner.poll(Instant::now()).unwrap();
            launches.poll(Instant::now()).unwrap();
            assert!(transport.poll(Instant::now()).unwrap() != ServiceTurn::Ended);
        });
        supervisor.terminate().unwrap();
        launches.revoke(id, Instant::now()).unwrap();
        drop(transport);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
