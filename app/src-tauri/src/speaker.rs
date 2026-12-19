//! Plays the agent's voice (PCM16, 24 kHz, mono) on the default speakers.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

const RATE: f64 = 24_000.0;
/// The speakers are still sounding, and the room echoing, this long after the last sample.
const TAIL: Duration = Duration::from_millis(400);

struct Queue {
    samples: VecDeque<i16>,
    /// Where the next output sample falls between the first two queued ones, 0 to 1.
    pos: f64,
    last: Option<Instant>,
}

impl Queue {
    /// The next output sample; `step` is input samples per output sample.
    fn next(&mut self, step: f64) -> f32 {
        while self.pos >= 1.0 {
            self.samples.pop_front();
            self.pos -= 1.0;
        }
        let Some(&a) = self.samples.front() else {
            self.pos = 0.0;
            return 0.0;
        };
        let b = self.samples.get(1).copied().unwrap_or(0);
        let v = (a as f64 + (b as f64 - a as f64) * self.pos) / 32768.0;
        self.pos += step;
        v as f32
    }
}

/// Dropping it ends the sound.
pub struct Speaker {
    queue: Arc<Mutex<Queue>>,
    #[allow(dead_code)]
    stream: cpal::Stream,
}

impl Speaker {
    pub fn open() -> Result<Speaker, String> {
        let device = cpal::default_host().default_output_device().ok_or("No speakers found.")?;
        let config = device.default_output_config().map_err(|e| format!("The speakers are not available: {e}"))?;
        let queue = Arc::new(Mutex::new(Queue { samples: VecDeque::new(), pos: 0.0, last: None }));
        let format = config.sample_format();
        let config = config.into();
        let stream = match format {
            SampleFormat::F32 => build::<f32>(&device, &config, queue.clone()),
            SampleFormat::I16 => build::<i16>(&device, &config, queue.clone()),
            SampleFormat::U16 => build::<u16>(&device, &config, queue.clone()),
            SampleFormat::I32 => build::<i32>(&device, &config, queue.clone()),
            other => return Err(format!("These speakers' format ({other}) is not supported.")),
        }
        .map_err(|e| format!("The speakers did not open: {e}"))?;
        stream.play().map_err(|e| format!("The speakers did not start: {e}"))?;
        Ok(Speaker { queue, stream })
    }

    pub fn play(&self, pcm: &[u8]) {
        let samples = pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]));
        self.queue.lock().unwrap().samples.extend(samples);
    }

    /// The user talked over it: say no more.
    pub fn hush(&self) {
        self.queue.lock().unwrap().samples.clear();
    }

    pub fn playing(&self) -> bool {
        let q = self.queue.lock().unwrap();
        // By the clock, not the queue: unplugged speakers never empty it.
        q.last.map_or(!q.samples.is_empty(), |t| t.elapsed() < TAIL)
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    queue: Arc<Mutex<Queue>>,
) -> Result<cpal::Stream, cpal::BuildStreamError> {
    let (channels, step) = (config.channels as usize, RATE / config.sample_rate.0 as f64);
    device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            let mut q = queue.lock().unwrap();
            if !q.samples.is_empty() {
                q.last = Some(Instant::now());
            }
            for frame in out.chunks_mut(channels) {
                frame.fill(T::from_sample(q.next(step)));
            }
        },
        |e| eprintln!("speakers: {e}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_voice_keeps_its_length_and_pitch_at_every_speaker_rate() {
        for rate in [16_000.0, 24_000.0, 44_100.0, 48_000.0, 96_000.0] {
            let tone = |i: usize| ((i as f64 / RATE * 440.0 * std::f64::consts::TAU).sin() * 16_000.0) as i16;
            let mut q = Queue { samples: (0..24_000).map(tone).collect(), pos: 0.0, last: None };
            let mut out = Vec::new();
            while !q.samples.is_empty() {
                out.push(q.next(RATE / rate));
            }
            assert!((out.len() as f64 - rate).abs() <= 8.0, "{rate} Hz gave {}", out.len());
            let crossings = out.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
            assert!((438..=441).contains(&crossings), "{rate} Hz: {crossings}");
            assert_eq!(q.next(1.0), 0.0, "silence after the end");
        }
    }
    /// Manual: opens the real speakers and plays silence.
    #[test]
    #[ignore]
    fn the_real_speakers_finish_and_can_be_hushed() {
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        let s = Speaker::open().unwrap();
        assert!(!s.playing());
        s.play(&[0; 48_000]);
        wait(500);
        assert!(s.playing());
        wait(1_500);
        assert!(!s.playing(), "one second, then the tail");
        s.play(&[0; 480_000]);
        wait(200);
        s.hush();
        wait(700);
        assert!(!s.playing());
    }
}
