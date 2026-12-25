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
- The timed windows are kept in a separate file, `state.toml`. If it is damaged, or if one of its windows is impossible, there are no windows. After the user closes a window, the app must save this file before it enforces the policies again. If the app stops before the save, a restart in the same boot opens the window again until its original end. If the save fails, the app must say so and try again. The answer to `pastegate close` says whether the end is saved.

Ready-made presets: *From iPhone only* (default), *To iPhone only*, *Ask both ways*, *Everything*, *Nothing*. A preset sets the two default policies and leaves the rules and the other settings alone.

## Parts

All Rust, in one Cargo workspace:

| Crate | Contents |
| --- | --- |
| `pastegate-core` | Configuration, rules, the decision state machine and its clock. No macOS calls, so every decision has a test on any system. |
| `pastegate-macos` | The clipboard and the two gates of Universal Clipboard. |
| `pastegate` | The menu bar app and the `pastegate` command, in one binary. The part that connects the decisions to macOS uses traits, so its tests run with a made-up clipboard, phone and clock. |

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
- **Keep incoming blocked (strict mode, not built yet):** the gate stays closed, so nothing can be pasted before approval. PasteGate cannot say what arrived, and approval must come while the other device still offers the item, 120 s by default on a Mac.
- **Read the types of every arrival.** If nothing reads them, macOS ignores later arrivals.

### What PasteGate does

**Outgoing.** The gate is closed all the time while PasteGate runs, also under `always`. For each allowed copy, PasteGate opens the gate, writes the same content again, waits 0.3 seconds and closes the gate. The gate is also open during the write. That takes milliseconds, but when macOS is slow it can take up to 3 seconds more. Then PasteGate gives up and closes the gate. So the gate is open for up to 3.3 seconds, but only if macOS saves the setting that closes it. If that fails, PasteGate tries once more at once and then every second. The gate can stay open for all that time, and PasteGate shows that outgoing copies are not protected. So a password stays back even under `always`, and an earlier clipboard that comes back is never offered.

**Incoming.** The gate is open only while some incoming copy could be allowed: by the policy, a timed window or a rule. macOS puts an arrival on the clipboard before anybody can decide. PasteGate then takes it off if it must not cross yet, and puts the earlier clipboard back. A blocked arrival is removed without a download. A held one is downloaded, kept in memory and delivered after a yes.

**Waiting times.** These follow from the measurements below:

- An allowed share starts 2 seconds after the last change of the clipboard. Until then, the user can cancel it, and a newer copy replaces it.
- A pause, a reset or a quit puts the settings back 2.5 seconds after the last change of the clipboard. Until then the outgoing gate stays closed. If a copy arrives at that moment, the gate closes again and the wait starts again.
- Before that, a pause, a reset or a quit waits for each write that macOS has not finished, because the earlier clipboard is only in memory. It also finishes the work that has started, and it still delivers an incoming copy that the user let in. If all this takes longer than 45 seconds, macOS hangs, and a quit goes on without it.
- PasteGate counts as paused only when both settings are back. Until then it tries again every second and shows the problem. A quit gives up after 5 seconds, and `pastegate reset` can put the setting back later.
- If macOS takes no new write, a removal of an incoming copy is tried again after 1 second, and then at longer intervals up to 8 seconds.
- At every start, the outgoing gate closes before anything else. This repairs a gate that a killed process left open.
- PasteGate checks both gates every second and closes one that another program opened.
- An allowed incoming copy is delivered only over the clipboard that PasteGate knows. If a newer copy came after the approval, that one stays, and PasteGate says that the allowed one was not delivered.

**Access to the clipboard.** PasteGate reads the content of a copy only when it needs it: to share it, to hold it, to check a text pattern or to put it back later. With the default preset and no rules, it reads no content. Newer versions of macOS can ask the user, or refuse, when an app reads the clipboard. In both cases PasteGate shows the problem and the copy does not cross. It never causes the prompt by itself in the state in which each read shows one.

AppKit keeps one clipboard object for the whole process, and two threads that use it together crash the process. All access takes turns behind one lock. The change count does not need the lock, so the app notices a new copy even during a slow download.

### Measured limits

Measured between two Macs with macOS 26:

- `useractivityd` looks at a new copy for up to 2 seconds. A gate that opened directly after a blocked copy let it cross in half a second. With the wait of 2.5 seconds, it did not cross in the 10 seconds after the quit.
- `useractivityd` changes its offer at most once a second. A share that follows another change sooner than that can be lost without an error. macOS does not confirm that a share arrived.
- While macOS downloads a remote item, it accepts no write to the clipboard. This can take 30 seconds. The menu keeps working and shows the wait.

### What PasteGate cannot prevent

- An incoming copy can be pasted for a moment, until PasteGate has taken it off the clipboard. For a held copy this lasts until its download ends.
- A copy made while the gate is open for another one can cross. That is 0.3 seconds plus the time of the write, so up to 3.3 seconds when macOS is slow, and longer when macOS does not save the setting that closes the gate. PasteGate takes the copy back and shows a warning, also when that worked, because a device that already read the copy keeps it.
- The warning can be missing. PasteGate looks at the clipboard once, after the share. If an incoming copy or an empty clipboard has already replaced the exposed copy by then, PasteGate cannot tell that there was one. If there were several, it reports only the last one. If the gate does not close, PasteGate reports that outgoing copies are not protected instead.
- Another setting can keep the outgoing gate open, for example a value for this Mac only or a managed profile. It wins over the value that PasteGate writes. Then macOS can offer every copy to the other devices, also under `never`, and PasteGate cannot stop that. It reads each setting back, so it sees this. The icon shows an error, and the menu, `pastegate status` and `pastegate check` say that outgoing copies are NOT protected. PasteGate tries again every second. The way out is to remove the other setting or to switch off Universal Clipboard.
- If the process is killed in that time, the outgoing gate stays open until the next start.
- After a kill at any other time, the outgoing gate stays closed until the next start or `pastegate reset`.
- macOS cannot check the clipboard and write to it in one step, and no app can lock it. So each write of PasteGate, to share, to put back or to deliver, has a gap. It lasts a few microseconds, and longer when macOS makes the write itself wait. Another copy can come at two moments:
  - **Between the check and the clearing.** That copy is lost, and PasteGate does not report it. The clipboard has what PasteGate wrote: the shared copy, the earlier one or the allowed one.
  - **Between the clearing and the content.** macOS then refuses the content of PasteGate, so the newer copy stays as it is. If it came from another device and must not cross, PasteGate takes it off and puts back what its own write had taken away.
  - In both cases nothing crosses that was not allowed, except a copy made while the gate is open for a share, as above. A blocked arrival never comes back.
- The clipboard is empty after a removed arrival when the earlier content is not known:
  - macOS refused the read.
  - The arrival replaced a copy before PasteGate read it. PasteGate reads a new copy after about a quarter of a second, and later if it still works on something else.
  - Two copies came within a tenth of a second, for example from two devices. PasteGate looks at the clipboard that often, so it sees only the last one and cannot tell what the first one was.
  - The earlier content came from another device, and it stayed because of the policy, a timed window, a rule or a pause. PasteGate does not download such an item.
  - The earlier content came from another device before PasteGate started.
- The clipboard is also empty when macOS clears it for a write of PasteGate and then refuses the content for no known reason.
- At a start and after a resume, PasteGate decides about the content on the clipboard. If it came from another device and must not cross, PasteGate removes it.
- The source app is the app in front at the time of the copy. A copy made by a program in the background gets the wrong name.
- A file promise, which an app delivers only on this Mac, is not shared.
- Other data that an app delivers only later can be lost when a copy is written again.

### Other limits

- Apple can remove or change these keys in any update. PasteGate checks itself after a macOS update and says so when a gate cannot be confirmed.
- PasteGate puts both keys back as it found them when it pauses or quits, which returns Universal Clipboard to normal. A key that was not there is deleted. A `reset` command does the same after a crash.
- PasteGate changes the settings of another process, so it is not sandboxed and is not planned for the App Store.
- Not tested yet: an iPhone as the other device, and macOS 27.
- Not measured: whether a copy made on the other device while the incoming gate was closed arrives when the gate opens.

## The command

`pastegate --help` lists the commands. They talk to the running app. `reset` and `check` also work without it.

The app listens on a Unix socket in its folder. The folder and the socket belong to the user, and no other user can open them.

A menu item is about the copy that the menu showed. If a newer copy came while the menu was open, *Share Now*, *Accept Now* and *Cancel* do nothing and say so.

`reset` and `check` take the lock of the app before they change a setting, so the app cannot start in the middle.

`check` tells what it really knows. That a gate is closed means that the setting is there and that this macOS knows its name. Only a copy to another device shows that the gate works, and `check` says so.

## Signature

The release workflow signs the app with a Developer ID, and Apple notarizes it. `scripts/build-app.sh` alone signs ad hoc, so macOS can ask again for permissions after each build of your own.

## Not there yet

- Hotkeys and a strict incoming mode, which closes the incoming gate until the user opens it. Both need new keys in the configuration.
