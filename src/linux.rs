use super::{SystemFacts, usage};
use std::fs;

#[derive(Clone, Copy)]
pub(super) struct Ticks {
    busy: u64,
    idle: u64,
}

impl Ticks {
    pub fn delta(self, old: Self) -> Option<(u64, u64)> {
        Some((
            self.busy.checked_sub(old.busy)?,
            self.idle.checked_sub(old.idle)?,
        ))
    }
}

fn cpu(stat: &str) -> Option<Ticks> {
    let mut fields = stat.lines().next()?.split_ascii_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let mut next = || fields.next()?.parse::<u64>().ok();
    // user, nice, system, idle, iowait, irq, softirq, steal. The trailing
    // guest times are included in user and nice already.
    let running = next()?.checked_add(next()?)?.checked_add(next()?)?;
    let idle = next()?.checked_add(next()?)?;
    let busy = running
        .checked_add(next()?)?
        .checked_add(next()?)?
        .checked_add(next()?)?;
    Some(Ticks { busy, idle })
}

fn facts(stat: &str, mem: &str) -> SystemFacts {
    let online = stat
        .lines()
        .filter(|line| {
            line.strip_prefix("cpu")
                .and_then(|tail| tail.as_bytes().first())
                .is_some_and(u8::is_ascii_digit)
        })
        .count();
    let kib = |key: &str| {
        let line = mem.lines().find_map(|line| line.strip_prefix(key))?;
        line.strip_suffix(" kB")?
            .trim()
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    };
    SystemFacts {
        logical_cpus: u16::try_from(online).ok().filter(|n| *n > 0),
        memory: kib("MemTotal:")
            .filter(|n| *n > 0)
            .and_then(|total| usage(total, kib("MemAvailable:")?)),
        swap: kib("SwapTotal:").and_then(|total| usage(total, kib("SwapFree:")?)),
        ..SystemFacts::default()
    }
}

pub(super) fn read() -> (SystemFacts, Option<Ticks>) {
    let stat = fs::read_to_string("/proc/stat").unwrap_or_default();
    let mem = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    (facts(&stat, &mem), cpu(&stat))
}

#[cfg(test)]
#[path = "../tests/support/linux_cases.rs"]
mod cases;
