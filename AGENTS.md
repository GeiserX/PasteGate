# PasteGate: agent notes

PasteGate is a macOS menu bar app that puts a separate rule on each direction of Universal Clipboard. The code
follows [docs/DESIGN.md](docs/DESIGN.md). Read it before you change anything, and change it in the same pull
request when the behaviour changes.

## Layout

- `crates/pastegate-core`: configuration, rules and the decision engine. No macOS calls, so its tests run anywhere.
- `crates/pastegate-macos`: the clipboard and the two gates of Universal Clipboard.
- `crates/pastegate`: the menu bar app and the `pastegate` command, in one binary.
- `scripts/build-app.sh`: builds `PasteGate.app` for Apple silicon and Intel, signed ad hoc.
- `.github/workflows/release.yml`: a `v*` tag builds the app, signs it with the Developer ID, has Apple notarize it and
  publishes the release. The notes come from the `CHANGELOG.md` entry of that version, so write the entry before the tag.
- `scripts/render-images.sh`: renders the app icon and the social preview from `docs/images/icon.svg` and `banner.svg`.

## Build and test

```bash
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
scripts/build-app.sh                                    # target/app/PasteGate.app
cargo run -p pastegate --example screens -- FOLDER      # pictures of the real windows, with made-up data
```

- The normal tests use private clipboards and private settings.
- `crates/pastegate-macos/tests/live.rs` changes the real clipboard and the real settings of two Macs. Its tests are
  ignored by default. Run them only when nobody uses either Mac.
- `rust-version` in `Cargo.toml` is a promise. CI builds with that version too.

## Rules

- **When in doubt, a direction stays closed.** A missing fact, an invalid file or a failed write never opens one.
- **Never set the `UASharedPboard*` keys by hand** or from a script on a Mac that somebody uses. A forgotten value
  switches off part of Universal Clipboard with no visible sign. `pastegate reset` restores only what
  PasteGate itself changed, so it does not repair a value that was set by hand.
- Clipboard contents never go into a log, a file, a test fixture or an issue. The app makes no network connections.
- `pastegate-core` and `pastegate-macos` hold no user interface, and only `pastegate-macos` touches the gates.
- Limits are documented, never hidden. A new one goes into "What PasteGate cannot prevent" in the design.

## How changes land

- Every change lands through a pull request with a green `ci-ok`. Never a draft, never a force push.
- Conventional commits. Actions are pinned to a commit SHA. A new job in `ci.yml` goes into
  the `needs` of `ci-ok`, and the list of results that `ci-ok` compares gets one more `success`.
- No AI attribution anywhere: no `Co-Authored-By` trailers and no "Generated with" lines.
- `bd` (Beads) is the maintainer's task tracker, and its data is not in this repository. Contributors use GitHub issues.
