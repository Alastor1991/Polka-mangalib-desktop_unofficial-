<task>
Goal: implement docs/tasks/15-paper-animations.md in this repo (Rust + Slint 1.19 client "Polka"): paper animations for the Screentone look only (page turn on tab and section change, a new sheet dropping on the stack when a title, news or comments open, a torn-edge removal when panels close or list items are removed, pressed buttons sinking into the paper, smooth halftone shadow on card hover), an "Анимации" switch in settings saved in config, and the debug variables POLKA_DEV_ANIM and POLKA_DEV_ANIM_FREEZE.

Read the task file fully first, then CONTRIBUTING.md, crates/polka/ui/theme.slint, crates/polka/ui/widgets.slint (PaperPanel, TitleCard, Btn, TabItem), crates/polka/ui/app.slint, crates/polka/ui/screens/home.slint, crates/polka/ui/comments.slint, crates/polka/ui/doc.slint, crates/polka-core/src/config.rs, crates/polka/src/gui/theme.rs and settings.rs.

Hard constraints: no transform-rotation and no scale (the software renderer used for screenshots cannot draw them); animate only x, y, width, height, opacity, clip, gradients, Path and drop-shadow. Nothing may delay a click. Expressive and Site looks must not change at all.

You may change: crates/polka/ui/** (except fonts/), crates/polka/src/gui/**, crates/polka-core/src/config.rs (field `animations` with a test), tools/mock-api/README.md. Nothing else. No new dependencies.
The machine is shared: run every cargo command as `nice -n 19 env CARGO_BUILD_JOBS=4 cargo ...`, one heavy command at a time. Your sandbox cannot open sockets or a display, so skip screenshots, video and the mock server; I record frames and video myself.
Code comments in plain natural Russian. Never use the em dash U+2014.
</task>
<done_when>
Everything in the task file's "Что сделать" list is implemented; `cargo fmt --all` clean; `cargo clippy --workspace --all-targets -- -D warnings` passes; `cargo test --workspace` passes except tests that need sockets in your sandbox (name them); `cargo build -p polka` passes. Run them yourself.
</done_when>
<autonomy>
Make reversible assumptions yourself and list them. Do not commit, do not push.
</autonomy>
<report>
Brief: files changed, how each animation is built and wired, commands and results, assumptions, anything skipped and why.
</report>
