//! Standalone check compiled in Sophia's launch-authentication test suite.
//! The provider executable must come from the separate public SDK build.
#[path = "../tests/support/agent.rs"]
mod shared;

use sophia_launch_authentication::{LaunchCoordinator, LaunchPolicy, LaunchService};
use sophia_protocol::service_files::{ServiceId, ServiceState, SystemFacts};
use sophia_runtime::{ProtectionDomainRole, service_files::HostServices};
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
        ServiceId::Volume => unreachable!("Sophia has its own test for it"),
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
        use sophia_protocol::service_files::ServiceFileLimits;
        use sophia_runtime::service_files::ServiceAccess;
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
        let domain = ProtectionDomainSpec::bubblewrap([policy.role])
            .unwrap()
            .path(ProtectionPath::read_only(&program))
            .unwrap()
            .path(ProtectionPath::read_only(socket))
            .unwrap();
        let domain = match service {
            ServiceId::Battery => {
                battery::grant(domain, std::path::Path::new(battery::SUPPLIES)).unwrap()
            }
            ServiceId::System | ServiceId::Volume => domain,
        };
        let spec = ProcessLaunchSpec::new(program)
            .env(SOPHIA_SERVICE_9P_SOCKET_ENV, transport.socket_path())
            .protection_domain(domain);
        let mut supervisor = ProcessSupervisor::new(SupervisedProcessKind::ServiceProvider, spec);
        let id = launches.reserve(policy, Instant::now()).unwrap();
        agent.until(&mut launches, |c| c.phase(id) == Some(Phase::Ready));
        supervisor
            .start_with_launch_channel(launches.take_channel(id, Instant::now()).unwrap())
            .unwrap();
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
