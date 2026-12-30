use std::process::Command;

#[test]
fn refuses_missing_ambiguous_or_shared_endpoints() {
    for binary in [
        env!("CARGO_BIN_EXE_sophia-system"),
        env!("CARGO_BIN_EXE_sophia-battery"),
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
