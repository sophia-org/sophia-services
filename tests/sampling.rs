use sophia_service_client::{
    Demand,
    protocol::{State, SystemFacts},
};
use sophia_system::Sampler;
use std::{thread, time::Duration};

fn sample(s: &mut Sampler, generation: u64) -> SystemFacts {
    let (seen, State::Available(facts)) = s.sample().unwrap() else {
        panic!("missing facts")
    };
    assert_eq!(seen, generation);
    assert!(facts.logical_cpus.unwrap() > 0);
    assert!(facts.memory.unwrap().total_bytes > 0);
    #[cfg(target_os = "macos")]
    assert!(facts.swap.is_none());
    #[cfg(target_os = "linux")]
    assert!(facts.swap.is_some());
    facts
}

#[test]
fn restart_measurement_after_each_demand_change() {
    let mut sampler = Sampler::default();
    assert!(sampler.sample().is_none());
    sampler.demand(Some(Demand {
        generation: 1,
        active: true,
    }));
    assert!(sample(&mut sampler, 1).cpu_busy_permille.is_none());
    thread::sleep(Duration::from_millis(1100));
    assert!(sample(&mut sampler, 1).cpu_busy_permille.unwrap() <= 1000);
    sampler.demand(Some(Demand {
        generation: 3,
        active: true,
    }));
    assert!(sample(&mut sampler, 3).cpu_busy_permille.is_none());
    sampler.demand(Some(Demand {
        generation: 4,
        active: false,
    }));
    assert!(sampler.sample().is_none());
    sampler.demand(Some(Demand {
        generation: 5,
        active: true,
    }));
    assert!(sample(&mut sampler, 5).cpu_busy_permille.is_none());
    sampler.demand(None);
    assert!(sampler.sample().is_none());
}
