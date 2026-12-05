//! Windows FFI wrappers. Only crate in the workspace that may use `unsafe`.
#![cfg(windows)]

pub mod job;
pub mod clipboard;
pub mod fs;
pub mod power;
pub mod process;
pub mod shell;
pub mod sysinfo;
pub mod stop_event;
pub mod text;
pub mod view;
pub mod window_image;
