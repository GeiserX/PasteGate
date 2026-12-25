# User journeys

How a person installs PasteGate and uses it, tested as a user would, with the evidence of what happened.

This is a living report. Each run updates it. The last run is below.

## Last run

- Date: 2026-12-25
- Commit walked: `be7b113` (v0.1.0, the first release)
- Rig: two Macs on one iCloud account.
  - **Mac under test** — a Mac mini running PasteGate from the Homebrew cask.
  - **Other device** — a second Mac mini, signed into the same iCloud account, with Bluetooth on and Wi-Fi active, running no PasteGate. It stands in for an iPhone. PasteGate puts its rule on the local clipboard whatever the other device is, so a second Mac exercises the same path an iPhone would. A real iPhone is still not tested (see *What an agent cannot judge*).
  - macOS 26.6.1 on both. Universal Clipboard carried a copy across in about 2 to 5 seconds.
- Method: each test used short random strings. One Mac set a known string; the other copied a different known string; the clipboard itself carried the proof, read once every 2 seconds with a timestamp. Where a result had to mean "the rule blocked it", the same direction was first shown to deliver, so a quiet link could not be mistaken for a block.

## Surfaces

| Surface | Entry point | Tested |
| --- | --- | --- |
| Install (cask) | `brew install --cask geiserx/pastegate/pastegate` | yes |
| Install (zip) | the notarized zip from the release | no — not walked this run |
| Command line | `pastegate` (status, set, preset, open, close, pause, resume, reset, check) | yes |
| Menu bar settings window | the icon in the menu bar | no — needs a person (see below) |
| Docs | README, `docs/DESIGN.md` | read |

## Journeys

| Journey | Goal in the person's words | Outcome | First useful result |
| --- | --- | --- | --- |
| Install | "I have PasteGate on my Mac" | done | under a minute |
| Readiness | "I can tell it works on my Mac" | done — `pastegate check` reported macOS knows both settings, Universal Clipboard is not switched off, and both directions can be set and read back | seconds |
| Accept from the other device | "A copy from my phone lands on my Mac" | done — the other Mac's string arrived and stayed | about 2 seconds after the copy |
| Hold back the other device | "A copy from my phone does not land" | done — the string never arrived across the arrival window (the copy plus the 2-to-5-second carry), and delivery resumed the moment the rule allowed it again | — |
| Share to the other device | "A copy on my Mac reaches my phone" | done — the Mac's string reached the other device | about 4 seconds after the copy |
| Keep a copy on my Mac | "A copy on my Mac does not leave" | done — the string never reached the other device, while the same path delivered a minute earlier | — |
| Recover | "I can put macOS back to normal" | done — `pastegate reset` reported the macOS settings are back; uninstall was clean | seconds |
| Change the settings in the window | "I set the rules by clicking" | not reached — needs a person (see below) |

### The rule for each direction (the main job)

Each direction was tested both ways, with a live check that the link worked, so a block means the rule and not a dead link.

- **Incoming = always:** the other Mac copied a string at 16:05:03; the Mac under test showed its own string until 16:05:03 and then the new string from 16:05:05, and kept it. Delivered.
- **Incoming = never:** the other Mac copied its string at 16:06:46 and held it for 90 seconds. Universal Clipboard carries a copy across in 2 to 5 seconds (the rig notes above), so the arrival window was about 16:06:48 to 16:06:51. The Mac under test watched from 16:06:32 to 16:07:53 — from 14 seconds before the copy to 67 seconds after it, which covers that whole arrival window with wide margin (the last 23 seconds of the 90-second hold were past the window and not watched). The string never showed across the watched interval, not even for one reading. Blocked. A delivery was shown on this same direction one minute before (16:05) and one minute after (16:09:11), so the link was alive on both sides of the block.
- **Outgoing = always:** the Mac under test copied a string at 15:52:12; the other Mac showed it from 15:52:16 and kept it. Delivered.
- **Outgoing = never:** the Mac under test copied a fresh string at 15:54:11 while the other Mac watched from 15:53:50 to 15:54:53. The other Mac never showed it. Blocked. The same direction had delivered about a minute before, so the link was alive.

## Findings

No defect was found in any surface that was tested. Nothing to fix.

One note, about the test machine and not the product: when the app is started over a remote shell on an unattended Mac, macOS leaves the app stopped, because it inherits the shell's process group; a `kill -CONT` starts it. A person who opens the app from Finder or `open -a` at their own Mac does not meet this. It is recorded here only so a future automated run does not read it as a hang.

## What held

The install from the cask, the readiness check, the four direction rules, and recovery all did what the README promises, on the commit above, with the evidence shown.

## Unverified areas

- **The settings window.** The menu bar window could not be opened or photographed over a remote shell: macOS refused the screen (`screencapture`: "could not create image from display"), and a click on the menu bar needs a permission that only a person at that Mac can grant. Only the command line was exercised. So this run does not show that the window itself shows or changes the rules; it shows that the rules work.
- **One trial each.** Each of the four direction rules was tested once, guided by hand, not as a blind walk. A blind walk was not run because notes about this project travel with the test accounts, which would color it.
- **The short gaps the design already warns about.** The clipboard was read every 2 seconds. That cannot catch the brief window the design describes: the roughly one-third of a second while an outgoing copy is shared, or the moment an incoming copy can sit before it is held under *ask*, *delay*, *manual* or a rule. These were not pushed.
- **One macOS version, plain text only.** macOS 26.6.1, short text strings. Other versions, other content kinds, rules, timed windows and the *ask*, *delay* and *manual* policies were not walked.

## What an agent cannot judge

- Whether a **real iPhone** behaves the same as the second Mac used here. The README says this too.
- How the menu bar window **feels** to use, and whether it reads well with a **real screen reader** or at large text sizes.
- Anything that needs **real devices** in a room together over time.

## For your own walk

Tell us where you paused, guessed, waited, or saw a result you did not trust.
