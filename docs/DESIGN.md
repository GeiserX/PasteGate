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

A **timed window** sets one or both directions to `always` for N minutes. Then the earlier policy returns. A window lasts 1 minute to 24 hours. It survives an app restart, and it ends at its original time. It does not survive a reboot of the Mac.

- A window covers only copies made while it is open. A copy that was already waiting keeps waiting.
- A window does not cover what is already on the clipboard when PasteGate starts or resumes, because nobody knows when that was copied. The rules and the default decide it.
- A clock set forward past the end closes the window. A clock set back does not extend it: the window also ends when its real length has passed.
- A clock that was set back and an app restart together do not extend it either. The stored window holds the time on the steady clock (see below) when it ends, and the identity of the boot. Without the same boot, nothing shows how much time has passed, so PasteGate drops the window.
- After a restart, PasteGate also drops a stored window when one of the clocks shows a time before the window was opened.

## Waiting copies

Each direction holds at most one copy. Every copy gets a new number, and an answer counts only for the number it was given for.

- A new copy replaces the one that waits in the same direction. The old one does not cross.
- A "yes" that comes after the timeout does nothing. A cancel wins when it comes at the same moment as the end of a delay.
- The hotkey, the menu item and the command release only a copy that waits under `manual`. They do not answer a prompt or shorten a delay.
- When the configuration changes, a waiting copy keeps waiting only if nothing that can decide it changed. That is the default policy for its direction, the rules for its direction with their order, and the setting for concealed content. Otherwise it does not cross, and the user copies again. This also applies to a copy that waits for a missing fact. A new timeout or delay applies to the next copy. A copy that waits for a fact keeps the times that were set when it was made.
- Timeouts, delays and the real length of a window use a steady clock. It does not follow changes to the system time, and it keeps counting while the Mac sleeps.

## Rules

Rules are checked from top to bottom. The first match decides. Without a match, the default for the direction applies. A rule can match on:

- direction
- content kind: text, link, image, file, other
- source app (outgoing only, by bundle id, upper and lower case are the same)
- size
- text pattern (regular expression, for text and links only)

All conditions of a rule must fit.

**Facts that are not known yet.** An incoming copy may first be known only by its content types. If a rule fits so far but needs a fact that is missing, such as the size or the text, the copy is held. No later rule, timed window or default decides in its place. A text pattern needs the content kind too, because an image can come with a text. When the fact arrives, the rules run again. If it never arrives, the copy never crosses. If one condition is known to fail, the rule is skipped, even when other facts are missing. For example, a text pattern never holds an image.

Content marked as concealed or transient by the source app, such as a password manager, never crosses. The user can switch off this protection, but only with an explicit setting. Then the rules and policies decide, as for any other content. Until PasteGate knows whether the content is marked, the copy is held.

## Order of decision

1. Paused: PasteGate does nothing, and the state it found at start applies.
2. No valid configuration was ever read: block.
3. Concealed or transient content: block.
4. First matching rule.
5. Active timed window.
6. Default policy for the direction.

A timed window does not override a rule, so a rule that blocks an app keeps blocking it.

A pause drops the copies that wait. They do not come back on resume. PasteGate never starts paused. After a start and after a resume, PasteGate looks at what is on the clipboard and decides it like a new copy, but no timed window covers it.

## Configuration

One TOML file, `~/Library/Application Support/PasteGate/config.toml`. The settings window and the command-line tool edit the same file, and PasteGate reloads it when it changes. An invalid file never opens a direction: PasteGate keeps the last valid configuration and shows the error. If there is none, both directions are `never`, and a timed window does not open them, because the rules are not known.

```toml
incoming = "always"          # required: always, never, ask, delay or manual
outgoing = "never"           # required
ask_timeout_seconds = 30     # 1 to 3600
delay_seconds = 10           # 1 to 3600
allow_concealed = false      # true lets concealed and transient content through

[[rules]]
direction = "outgoing"       # incoming or outgoing; left out: both
app = "com.example.editor"   # needs direction = "outgoing"
kind = "text"                # text, link, image, file or other
min_bytes = 1                # these sizes are included
max_bytes = 100000
pattern = '\d{6}'
policy = "never"             # required
```

- An unknown key is an error. So is a rule without a condition, and a rule whose conditions exclude each other, such as `kind = "image"` with a `pattern`.
- On the first run PasteGate writes the file with the default preset. If the file disappears later, that counts as an invalid file.
- A write replaces the whole file in one step and keeps the user's comments. Two writers take turns with a lock file, `config.toml.lock`. If `config.toml` is a symbolic link, the lock is next to the real file.
- The timed windows are kept in a separate file, `state.toml`. If it is damaged, or if one of its windows is impossible, there are no windows. After the user closes a window, the app must save this file before it enforces the policies again. If the app stops before the save, a restart in the same boot opens the window again until its original end. If the save fails, the app must say so and try again.

Ready-made presets: *From iPhone only* (default), *To iPhone only*, *Ask both ways*, *Everything*, *Nothing*. A preset sets the two default policies and leaves the rules and the other settings alone.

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
- Logs never contain clipboard contents, only the kind, the size and the decision. The source app is left out too.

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
