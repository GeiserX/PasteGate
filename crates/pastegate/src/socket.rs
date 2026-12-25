//! How the `pastegate` command talks to the running app: a Unix socket in the
//! private folder, one line of JSON each way.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;
use std::{fs, thread};

use serde::{Deserialize, Serialize};

use crate::command::Command;
use crate::controller::Message;
use crate::status::Status;

const LONGEST_LINE: u64 = 4096;
/// The client is on this Mac, so its line is there at once.
const READ_TIME: Duration = Duration::from_secs(2);
/// `reset` waits for the clipboard, and that for a download of 30 seconds.
const ANSWER_TIME: Duration = Duration::from_secs(60);

/// What the app answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct Answer {
    /// Whether it did what was asked.
    pub ok: bool,
    /// For the user.
    pub message: String,
    /// The state after it.
    pub status: Option<Status>,
}

/// Listens. The caller has the lock of the folder, so a socket that is already
/// there belongs to a dead process.
pub fn serve(path: &Path, messages: Sender<Message>) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    // The folder is private, so nobody gets in before the next line.
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    thread::Builder::new()
        .name("pastegate-socket".to_owned())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let messages = messages.clone();
                // Without a thread for it, the client sees a closed connection.
                let _ = thread::Builder::new().spawn(move || serve_one(stream, &messages));
            }
        })?;
    Ok(())
}

fn serve_one(mut stream: UnixStream, messages: &Sender<Message>) {
    if !is_same_user(&stream) {
        return;
    }
    let answer = match read_command(&stream) {
        Ok(command) => carry_out(command, messages),
        Err(error) => Answer {
            ok: false,
            message: error.to_string(),
            status: None,
        },
    };
    let _ = write_line(&mut stream, &answer);
}

fn read_command(stream: &UnixStream) -> io::Result<Command> {
    stream.set_read_timeout(Some(READ_TIME))?;
    let mut line = String::new();
    BufReader::new(stream.take(LONGEST_LINE)).read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

fn carry_out(command: Command, messages: &Sender<Message>) -> Answer {
    let late = || Err("PasteGate did not answer in time".to_owned());
    let gone = || Err("PasteGate is quitting".to_owned());
    let result = if command == Command::Status {
        Ok(String::new())
    } else {
        let (sender, receiver) = channel();
        let reply = Box::new(move |result| drop(sender.send(result)));
        if messages.send(Message::Command(command, reply)).is_err() {
            gone()
        } else {
            receiver
                .recv_timeout(ANSWER_TIME)
                .unwrap_or_else(|_| late())
        }
    };
    let (sender, receiver) = channel();
    let _ = messages.send(Message::Status(Box::new(move |status| {
        drop(sender.send(status));
    })));
    let status = receiver.recv_timeout(READ_TIME).ok();
    // Any other command did its work, so there the state is only an extra.
    let result = if command == Command::Status && status.is_none() {
        late()
    } else {
        result
    };
    let (ok, message) = match result {
        Ok(message) => (true, message),
        Err(message) => (false, message),
    };
    Answer {
        ok,
        message,
        status,
    }
}

/// Sends one command to the running app. `None` when no app runs.
pub fn ask(path: &Path, command: Command) -> io::Result<Option<Answer>> {
    let mut stream = match UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if !is_same_user(&stream) {
        return Err(io::Error::other("another user has the socket"));
    }
    stream.set_read_timeout(Some(ANSWER_TIME + READ_TIME))?;
    write_line(&mut stream, &command)?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    Ok(Some(serde_json::from_str(&line)?))
}

fn write_line(stream: &mut UnixStream, value: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    stream.write_all(&line)
}

/// The file permissions say the same. This also holds if somebody changes them.
fn is_same_user(stream: &UnixStream) -> bool {
    let (mut user, mut group) = (0, 0);
    // SAFETY: the descriptor is open, and both pointers are valid for the call.
    let failed = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut user, &mut group) };
    // SAFETY: the call has no conditions.
    failed == 0 && user == unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::sample;

    #[test]
    fn a_command_gets_its_answer_and_only_this_user_can_connect() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("s");
        assert!(ask(&path, Command::Pause).unwrap().is_none(), "no app");
        // Left by a dead process.
        drop(UnixListener::bind(&path).unwrap());
        assert!(ask(&path, Command::Pause).unwrap().is_none(), "dead app");

        let (messages, inbox) = channel();
        serve(&path, messages).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        thread::spawn(move || {
            for message in inbox {
                match message {
                    Message::Command(Command::Pause, reply) => reply(Ok("paused".into())),
                    Message::Command(_, reply) => reply(Err("no".into())),
                    Message::Status(reply) => reply(sample()),
                    _ => panic!("nothing else is sent"),
                }
            }
        });
        let answer = ask(&path, Command::Pause).unwrap().unwrap();
        assert!(answer.ok);
        assert_eq!(answer.message, "paused");
        assert_eq!(answer.status, Some(sample()));
        assert!(
            !ask(&path, Command::Share { copy: None })
                .unwrap()
                .unwrap()
                .ok
        );

        // Something that is not a command.
        let mut stream = UnixStream::connect(&path).unwrap();
        stream.write_all(b"{\"command\":\"x\"}\n").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        assert!(line.contains("\"ok\":false"), "{line}");
    }

    #[test]
    fn a_status_that_does_not_come_is_a_failure() {
        // Nobody reads the messages.
        let (messages, _inbox) = channel();
        let answer = carry_out(Command::Status, &messages);
        assert!(!answer.ok && answer.status.is_none(), "{answer:?}");
        assert!(answer.message.contains("did not answer"), "{answer:?}");
    }
}
