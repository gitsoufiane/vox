use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use sherpa_onnx::{GenerationConfig, OfflineTts, OfflineTtsConfig};

use crate::catalog::{Family, Model};
use crate::pacing::Pacer;
use crate::store;

pub struct Engine {
    pub model: &'static Model,
    backend: Backend,
}

enum Backend {
    Sherpa { tts: OfflineTts, lang: String },
    Phonon(crate::phonon::Phonon),
    Breeze(crate::breeze::Breeze),
}

pub struct Request<'a> {
    pub text: &'a str,
    pub voice: Option<&'a str>,
    pub speed: f32,
}

impl Engine {
    pub fn load(model: &'static Model, threads: i32) -> Result<Self> {
        if !store::is_installed(model) {
            bail!(
                "model '{}' is not installed; run `vox install {}`",
                model.id,
                model.id
            );
        }
        let dir = store::model_path(model);
        if model.family == Family::Phonon {
            let p = crate::phonon::Phonon::load(&dir)
                .with_context(|| format!("Phonon could not load {}", dir.display()))?;
            return Ok(Self {
                model,
                backend: Backend::Phonon(p),
            });
        }
        if model.family == Family::Breeze {
            let b = crate::breeze::Breeze::load(&dir)
                .with_context(|| format!("Breeze could not load {}", dir.display()))?;
            return Ok(Self {
                model,
                backend: Backend::Breeze(b),
            });
        }
        let cfg = OfflineTtsConfig {
            model: model.engine_config(&dir, threads),
            ..Default::default()
        };
        let tts = OfflineTts::create(&cfg)
            .with_context(|| format!("sherpa-onnx could not load {}", dir.display()))?;
        let lang = match tts.lang() {
            l if l.is_empty() => "en-us".to_string(),
            l => l,
        };
        Ok(Self {
            model,
            backend: Backend::Sherpa { tts, lang },
        })
    }

    pub fn sample_rate(&self) -> u32 {
        match &self.backend {
            Backend::Sherpa { tts, .. } => tts.sample_rate() as u32,
            Backend::Phonon(p) => p.sample_rate(),
            Backend::Breeze(_) => crate::breeze::SAMPLE_RATE,
        }
    }

    /// Speak `req.text` sentence by sentence and pass each chunk of samples to `sink`.
    /// Stops early when `cancel` no longer equals `epoch`.
    pub fn synth(
        &mut self,
        req: &Request,
        cancel: &Arc<AtomicU64>,
        epoch: u64,
        mut sink: impl FnMut(Vec<f32>),
    ) -> Result<()> {
        let model = self.model;
        let mut pacer = Pacer::new(self.sample_rate(), req.speed);
        match &mut self.backend {
            Backend::Phonon(p) => p.set_speed(req.speed)?,
            // shortcut: mlx-audio's Breeze has no speed control, so `speed` only scales the
            // pauses; add time stretching if a user needs it.
            Backend::Breeze(_) if req.speed != 1.0 => {
                eprintln!("vox: breeze ignores speed {}", req.speed)
            }
            _ => {}
        }
        let rate_sink = &mut sink;
        speak(
            req.text,
            &mut pacer,
            cancel,
            epoch,
            rate_sink,
            |sentence, paced| {
                let voice = req.voice.unwrap_or(model.default_voice());
                match &mut self.backend {
                    Backend::Phonon(p) => {
                        let index = model.voice_index(voice)?;
                        p.synth(sentence, model.voices[index], cancel, epoch, &mut |s| {
                            paced(s)
                        })
                    }
                    Backend::Breeze(b) => b.synth(
                        sentence,
                        model.voice_index(voice)?,
                        cancel,
                        epoch,
                        &mut |s| paced(s),
                    ),
                    Backend::Sherpa { tts, lang } => {
                        let one = Request {
                            text: sentence,
                            ..*req
                        };
                        sherpa_sentence(model, tts, lang, &one, cancel, epoch, paced)
                    }
                }
            },
        )
    }
}

/// Clean the text, then synthesize it sentence by sentence with even pauses.
fn speak(
    text: &str,
    pacer: &mut Pacer,
    cancel: &AtomicU64,
    epoch: u64,
    sink: &mut impl FnMut(Vec<f32>),
    mut synth: impl FnMut(&str, &mut dyn FnMut(Vec<f32>)) -> Result<()>,
) -> Result<()> {
    for sentence in split_sentences(&crate::text::clean(text)) {
        if cancel.load(Ordering::SeqCst) != epoch {
            break;
        }
        synth(&sentence, &mut |samples| pacer.push(samples, sink))?;
        if cancel.load(Ordering::SeqCst) != epoch {
            break;
        }
        pacer.end(&sentence, sink);
    }
    Ok(())
}

fn sid_for(model: &Model, tts: &OfflineTts, voice: Option<&str>) -> Result<i32> {
    let sid = model.voice_index(voice.unwrap_or(model.default_voice()))? as i32;
    let n = tts.num_speakers().max(1);
    if sid >= n {
        bail!(
            "voice id {sid} is out of range: {} has {n} voices",
            model.id
        );
    }
    Ok(sid)
}

fn sherpa_sentence(
    model: &Model,
    tts: &OfflineTts,
    model_lang: &str,
    req: &Request,
    cancel: &Arc<AtomicU64>,
    epoch: u64,
    mut sink: impl FnMut(Vec<f32>),
) -> Result<()> {
    let sentence = req.text;
    let sid = sid_for(model, tts, req.voice)?;
    let lang = match model.family {
        Family::Kokoro => model
            .voices
            .get(sid as usize)
            .and_then(|v| kokoro_lang(v))
            .unwrap_or(model_lang),
        _ => model_lang,
    };
    let extra = (model.family == Family::Supertonic)
        .then(|| [("lang".to_string(), serde_json::json!("en"))].into());
    let phonemes = if model.needs_phonemes() {
        let r = piper_phonemize::phonemize(sentence, lang).context("phonemizer failed")?;
        let v: Vec<Vec<i32>> = (0..r.num_sentences())
            .filter_map(|i| r.get_phonemes(i))
            .filter(|p| !p.is_empty())
            .collect();
        if v.is_empty() {
            return Ok(());
        }
        Some(v)
    } else {
        None
    };
    let cfg = GenerationConfig {
        sid,
        speed: req.speed,
        phoneme_codepoints: phonemes,
        extra,
        ..Default::default()
    };
    let c = cancel.clone();
    let audio = tts.generate_with_config(
        sentence,
        &cfg,
        Some(move |_: &[f32], _: f32| c.load(Ordering::SeqCst) == epoch),
    );
    if cancel.load(Ordering::SeqCst) != epoch {
        return Ok(());
    }
    match audio {
        Some(a) if !a.samples().is_empty() => sink(a.samples().to_vec()),
        Some(_) => {}
        // Not the text itself: it can be a selected secret, and errors reach daemon.log.
        None => bail!(
            "{} could not speak a {}-character sentence",
            model.id,
            sentence.chars().count()
        ),
    }
    Ok(())
}

/// eSpeak language for a Kokoro voice, from the first letter of its name.
/// Same mapping as `ALIASES`/`LANG_CODES` in hexgrad/kokoro `pipeline.py`. Upstream uses
/// misaki, not eSpeak, for Japanese and Chinese, so those two are only approximate here.
/// piper-phonemize 1.6.1 rejects "fr-fr" and "en-gb", so the eSpeak voice names are used.
fn kokoro_lang(voice: &str) -> Option<&'static str> {
    Some(match voice.chars().next()? {
        'a' => "en-us",
        'b' => "en-gb-x-rp",
        'e' => "es",
        'f' => "fr",
        'h' => "hi",
        'i' => "it",
        'p' => "pt-br",
        'j' => "ja",
        'z' => "cmn",
        _ => return None,
    })
}

/// Split text into sentence-sized chunks so playback can start after the first one.
pub fn split_sentences(text: &str) -> Vec<String> {
    // Break at a space after SOFT_MAX chars; break anywhere at HARD_MAX (text without spaces).
    const SOFT_MAX: usize = 300;
    const HARD_MAX: usize = 600;
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut len = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' {
            flush(&mut out, &mut cur, &mut len);
            continue;
        }
        let c = if c.is_whitespace() { ' ' } else { c };
        if c == ' ' && (cur.is_empty() || cur.ends_with(' ')) {
            continue;
        }
        cur.push(c);
        len += 1;
        let next_is_break = chars.peek().is_none_or(|n| n.is_whitespace());
        let end = match c {
            '。' | '！' | '？' => true,
            '!' | '?' | ';' => next_is_break,
            '.' => next_is_break && !ends_with_abbreviation(&cur),
            // `He said "Stop." Then` ends after the closing quote or bracket.
            '"' | '”' | '’' | '\'' | ')' => {
                next_is_break && cur.chars().rev().nth(1).is_some_and(|p| ".!?".contains(p))
            }
            _ => false,
        };
        if end || (len >= SOFT_MAX && c == ' ') || len >= HARD_MAX {
            flush(&mut out, &mut cur, &mut len);
        }
    }
    flush(&mut out, &mut cur, &mut len);
    out
}

/// `cur` ends with '.'; true for a title or initials: "Dr.", "J.", "U.S.", "e.g.".
/// shortcut: "... in the U.S. Then" stays one chunk; that only delays the next audio.
fn ends_with_abbreviation(cur: &str) -> bool {
    const TITLES: &[&str] = &["mr", "mrs", "ms", "dr", "prof", "st", "jr", "sr", "vs"];
    let word = cur[..cur.len() - 1]
        .rsplit(' ')
        .next()
        .unwrap_or("")
        .trim_start_matches(|c: char| !c.is_alphanumeric());
    let initials = !word.is_empty()
        && word.split('.').all(|part| {
            let mut it = part.chars();
            matches!((it.next(), it.next()), (Some(c), None) if c.is_alphabetic())
        })
        && (word.contains('.') || word.chars().all(char::is_uppercase));
    initials || TITLES.contains(&word.to_lowercase().as_str())
}

fn flush(out: &mut Vec<String>, cur: &mut String, len: &mut usize) {
    let t = cur.trim();
    if t.chars().any(|c| c.is_alphanumeric()) {
        out.push(t.to_string());
    }
    cur.clear();
    *len = 0;
}

#[cfg(test)]
mod tests {
    use super::{kokoro_lang, speak, split_sentences};
    use crate::pacing::Pacer;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn speech_is_cleaned_split_and_paced() {
        let mut pacer = Pacer::new(1000, 1.0);
        let (mut heard, mut out) = (Vec::new(), Vec::new());
        speak(
            "**Bold** one. Next.",
            &mut pacer,
            &AtomicU64::new(0),
            0,
            &mut |s| out.extend(s),
            |sentence, sink| {
                heard.push(sentence.to_string());
                sink([vec![0.0; 500], vec![0.5; 10], vec![0.0; 500]].concat());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(heard, ["Bold one.", "Next."]);
        // head 20 + speech 10 + tail 40, a 330 ms gap, then the same again.
        assert_eq!(out.len(), 70 + 330 + 70);
    }

    #[test]
    fn kokoro_voice_picks_language() {
        assert_eq!(kokoro_lang("af_heart"), Some("en-us"));
        assert_eq!(kokoro_lang("bm_george"), Some("en-gb-x-rp"));
        assert_eq!(kokoro_lang("zf_xiaobei"), Some("cmn"));
        assert_eq!(kokoro_lang("3"), None);
    }

    #[test]
    fn every_kokoro_language_is_known_to_the_phonemizer() {
        for v in crate::catalog::find("kokoro").unwrap().voices {
            let lang = kokoro_lang(v).unwrap();
            assert!(
                piper_phonemize::phonemize("hello", lang).is_some(),
                "{v} -> {lang}"
            );
        }
    }

    #[test]
    fn splits_on_sentence_ends() {
        assert_eq!(
            split_sentences("Hi there. How are you?  Fine!"),
            vec!["Hi there.", "How are you?", "Fine!"]
        );
    }

    #[test]
    fn keeps_decimals_and_urls_together() {
        assert_eq!(
            split_sentences("Pi is 3.14 and see example.com today."),
            vec!["Pi is 3.14 and see example.com today."]
        );
    }

    #[test]
    fn drops_empty_and_punctuation_only() {
        assert!(split_sentences("   ").is_empty());
        assert!(split_sentences("... !!").is_empty());
        assert_eq!(split_sentences("\n\nHello\n\n"), vec!["Hello"]);
    }

    #[test]
    fn splits_on_line_breaks() {
        assert_eq!(
            split_sentences("# Title\n- first item\n- second item"),
            vec!["# Title", "- first item", "- second item"]
        );
    }

    #[test]
    fn splits_cjk_without_spaces() {
        assert_eq!(
            split_sentences("你好。今天很好！"),
            vec!["你好。", "今天很好！"]
        );
    }

    #[test]
    fn keeps_abbreviations_and_initials() {
        assert_eq!(
            split_sentences("Dr. Smith met J. Doe. Then left."),
            vec!["Dr. Smith met J. Doe.", "Then left."]
        );
        assert_eq!(
            split_sentences("The U.S. Army is here, e.g. today. Bye."),
            vec!["The U.S. Army is here, e.g. today.", "Bye."]
        );
    }

    #[test]
    fn splits_after_closing_quote() {
        assert_eq!(
            split_sentences("He said \"Stop.\" Then he left. (See this.) Ok."),
            vec!["He said \"Stop.\"", "Then he left.", "(See this.)", "Ok."]
        );
        assert_eq!(
            split_sentences("It's \"fine\" here."),
            vec!["It's \"fine\" here."]
        );
    }

    #[test]
    fn caps_text_without_spaces() {
        let long = "x".repeat(2000);
        let parts = split_sentences(&long);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| p.chars().count() <= 600));
    }

    #[test]
    fn caps_very_long_runs() {
        let long = "word ".repeat(200);
        let parts = split_sentences(&long);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| p.chars().count() <= 305));
    }
}
