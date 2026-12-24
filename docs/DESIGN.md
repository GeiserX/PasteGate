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

## Open question

Universal Clipboard has one switch for both directions and no public interface to control them separately. How PasteGate enforces each policy, and its exact limits, is being measured. The result goes here before the first release.
