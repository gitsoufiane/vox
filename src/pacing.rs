//! Give every sentence the same pause: models add up to a second of silence of their own.

/// About -46 dBFS. Lower than audible speech, so soft consonants survive the trim.
const QUIET: f32 = 0.005;
/// Silence kept before and after the speech of a sentence, so no onset or release is cut.
const HEAD_MS: u32 = 20;
const TAIL_MS: u32 = 40;
/// Gap between sentences. With the margins this gives about 400 ms, near the median pause
/// measured in read speech (398 ms for news, mdpi.com/2226-471X/8/1/23).
const SENTENCE_GAP_MS: u32 = 330;
/// Gap after a chunk that did not end a sentence (a list item, a heading, a very long run).
const BREAK_GAP_MS: u32 = 220;

/// Streams one utterance: trims the silence around each sentence and puts a fixed gap
/// between sentences. Quiet audio is held back until speech follows it.
pub struct Pacer {
    rate: u32,
    speed: f32,
    held: Vec<f32>,
    /// Gap owed before the next speech; 0 before the first sentence.
    gap: usize,
    started: bool,
}

impl Pacer {
    pub fn new(rate: u32, speed: f32) -> Self {
        Self {
            rate,
            speed,
            held: Vec::new(),
            gap: 0,
            started: false,
        }
    }

    fn samples(&self, ms: u32) -> usize {
        (self.rate as u64 * ms as u64 / 1000) as usize
    }

    pub fn push(&mut self, mut chunk: Vec<f32>, sink: &mut impl FnMut(Vec<f32>)) {
        let loud = |s: &f32| s.abs() >= QUIET;
        let Some(last) = chunk.iter().rposition(loud) else {
            self.held.append(&mut chunk);
            return;
        };
        let tail = chunk.split_off(last + 1);
        let mut out = std::mem::take(&mut self.held);
        out.append(&mut chunk);
        if !self.started {
            self.started = true;
            let first = out.iter().position(loud).unwrap_or(0);
            out.drain(..first.saturating_sub(self.samples(HEAD_MS)));
            let gap = std::mem::take(&mut self.gap);
            out.splice(0..0, std::iter::repeat_n(0.0, gap));
        }
        self.held = tail;
        sink(out);
    }

    /// Close the current sentence: keep a short tail and owe a gap to the next one.
    pub fn end(&mut self, sentence: &str, sink: &mut impl FnMut(Vec<f32>)) {
        let mut tail = std::mem::take(&mut self.held);
        if !self.started {
            return;
        }
        tail.truncate(self.samples(TAIL_MS));
        if !tail.is_empty() {
            sink(tail);
        }
        let full = sentence
            .trim_end_matches(['"', '”', '’', '\'', ')'])
            .ends_with(['.', '!', '?', '。', '！', '？']);
        let ms = if full { SENTENCE_GAP_MS } else { BREAK_GAP_MS };
        self.gap = self.samples((ms as f32 / self.speed) as u32);
        self.started = false;
    }
}

#[cfg(test)]
mod tests {
    use super::Pacer;

    // 1000 Hz makes one sample one millisecond.
    fn run(speed: f32, sentences: &[(&str, &[Vec<f32>])]) -> Vec<f32> {
        let mut pacer = Pacer::new(1000, speed);
        let mut out = Vec::new();
        for (text, chunks) in sentences {
            for c in *chunks {
                pacer.push(c.clone(), &mut |s| out.extend(s));
            }
            pacer.end(text, &mut |s| out.extend(s));
        }
        out
    }

    fn quiet(n: usize) -> Vec<f32> {
        vec![0.0; n]
    }

    fn loud(n: usize) -> Vec<f32> {
        vec![0.5; n]
    }

    #[test]
    fn trims_edges_and_adds_one_gap_between_sentences() {
        let a = [quiet(200), loud(10), quiet(500)];
        let b = [quiet(300), loud(10), quiet(900)];
        let out = run(1.0, &[("A.", &a), ("B.", &b)]);
        // head 20 + speech + tail 40, gap 330, then the same again.
        assert_eq!(out.len(), 20 + 10 + 40 + 330 + 20 + 10 + 40);
        assert!(out[70..420].iter().all(|s| *s == 0.0));
    }

    #[test]
    fn keeps_pauses_inside_a_sentence() {
        let chunks = [loud(10), quiet(250), loud(10)];
        assert_eq!(run(1.0, &[("A", &chunks)]).len(), 270);
    }

    #[test]
    fn gap_follows_punctuation_and_speed() {
        let c = [loud(10)];
        assert_eq!(run(1.0, &[("Title", &c), ("B.", &c)]).len(), 20 + 220);
        assert_eq!(run(2.0, &[("A.", &c), ("B.", &c)]).len(), 20 + 165);
    }

    #[test]
    fn silent_sentences_give_no_audio_and_no_gap() {
        let s = [quiet(400)];
        let c = [loud(10)];
        assert!(run(1.0, &[("A.", &s)]).is_empty());
        assert_eq!(run(1.0, &[("A.", &s), ("B.", &c)]).len(), 10);
    }
}
