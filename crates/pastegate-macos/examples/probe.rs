//! A tool for manual tests. It reads one command per line and prints one line
//! starting with `=` for each. It never prints clipboard contents.
//!
//! ```text
//! cargo run -p pastegate-macos --example probe
//! ```
//!
//! | Command | What it does |
//! | --- | --- |
//! | `status` | both gates and the main switch |
//! | `gate in\|out open\|closed` | sets one gate |
//! | `reset` | takes back what PasteGate set |
//! | `current`, `access` | what is on the clipboard, and whether it may be read |
//! | `text T`, `share T`, `withdraw` | writes, shares or takes back a transient text |
//! | `interrupt T1 T2` | shares T1 while another app copies T2 |
//! | `big N` | writes N bytes of text |
//! | `image` | writes a transient picture of 1 pixel |
//! | `content` | the types and sizes of what is on the clipboard now |
//! | `has T SECONDS` | waits for exactly this text: `yes` or `no` |
//! | `arrival SECONDS` | waits for a remote arrival and reads only its types |
//! | `hold SECONDS MS` | waits for a remote arrival and holds it, with a read timeout |
//! | `deliver` | puts the held item on the clipboard |
//! | `save`, `restore` | keeps the clipboard, and puts it back behind a closed outgoing gate |
//! | `watch SECONDS` | prints every change |
//!
//! At the end of the input it does `restore` and `reset`.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(target_os = "macos")]
mod mac {
    use std::error::Error;
    use std::io::{BufRead, stdin};
    use std::thread;
    use std::time::{Duration, Instant};

    use pastegate_macos::{
        Change, Clipboard, Direction, Gate, Gates, Item, Origin, QUIET_TIME, ReadOptions, Snapshot,
        Watcher,
    };

    type Answer = Result<String, Box<dyn Error>>;

    /// One pixel.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0xd, 0xa, 0x1a, 0xa, 0x0, 0x0, 0x0, 0xd, 0x49, 0x48, 0x44, 0x52,
        0x0, 0x0, 0x0, 0x1, 0x0, 0x0, 0x0, 0x1, 0x8, 0x6, 0x0, 0x0, 0x0, 0x1f, 0x15, 0xc4, 0x89,
        0x0, 0x0, 0x0, 0xd, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f,
        0x0, 0x5, 0x0, 0x1, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x0, 0x0, 0x0, 0x0, 0x49, 0x45, 0x4e,
        0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    struct Probe {
        clipboard: Clipboard,
        gates: Gates,
        saved: Option<Snapshot>,
        held: Option<Snapshot>,
    }

    pub fn main() {
        let mut probe = Probe {
            clipboard: Clipboard::general(),
            gates: Gates::new(),
            saved: None,
            held: None,
        };
        for line in stdin().lock().lines().map_while(Result::ok) {
            let words: Vec<&str> = line.split_whitespace().collect();
            match probe.run(&words) {
                Ok(answer) => println!("= {answer}"),
                Err(error) => println!("= error: {error}"),
            }
        }
        // The end of the process would also end a write that still waits for a
        // download, so try again until one is done.
        let end = Instant::now() + Duration::from_secs(40);
        while probe.saved.is_some() && Instant::now() < end {
            let restored = probe.restore();
            eprintln!("restore: {restored:?}");
            if restored.is_err() {
                thread::sleep(Duration::from_secs(1));
            }
        }
        for direction in Direction::ALL {
            eprintln!("reset {direction}: {:?}", probe.gates.reset(direction));
        }
    }

    impl Probe {
        fn run(&mut self, words: &[&str]) -> Answer {
            let options = ReadOptions::default();
            Ok(match *words {
                ["status"] => format!("{:?}", self.gates.status()),
                ["access"] => format!("{:?}", self.clipboard.access()),
                ["current"] => format!("{:?}", self.clipboard.current()),
                ["gate", direction, gate] => {
                    let direction = match direction {
                        "in" => Direction::Incoming,
                        "out" => Direction::Outgoing,
                        _ => return Err("in or out".into()),
                    };
                    let gate = match gate {
                        "open" => Gate::Open,
                        "closed" => Gate::Closed,
                        _ => return Err("open or closed".into()),
                    };
                    self.gates.set(direction, gate)?;
                    format!("{direction} {gate}")
                }
                ["reset"] => {
                    let [incoming, outgoing] = Direction::ALL.map(|d| self.gates.reset(d));
                    format!("incoming {:?}, outgoing {:?}", incoming?, outgoing?)
                }
                ["text", text] => format!("{:?}", self.clipboard.write(&transient(text))?),
                ["big", bytes] => {
                    let text = "PasteGate test. ".repeat(bytes.parse::<usize>()?.div_ceil(16));
                    format!("{:?}", self.clipboard.write(&transient(&text))?)
                }
                ["image"] => {
                    let picture = Snapshot::new(vec![
                        Item::new()
                            .with("public.png", PNG)
                            .with("org.nspasteboard.TransientType", ""),
                    ]);
                    format!("{:?}", self.clipboard.write(&picture)?)
                }
                ["content"] => {
                    let change = self.clipboard.current();
                    let content = self.clipboard.snapshot(change.count, options)?;
                    let origin = change.origin;
                    format!("{origin:?} {:?} {content:?}", content.kind())
                }
                ["share", text] => {
                    let shared = transient(text);
                    let start = Instant::now();
                    let report = self.clipboard.share(
                        &self.gates,
                        self.clipboard.count(),
                        &shared,
                        options,
                    )?;
                    format!("{report:?} in {:?}", start.elapsed())
                }
                ["interrupt", shared, private] => {
                    let private = transient(private);
                    let count = self.clipboard.count();
                    // Past the wait of the share, so the gate is open.
                    thread::sleep(QUIET_TIME);
                    let user = thread::spawn(move || {
                        thread::sleep(Duration::from_millis(150));
                        Clipboard::general().write(&private)
                    });
                    let report =
                        self.clipboard
                            .share(&self.gates, count, &transient(shared), options)?;
                    user.join().map_err(|_| "the other app failed")??;
                    format!("{report:?}")
                }
                ["withdraw"] => format!("{:?}", self.clipboard.withdraw(&self.gates, options)?),
                ["has", text, seconds] => {
                    let end = Instant::now() + Duration::from_secs(seconds.parse()?);
                    let mut found = false;
                    while !found && Instant::now() < end {
                        thread::sleep(Duration::from_millis(100));
                        let now = self.clipboard.snapshot(self.clipboard.count(), options);
                        found = now.is_ok_and(|now| now.text() == Some(text));
                    }
                    let origin = self.clipboard.current().origin;
                    format!("{} {origin:?}", if found { "yes" } else { "no" })
                }
                ["arrival", seconds] => {
                    format!("{:?}", self.arrival(Duration::from_secs(seconds.parse()?))?)
                }
                ["hold", seconds, timeout] => self.hold(
                    Duration::from_secs(seconds.parse()?),
                    Duration::from_millis(timeout.parse()?),
                )?,
                ["deliver"] => {
                    let written = use_up(&mut self.held, "nothing is held", |held| {
                        Ok(self.clipboard.deliver(self.clipboard.count(), held)?)
                    })?;
                    format!("{written:?}")
                }
                ["save"] => {
                    let count = self.clipboard.count();
                    let saved = self.clipboard.snapshot(count, options)?;
                    let answer = format!("{} bytes, {:?}", saved.size(), saved.losses());
                    self.saved = Some(saved);
                    answer
                }
                ["restore"] => self.restore()?,
                ["watch", seconds] => {
                    let interval = Duration::from_millis(250);
                    let _watcher = Watcher::start(self.clipboard.clone(), interval, |change| {
                        println!("{change:?}");
                    })?;
                    thread::sleep(Duration::from_secs(seconds.parse()?));
                    "done".to_owned()
                }
                _ => return Err("unknown command".into()),
            })
        }

        fn arrival(&self, wait: Duration) -> Result<Change, Box<dyn Error>> {
            let end = Instant::now() + wait;
            let before = self.clipboard.count();
            loop {
                let change = self.clipboard.current();
                if change.count != before && change.origin == Origin::Remote {
                    return Ok(change);
                }
                if Instant::now() > end {
                    return Err("nothing arrived".into());
                }
                thread::sleep(Duration::from_millis(20));
            }
        }

        fn hold(&mut self, wait: Duration, timeout: Duration) -> Answer {
            let arrival = self.arrival(wait)?;
            let options = ReadOptions {
                timeout,
                ..ReadOptions::default()
            };
            let start = Instant::now();
            let held = self
                .clipboard
                .hold(&arrival, self.saved.as_ref(), options)?;
            let answer = format!("{:?} -> {held:?} in {:?}", arrival.types, start.elapsed());
            self.held = held.item.ok();
            Ok(answer)
        }

        fn restore(&mut self) -> Answer {
            let written = use_up(&mut self.saved, "nothing is saved", |saved| {
                self.gates.set(Direction::Outgoing, Gate::Closed)?;
                Ok(self.clipboard.write(saved)?)
            })?;
            // The daemon must find the gate closed when it looks at the new
            // copy, or the restored copy goes to the other devices.
            thread::sleep(QUIET_TIME);
            Ok(format!("{written:?}"))
        }
    }

    /// Runs `work` with the value and drops the value only after a success. It can
    /// be the only copy, and a write that failed or still waits can need it again.
    fn use_up<T, R>(
        slot: &mut Option<T>,
        missing: &str,
        work: impl FnOnce(&T) -> Result<R, Box<dyn Error>>,
    ) -> Result<R, Box<dyn Error>> {
        let done = work(slot.as_ref().ok_or(missing)?)?;
        *slot = None;
        Ok(done)
    }

    #[cfg(test)]
    #[test]
    fn a_failure_keeps_the_only_copy() {
        use pastegate_macos::Error::WriteStillRunning;

        let mut slot = Some("copy");
        assert!(
            use_up(&mut slot, "missing", |_| Err::<(), _>(
                WriteStillRunning.into()
            ))
            .is_err()
        );
        assert_eq!(slot, Some("copy"));
        assert!(use_up(&mut slot, "missing", |_| Ok(())).is_ok());
        assert_eq!(slot, None);
    }

    /// Marked, so clipboard managers do not store it.
    fn transient(text: &str) -> Snapshot {
        Snapshot::new(vec![
            Item::new()
                .with("public.utf8-plain-text", text)
                .with("org.nspasteboard.TransientType", ""),
        ])
    }
}
