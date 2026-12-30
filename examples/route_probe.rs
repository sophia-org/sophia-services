//! Used by `checks/sandbox` on macOS. Says which of the host's routing tables its
//! sandbox lets it read: the interfaces, the IPv4 routes and the IPv6 routes.
#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::{io::Write, os::fd::FromRawFd, ptr};
    let fd = std::env::var("SOPHIA_SERVICE_9P_FD").unwrap();
    // SAFETY: the launcher passed this descriptor to this process alone.
    let mut role = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd.parse().unwrap()) };
    let answers = [(0, 6), (libc::AF_INET, 1), (libc::AF_INET6, 1)].map(|(family, list)| {
        let mut name = [libc::CTL_NET, libc::PF_ROUTE, 0, family, list, 0];
        let mut size = 0;
        // SAFETY: with no buffer, the kernel writes only the size to `size`.
        let result = unsafe {
            let (name, size) = (name.as_mut_ptr(), &raw mut size);
            libc::sysctl(name, 6, ptr::null_mut(), size, ptr::null_mut(), 0)
        };
        u8::from(result == 0 && size > 0)
    });
    role.write_all(&answers).unwrap();
}
