use super::*;

#[test]
fn demand_identity_and_heartbeat() {
    let mut provider = Battery::default();
    provider.demand(Some(Demand {
        generation: 2,
        active: true,
    }));
    let state = State::Waiting;
    assert!(provider.due(state, 10));
    provider.last = Some((state, 10));
    assert!(!provider.due(state, 8009));
    assert!(provider.due(state, 8010));
    assert!(provider.due(State::Unsupported, 20));
    provider.demand(Some(Demand {
        generation: 4,
        active: true,
    }));
    assert!(provider.due(state, 20));
    provider.last = Some((state, 20));
    provider.demand(Some(Demand {
        generation: 5,
        active: false,
    }));
    assert!(provider.last.is_none() && provider.generation.is_none());
}

#[test]
fn one_total_and_no_invented_estimate() {
    let mut packs = [
        Pack {
            energy: Some((60, 90)),
            flow: Some(Flow::Charging),
            seconds: Some(60),
            ..Pack::default()
        },
        Pack {
            energy: Some((10, 10)),
            flow: Some(Flow::Full),
            ..Pack::default()
        },
    ];
    let State::Available(facts) = combine(&packs, Some(true)) else {
        panic!()
    };
    assert_eq!(facts.charge_permille, Some(700));
    assert_eq!(facts.flow, Some(Flow::Charging));
    assert_eq!(facts.time_left_seconds, None);
    packs[1].energy = None;
    packs[1].fraction = Some(1000);
    packs[1].flow = Some(Flow::Discharging);
    let State::Available(facts) = combine(&packs, Some(true)) else {
        panic!()
    };
    assert_eq!(facts.charge_permille, None);
    assert_eq!(facts.flow, None);
    assert_eq!(fraction((1, 0)), None);
    assert_eq!(fraction((13, 12)), Some(1000));
    assert_eq!(fraction((0, 12)), Some(0));
    assert_eq!(combine(&[], None), State::Unsupported);
    assert_eq!(combine(&[Pack::default()], None), State::Waiting);
}

#[cfg(target_os = "linux")]
#[test]
fn power_supply_files() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("battery-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let read = || host::from_dir(&dir).unwrap_or(State::Waiting);
    assert_eq!(read(), State::Unsupported);
    let write = |name: &str, fields: &[(&str, &str)]| {
        let supply = dir.join(name);
        fs::create_dir_all(&supply).unwrap();
        for (key, value) in fields {
            fs::write(supply.join(key), format!("{value}\n")).unwrap();
        }
    };
    write("mouse", &[("type", "Battery"), ("scope", "Device")]);
    write("AC", &[("type", "Mains"), ("online", "1")]);
    write("bay", &[("type", "Battery"), ("present", "0")]);
    assert_eq!(read(), State::Unsupported);
    write(
        "BAT0",
        &[
            ("type", "Battery"),
            ("status", "Not charging"),
            ("capacity", "99"),
            ("energy_now", "44840000"),
            ("energy_full", "45260000"),
            ("time_to_full_now", "999"),
        ],
    );
    let facts = || match read() {
        State::Available(value) => value,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        facts(),
        BatteryFacts {
            charge_permille: Some(991),
            flow: Some(Flow::Holding),
            external_power: Some(true),
            time_left_seconds: None
        }
    );
    write("AC", &[("online", "0")]);
    write("BAT0", &[("status", "Discharging")]);
    assert_eq!(facts().flow, Some(Flow::Discharging));
    assert_eq!(facts().external_power, Some(false));
    assert_eq!(facts().time_left_seconds, None);
    write(
        "BAT0",
        &[("time_to_empty_now", "0"), ("time_to_empty_avg", "120")],
    );
    assert_eq!(facts().time_left_seconds, Some(120));
    write(
        "BAT1",
        &[
            ("type", "Battery"),
            ("charge_now", "1000000"),
            ("charge_full", "2000000"),
            ("voltage_now", "12000000"),
            ("status", "Discharging"),
        ],
    );
    assert_eq!(facts().charge_permille, Some(821));
    assert_eq!(facts().time_left_seconds, None);
    fs::remove_file(dir.join("BAT1/voltage_now")).unwrap();
    assert_eq!(facts().charge_permille, None);
    fs::remove_file(dir.join("BAT1/type")).unwrap();
    assert_eq!(read(), State::Waiting);
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(read(), State::Waiting);
}

#[cfg(target_os = "macos")]
#[test]
fn denied_power_service_is_not_an_empty_list() {
    if std::env::var_os("TEST_POWER_DENIED").is_some() {
        assert_eq!(
            host::read().unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        return;
    }
    let status=std::process::Command::new("/usr/bin/sandbox-exec")
        .arg("-p")
        .arg(r#"(version 1)(allow default)(deny mach-lookup (global-name "com.apple.PowerManagement.control"))"#)
        .arg(std::env::current_exe().unwrap())
        .args(["--exact","tests::denied_power_service_is_not_an_empty_list"])
        .env("TEST_POWER_DENIED","1")
        .status().unwrap();
    assert!(status.success());
}
