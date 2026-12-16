#[cfg(any(test, not(target_os = "linux")))]
mod audio_resampler;
mod keyboard;
/// cbindgen:ignore
pub mod platform;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use platform::{
    clip_cursor, get_cursor, get_cursor_data, get_cursor_pos, get_focused_display,
    set_cursor_pos, start_os_service,
};
#[cfg(not(any(target_os = "ios")))]
/// cbindgen:ignore
mod server;
#[cfg(not(any(target_os = "ios")))]
pub use self::server::*;
mod client;
mod lan;
#[cfg(not(any(target_os = "ios")))]
mod rendezvous_mediator;
#[cfg(not(any(target_os = "ios")))]
pub use self::rendezvous_mediator::*;
/// cbindgen:ignore
pub mod common;
mod zhidie;
mod zhidie_api;
#[cfg(windows)] mod zhidie_agent_cloud;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod zhidie_agent_link;
#[cfg(windows)] pub mod zhidie_cleanup;
mod zhidie_drop;
#[cfg(target_os = "macos")] mod zhidie_hostmon;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod zhidie_managed;
#[cfg(any(windows, test))]
mod zhidie_relogon;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod zhidie_update;
#[cfg(any(target_os = "macos", all(test, not(any(target_os = "android", target_os = "ios")))))]
mod zhidie_update_mac;
#[cfg(any(windows, test))]
mod zhidie_arch;
#[cfg(any(windows, target_os = "macos"))]
mod zhidie_download;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod zhidie_go;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod zhidie_jobs;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod zhidie_ssh;
#[cfg(windows)]
mod zhidie_lan;
#[cfg(any(target_os = "macos", test))]
mod zhidie_lan_mac;
#[cfg(any(target_os = "macos", test))]
mod zhidie_lan_host_mac;
#[cfg(windows)]
mod zhidie_tray;
#[cfg(windows)]
mod zhidie_glass_popup;
#[cfg(not(any(target_os = "ios")))]
pub mod ipc;
#[cfg(not(any(
    target_os = "android",
    target_os = "ios",
    feature = "flutter"
)))]
pub mod ui;
pub(crate) mod update_metadata;
pub(crate) mod update_hash;
#[cfg(target_os = "macos")]
mod manual_update;
mod version;
pub use version::*;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
mod bridge_generated;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
pub mod flutter;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
pub mod flutter_ffi;
use common::*;
mod auth_2fa;
mod trusted_devices;
#[cfg(not(target_os = "ios"))]
mod clipboard;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod core_main;
mod custom_server;
mod lang;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod port_forward;
mod port_forward_mux;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod tray;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod whiteboard;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod updater;

mod ui_cm_interface;
mod ui_interface;
mod ui_session_interface;

mod hbbs_http;

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub mod clipboard_file;

pub mod privacy_mode;

#[cfg(windows)]
pub mod virtual_display_manager;

mod kcp_stream;
