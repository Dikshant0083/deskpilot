//! The microphone, open only while the talk keys are held. Any input format
//! becomes what the brain reads: PCM16, mono, 24 kHz.

use std::sync::mpsc::Sender;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

const RATE: f64 = 24_000.0;

/// Averages the input samples under each output sample (a plain low-pass, so
/// 48 kHz does not alias); repeats them when the mic is slower than 24 kHz.
struct Resampler {
    /// Output samples per input sample.
    step: f64,
    pos: f64,
    sum: f64,
    n: u32,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        Resampler {
            step: RATE / rate as f64,
            pos: 0.0,
            sum: 0.0,
            n: 0,
        }
    }

    fn push(&mut self, sample: f32, out: &mut Vec<u8>) {
        self.sum += sample as f64;
        self.n += 1;
        self.pos += self.step;
        if self.pos < 1.0 {
            return;
        }
        let v = ((self.sum / self.n as f64).clamp(-1.0, 1.0) * i16::MAX as f64) as i16;
        while self.pos >= 1.0 {
            out.extend_from_slice(&v.to_le_bytes());
            self.pos -= 1.0;
        }
        (self.sum, self.n) = (0.0, 0);
    }
}

/// Dropping it closes the microphone.
pub struct Mic(#[allow(dead_code)] cpal::Stream);

/// Inputs that record the computer's own sound, not a voice.
fn is_loopback(name: &str) -> bool {
    let n = name.to_lowercase();
    ["stereo mix", "what u hear", "wave out", "loopback", "monitor of"].iter().any(|k| n.contains(k))
}

pub fn open(tx: Sender<Vec<u8>>) -> Result<Mic, String> {
    let host = cpal::default_host();
    // Windows can make "Stereo Mix" (what the speakers play) the default
    // input: it never hears the user. Take a real microphone instead.
    let real = |d: &cpal::Device| d.name().is_ok_and(|n| !is_loopback(&n));
    let device = host
        .default_input_device()
        .filter(real)
        .or_else(|| host.input_devices().ok()?.find(real))
        .ok_or("No microphone found. Plug one in, or type your request.")?;
    if let Ok(name) = device.name() {
        eprintln!("mic: {name}");
    }
    let config = device
        .default_input_config()
        .map_err(|e| format!("The microphone is not available: {e}"))?;
    let format = config.sample_format();
    let config = config.into();
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, &config, tx),
        SampleFormat::I16 => build::<i16>(&device, &config, tx),
        SampleFormat::U16 => build::<u16>(&device, &config, tx),
        SampleFormat::I32 => build::<i32>(&device, &config, tx),
        other => return Err(format!("This microphone's format ({other}) is not supported.")),
    }
    .map_err(|e| format!("The microphone did not open. Check the system's microphone privacy setting. ({e})"))?;
    stream.play().map_err(|e| format!("The microphone did not start: {e}"))?;
    Ok(Mic(stream))
}

fn build<T: SizedSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    tx: Sender<Vec<u8>>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let mut resampler = Resampler::new(config.sample_rate.0);
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            let mut pcm = Vec::with_capacity(data.len());
            for frame in data.chunks_exact(channels) {
                let mono = frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / channels as f32;
                resampler.push(mono, &mut pcm);
            }
            let _ = tx.send(pcm);
        },
        |e| eprintln!("microphone: {e}"),
        None,
    )
}

/// Loudness of a PCM16 chunk, 0 to 1, for the listening animation.
pub fn level(pcm: &[u8]) -> f32 {
    let samples = pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0);
    let n = samples.len().max(1) as f32;
    ((samples.map(|s| s * s).sum::<f32>() / n).sqrt() * 6.0).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_recorders_are_not_microphones() {
        assert!(is_loopback("Stereo Mix (Realtek(R) Audio)"));
        assert!(is_loopback("Monitor of Built-in Audio"));
        assert!(!is_loopback("Microphone Array (Intel® Smart Sound Technology for Digital Microphones)"));
        assert!(!is_loopback("MacBook Pro Microphone"));
    }

    fn run(rate: u32, seconds: f64, f: impl Fn(f64) -> f32) -> Vec<i16> {
        let mut r = Resampler::new(rate);
        let mut out = Vec::new();
        for i in 0..(rate as f64 * seconds) as usize {
            r.push(f(i as f64 / rate as f64), &mut out);
        }
        out.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
    }

    #[test]
    fn every_mic_rate_becomes_24_khz() {
        for rate in [8_000, 16_000, 24_000, 44_100, 48_000, 96_000] {
            let out = run(rate, 1.0, |_| 0.5);
            assert!((out.len() as i64 - 24_000).abs() <= 3, "{rate} Hz gave {}", out.len());
            assert!(out.iter().all(|s| (*s - 16_383).abs() <= 1), "{rate} Hz changed the level");
        }
    }

    #[test]
    fn speech_keeps_its_pitch_and_loud_input_does_not_wrap() {
        let out = run(48_000, 1.0, |t| (t * 440.0 * std::f64::consts::TAU).sin() as f32);
        let crossings = out.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert!((438..=441).contains(&crossings), "{crossings} Hz");
        assert!(run(24_000, 0.01, |_| 3.0).iter().all(|s| *s == i16::MAX));
    }
}

