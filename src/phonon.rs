use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use ptts::checkpoint::{Checkpoint, ResolveOptions};
use ptts::preprocess::Lang;
use ptts::synth::{DeviceKind, Quant, SpeechOptions, Synth};

// Pinned so an install is reproducible. Both repositories are Apache-2.0.
const MODEL_URL: &str =
    "https://huggingface.co/gradium/phonon-31m-en/resolve/92741c5b07d085ff840e26fea8ce43110b87852f";
const VOICES_URL: &str =
    "https://huggingface.co/gradium/phonon-voices/resolve/48cc4f312168a83651a71485b58640f09ad4bc36";
const MODEL_FILES: &[&str] = &[
    "config.json",
    "tokenizer.json",
    "default-voice.safetensors",
    "model.q8.gguf",
];

/// English voices of the `gradium/phonon-voices` catalog: (name, file id). "default" ships with the model.
const VOICES: &[(&str, &str)] = &[
    ("default", ""),
    ("Zoey", "NbpkqMVS3CJeq2j8"),
    ("Juniper", "NIWIOv5vTi5eRMj8"),
    ("Everly", "vjFyp2BcCyTlUmYb"),
    ("Harper", "4SZHfMpw-p46Ywgs"),
    ("Hadley", "bXwrkHhURL1VFJdG"),
    ("Delia", "nGzMHMPAWGaJFHOo"),
    ("Easton", "LMDIYE0Oa377Qh6Z"),
    ("Micah", "40QrMVgAxFiUnP9f"),
    ("Trevor", "0zLApsZfVLLNaEGl"),
    ("Russell", "_6Aslh2DxfmnRLmP"),
    ("Preston", "qIxlZ7Ei8KvWlyQH"),
    ("Miles", "d9XCyhjo4JhkHF1d"),
    ("Sterling", "6MFfc37kq0sBjBjy"),
    ("Marlowe", "Bla6SbVMczYnOhfK"),
    ("Brooklyn", "D6COLz20Hw7uh3UK"),
    ("Maeve", "6PWnV0Nq4wu7RVBT"),
    ("Freya", "GgfEkEJtxZR7gnpy"),
    ("Pippa", "uem82D50GRv2Dwma"),
    ("Elodie-Rose", "y9bQqIDnyxwqK01t"),
    ("Imogen", "gDT1nz7Ie36ZhL-C"),
    ("Lottie", "m9MxpY6IUGXtWp76"),
    ("Alfie", "X6NceqF285Gr04gb"),
    ("Hugh", "YyKcxPG7iIgS3jsK"),
    ("Edwin", "zUCxzrOrugTSis03"),
    ("Spencer", "JOW0vchyswkQUMDS"),
    ("Toby", "dME3IWyZBvmh1n1q"),
    ("Teddy", "Zn7g6NxLqXlJb7Qi"),
    ("Bryony", "gfP44RlHwr2kEwk7"),
    ("Reuben", "CF0NgaMwHMMrHZn0"),
    ("Tilly", "4rdlkbxRv4m3UQTW"),
];

pub const VOICE_NAMES: &[&str] = &[
    "default",
    "Zoey",
    "Juniper",
    "Everly",
    "Harper",
    "Hadley",
    "Delia",
    "Easton",
    "Micah",
    "Trevor",
    "Russell",
    "Preston",
    "Miles",
    "Sterling",
    "Marlowe",
    "Brooklyn",
    "Maeve",
    "Freya",
    "Pippa",
    "Elodie-Rose",
    "Imogen",
    "Lottie",
    "Alfie",
    "Hugh",
    "Edwin",
    "Spencer",
    "Toby",
    "Teddy",
    "Bryony",
    "Reuben",
    "Tilly",
];

/// Download the model and every English voice into `dir`.
pub fn download(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir.join("voices"))?;
    let mut jobs: Vec<(String, std::path::PathBuf)> = MODEL_FILES
        .iter()
        .map(|f| (format!("{MODEL_URL}/{f}"), dir.join(f)))
        .collect();
    jobs.extend(
        VOICES
            .iter()
            .filter(|(_, id)| !id.is_empty())
            .map(|(name, id)| {
                (
                    format!("{VOICES_URL}/voices/{id}.safetensors"),
                    dir.join("voices").join(format!("{name}.safetensors")),
                )
            }),
    );
    for (i, (url, path)) in jobs.iter().enumerate() {
        eprint!("\r  file {}/{}", i + 1, jobs.len());
        let resp = ureq::get(url)
            .call()
            .with_context(|| format!("download failed: {url}"))?;
        let mut out = std::fs::File::create(path)?;
        std::io::copy(&mut resp.into_body().into_reader(), &mut out)
            .with_context(|| format!("cannot save {}", path.display()))?;
    }
    eprintln!();
    Ok(())
}

pub struct Phonon {
    tts: Synth,
}

impl Phonon {
    /// Uses ptts's default of one thread per core; vox's `threads` setting is for sherpa-onnx.
    pub fn load(dir: &Path) -> Result<Self> {
        let ck = Checkpoint::resolve(
            dir,
            ResolveOptions {
                quant: Quant::Q80,
                weights: None,
            },
        )
        .map_err(|e| anyhow!("{e}"))?;
        let mut tts = ck
            .builder(Lang::En)
            .device(DeviceKind::Cpu)
            .build()
            .map_err(|e| anyhow!("{e}"))?;
        ck.register_voices(&mut tts);
        Ok(Self { tts })
    }

    pub fn sample_rate(&self) -> u32 {
        self.tts.sample_rate()
    }

    /// Phonon has no speed factor; `duration_delta` changes the speaking rate (0 is normal).
    /// The rebuild costs a few milliseconds, so set it once per request.
    pub fn set_speed(&mut self, speed: f32) -> Result<()> {
        let delta = duration_delta(speed);
        let conditions = std::iter::once(("duration_delta".to_string(), format!("{delta:.3}")));
        self.tts
            .set_conditions(conditions.collect())
            .map_err(|e| anyhow!("{e}"))
    }

    pub fn synth(
        &self,
        text: &str,
        voice: &str,
        cancel: &Arc<AtomicU64>,
        epoch: u64,
        sink: &mut impl FnMut(Vec<f32>),
    ) -> Result<()> {
        if !self.tts.voices().iter().any(|v| v == voice) {
            bail!("unknown voice '{voice}' for phonon; run `vox voices phonon`");
        }
        let opts = SpeechOptions::default().voice(voice);
        // Dropping the stream stops and joins its worker threads.
        for chunk in self
            .tts
            .stream_with(text, &opts)
            .map_err(|e| anyhow!("{e}"))?
        {
            if cancel.load(Ordering::SeqCst) != epoch {
                return Ok(());
            }
            let pcm = chunk.map_err(|e| anyhow!("{e}"))?;
            if !pcm.is_empty() {
                sink(pcm);
            }
        }
        Ok(())
    }
}

/// Map vox speed (1.0 normal, 2.0 twice as fast) to Phonon's `duration_delta`.
/// The upstream CLI guide says small values work best, so it is clamped to +/-0.6:
/// measured on a 5.6 s sentence, -0.6 gave 4.6 s and +0.6 gave 6.5 s.
fn duration_delta(speed: f32) -> f32 {
    (-(speed.ln()) * 0.6).clamp(-0.6, 0.6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_lists_match() {
        let names: Vec<_> = VOICES.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, VOICE_NAMES);
    }

    #[test]
    fn speed_maps_to_bounded_delta() {
        assert_eq!(duration_delta(1.0), 0.0);
        assert!(duration_delta(1.5) < 0.0);
        assert!(duration_delta(0.5) > 0.0);
        assert_eq!(duration_delta(4.0), -0.6);
        assert_eq!(duration_delta(0.25), 0.6);
    }
}
