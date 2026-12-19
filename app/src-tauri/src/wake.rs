//! "Hey Jarvis", heard on this computer. The microphone's sound goes only to
//! Windows' own offline recognizer, in a small helper process (wake.ps1).

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender};

/// PCM16 mono at 24 kHz.
const BYTES_PER_SECOND: f64 = 48_000.0;
/// Enough to hold the words and the request said in the same breath.
const KEEP: usize = 10 * 48_000;

pub struct Wake {
    /// Closing it ends the helper.
    audio: Sender<Vec<u8>>,
    heard: Receiver<f64>,
    recent: Recent,
}

impl Wake {
    /// The helper's recognizer takes a second or two to start; sound waits for it.
    pub fn start() -> Result<Wake, String> {
        let (audio, heard) = imp::start()?;
        Ok(Wake { audio, heard, recent: Recent::default() })
    }

    /// Listen on. Some: the words were said, and this is the sound from there on.
    pub fn hear(&mut self, pcm: Vec<u8>) -> Result<Option<Vec<u8>>, String> {
        self.recent.push(&pcm);
        self.audio.send(pcm).map_err(|_| "\"Hey Jarvis\" stopped working. Start Deskpilot again.")?;
        Ok(self.heard.try_iter().last().map(|at| self.recent.since(at)))
    }
}

/// The last seconds of sound, by their place in the whole stream.
#[derive(Default)]
struct Recent {
    sound: VecDeque<u8>,
    total: usize,
}

impl Recent {
    fn push(&mut self, pcm: &[u8]) {
        self.sound.extend(pcm);
        self.total += pcm.len();
        self.sound.drain(..self.sound.len().saturating_sub(KEEP));
    }

    /// From `seconds` into the stream to now, starting on a whole sample.
    fn since(&self, seconds: f64) -> Vec<u8> {
        let start = ((seconds * BYTES_PER_SECOND) as usize) & !1;
        let dropped = self.total - self.sound.len();
        self.sound.iter().skip(start.saturating_sub(dropped)).copied().collect()
    }
}

#[cfg(windows)]
mod imp {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::sync::mpsc::{Receiver, Sender, channel};

    pub fn start() -> Result<(Sender<Vec<u8>>, Receiver<f64>), String> {
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", include_str!("wake.ps1")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut helper =
            crate::agent::hidden(&mut cmd).spawn().map_err(|e| format!("\"Hey Jarvis\" cannot start: {e}"))?;
        let (mut stdin, stdout) = (helper.stdin.take().unwrap(), helper.stdout.take().unwrap());
        let (audio, sound) = channel::<Vec<u8>>();
        // A full pipe blocks its writer, so never the worker thread.
        std::thread::spawn(move || {
            for pcm in sound {
                if stdin.write_all(&pcm).is_err() {
                    break;
                }
            }
            drop(stdin);
            let _ = helper.kill();
            let _ = helper.wait();
        });
        let (tx, heard) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                eprintln!("hey jarvis: {line}");
                let at = line.strip_prefix("wake ").and_then(|l| l.split(' ').next()?.parse().ok());
                if at.is_some_and(|at| tx.send(at).is_err()) {
                    break;
                }
            }
        });
        Ok((audio, heard))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Receiver, Sender};

    pub fn start() -> Result<(Sender<Vec<u8>>, Receiver<f64>), String> {
        Err("\"Hey Jarvis\" works on Windows only for now. Use the Talk button.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_said_from_the_words_on_is_kept_and_nothing_before() {
        let mut r = Recent::default();
        for second in 0..30u8 {
            r.push(&[second; 48_000]);
        }
        let from = r.since(28.5);
        assert_eq!((from.len(), from[0], from[from.len() - 1]), (72_000, 28, 29));
        assert_eq!(r.since(3.0).len(), KEEP, "older sound is gone");
        assert!(r.since(99.0).is_empty());
        assert_eq!(r.since(29.0 + 1.0 / 48_000.0).len() % 2, 0, "whole samples");
    }

    /// Slow (starts PowerShell): the real helper, with Windows' own test voice.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn the_helper_hears_the_words() {
        let wav = std::fs::read(std::env::var("WAKE_WAV").expect("WAKE_WAV: a 24 kHz mono PCM16 wav")).unwrap();
        let mut w = Wake::start().unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut sound = wav[44..].chunks(4800).map(<[u8]>::to_vec);
        while std::time::Instant::now() < end {
            if let Some(from) = w.hear(sound.next().unwrap_or(vec![0; 4800])).unwrap() {
                assert!(!from.is_empty());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("not heard");
    }
}
