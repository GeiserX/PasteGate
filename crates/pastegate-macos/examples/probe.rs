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
        Change, Clipboard, Direction, Gate, Gates, Item, Origin, ReadOptions, Snapshot, Watcher,
    };

    type Answer = Result<String, Box<dyn Error>>;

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
        if probe.saved.is_some() {
            eprintln!("restore: {:?}", probe.restore());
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
                    let user = thread::spawn(move || {
                        thread::sleep(Duration::from_millis(150));
                        Clipboard::general().write(&private)
                    });
                    let count = self.clipboard.count();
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
                    let held = self.held.take().ok_or("nothing is held")?;
                    format!("{:?}", self.clipboard.deliver(&held)?)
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
            let saved = self.saved.take().ok_or("nothing is saved")?;
            self.gates.set(Direction::Outgoing, Gate::Closed)?;
            let written = self.clipboard.write(&saved)?;
            // The daemon looks at a new copy for about a second. It must find
            // the gate closed, or the restored copy goes to the other devices.
            thread::sleep(Duration::from_secs(2));
            Ok(format!("{written:?}"))
        }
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
