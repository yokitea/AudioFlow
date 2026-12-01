//! Desktop entry point. The shell itself lives in `lib.rs` so Android and iOS can link the same
//! builder through Tauri's `mobile_entry_point`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    audioflow_app::run();
}
