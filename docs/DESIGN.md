# PasteGate design

## Goal

We want a separate rule for each direction of Universal Clipboard:

- **Incoming:** something copied on the iPhone (or another device) arrives at this Mac.
- **Outgoing:** something copied on this Mac is offered to the other devices.

The setup we want to work best is *incoming always, outgoing never*.

## Policies

Each direction has one default policy.

| Policy | Meaning |
| --- | --- |
| `always` | The copy crosses at once. |
| `never` | The copy does not cross. |
| `ask` | A prompt asks. No answer before the timeout means no. |
| `delay` | The copy crosses after a set time, unless the user cancels or copies something else. |
| `manual` | The copy crosses only when the user presses the hotkey, the menu item or runs the command. |

A **timed window** sets one or both directions to `always` for N minutes. Then the earlier policy returns. A window survives an app restart, and it ends at its original time.

## Rules

Rules are checked from top to bottom. The first match decides. Without a match, the default for the direction applies. A rule can match on:

- direction
- content kind: text, link, image, file, other
- source app (outgoing only, by bundle id)
- size
- text pattern (regular expression)

Content marked as concealed or transient by the source app, such as a password manager, never crosses. The user can switch off this protection, but only with an explicit setting.

## Order of decision

1. Paused: PasteGate does nothing, and the state it found at start applies.
2. Concealed or transient content: block.
3. First matching rule.
4. Active timed window.
5. Default policy for the direction.

A timed window does not override a rule, so a rule that blocks an app keeps blocking it.

## Configuration

One TOML file, `~/Library/Application Support/PasteGate/config.toml`. The settings window and the command-line tool edit the same file, and PasteGate reloads it when it changes. An invalid file never opens a direction: PasteGate keeps the last valid configuration and shows the error. If there is none, both directions are `never`.

Ready-made presets: *From iPhone only* (default), *To iPhone only*, *Ask both ways*, *Everything*, *Nothing*.

## Parts

All Rust, in one Cargo workspace:

| Crate | Contents |
| --- | --- |
| `pastegate-core` | Configuration, rules, the decision state machine and its clock. No macOS calls, so every decision has a test on any system. |
| `pastegate-macos` | The clipboard, Universal Clipboard and prompts, behind a small trait. |
| `pastegate` | The menu bar app and the `pastegate` command. |

Another language is allowed only for something Rust cannot do.

## Privacy

- No network connections, analytics or accounts.
- PasteGate keeps no clipboard history. An item held for a decision lives in memory only.
- Logs never contain clipboard contents, only the kind, the size and the decision.

## How macOS enforces it

Apple's clipboard daemon, `useractivityd`, reads two settings in the domain `com.apple.coreservices.useractivityd`. They are undocumented. The daemon reads them live, so no restart is needed.

| Direction | Key | Closed | Open |
| --- | --- | --- | --- |
| Outgoing | `UASharedPboardLocalAdvertisementTime` | `0` | key deleted |
| Incoming | `UASharedPboardRemoteAvailableTimeout` | `0` | key deleted |

Measured between two Macs on macOS 26.6.1 and 26.7.4: each key closes its own direction and leaves the other one working.

- **Share one item:** open the outgoing gate, write the content again, wait 0.3 s, close the gate. Another copy made in that time is shared too.
- **Withdraw a shared item:** with the outgoing gate closed, write the content again as a normal copy. A copy marked `currentHostOnly` does not withdraw it.
- **Do not relabel instead of closing the gate.** A normal copy that is marked `currentHostOnly` 0.5 s later can still be pasted on the other device.
- **Hold an incoming item (default):** read the types, download the content into memory, put the earlier clipboard back, then ask. Until that finishes, the item can be pasted: about 60 ms for text and 1.3 s for 1 MB.
- **Keep incoming blocked (strict mode):** the gate stays closed, so nothing can be pasted before approval. PasteGate cannot say what arrived, and approval must come while the other device still offers the item, 120 s by default on a Mac.
- **Read the types of every arrival.** If nothing reads them, macOS ignores later arrivals.

### Limits

- Apple can remove or change these keys in any update. PasteGate checks itself after a macOS update and says so when a gate cannot be confirmed.
- PasteGate deletes both keys when it quits, which returns Universal Clipboard to normal. A `reset` command does the same after a crash.
- PasteGate changes the settings of another process, so it is not sandboxed and is not planned for the App Store.
- Not tested yet: an iPhone as the other device, and macOS 27.
