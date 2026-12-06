//! build.rs — runs `tauri_build::build()`.
//!
//! Why: `tauri::generate_context!()` in `src/lib.rs` needs the config and ACL
//! artefacts tauri-build generates. This crate has no frontend build: its only
//! local page is the committed `static/index.html`, so there is no pnpm step
//! and nothing for `SKIP_UI_BUILD` to skip.
//! What: delegates to `tauri_build::build()`.
//! Test: compiling the crate (`cargo check -p trusty-assistants-app`).

fn main() {
    tauri_build::build();
}
