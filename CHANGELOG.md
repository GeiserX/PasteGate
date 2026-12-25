# Changelog

All notable changes to PasteGate are listed here, newest first. Versions follow [Semantic Versioning](https://semver.org).

## [0.1.0] - 2026-12-25

### Install

```bash
brew install --cask geiserx/pastegate/pastegate
```

Or download `PasteGate-0.1.0-macos.zip` from [the release](https://github.com/GeiserX/PasteGate/releases/tag/v0.1.0), unzip it and move `PasteGate.app` to your Applications folder. The app runs on Apple silicon and Intel Macs with macOS 13 or later.

I sign this build with my Developer ID, and Apple notarized it, so Gatekeeper opens it normally.

### The first release

Apple's Universal Clipboard is all or nothing. I wanted to paste from my iPhone on my Mac without offering everything I copy on the Mac to my other devices. PasteGate puts a separate rule on each direction.

- Each direction has its own policy: always, never, ask, after a delay, or only by hand. PasteGate starts with incoming copies allowed and outgoing copies blocked.
- Rules can match the app that a copy leaves from, the kind of content, the size or a text pattern. The first match decides.
- A timed window opens a direction for some minutes. Then the earlier policy applies again.
- Content that a password manager marks as concealed is not shared, unless you switch that protection off. There is one short gap: while PasteGate shares another copy, a concealed copy made at that moment can cross too, and a device that read it keeps it.
- The app lives in the menu bar. The `pastegate` command does the same from a terminal or a script, with `status --json`.
- PasteGate makes no network connections, needs no account and keeps no clipboard history.

### Known limits

- I measured it between two Macs with macOS 26. An iPhone as the other device is not tested yet.
- An incoming copy can be pasted for a moment, until PasteGate takes it off the clipboard.
- PasteGate uses two undocumented macOS settings, and Apple can change them in any update.

The full list is in [What PasteGate cannot prevent](https://github.com/GeiserX/PasteGate/blob/v0.1.0/docs/DESIGN.md#what-pastegate-cannot-prevent).
