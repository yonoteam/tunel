use tunel_cp::daemon::CpConfig;

// Startup App cleanup can retain the singleton after the fixture drops Cp.
// Only that exact contention is pending; malformed paths and other errors fail.
pub fn probe<T>(cfg: &CpConfig, attempt: anyhow::Result<T>) -> Result<Option<T>, String> {
    match attempt {
        Ok(cp) => Ok(Some(cp)),
        Err(error) => {
            let socket = &cfg.adapter_socket;
            let contention = format!(
                "another tunel-cp daemon already owns {} (could not lock {}: {}); refusing to start a second one",
                socket.display(),
                proto::lockfile::sibling(socket, ".pid").display(),
                std::io::Error::from_raw_os_error(libc::EWOULDBLOCK),
            );
            if error.to_string() == contention {
                Ok(None)
            } else {
                Err(format!("{error:#}"))
            }
        }
    }
}

#[track_caller]
pub fn wait<T>(probe: impl FnMut() -> Result<Option<T>, String>) -> T {
    proto::testing::wait("the previous control plane to release its singleton", probe)
}
