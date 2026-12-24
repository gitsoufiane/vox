use std::num::NonZero;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rodio::buffer::SamplesBuffer;
use rodio::cpal::{BufferSize, ErrorKind};
use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};

pub struct Speaker {
    _device: MixerDeviceSink,
    player: Player,
    /// Set when the device is gone and this stream can never play again.
    broken: Arc<AtomicBool>,
}

impl Speaker {
    pub fn open() -> Result<Self> {
        let broken = Arc::new(AtomicBool::new(false));
        let flag = broken.clone();
        // A change of the default output needs nothing: CoreAudio moves the stream itself.
        let on_error = move |e: rodio::cpal::Error| {
            if matches!(
                e.kind(),
                ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated
            ) {
                eprintln!("vox: audio stream error: {e}");
                flag.store(true, Ordering::SeqCst);
            }
        };
        // rodio asks for a fixed 50 ms buffer (2048 samples at 44.1 kHz); some Bluetooth
        // headphones allow at most 1024, so retry with the device's own buffer size.
        let mut device = DeviceSinkBuilder::from_default_device()
            .and_then(|b| {
                b.with_error_callback(on_error.clone())
                    .open_sink_or_fallback()
            })
            .or_else(|first| {
                DeviceSinkBuilder::from_default_device()
                    .and_then(|b| {
                        b.with_buffer_size(BufferSize::Default)
                            .with_error_callback(on_error)
                            .open_stream()
                    })
                    .map_err(|_| first)
            })
            .context("no audio output device")?;
        device.log_on_drop(false);
        let player = Player::connect_new(device.mixer());
        Ok(Self {
            _device: device,
            player,
            broken,
        })
    }

    pub fn push(&self, samples: Vec<f32>, sample_rate: u32) {
        let Some(sr) = NonZero::new(sample_rate) else {
            return;
        };
        self.player
            .append(SamplesBuffer::new(NonZero::<u16>::MIN, sr, samples));
    }

    pub fn stop(&self) {
        // rodio's clear() also pauses the player; resume so later chunks play.
        self.player.clear();
        self.player.play();
    }

    pub fn wait(&self) {
        self.player.sleep_until_end();
    }

    pub fn is_idle(&self) -> bool {
        self.player.empty()
    }
}

/// How long the daemon keeps the device open after speech. While it is open, macOS does not
/// let the Mac go to sleep.
const IDLE_CLOSE: Duration = Duration::from_secs(5);

/// The daemon's speaker: opened for speech, closed again when quiet.
#[derive(Default)]
pub struct Output {
    state: Mutex<Option<(Speaker, Instant)>>,
}

impl Output {
    fn lock(&self) -> MutexGuard<'_, Option<(Speaker, Instant)>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push(&self, samples: Vec<f32>, sample_rate: u32) -> Result<()> {
        let mut state = self.lock();
        let usable = state
            .take()
            .filter(|(s, _)| !s.broken.load(Ordering::SeqCst));
        let speaker = match usable {
            Some((s, _)) => s,
            None => Speaker::open()?,
        };
        speaker.push(samples, sample_rate);
        *state = Some((speaker, Instant::now()));
        Ok(())
    }

    pub fn stop(&self) {
        if let Some((s, _)) = &*self.lock() {
            s.stop();
        }
    }

    pub fn is_idle(&self) -> bool {
        self.lock().as_ref().is_none_or(|(s, _)| s.is_idle())
    }

    /// Close the device after `IDLE_CLOSE` of quiet, or at once when it is gone.
    pub fn release_if_idle(&self) {
        let mut state = self.lock();
        let Some((speaker, used)) = state.as_mut() else {
            return;
        };
        if speaker.broken.load(Ordering::SeqCst) {
            *state = None;
        } else if !speaker.is_idle() {
            *used = Instant::now();
        } else if used.elapsed() >= IDLE_CLOSE {
            *state = None;
        }
    }
}

pub fn write_wav(path: &Path, samples: &[f32], sample_rate: u32) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)
        .with_context(|| format!("cannot write {}", path.display()))?;
    for s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
    }
    w.finalize()?;
    Ok(())
}
