//! Reap real residents owned by a fixture even when its launcher simulates a failed stop.
use std::path::PathBuf;
use std::sync::Arc;
use tunel_cp::launcher::{ChildLauncher, ResidentLauncher, StopOutcome};
use tunel_cp::registry::Registry;

pub struct Residents {
    launcher: Arc<ChildLauncher>,
    registry: PathBuf,
}
impl Residents {
    pub fn new(launcher: Arc<ChildLauncher>, registry: PathBuf) -> Self {
        Self { launcher, registry }
    }
}
impl Drop for Residents {
    fn drop(&mut self) {
        if !self.registry.exists() {
            return;
        }
        let registry = match Registry::load_or_create(&self.registry) {
            Ok(registry) => registry,
            Err(error) => {
                if std::thread::panicking() {
                    eprintln!("fixture registry unreadable during cleanup: {error}");
                } else {
                    panic!("fixture registry unreadable during cleanup: {error}");
                }
                return;
            }
        };
        let mut failures = Vec::new();
        for record in registry.list() {
            match self.launcher.stop(&record.unit) {
                Ok(StopOutcome::Stopped | StopOutcome::NotFound) => {}
                other => failures.push(format!("{}: {other:?}", record.unit)),
            }
        }
        if !failures.is_empty() {
            if std::thread::panicking() {
                eprintln!("fixture cleanup failed: {failures:?}");
            } else {
                panic!("fixture cleanup failed: {failures:?}");
            }
        }
    }
}
