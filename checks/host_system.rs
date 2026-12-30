//! Standalone check compiled in Sophia's launch-authentication test suite.
//! The provider executable must come from the separate public SDK build.
#[path = "../tests/support/agent.rs"]
mod shared;

use sophia_launch_authentication::{LaunchCoordinator, LaunchPolicy, LaunchService};
use sophia_protocol::service_files::{ServiceState, SystemFacts};
use sophia_runtime::{ProtectionDomainRole, service_files::SystemService};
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

fn check_samples(system: &SystemService, mut tick: impl FnMut()) {
    until(&mut tick, || system.state().demand().is_some());
    assert!(!system.state().demand().unwrap().active);
    let quiet = || {
        assert_eq!(system.state().current().1, ServiceState::Waiting);
        assert!(!system.state().demand().unwrap().active);
    };
    quiet();
    system.state().set_readers(1, Instant::now());
    for cycle in 0..2 {
        system.state().set_locked(false, Instant::now());
        for cpu in [false, true] {
            until(&mut tick, || {
                matches!(
                    system.state().current().1,
                    ServiceState::Available(SystemFacts { cpu_busy_permille, .. })
                        if cpu_busy_permille.is_some() == cpu
                )
            });
            let ServiceState::Available(facts) = system.state().current().1 else {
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
            system.state().set_readers(0, Instant::now());
        }
        quiet();
        let idle = Instant::now();
        until(&mut tick, || idle.elapsed() > Duration::from_millis(1200));
        quiet();
    }
}

#[test]
fn system_inside_protection_domain() {
    let program = PathBuf::from(std::env::var_os("SYSTEM_PROVIDER").unwrap())
        .canonicalize()
        .unwrap();
    exercise(program);
}

// The full PureDarwin guest starts the owner as an executable.
#[cfg(not(test))]
fn main() {
    exercise(PathBuf::from("/channel-probe"));
    println!("SYSTEM verified");
}

fn exercise(program: PathBuf) {
    let publication = LaunchService::default();
    let mut launches = LaunchCoordinator::new(publication.clone(), shared::namespaces());
    let mut agent = shared::Agent::new();
    assert!(publication.publish(Some(agent.ingress.clone())));
    agent.until(&mut launches, LaunchCoordinator::ready);
    let system = SystemService::new(false);
    let policy = LaunchPolicy {
        principal: 11,
        namespace: 1,
        audience: 11,
        role: ProtectionDomainRole::ServiceProvider,
    };

    #[cfg(target_os = "macos")]
    {
        use sophia_launch_authentication::headless::HeadlessSession;
        let mut owner =
            HeadlessSession::new(launches, system.clone(), program, policy, Instant::now())
                .unwrap();
        check_samples(&system, || {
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
        use sophia_protocol::service_files::{ServiceFileLimits, ServiceId, ServiceProfile};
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
            ServiceProfile::Provider(ServiceId::System),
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
        check_samples(&system, || {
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
