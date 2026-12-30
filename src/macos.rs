use super::{SystemFacts, usage};
// libSystem exports this right accessor. The libc crate is retiring its
// declaration while retaining the statistics functions and record types.
unsafe extern "C" {
    fn mach_host_self() -> libc::host_t;
}

use std::{ffi::CStr, mem, ptr, sync::OnceLock};

#[derive(Clone, Copy)]
pub(super) struct Ticks([u32; 4]);

impl Ticks {
    pub fn delta(self, old: Self) -> Option<(u64, u64)> {
        // Mach counters are 32-bit and roll over independently.
        let ticks =
            |index: i32| u64::from(self.0[index as usize].wrapping_sub(old.0[index as usize]));
        Some((
            ticks(libc::CPU_STATE_USER)
                + ticks(libc::CPU_STATE_SYSTEM)
                + ticks(libc::CPU_STATE_NICE),
            ticks(libc::CPU_STATE_IDLE),
        ))
    }
}

fn sysctl<const N: usize>(name: &CStr) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    let mut count = N;
    // SAFETY: the name is terminated, the output length matches the buffer
    // and the null input requests a read only.
    let code = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            bytes.as_mut_ptr().cast(),
            &mut count,
            ptr::null_mut(),
            0,
        )
    };
    (code == 0 && count == N).then_some(bytes)
}

fn memory(host: libc::host_t) -> Option<sophia_service_client::protocol::Usage> {
    let total = u64::from_ne_bytes(sysctl(c"hw.memsize")?);
    // SAFETY: sysconf takes one selector and returns a scalar.
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    if total == 0 || page == 0 {
        return None;
    }
    // SAFETY: vm_statistics64 contains integer counters. Older kernels may
    // return only a prefix. The two fields used here are in its first words.
    let mut vm: libc::vm_statistics64 = unsafe { mem::zeroed() };
    // HOST_VM_INFO64_REV0_COUNT from mach/host_info.h. Asking for the
    // build SDK's latest revision exceeds older Darwin kernels' limits.
    const REV0: u32 = (mem::offset_of!(libc::vm_statistics64, decompressions)
        / mem::size_of::<libc::integer_t>()) as u32;
    let mut count = REV0;
    // SAFETY: flavor, destination layout and count in integer words agree.
    let status = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            ptr::from_mut(&mut vm).cast(),
            &mut count,
        )
    };
    if status != libc::KERN_SUCCESS || count != REV0 {
        return None;
    }
    // Estimate reclaimable pages as free plus inactive. Speculative pages
    // already count as free. Do not add purgeable pages a second time.
    let pages = u64::from(vm.free_count) + u64::from(vm.inactive_count);
    usage(total, pages.checked_mul(page)?)
}

pub(super) fn read() -> (SystemFacts, Option<Ticks>) {
    // Acquire one host send right on the first active sample and keep it for
    // this process. Acquiring a fresh right per sample leaks references.
    static HOST: OnceLock<libc::host_t> = OnceLock::new();
    // SAFETY: mach_host_self takes no arguments.
    let host = *HOST.get_or_init(|| unsafe { mach_host_self() });
    let mut load = libc::host_cpu_load_info { cpu_ticks: [0; 4] };
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: the flavor and output word count match host_cpu_load_info.
    let status = unsafe {
        libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            ptr::from_mut(&mut load).cast(),
            &mut count,
        )
    };
    let ticks = (status == libc::KERN_SUCCESS && count == libc::HOST_CPU_LOAD_INFO_COUNT)
        .then_some(Ticks(load.cpu_ticks));
    let logical_cpus = sysctl(c"hw.logicalcpu")
        .map(u32::from_ne_bytes)
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| *n > 0);
    // The standard runtime policy does not grant vm.swapusage.
    (
        SystemFacts {
            logical_cpus,
            memory: memory(host),
            ..SystemFacts::default()
        },
        ticks,
    )
}
