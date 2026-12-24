use std::path::Path;

use anyhow::{Context, Result};
use sherpa_onnx::{
    OfflineTtsKittenModelConfig, OfflineTtsKokoroModelConfig, OfflineTtsModelConfig,
    OfflineTtsSupertonicModelConfig, OfflineTtsVitsModelConfig,
};

const RELEASE_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Kokoro,
    Kitten,
    Piper,
    Supertonic,
    /// Gradium Phonon through the `ptts` crate, files from Hugging Face (see `phonon.rs`).
    Phonon,
    /// Breeze TTS 2 through `mlx-audio` in a Python worker (see `breeze.rs`).
    Breeze,
}

pub struct Model {
    pub id: &'static str,
    pub archive: &'static str,
    pub family: Family,
    pub size_mb: u32,
    pub about: &'static str,
    /// Voice names in speaker-id order. Empty when the model has one voice.
    pub voices: &'static [&'static str],
    /// SHA-256 of the release archive (GitHub asset digest). Empty for Phonon and Breeze, which
    /// check each file in their own module; the `tts-models` release assets can be replaced.
    pub sha256: &'static str,
}

impl Model {
    pub fn url(&self) -> String {
        format!("{RELEASE_URL}/{}.tar.bz2", self.archive)
    }

    /// Speaker index for a voice name or number, checked against the model's voice count.
    pub fn voice_index(&self, name: &str) -> Result<usize> {
        let count = match self.family {
            Family::Supertonic => 10,
            _ => self.voices.len().max(1),
        };
        name.parse::<usize>()
            .ok()
            .filter(|&n| n < count)
            .or_else(|| self.voices.iter().position(|v| *v == name))
            .with_context(|| {
                format!(
                    "unknown voice '{name}' for {}; run `vox voices {}`",
                    self.id, self.id
                )
            })
    }

    pub fn default_voice(&self) -> &'static str {
        match self.family {
            Family::Kokoro => "af_heart",
            Family::Phonon => "default",
            Family::Breeze => "woman",
            _ => self.voices.first().copied().unwrap_or("0"),
        }
    }

    /// "default", "installed", "default*" (default but missing), or "-".
    pub fn state(&self, default_model: &str) -> &'static str {
        match (crate::store::is_installed(self), self.id == default_model) {
            (true, true) => "default",
            (true, false) => "installed",
            (false, true) => "default*",
            (false, false) => "-",
        }
    }

    /// Voice names to offer in the picker. Empty when the model has one fixed voice.
    pub fn voice_names(&self) -> Vec<String> {
        if !self.voices.is_empty() {
            return self.voices.iter().map(|v| v.to_string()).collect();
        }
        if self.family == Family::Supertonic {
            return (0..10).map(|i| i.to_string()).collect();
        }
        Vec::new()
    }

    /// Kokoro, Kitten and Piper read phonemes; Supertonic reads raw text.
    pub fn needs_phonemes(&self) -> bool {
        !matches!(
            self.family,
            Family::Supertonic | Family::Phonon | Family::Breeze
        )
    }

    pub fn engine_config(&self, dir: &Path, threads: i32) -> OfflineTtsModelConfig {
        let f = |name: &str| Some(dir.join(name).to_string_lossy().into_owned());
        let first_onnx = || {
            std::fs::read_dir(dir).ok().and_then(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .find(|n| n.ends_with(".onnx"))
            })
        };
        let mut m = OfflineTtsModelConfig {
            num_threads: threads,
            ..Default::default()
        };
        match self.family {
            Family::Kokoro => {
                m.kokoro = OfflineTtsKokoroModelConfig {
                    model: first_onnx().and_then(|n| f(&n)),
                    voices: f("voices.bin"),
                    tokens: f("tokens.txt"),
                    length_scale: 1.0,
                    ..Default::default()
                }
            }
            Family::Kitten => {
                m.kitten = OfflineTtsKittenModelConfig {
                    model: first_onnx().and_then(|n| f(&n)),
                    voices: f("voices.bin"),
                    tokens: f("tokens.txt"),
                    length_scale: 1.0,
                    ..Default::default()
                }
            }
            Family::Piper => {
                m.vits = OfflineTtsVitsModelConfig {
                    model: first_onnx().and_then(|n| f(&n)),
                    tokens: f("tokens.txt"),
                    noise_scale: 0.667,
                    noise_scale_w: 0.8,
                    length_scale: 1.0,
                    ..Default::default()
                }
            }
            Family::Supertonic => {
                m.supertonic = OfflineTtsSupertonicModelConfig {
                    duration_predictor: f("duration_predictor.int8.onnx"),
                    text_encoder: f("text_encoder.int8.onnx"),
                    vector_estimator: f("vector_estimator.int8.onnx"),
                    vocoder: f("vocoder.int8.onnx"),
                    tts_json: f("tts.json"),
                    unicode_indexer: f("unicode_indexer.bin"),
                    voice_style: f("voice.bin"),
                }
            }
            Family::Phonon => unreachable!("Phonon models load through phonon.rs"),
            Family::Breeze => unreachable!("Breeze models load through breeze.rs"),
        }
        m
    }
}

// Order and names from the speaker_names metadata in the model files.
const KOKORO_V1_VOICES: &[&str] = &[
    "af_alloy",
    "af_aoede",
    "af_bella",
    "af_heart",
    "af_jessica",
    "af_kore",
    "af_nicole",
    "af_nova",
    "af_river",
    "af_sarah",
    "af_sky",
    "am_adam",
    "am_echo",
    "am_eric",
    "am_fenrir",
    "am_liam",
    "am_michael",
    "am_onyx",
    "am_puck",
    "am_santa",
    "bf_alice",
    "bf_emma",
    "bf_isabella",
    "bf_lily",
    "bm_daniel",
    "bm_fable",
    "bm_george",
    "bm_lewis",
    "ef_dora",
    "em_alex",
    "ff_siwis",
    "hf_alpha",
    "hf_beta",
    "hm_omega",
    "hm_psi",
    "if_sara",
    "im_nicola",
    "jf_alpha",
    "jf_gongitsune",
    "jf_nezumi",
    "jf_tebukuro",
    "jm_kumo",
    "pf_dora",
    "pm_alex",
    "pm_santa",
    "zf_xiaobei",
    "zf_xiaoni",
    "zf_xiaoxiao",
    "zf_xiaoyi",
    "zm_yunjian",
    "zm_yunxi",
    "zm_yunxia",
    "zm_yunyang",
    "em_santa",
];

// Order and names from the speaker_names metadata in the model files.
const KITTEN_V08_VOICES: &[&str] = &[
    "expr-voice-2-m",
    "expr-voice-2-f",
    "expr-voice-3-m",
    "expr-voice-3-f",
    "expr-voice-4-m",
    "expr-voice-4-f",
    "expr-voice-5-m",
    "expr-voice-5-f",
];

pub const MODELS: &[Model] = &[
    Model {
        id: "kokoro",
        archive: "kokoro-multi-lang-v1_0",
        family: Family::Kokoro,
        size_mb: 334,
        about: "Kokoro 82M v1.0, natural voice, 54 voices in 9 languages",
        voices: KOKORO_V1_VOICES,
        sha256: "60703707bc05ccd48d60e1eb723f38b07d6e474795a0b6a588d7220400e0f7a4",
    },
    Model {
        id: "kokoro-int8",
        archive: "kokoro-int8-multi-lang-v1_0",
        family: Family::Kokoro,
        size_mb: 126,
        about: "Kokoro v1.0 int8, smaller download, about 4x slower on Apple CPUs",
        voices: KOKORO_V1_VOICES,
        sha256: "72c347230107ef8a31098ec4d468a605244beef5f1ed00db97efa13518800653",
    },
    Model {
        id: "kitten-nano",
        archive: "kitten-nano-en-v0_8-int8",
        family: Family::Kitten,
        size_mb: 30,
        about: "KittenTTS nano v0.8 int8, tiny, 8 English voices",
        voices: KITTEN_V08_VOICES,
        sha256: "6fa5be852612ce761094ba74ee6123b4fc4acfefa79bf64dc63acae4a83af2fd",
    },
    Model {
        id: "kitten-mini",
        archive: "kitten-mini-en-v0_8",
        family: Family::Kitten,
        size_mb: 64,
        about: "KittenTTS mini v0.8, better than nano, 8 English voices",
        voices: KITTEN_V08_VOICES,
        sha256: "518f9b130320f690d5b5476df77bde4215fca67773cda16710318e5081234b9d",
    },
    Model {
        id: "piper-lessac",
        archive: "vits-piper-en_US-lessac-medium-int8",
        family: Family::Piper,
        size_mb: 20,
        about: "Piper en_US lessac medium int8, smallest, research use only",
        voices: &[],
        sha256: "f1c6d0295cf16087b05f80fdca5b44daca5cd78e2c425d419a42ba34929805f9",
    },
    Model {
        id: "piper-ryan",
        archive: "vits-piper-en_US-ryan-high-int8",
        family: Family::Piper,
        size_mb: 33,
        about: "Piper en_US ryan high int8, one male voice, non-commercial",
        voices: &[],
        sha256: "df13fc140db80fd586e98834cad703a8988c1004748daa068dd07a59e502013e",
    },
    Model {
        id: "supertonic",
        archive: "sherpa-onnx-supertonic-3-tts-int8-2026-05-11",
        family: Family::Supertonic,
        size_mb: 123,
        about: "Supertonic 3 int8, 44.1 kHz, 10 voices, English only in vox",
        voices: &[],
        sha256: "82fa96f91c4ef8abaae3a14a3f4153facf88bed821d1f7331cec2700f432c427",
    },
    Model {
        id: "phonon",
        archive: "phonon-31m-en",
        family: Family::Phonon,
        size_mb: 69,
        about: "Gradium Phonon 31M, English, 31 voices, fastest (default)",
        voices: crate::phonon::VOICE_NAMES,
        sha256: "",
    },
    Model {
        id: "breeze",
        archive: "breeze-tts-2-mlx",
        family: Family::Breeze,
        size_mb: 7630,
        about: "Breeze TTS 2 (MLX), slow, needs uv and 10 GB RAM, non-commercial",
        voices: crate::breeze::VOICE_NAMES,
        sha256: "",
    },
];

pub fn find(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_findable() {
        for (i, m) in MODELS.iter().enumerate() {
            assert!(
                MODELS[..i].iter().all(|o| o.id != m.id),
                "duplicate {}",
                m.id
            );
            assert_eq!(find(m.id).unwrap().archive, m.archive);
        }
    }

    #[test]
    fn voice_names_cover_every_model_family() {
        assert_eq!(find("kokoro").unwrap().voice_names().len(), 54);
        assert_eq!(find("phonon").unwrap().voice_names().len(), 31);
        assert_eq!(find("supertonic").unwrap().voice_names().len(), 10);
        assert!(find("piper-lessac").unwrap().voice_names().is_empty());
    }

    #[test]
    fn kokoro_voice_ids_match_upstream_order() {
        let k = find("kokoro").unwrap();
        assert_eq!(k.voices.len(), 54);
        assert_eq!(k.voice_index("af_alloy").unwrap(), 0);
        assert_eq!(k.voice_index("af_heart").unwrap(), 3);
        assert_eq!(k.voice_index("em_santa").unwrap(), 53);
        assert_eq!(k.voice_index("7").unwrap(), 7);
        assert!(k.voice_index("nope").is_err());
    }

    #[test]
    fn numeric_voices_are_range_checked() {
        assert!(find("kokoro").unwrap().voice_index("54").is_err());
        assert_eq!(find("phonon").unwrap().voice_index("3").unwrap(), 3);
        assert!(find("phonon").unwrap().voice_index("31").is_err());
        assert_eq!(find("piper-lessac").unwrap().voice_index("0").unwrap(), 0);
        assert!(find("piper-lessac").unwrap().voice_index("1").is_err());
        assert_eq!(find("supertonic").unwrap().voice_index("9").unwrap(), 9);
        assert!(find("supertonic").unwrap().voice_index("10").is_err());
        for m in MODELS {
            assert!(m.voice_index(m.default_voice()).is_ok(), "{}", m.id);
        }
    }

    #[test]
    fn every_archive_model_has_a_sha256() {
        for m in MODELS
            .iter()
            .filter(|m| !matches!(m.family, Family::Phonon | Family::Breeze))
        {
            assert_eq!(m.sha256.len(), 64, "{}", m.id);
            assert!(m.sha256.bytes().all(|b| b.is_ascii_hexdigit()), "{}", m.id);
        }
    }
}
