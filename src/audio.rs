use std::num::NonZero;
use std::path::Path;

use anyhow::{Context, Result};
use rodio::buffer::SamplesBuffer;
use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};

pub struct Speaker {
    _device: MixerDeviceSink,
    player: Player,
}

impl Speaker {
    pub fn open() -> Result<Self> {
        // rodio asks for a fixed 50 ms buffer (2048 samples at 44.1 kHz); some Bluetooth
        // headphones allow at most 1024, so retry with the device's own buffer size.
        let mut device = DeviceSinkBuilder::open_default_sink()
            .or_else(|first| {
                DeviceSinkBuilder::from_default_device()
                    .and_then(|b| {
                        b.with_buffer_size(rodio::cpal::BufferSize::Default)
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
