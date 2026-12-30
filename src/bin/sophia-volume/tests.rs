use super::*;

fn found(key: &str, name: &str) -> Found {
    Found {
        key: key.into(),
        name: name.into(),
    }
}

fn side(devices: Vec<Found>, default: &str) -> Side {
    Side {
        devices,
        default: Some(default.into()),
        level_permille: Some(1200),
        muted: Some(false),
        can_set_level: true,
        can_set_mute: true,
        can_set_default: true,
    }
}

#[test]
fn names_fit_the_contract_and_stay_distinct() {
    let long = "é".repeat(40);
    let devices = [
        found("a", &long),
        found("b", &long),
        found("c", "\n"),
        found("d", " USB\tMic "),
    ];
    let endpoint = endpoint(
        &side(devices.to_vec(), "a"),
        Direction::Output,
        &mut Identifiers::default(),
    );
    let names: Vec<_> = endpoint.devices.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names[0], "é".repeat(24));
    assert_eq!(names[1], format!("{} (2)", "é".repeat(22)));
    assert_eq!(names[2..], ["Sound device", "USBMic"]);
    assert!(names.iter().all(|name| name.len() <= VOLUME_NAME_BYTES));
}

#[test]
fn the_default_is_listed_even_when_the_host_names_it_last() {
    let devices: Vec<_> = (0..12)
        .map(|n| found(&n.to_string(), &format!("Device {n}")))
        .collect();
    let mut ids = Identifiers::default();
    let endpoint = endpoint(&side(devices, "11"), Direction::Input, &mut ids);
    assert_eq!(endpoint.devices.len(), VOLUME_DEVICES);
    let last = endpoint.devices.last().unwrap();
    assert_eq!(
        (last.name.as_str(), Some(last.id)),
        ("Device 11", endpoint.default)
    );
    assert_eq!(
        endpoint.level_permille,
        Some(1000),
        "above the normal maximum"
    );
}

#[test]
fn an_identifier_stays_with_its_device_and_direction() {
    let mut ids = Identifiers::default();
    let first = ids.of(Direction::Output, "a");
    let other = ids.of(Direction::Input, "a");
    assert_ne!(first, other);
    assert_ne!(ids.of(Direction::Output, "b"), first);
    assert_eq!(ids.of(Direction::Output, "a"), first);
    assert_eq!(ids.key(Direction::Output, first), Some("a"));
    assert_eq!(ids.key(Direction::Input, first), None);
    assert_eq!(ids.key(Direction::Output, 0), None);
}

#[test]
fn a_missing_default_leaves_no_level_and_no_devices_means_waiting() {
    let gone = side(vec![found("a", "Speakers")], "b");
    let endpoint = endpoint(&gone, Direction::Output, &mut Identifiers::default());
    assert_eq!((endpoint.default, endpoint.level_permille), (None, None));
    assert!(!endpoint.can_set_level && !endpoint.can_set_mute && endpoint.can_set_default);
    let empty = Sound::default();
    assert_eq!(facts(&empty, &mut Identifiers::default()), State::Waiting);
}

#[test]
fn a_linked_device_has_one_identifier() {
    let both = side(vec![found("0", "Card")], "0");
    let sound = Sound {
        linked: true,
        output: both.clone(),
        input: both,
    };
    let State::Available(facts) = facts(&sound, &mut Identifiers::default()) else {
        panic!("a card is available");
    };
    assert_eq!(facts.output.default, facts.input.default);
}

/// Changes nothing: every value written is the one just read.
#[test]
#[ignore = "needs real sound devices"]
fn the_host_accepts_its_own_values() {
    let mut host = host::Host::new().unwrap();
    let Ok(before) = host.read() else {
        panic!("no sound service");
    };
    for (direction, side) in [
        (Direction::Output, &before.output),
        (Direction::Input, &before.input),
    ] {
        println!(
            "{direction:?}: {} devices, level {:?}, muted {:?}, can {}{}{}",
            side.devices.len(),
            side.level_permille,
            side.muted,
            u8::from(side.can_set_level),
            u8::from(side.can_set_mute),
            u8::from(side.can_set_default),
        );
        let Some(key) = &side.default else { continue };
        if let (Some(level), true) = (side.level_permille, side.can_set_level) {
            let outcome = host.apply(direction, key, Change::Level(level));
            assert_eq!(outcome, ActionOutcome::Done);
        }
        if let (Some(muted), true) = (side.muted, side.can_set_mute) {
            let outcome = host.apply(direction, key, Change::Mute(muted));
            assert_eq!(outcome, ActionOutcome::Done);
        }
        let outcome = host.apply(direction, key, Change::Default);
        assert_eq!(outcome, ActionOutcome::Done);
        let outcome = host.apply(direction, "no such device", Change::Default);
        assert_eq!(outcome, ActionOutcome::Refused);
    }
    let Ok(after) = host.read() else {
        panic!("the sound service left");
    };
    let mut ids = Identifiers::default();
    assert_eq!(facts(&before, &mut ids), facts(&after, &mut ids));
}

/// Really changes the sound, so it runs only where the devices are simulated.
#[test]
#[ignore = "needs simulated devices"]
fn a_simulated_host_obeys_and_announces_each_change() {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    assert!(std::env::var_os("SIMULATED_SOUND").is_some());

    fn read(host: &mut host::Host) -> Sound {
        let Ok(sound) = host.read() else {
            panic!("no sound service");
        };
        sound
    }
    fn change(
        host: &mut host::Host,
        (direction, key): (Direction, &str),
        change: Change,
        reached: impl Fn(&Side) -> bool,
    ) {
        let outcome = host.apply(direction, key, change);
        assert_eq!(outcome, ActionOutcome::Done, "{direction:?} {change:?}");
        // A host without notices is compared often instead.
        let notices = host.changes().map(|changes| {
            let limit = Timespec {
                tv_sec: 2,
                tv_nsec: 0,
            };
            poll(&mut [PollFd::new(&changes, PollFlags::IN)], Some(&limit)).unwrap()
        });
        match notices {
            Some(heard) => assert_eq!(heard, 1, "no notice of {change:?}"),
            None => assert!(host.compare_ms().is_some_and(|every| every <= 250)),
        }
        host.changed();
        // A notice may precede the value that it announces.
        for _ in 0..100 {
            let sound = read(host);
            if reached(match direction {
                Direction::Output => &sound.output,
                Direction::Input => &sound.input,
            }) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("{direction:?} never showed {change:?}");
    }

    let mut host = host::Host::new().unwrap();
    let sound = read(&mut host);
    assert_eq!(sound.output.devices.len(), 2);
    assert!(!sound.input.devices.is_empty());
    for (direction, side) in [
        (Direction::Output, &sound.output),
        (Direction::Input, &sound.input),
    ] {
        let at = (direction, side.default.as_deref().expect("a default"));
        for level in [250, 0, 1000] {
            change(&mut host, at, Change::Level(level), |side| {
                side.level_permille == Some(level)
            });
        }
        for muted in [true, false] {
            change(&mut host, at, Change::Mute(muted), |side| {
                side.muted == Some(muted)
            });
        }
    }
    let output = &sound.output;
    let mut others = output.devices.iter().map(|found| &found.key);
    let other = others.find(|key| Some(*key) != output.default.as_ref());
    let other = other.expect("a second output");
    change(
        &mut host,
        (Direction::Output, other),
        Change::Default,
        |side| side.default.as_ref() == Some(other),
    );
}
