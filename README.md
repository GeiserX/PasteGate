<p align="center">
  <img src="docs/images/banner.svg" alt="PasteGate: a rule for every copy, each way" width="100%">
</p>

<h1 align="center">PasteGate</h1>

<p align="center">
  <a href="https://github.com/GeiserX/PasteGate/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/GeiserX/PasteGate/ci.yml?branch=main&style=flat-square&label=CI" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/GeiserX/PasteGate?style=flat-square" alt="License"></a>
</p>

Apple's Universal Clipboard is all or nothing: while it is on, what you copy on your Mac is offered to your iPhone, and the other way round. PasteGate is a macOS menu bar app that puts a separate rule on each direction, so the phone can paste to your Mac while your Mac shares nothing back.

<p align="center">
  <img src="docs/images/settings.png" alt="PasteGate settings: a policy for each direction and a list of rules" width="640">
</p>

> **Status: first release.** We measured it between two Macs with macOS 26. An iPhone as the other device is not tested yet.

## Features

- A policy for each direction: always, never, ask, after a delay, or only by hand
- Rules by app, kind of content, size or text pattern; the first match decides
- Timed windows that open a direction for some minutes, and then the earlier policy applies again
- Content that a password manager marks as concealed is not shared, unless you switch that protection off (one short gap is under [Good to know](#good-to-know))
- Presets such as *From iPhone only* and *Ask both ways*
- A `pastegate` command for scripts, with `status --json`
- No network connections, no accounts and no clipboard history

## Quick start

You need macOS 13 or later, on Apple silicon or Intel.

```bash
brew install --cask geiserx/pastegate/pastegate
open -a PasteGate
```

Without Homebrew, download the zip from the [latest release](https://github.com/GeiserX/PasteGate/releases/latest) and move `PasteGate.app` to your Applications folder. The app is signed with a Developer ID and notarized by Apple.

An icon appears in the menu bar. PasteGate starts with *From iPhone only*: copies from your other devices arrive, and copies from this Mac stay here. When you quit, macOS gets its own settings back.

Homebrew also installs the `pastegate` command. With the zip, the command is inside the app. To call it by name in this terminal, run `alias pastegate=/Applications/PasteGate.app/Contents/MacOS/pastegate`.

### Build it yourself

You need the Xcode command line tools and Rust 1.89 or later from [rustup](https://rustup.rs).

```bash
git clone https://github.com/GeiserX/PasteGate.git && cd PasteGate
rustup target add aarch64-apple-darwin x86_64-apple-darwin
scripts/build-app.sh && open target/app/PasteGate.app
alias pastegate="$PWD/target/app/PasteGate.app/Contents/MacOS/pastegate"
```

## Good to know

- macOS puts an incoming copy on the clipboard before any app can decide. It can be pasted for a moment, until PasteGate takes it off.
- While PasteGate shares one copy, the way out is open for about a third of a second, or a few seconds when macOS is slow. Another copy made in that time can cross too, even a concealed one, and a device that read it keeps it.
- PasteGate uses two undocumented macOS settings. Apple can change them in any update, and `pastegate check` tests what can be tested on your Mac.
- After a crash, `pastegate reset` returns Universal Clipboard to normal.

The full list is in [What PasteGate cannot prevent](docs/DESIGN.md#what-pastegate-cannot-prevent).

## Documentation

- [Design](docs/DESIGN.md): policies, rules, the configuration file, how macOS enforces it, and every known limit
- [Security policy](SECURITY.md): how to report a problem in private
- [Changelog](CHANGELOG.md): what each release changed

## Useful tools & discounts

If you care about what leaves your Mac, these tools and discounts pair well with PasteGate:

- **[Raycast](https://raycast.com/?via=sergio-fernandez)** — a macOS launcher with script commands, handy for running `pastegate` from the keyboard; **10% off** Raycast Pro.
- **[AdGuard](https://adguard.com?aid=138805)** — blocks ads and trackers across all apps on your Mac, which covers the network side that PasteGate does not touch.
- **[CashPilot](https://github.com/GeiserX/CashPilot)** — another project by the same author: a self-hosted dashboard that puts idle homelab hardware to work.
- More tools and discounts across GeiserX projects: **[geiserx.github.io/referrals](https://geiserx.github.io/referrals/)**.

<sub>Some links above may be affiliate links — if you use them, the author may earn a small commission at no extra cost to you, which helps keep PasteGate maintained. Direct support: [GitHub Sponsors](https://github.com/sponsors/geiserx) · [Buy Me a Coffee](https://www.buymeacoffee.com/geiser).</sub>

## License

[GPL-3.0-or-later](LICENSE)
