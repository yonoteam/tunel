use tunel_cp::daemon::CpConfig;

// Startup app cleanup can retain the singleton after the fixture drops `Cp`.
// Retry only the exact contention error. Propagate path and other errors:
// the lock and singleton wrappers convert the I/O error to text, and the
// refusal's shared prefix also wraps permission and malformed-path failures.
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
