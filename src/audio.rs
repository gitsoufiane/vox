use std::num::NonZero;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rodio::buffer::SamplesBuffer;
use rodio::cpal::traits::HostTrait;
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
        let open_default = |buffer: Option<BufferSize>| {
            DeviceSinkBuilder::from_default_device().and_then(|mut b| {
                if let Some(size) = buffer {
                    b = b.with_buffer_size(size);
                }
                b.with_error_callback(on_error.clone()).open_stream()
            })
        };
        // rodio asks for a fixed 50 ms buffer (2048 samples at 44.1 kHz); some Bluetooth
        // headphones allow at most 1024, so retry with the device's own buffer size, then
        // any format of the default device, then any other device.
        let mut device = open_default(None)
            .or_else(|first| {
                open_default(Some(BufferSize::Default))
                    .or_else(|_| {
                        DeviceSinkBuilder::from_default_device().and_then(|b| {
                            b.with_error_callback(on_error.clone())
                                .open_sink_or_fallback()
                        })
                    })
                    .ok()
                    .or_else(|| {
                        let mut others = rodio::cpal::default_host().output_devices().ok()?;
                        others.find_map(|d| {
                            DeviceSinkBuilder::from_device(d)
                                .and_then(|b| {
                                    b.with_error_callback(on_error.clone())
                                        .open_sink_or_fallback()
                                })
                                .ok()
                        })
                    })
                    .ok_or(first)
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

/// What to do with an open device.
#[derive(Debug, PartialEq)]
enum Upkeep {
    Keep,
    /// Speech is playing: the quiet time starts again.
    Busy,
    Close,
    /// The device died with speech still queued.
    Lost,
}

fn upkeep(broken: bool, idle: bool, quiet: Duration) -> Upkeep {
    match (broken, idle) {
        (true, true) => Upkeep::Close,
        (true, false) => Upkeep::Lost,
        (false, false) => Upkeep::Busy,
        (false, true) if quiet >= IDLE_CLOSE => Upkeep::Close,
        (false, true) => Upkeep::Keep,
    }
}

/// The daemon's speaker: opened for speech, closed again when quiet.
#[derive(Default)]
pub struct Output {
    state: Mutex<Option<(Speaker, Instant)>>,
    /// The last speech was cut off because the device died.
    lost: AtomicBool,
}

impl Output {
    fn lock(&self) -> MutexGuard<'_, Option<(Speaker, Instant)>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push(&self, samples: Vec<f32>, sample_rate: u32) -> Result<()> {
        let mut state = self.lock();
        let usable = state.take().filter(|(s, _)| {
            let broken = s.broken.load(Ordering::SeqCst);
            if broken && !s.is_idle() {
                self.lost.store(true, Ordering::SeqCst);
            }
            !broken
        });
        let speaker = match usable {
            Some((s, _)) => s,
            None => Speaker::open()?,
        };
        speaker.push(samples, sample_rate);
        *state = Some((speaker, Instant::now()));
        Ok(())
    }

    /// Drop the stream. `Player::clear` would wait for a dead device to drain it, forever.
    pub fn stop(&self) {
        self.lock().take();
        self.lost.store(false, Ordering::SeqCst);
    }

    pub fn is_idle(&self) -> bool {
        self.lock().as_ref().is_none_or(|(s, _)| s.is_idle())
    }

    pub fn was_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    /// Close the device after `IDLE_CLOSE` of quiet, or at once when it is gone.
    pub fn release_if_idle(&self) {
        let mut state = self.lock();
        let Some((speaker, used)) = state.as_mut() else {
            return;
        };
        let broken = speaker.broken.load(Ordering::SeqCst);
        match upkeep(broken, speaker.is_idle(), used.elapsed()) {
            Upkeep::Keep => {}
            Upkeep::Busy => *used = Instant::now(),
            Upkeep::Close => *state = None,
            Upkeep::Lost => {
                self.lost.store(true, Ordering::SeqCst);
                *state = None;
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_closes_only_when_quiet_or_gone() {
        let short = Duration::from_secs(1);
        assert_eq!(upkeep(false, false, IDLE_CLOSE), Upkeep::Busy);
        assert_eq!(upkeep(false, true, short), Upkeep::Keep);
        assert_eq!(upkeep(false, true, IDLE_CLOSE), Upkeep::Close);
        assert_eq!(upkeep(true, true, short), Upkeep::Close);
        assert_eq!(upkeep(true, false, short), Upkeep::Lost);
    }
}
