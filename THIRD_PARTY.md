# Third-party software and models

vox is GPL-3.0-or-later. This file lists what it builds with and what it downloads. It is a summary, not legal advice: the linked license texts decide.

## Code linked into the `vox` binary

| project | license |
|---------|---------|
| [eSpeak NG](https://github.com/espeak-ng/espeak-ng), through [piper-phonemize](https://github.com/csukuangfj/piper-phonemize) | GPL-3.0-or-later |
| [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) | Apache-2.0 |
| kaldi-native-fbank, OpenFst, kissfft, ssentencepiece, utf8proc (bundled with sherpa-onnx) | see each project; they need notices if you ship binaries |
| [ONNX Runtime](https://github.com/microsoft/onnxruntime) | MIT |
| [ptts](https://crates.io/crates/ptts) (Phonon runtime) | MIT or Apache-2.0 |

`cargo metadata` lists the license of every Rust dependency.

## Models, downloaded on request and not part of this repository

| vox model | source | license |
|-----------|--------|---------|
| `phonon` | [Gradium Phonon 31M](https://huggingface.co/gradium/phonon-31m-en) and its voices | Apache-2.0 |
| `kokoro` | [Kokoro 82M](https://huggingface.co/hexgrad/Kokoro-82M) | Apache-2.0 |
| `supertonic` | [Supertonic 3](https://huggingface.co/Supertone/supertonic-3) | OpenRAIL-M (use restrictions) |
