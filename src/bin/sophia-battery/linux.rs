use super::{Flow, Pack, Reading, combine, fraction};
use std::{fs, io, path::Path};

fn field(base: &Path, name: &str) -> io::Result<Option<String>> {
    match fs::read_to_string(base.join(name)) {
        Ok(s) => Ok(Some(s.trim().to_owned())),
        Err(e)
            if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENODATA) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn number(base: &Path, name: &str) -> io::Result<Option<u64>> {
    field(base, name)?
        .map(|s| {
            s.parse()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, name.to_owned()))
        })
        .transpose()
}

fn pack(base: &Path, ac: Option<bool>) -> io::Result<Pack> {
    let pair = |now, full| -> io::Result<Option<(u128, u128)>> {
        Ok(number(base, now)?
            .zip(number(base, full)?)
            .filter(|(_, f)| *f > 0)
            .map(|(n, f)| (u128::from(n), u128::from(f))))
    };
    // sysfs uses micro-Wh, micro-Ah and micro-V. Normalize to pico-Wh
    // before adding batteries, never average their percentages.
    let mut energy =
        pair("energy_now", "energy_full")?.map(|(n, f)| (n * 1_000_000, f * 1_000_000));
    let mut ratio = None;
    if energy.is_none() {
        if let Some((n, f)) = pair("charge_now", "charge_full")? {
            ratio = fraction((n, f));
            if let Some(v) = number(base, "voltage_now")?
                .filter(|v| *v > 0)
                .map(u128::from)
            {
                energy = Some((n * v, f * v));
            }
        } else {
            ratio = number(base, "capacity")?
                .filter(|n| *n <= 100)
                .map(|n| n as u16 * 10);
        }
    }
    let flow = match field(base, "status")?.as_deref() {
        Some("Charging") => Some(Flow::Charging),
        Some("Discharging") => Some(Flow::Discharging),
        Some("Full") => Some(Flow::Full),
        Some("Not charging") if ac == Some(true) => Some(Flow::Holding),
        _ => None,
    };
    let estimate = |name| -> io::Result<Option<u32>> {
        Ok(number(base, name)?
            .and_then(|n| u32::try_from(n).ok())
            .filter(|s| *s > 0))
    };
    let seconds = match flow {
        Some(Flow::Discharging) => {
            estimate("time_to_empty_now")?.or(estimate("time_to_empty_avg")?)
        }
        Some(Flow::Charging) => estimate("time_to_full_now")?.or(estimate("time_to_full_avg")?),
        _ => None,
    };
    Ok(Pack {
        energy,
        fraction: ratio,
        flow,
        seconds,
    })
}

pub(super) fn from_dir(dir: &Path) -> io::Result<Reading> {
    let mut batteries = Vec::new();
    let mut external = None;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if field(&path, "scope")?.as_deref() == Some("Device") {
            continue;
        }
        match field(&path, "type")?.as_deref() {
            Some("Battery") if number(&path, "present")? != Some(0) => batteries.push(path),
            Some("Battery") => {}
            None | Some("") => return Err(io::Error::from(io::ErrorKind::InvalidData)),
            _ => {
                if let Some(online) = number(&path, "online")? {
                    external = Some(external.unwrap_or(false) || online != 0);
                }
            }
        }
    }
    let packs = batteries
        .iter()
        .map(|path| pack(path, external))
        .collect::<io::Result<Vec<_>>>()?;
    Ok(combine(&packs, external))
}

pub(super) fn read() -> io::Result<Reading> {
    from_dir(Path::new("/sys/class/power_supply"))
}
