# Contributing

1. `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`
   (integration tests need a built `target/debug/fileserver`: `cargo build`).
2. Run the UI checks: `impeccable detect assets/index.html desktop/index.html`.
3. Commit as configured in your global git config; do not add co-author trailers.
4. Update `CHANGELOG.md` under "Unreleased", and keep docs in `docs/` in sync
   with API/flag changes.

Layout: `src/` server + `src/search/` AI search, `src/bin/deskapp.rs` desktop
shell, `src/bin/fsclient.rs` CLI, `assets/` phone UI, `desktop/` desktop UI,
`docs/architecture/` architecture and API reference.
