<task>
Goal: implement docs/tasks/12-themes-screens.md in this repo (Rust + Slint 1.19 desktop client "Polka"): bring all remaining screens (screens/catalog.slint, screens/title.slint and screens/title_extras.slint with all tabs, comments.slint, controls of screens/reader.slint and screens/ranobe.slint, full-screen text doc.slint and rich.slint, screens/library.slint, screens/downloads.slint, screens/settings.slint; all under crates/polka/ui) to the three looks `expressive`, `screentone` and `site`, replace std-widgets with our own widgets in all three looks, and colour the Expressive title page from the cover.

Read the task file fully first, then CONTRIBUTING.md, the section «Оформления окна» in docs/architecture.md, crates/polka/ui/theme.slint, crates/polka/ui/widgets.slint (Field is drawn only for the site look, expressive and screentone still wrap std LineEdit; it already has PageScrollView, Btn, Chip, TabBar, TabItem, Tag, Halftone, ScoreBadge, LinkText, Cover, TitleCard, ListFooter, CardGrid, SectionTitle, Heading, Dim, Card, Divider, StatusPane, Icon, Field, IconBtn, Toast, FormRow, RowItem, RowList, StripArrow, CardStrip, TextTab, PaperPanel), crates/polka/ui/nav.slint, crates/polka/ui/screens/home.slint (finished reference screen for all three looks) and crates/polka/ui/screens/settings.slint (SettingsSwitch and SettingsComboBox are local site-styled wrappers; move such controls into widgets.slint as the shared Toggle and Select). Reference mockups: docs/tasks/themes/expressive.html, docs/tasks/themes/screentone.html; site measurements in docs/tasks/14-theme-site.md and PNGs in /home/uwu/.cache/polka-site-ref/ (read-only).

Work screen by screen in this order and keep the build green after each: shared widgets (finish Field for expressive and screentone; add TextArea, Select, Check, Toggle, Progress, Loading), catalog, title + title_extras, comments, doc/rich, reader, ranobe, library, downloads, settings. The Expressive cover colours: compute the seed with polka_core::palette::seed_from_rgba in the image decode thread for the title cover, call App::set_theme_seed when the title cover arrives, and return to DEFAULT_SEED when leaving the title, its reader and its comments.

You may change: crates/polka/ui/** (except fonts/), crates/polka/src/gui/**. Do not touch crates/libsocial, polka-core (except reading palette), docs/, fonts. No new dependencies. The home screen and the shell must look exactly as now.

The machine is shared: run every cargo command as `nice -n 19 env CARGO_BUILD_JOBS=4 cargo ...`, one heavy command at a time. Your sandbox cannot open sockets or a display, so skip screenshots and the mock server; screenshots are taken outside after you finish.
Code comments in plain natural Russian. Never use the em dash U+2014.
</task>
<done_when>
Every item of the task file's «Экраны» list and the widget table is implemented; no file under crates/polka/ui imports LineEdit, ComboBox, CheckBox, Switch, TextEdit, TabWidget, ProgressIndicator or Spinner from std-widgets any more (ScrollView, ListView and Palette may stay); `cargo fmt --all` clean; `cargo clippy --workspace --all-targets -- -D warnings` passes; `cargo build -p polka` passes; `cargo test --workspace` passes except tests that need sockets in your sandbox (name them). Run them yourself.
</done_when>
<autonomy>
Make reversible assumptions yourself and list them. Do not commit, do not push. If the work is too big for one run, finish whole screens, keep the build green, and list exactly which screens remain.
</autonomy>
<report>
Brief: files changed per screen, new widgets, commands and results, assumptions, what remains.
</report>
