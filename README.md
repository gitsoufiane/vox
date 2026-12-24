# vox

Fast local text-to-speech for macOS. One Rust binary, offline after the first model download.

- Engine: [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) 2.0.4, ONNX Runtime linked in statically.
- Words outside the model lexicon: [piper-phonemize](https://crates.io/crates/piper-phonemize) (eSpeak NG, data embedded).
- Models: from the official `tts-models` release of sherpa-onnx.
- Daemon: keeps the model loaded and plays audio while later sentences are still generated.

## Install

Homebrew. The repository is its own tap (`Formula/vox.rb`):

```bash
brew tap gitsoufiane/vox https://github.com/gitsoufiane/vox
brew install gitsoufiane/vox/vox
```

npm. Builds the binary with Cargo during install; npm 12 needs both flags; the second names the git source, not the package:

```bash
npm install -g github:gitsoufiane/vox --allow-git=all --allow-scripts=github:gitsoufiane/vox
```

From a checkout: `cargo install --path . --locked`.

## Upgrade

```bash
brew update
brew upgrade gitsoufiane/vox/vox
```

Use the full name: plain `brew upgrade vox` picks an unrelated music player cask. `brew upgrade` with no name upgrades vox too.

From 0.5.0 on, the daemon restarts itself when idle after an upgrade. From an older version, run `vox daemon install` once. If the selection hotkey stops working after an upgrade, turn `vox` off and on again in System Settings > Privacy & Security > Accessibility: macOS ties that permission to the exact binary.

Then, for any of these:

```bash
vox install phonon                         # downloads the default model
vox daemon install                          # start at login
vox skill install                           # Pi agent skill, then /reload in Pi
```

Both packages build from source, so they need a Rust toolchain: Homebrew installs it as a build dependency, and npm expects `cargo` on PATH (`brew install rust`).

The skill text lives in `skills/vox/SKILL.md` and is built into the binary. `vox skill install` writes it to `$PI_CODING_AGENT_DIR/skills/vox/` (default `~/.pi/agent`); run it again after you change the skill and rebuild.

The first build downloads the prebuilt sherpa-onnx and piper-phonemize static libraries from their GitHub releases. Those crates do not check a hash; the Homebrew formula pins the two archives with `resource` blocks and SHA-256, so a `brew install` build fails if either changes upstream.

## Use

```bash
vox say "Hello there."
echo "From stdin" | vox say
vox say                         # clipboard
vox say --selection --no-wait   # copy the front app's selection, then speak
vox hotkeys                     # show global keys, open the Accessibility pane
vox say -o out.wav "To a file"
vox stop

vox models                      # catalog and state
vox try supertonic              # download, speak a test line, print timing
vox use                         # pick the model and voice from a list
vox use kokoro -v af_bella -s 1.1
vox install                     # pick a model to download
vox remove                      # pick an installed model to delete
vox voices
vox status
```

`vox use`, `vox install`, `vox remove`, and `vox try` open a picker when you leave out the model id and run in a terminal: arrow keys move, typing filters, Enter selects, Esc cancels. When stdin or stdout is not a terminal (scripts, pipes), pass the id as an argument.

## Models

| id | size | notes |
|----|------|-------|
| `phonon` | 69 MB | default; [Gradium Phonon 31M](https://huggingface.co/gradium/phonon-31m-en), English, 31 voices (`default` plus the US and UK voices of `gradium/phonon-voices`), fastest |
| `kokoro` | 334 MB | 54 voices in 9 languages |
| `kokoro-int8` | 126 MB | smaller, about 4x slower on Apple CPUs |
| `kitten-nano` | 30 MB | 8 English voices |
| `kitten-mini` | 64 MB | 8 English voices |
| `piper-lessac` | 20 MB | one voice, fastest; research use only |
| `piper-ryan` | 33 MB | one male voice; non-commercial use only |
| `supertonic` | 123 MB | 44.1 kHz, 10 numbered voices, English only in vox |
| `breeze` | 7630 MB | [Breeze TTS 2](https://huggingface.co/BreezeBlue/Breeze-TTS-2) MLX, voices `woman`, `man`; research and non-commercial use only |

Every model file is checked against a SHA-256 pinned in `src/catalog.rs`, `src/phonon.rs` or `src/breeze.rs`, and a model counts as installed only after it is fully unpacked. A voice can be a name or its number from `vox voices`. `vox install <id>` also makes that model the default when the current default is not installed.

`breeze` needs Apple Silicon, [`uv`](https://docs.astral.sh/uv/) (`brew install uv`) and about 10 GB of memory. It runs `mlx-audio` in a Python worker, ignores `--speed`, and generates at about real time, so long text can have gaps. Each voice is designed once, then cloned from that clip.

Phonon runs through the [`ptts`](https://crates.io/crates/ptts) crate (q8 weights on the CPU), not sherpa-onnx. `vox install phonon` downloads pinned files from Hugging Face. Its speed setting is the model's `duration_delta`, which changes the rate less than other models: `-s 1.5` made one sentence about 10% shorter.

The first letter of a Kokoro voice sets the pronunciation language (`a` US English, `b` British, `e` Spanish, `f` French, `h` Hindi, `i` Italian, `p` Brazilian Portuguese, `j` Japanese, `z` Chinese), the same mapping as upstream Kokoro. Japanese and Chinese go through eSpeak here, not misaki, so they are rougher.

To add a model, add an entry to `MODELS` in `src/catalog.rs` with the release archive name and its SHA-256 (the `digest` of the asset in `gh api repos/k2-fsa/sherpa-onnx/releases/tags/tts-models`). Kokoro, Kitten, Piper (VITS) and Supertonic layouts are supported.

## Measured on an M4 Pro (`vox try`, one sentence, cold process)

| model | load | first audio | speed |
|-------|------|-------------|-------|
| kokoro | 0.31 s | 0.22 s | 7x real time |
| piper-lessac | 0.49 s | 0.14 s | 9x |
| supertonic | 0.24 s | 0.27 s | 8x |
| kitten-nano | 0.25 s | 0.42 s | 5x |
| kitten-mini | 0.23 s | 0.55 s | 3x |
| phonon | 0.02 s | 0.03 s | 33x |

With the daemon running, `vox say --no-wait` returns after about 0.3 s, when the first sentence is queued.

## Privacy

Speech is generated on your Mac. vox has no telemetry, and it never sends your text anywhere. It uses the network only to build and to download the models you ask for (GitHub and Hugging Face; `breeze` also fetches Python packages through `uv`). vox's own error messages give the length of a sentence, not its text, but an engine library can print its own warnings to the daemon log.

## What is read aloud

Selected text is cleaned before it is spoken: Markdown marks, table borders, emoji and terminal color codes are dropped, an `http` or `https` address is read as its host name, a fenced code block is read as "Code block", and most lines wrapped by a PDF or an email are joined.

## License

vox is free software under the [GNU General Public License v3.0 or later](LICENSE). It links eSpeak NG (GPL) through `piper-phonemize`. Each model has its own license: see [THIRD_PARTY.md](THIRD_PARTY.md) before you use one commercially.

## Files

- Models and config: `~/Library/Application Support/vox` (override with `VOX_HOME`).
- Socket: `vox.sock` in the same folder, mode 0600.
- Daemon log: `daemon.log` in the same folder.
- Launch agent: `~/Library/LaunchAgents/dev.vox.daemon.plist`.

## Menu bar

While the daemon runs, vox shows a waveform icon in the menu bar. It turns into a speaker while vox is talking. The menu has Stop Speaking and Quit vox; after Quit the daemon stays off until the next login or `vox daemon install`.

## Global hotkeys

The daemon registers two keys with the macOS Carbon hotkey API (`global-hotkey` crate), so no extra tool is needed:

- Ctrl+Option+S: copy the selection in the front app and speak it.
- Ctrl+Option+X: stop.

Copying presses Cmd+C, which needs Accessibility access for the `vox` binary: System Settings > Privacy & Security > Accessibility. Afterwards vox puts the clipboard back as it was, with every type (text, images, files). `vox hotkeys --speak ctrl+alt+r --stop ""` changes the keys (`""` turns one off); restart with `vox daemon install`.

The daemon does not start when the default model is missing (it logs why and exits, so launchd does not retry). Run `vox use` to pick an installed model, then `vox daemon install`.
