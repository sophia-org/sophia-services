use std::process::Command;

#[test]
fn refuses_missing_ambiguous_or_shared_endpoints() {
    for binary in [
        env!("CARGO_BIN_EXE_sophia-system"),
        env!("CARGO_BIN_EXE_sophia-battery"),
        #[cfg(not(target_os = "linux"))]
        env!("CARGO_BIN_EXE_sophia-network"),
    ] {
        for (fd, path, reason) in [
            (None, None, "exactly one"),
            (Some("7"), Some("/unused"), "exactly one"),
            (Some("7"), None, "distinct"),
        ] {
            let mut cmd = Command::new(binary);
            cmd.env_clear().env("SOPHIA_LAUNCH_AUTH_FD", "7");
            if let Some(fd) = fd {
                cmd.env("SOPHIA_SERVICE_9P_FD", fd);
            }
            if let Some(path) = path {
                cmd.env("SOPHIA_SERVICE_9P_SOCKET", path);
            }
            let output = cmd.output().unwrap();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains(reason));
        }
    }
}

/// Its own socket would show the sandbox's empty network as "not connected".
#[cfg(target_os = "linux")]
#[test]
fn network_needs_the_socket_that_session_opened() {
    use std::os::fd::AsRawFd;
    let (pipe, _other) = std::io::pipe().unwrap();
    let not_a_socket = pipe.as_raw_fd().to_string();
    for value in [
        None,
        Some("1"),
        Some("x"),
        Some("900"),
        Some(&*not_a_socket),
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sophia-network"));
        cmd.env_clear().env("SOPHIA_SERVICE_9P_SOCKET", "/unused");
        if let Some(value) = value {
            cmd.env("SOPHIA_SERVICE_HOST_FD", value);
        }
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("SOPHIA_SERVICE_HOST_FD"));
    }
}
