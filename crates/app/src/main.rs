//! Desktop entry point. The shell itself lives in `lib.rs`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    audioflow_app::run();
}
