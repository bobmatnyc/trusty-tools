#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! `trusty-assistants-app` binary; the logic lives in `src/lib.rs`.

fn main() -> tauri::Result<()> {
    trusty_assistants_app::run()
}
