//! Apps: a folder with a `tunel-app.toml`, or a bare `.html` file, that the
//! daemon starts as a confined unit and the phone frames on its own origin.

pub mod launch;
pub mod manifest;
pub mod ports;
pub mod probe;
pub mod static_server;
pub mod supervisor;
