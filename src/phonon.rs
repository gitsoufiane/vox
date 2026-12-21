use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, anyhow, bail};
use ptts::checkpoint::{Checkpoint, ResolveOptions};
use ptts::preprocess::Lang;
use ptts::synth::{DeviceKind, Quant, SpeechOptions, Synth};

// Pinned commits so an install is reproducible; both repositories are Apache-2.0.
const MODEL_URL: &str =
    "https://huggingface.co/gradium/phonon-31m-en/resolve/92741c5b07d085ff840e26fea8ce43110b87852f";
const VOICES_URL: &str =
    "https://huggingface.co/gradium/phonon-voices/resolve/48cc4f312168a83651a71485b58640f09ad4bc36";
/// (file, sha256) at the pinned commit, from the Hugging Face paths-info API.
const MODEL_FILES: &[(&str, &str)] = &[
    (
        "config.json",
        "b5d0f88353638370d94035b7d73d7d6577c0554d78f8d7ecfd40490aae39ae85",
    ),
    (
        "tokenizer.json",
        "691a00068fa7b989f2f3e5ae5daa2d1a5bb319f2d5360deafcfb19a8bb6e7936",
    ),
    (
        "default-voice.safetensors",
        "dc537478eaadc1a5257fcda2e3501ab81e14c111a5d95a5838f350db2afd0f1a",
    ),
    (
        "model.q8.gguf",
        "a7d9aad2cd6dc66473f24a08bc6d2939030ef4d751ef82349361fbef3272dbae",
    ),
];

/// English voices of `gradium/phonon-voices`: (name, file id, sha256). "default" ships with the model.
const VOICES: &[(&str, &str, &str)] = &[
    ("default", "", ""),
    (
        "Zoey",
        "NbpkqMVS3CJeq2j8",
        "97c7f8c253413574406ab80dd23f49c3ebb2517163b00a9bf86b9c4cf43e7e23",
    ),
    (
        "Juniper",
        "NIWIOv5vTi5eRMj8",
        "444378eb06b7c492b86e8fc7d13e4db1a3c0cf3e68891a960bf6f0a41a13ef35",
    ),
    (
        "Everly",
        "vjFyp2BcCyTlUmYb",
        "958ea94da14f46dd48c7f64adac11ed2ad2aa45f7ccd165dfebab5272664402e",
    ),
    (
        "Harper",
        "4SZHfMpw-p46Ywgs",
        "6b3da6e2d796a20c51af892c482bd6509fb88267a221aff83c870843dee2a123",
    ),
    (
        "Hadley",
        "bXwrkHhURL1VFJdG",
        "a879938aa9a2df0a8220bdadef88137929f71e887bd91e7db205bd5fa11661d2",
    ),
    (
        "Delia",
        "nGzMHMPAWGaJFHOo",
        "a0c3dcb91b2247eca56536be9ae8e8becc1c807b1136c5fe101552d6a155b24a",
    ),
    (
        "Easton",
        "LMDIYE0Oa377Qh6Z",
        "45c582673cb20edb04ddcca2b5a8865ddfb0a82599efadb269021e87d20fbdd4",
    ),
    (
        "Micah",
        "40QrMVgAxFiUnP9f",
        "0de1098d1051686a138d068e83ff09deb5053328bc74ec9541a1fdb90bfc24da",
    ),
    (
        "Trevor",
        "0zLApsZfVLLNaEGl",
        "dc1341c8937af5534e6bbcc5c0fc5e7c10312229b59061228074f93683fe2261",
    ),
    (
        "Russell",
        "_6Aslh2DxfmnRLmP",
        "beae9e4030efce0a935fcb0f807dc0784d598bcaa87ad4aacb047436b1eaa411",
    ),
    (
        "Preston",
        "qIxlZ7Ei8KvWlyQH",
        "6e04b84d3ae8751b22bca0a4f63936f9cb648f4f2182b2d0788071ea1c0b68a1",
    ),
    (
        "Miles",
        "d9XCyhjo4JhkHF1d",
        "eab20e4f159b48cfbc01b1885804e24f681f80e7a64f909182763a4e3361bee8",
    ),
    (
        "Sterling",
        "6MFfc37kq0sBjBjy",
        "0447c106505097813fd0101518973934e288341b187adbfb2d0bf9b4c9a0c02e",
    ),
    (
        "Marlowe",
        "Bla6SbVMczYnOhfK",
        "f739e8c4c76ee7f92e7c94a82002748c8cd22e99582ac49f7b9b94cd63786e18",
    ),
    (
        "Brooklyn",
        "D6COLz20Hw7uh3UK",
        "b7bf782fc1bc8b4f6200becee34d2b40f97a11bdcea0d0385e0880a3d70fda8f",
    ),
    (
        "Maeve",
        "6PWnV0Nq4wu7RVBT",
        "56494ee67d533ad227ff0dfd0b1c13ff5aa91f1ad6e596e66c2986ba3005e844",
    ),
    (
        "Freya",
        "GgfEkEJtxZR7gnpy",
        "eb3cd47418349e618408c16bea7153988b3ad04b41a6033039dd474a9a4dcd23",
    ),
    (
        "Pippa",
        "uem82D50GRv2Dwma",
        "d41a8f01d6e33450f1ce062d332914da10beee99e585dab531750706f187c48a",
    ),
    (
        "Elodie-Rose",
        "y9bQqIDnyxwqK01t",
        "21eade9d83b2e66b9364e1b6cd999a3a6704c000a71f27f34e05ace5cdfd58bb",
    ),
    (
        "Imogen",
        "gDT1nz7Ie36ZhL-C",
        "1980ab3c35fa98a25b5f3b5e643fd852e14ca8a12a4a26b06aaf1abf2a8c68b1",
    ),
    (
        "Lottie",
        "m9MxpY6IUGXtWp76",
        "a906ebf17e43fded12b3d6bd077abb2df33bc86eff51c1beeb82e5d416527db3",
    ),
    (
        "Alfie",
        "X6NceqF285Gr04gb",
        "4de75497fff3030168e8aa6dca23ffeb332b1bc8c25d0bf3507ceadac953ae9c",
    ),
    (
        "Hugh",
        "YyKcxPG7iIgS3jsK",
        "3169d74b47a54d1eb15e4c243f56393abe9fe90c7e1c308ecf96ee67618b152a",
    ),
    (
        "Edwin",
        "zUCxzrOrugTSis03",
        "ff1d0735b8b45710462b1d1f846da040f970c6eb62c7c2f36dbfb8e5bde74f1e",
    ),
    (
        "Spencer",
        "JOW0vchyswkQUMDS",
        "cc9ac1107b0ffce282374a19beb7bfa95847724e6b7afbac991b4ae4277d5e6d",
    ),
    (
        "Toby",
        "dME3IWyZBvmh1n1q",
        "09ab315c7f4b72b4d71e66cb756184cedfb1f14d222d096e115bf95bfe7b29dc",
    ),
    (
        "Teddy",
        "Zn7g6NxLqXlJb7Qi",
        "baea0ea9506f3237a5ebfc61afb7c72dbd189c5603b199ef42fbb00dbda379e0",
    ),
    (
        "Bryony",
        "gfP44RlHwr2kEwk7",
        "bcc207a73b7885e45b49ab633d3377a10158292e3a7cef9cd6764ad107f1cb9b",
    ),
    (
        "Reuben",
        "CF0NgaMwHMMrHZn0",
        "dc537478eaadc1a5257fcda2e3501ab81e14c111a5d95a5838f350db2afd0f1a",
    ),
    (
        "Tilly",
        "4rdlkbxRv4m3UQTW",
        "1825368996affd46d115dc77a8e3b0b07dbc375e86109f8e3db44897d842c079",
    ),
];

const NAMES: [&str; VOICES.len()] = {
    let mut names = [""; VOICES.len()];
    let mut i = 0;
    while i < names.len() {
        names[i] = VOICES[i].0;
        i += 1;
    }
    names
};
pub const VOICE_NAMES: &[&str] = &NAMES;

/// Download the model and every English voice into `dir`, checking each file's SHA-256.
pub fn download(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir.join("voices"))?;
    let mut jobs: Vec<(String, std::path::PathBuf, &str)> = MODEL_FILES
        .iter()
        .map(|(f, sha)| (format!("{MODEL_URL}/{f}"), dir.join(f), *sha))
        .collect();
    jobs.extend(
        VOICES
            .iter()
            .filter(|(_, id, _)| !id.is_empty())
            .map(|(name, id, sha)| {
                (
                    format!("{VOICES_URL}/voices/{id}.safetensors"),
                    dir.join("voices").join(format!("{name}.safetensors")),
                    *sha,
                )
            }),
    );
    for (i, (url, path, sha)) in jobs.iter().enumerate() {
        eprint!("\r  file {}/{}", i + 1, jobs.len());
        crate::store::download_checked(url, path, sha)?;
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

    /// `voice` is a name from `VOICE_NAMES`; `Model::voice_index` has already checked it.
    pub fn synth(
        &self,
        text: &str,
        voice: &str,
        cancel: &Arc<AtomicU64>,
        epoch: u64,
        sink: &mut impl FnMut(Vec<f32>),
    ) -> Result<()> {
        if !self.tts.voices().iter().any(|v| v == voice) {
            bail!(
                "voice '{voice}' is missing from the installed phonon model; run `vox remove phonon` and `vox install phonon`"
            );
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
    fn voice_names_follow_the_voice_table() {
        assert_eq!(VOICE_NAMES.len(), 31);
        assert_eq!(VOICE_NAMES[0], "default");
        assert_eq!(VOICE_NAMES[1], "Zoey");
        for (_, id, sha) in VOICES.iter().skip(1) {
            assert_eq!(id.len(), 16);
            assert_eq!(sha.len(), 64);
        }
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
