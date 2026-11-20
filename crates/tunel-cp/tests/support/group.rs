//! Own a fixture's process group, including descendants, through panic paths.
use std::ops::Deref;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

pub struct Group(Child);
impl Group {
    pub fn spawn(command: &mut Command) -> Self {
        Self(
            command
                .process_group(0)
                .spawn()
                .expect("spawn owned fixture group"),
        )
    }
}
impl Deref for Group {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: spawn gave this child a dedicated process group; its leader
        // is not reaped until after the kill, so the group id cannot be reused.
        unsafe {
            libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.0.wait();
    }
}
