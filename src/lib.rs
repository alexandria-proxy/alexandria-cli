#![allow(non_camel_case_types, non_upper_case_globals)]

#[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "macos")))]
compile_error!("alexandria-cli supports Linux, FreeBSD and macOS");

pub mod cfg;
pub mod cli;
pub mod diag;
pub mod dmn;
pub mod eng;
pub mod ipc;
mod net;
pub mod sub;
pub mod svc;

pub use cfg::route;
pub use cli::ctl;
pub use eng::conf as eng_cfg;
pub use sub::{cache as sub_cache, link, pick, sub_https};
