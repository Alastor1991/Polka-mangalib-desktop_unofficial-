<task>
Goal: fix the two bugs described in docs/tasks/13-library-and-db-lock.md in this repo (Rust + Slint 1.19 desktop client "Polka"): (1) the logged-in library hangs on «Загружаю…» against the mock API, because the mock answers `/api/bookmarks?...` with a catalog page (its route `^/api/(manga|book|anime)` also matches `/api/bookmarks`), and the window never leaves the loading state when a page parses to zero items but reports a next page; (2) a second launch of the window fails with «database is locked».

Read the task file fully first, then CONTRIBUTING.md (rule 5: no account data in fixtures, write bookmark answers by hand following the real response shape), crates/libsocial/src/bookmarks_ext.rs (BookmarkListQuery), crates/polka-core/src/shelf.rs, crates/polka/src/gui/library.rs, tools/mock-api/mock_api.py, crates/polka-core/src/db.rs (Db::open, Db::init).

Before changing the database code, find where the lock error really comes from (which call, which other connection or process holds the write lock) and fix the cause, not the timeout. If a second window must not run, refuse clearly («Полка уже запущена») through a lock file next to the database instead of crashing.

You may change: tools/mock-api/mock_api.py, crates/polka/src/gui/**, crates/polka-core/src/db.rs, crates/polka-core/src/context.rs (where Db::open is called; a lock file for «Полка уже запущена» fits here), crates/polka-core/src/shelf.rs (the next-page decision moved out of gui/library.rs) and any other polka-core module the cause lives in, with tests. Do not use crates/libsocial/tests/fixtures/account_bookmarks.json for the mock (account data). No new dependencies unless the task file allows them.
The machine is shared: run every cargo command as `nice -n 19 env CARGO_BUILD_JOBS=4 cargo ...`, one heavy command at a time. Your sandbox cannot open sockets or a display: write tests that do not need them, and say which checks must be run outside.
Code comments in plain natural Russian. Never use the em dash U+2014.
</task>
<done_when>
Both fixes implemented with tests where possible (the empty-page-with-next case without the window; two Db::open on one file in a row and concurrently); `cargo fmt --all` clean; clippy with `-D warnings` passes; `cargo test --workspace` passes except tests that need sockets in your sandbox (name them). Run them yourself.
</done_when>
<autonomy>
Make reversible assumptions yourself and list them. Do not commit, do not push.
</autonomy>
<report>
Brief: the real cause of each bug, files changed, tests added, commands and results, what must be checked outside the sandbox.
</report>
