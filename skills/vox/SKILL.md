---
name: vox
description: Speak text aloud on this Mac with vox, a local Rust text-to-speech CLI (Gradium Phonon by default, plus Kokoro and other models). Use when the user says "read this aloud", "say it", "speak", "read me the answer", "TTS", "text to speech", "change the voice", "try another TTS model", "install a voice model", "stop talking", or asks to save speech as a WAV file. Also for questions about the Ctrl+Option+S hotkey that reads selected text in any app.
---

# vox

`vox` is a local text-to-speech CLI, installed with `brew install gitsoufiane/vox/vox` (binary `$(brew --prefix)/bin/vox`) or `npm install -g github:gitsoufiane/vox --allow-git=all --allow-scripts=github:gitsoufiane/vox`; source: [gitsoufiane/vox](https://github.com/gitsoufiane/vox). A launchd daemon (`dev.vox.daemon`) keeps the model loaded, so speech starts in about 0.03 s. Everything runs offline after a model is downloaded. `vox skill install` writes this skill to `$PI_CODING_AGENT_DIR/skills/vox/` (default `~/.pi/agent/skills/vox`).

## Speak

```bash
vox say "Text to read."               # waits until speech ends
vox say --no-wait "Long text..."      # returns when audio starts; use from the agent
echo "text" | vox say                 # stdin
vox say                               # clipboard
vox say -v am_michael -s 1.2 "Hi"     # voice and speed for one call
vox say -m supertonic "Hi"            # another model for one call
vox say -o /tmp/out.wav "Hi"          # write a 16-bit WAV, no playback
vox stop                              # stop current speech
```

- From the agent, use `--no-wait` for anything longer than one sentence, so the `bash` call does not block for the whole speech.
- A new `vox say` replaces the speech that is playing.
- Speak only what the user asked to hear. vox drops Markdown marks itself; read code only when asked.
- Lists and headings are read as separate sentences; wrapped lines of one sentence are joined.
- `--speed` must be between 0.25 and 4.0.

## Models and voices

```bash
vox models                          # catalog, size, installed, default
vox install supertonic              # download from the k2-fsa sherpa-onnx release
vox try kitten-mini                 # download if needed, speak a test line, print timing
vox use kokoro -v af_bella -s 1.1   # set default model, voice, speed (daemon picks it up)
vox use                             # in a terminal: pick the model and voice from a list
vox voices [model]                  # voice names and ids
vox remove kokoro-int8
vox status                          # config, daemon state, paths
```

Catalog ids: `phonon` (default; Gradium Phonon 31M, English, fastest, voices `default`, `Zoey`, `Hugh`, `Easton`, ... from `vox voices phonon`; `-s` changes its rate only a little), `kokoro` (54 voices in 9 languages), `kokoro-int8`, `kitten-nano`, `kitten-mini`, `piper-lessac`, `piper-ryan`, `supertonic` (44.1 kHz, numbered voices 0-9, English only in vox), `breeze` (Breeze TTS 2 through `mlx-audio`, voices `woman` and `man`, 7.6 GB, needs `uv` and about 10 GB memory, about real time, ignores `-s`, research and non-commercial use only). A voice can be a name or its number from `vox voices`. Every download is checked against a pinned SHA-256. `vox install <id>` also makes that model the default when the current default is not installed. The first letter of a Kokoro voice picks the pronunciation language: `a` US English, `b` British, `e` Spanish, `f` French, `h` Hindi, `i` Italian, `p` Brazilian Portuguese, `j` Japanese, `z` Chinese (Japanese and Chinese use eSpeak, so they are rougher than upstream Kokoro). Models live in `~/Library/Application Support/vox/models`; config is `config.json` next to them.

## Hotkey and other apps

- Any app: select text, press Ctrl+Option+S; Ctrl+Option+X stops. The vox daemon registers these keys itself (no skhd). Copying the selection needs Accessibility access for the `vox` binary (`which vox`, for Homebrew `$(brew --prefix)/bin/vox`).
- `vox hotkeys` shows the keys and opens the Accessibility pane. `vox hotkeys --speak ctrl+alt+r --stop ""` changes them (`""` turns one off); then run `vox daemon install` to restart the daemon.

## Menu bar

The daemon shows a menu bar icon: a waveform when idle, a speaker while talking, with Stop Speaking and Quit vox.

## Daemon

```bash
vox daemon install    # launchd agent, starts at login
vox daemon stop       # launchd restarts it only after a crash
vox daemon uninstall
```

Log: `~/Library/Application Support/vox/daemon.log`. Without the daemon, `vox say` loads the model itself (about 0.5 s more).

## Pitfalls

- vox cleans the text before it speaks: Markdown marks and emoji are dropped, a URL is read as its host name, a fenced code block is read as "Code block". To have code read out, pass it without fences.
- Put `--` before text that starts with a dash and no space, such as `-- -v means verbose`.
- `vox say --selection` and the speak hotkey press Cmd+C; the process that does it needs Accessibility access, otherwise it fails with a clear error. The clipboard is put back afterwards, with every type (text, images, files); with no selection nothing is spoken.
- If a hotkey does nothing, another app may own the same keys: check `vox status` and `daemon.log` for `cannot register`, then pick other keys with `vox hotkeys`.
- After editing this skill in the repository, run `vox skill install` again (the text is built into the binary), then `/reload` in Pi.
- `kokoro-int8` is about 4x slower than `kokoro` on Apple CPUs (measured on an M4 Pro); prefer `kokoro`.
- If the daemon is not running, check `daemon.log`: it does not start when the default model is missing. Run `vox use` to pick an installed one, then `vox daemon install`.
- Exit code 1 with `unknown voice` or `not installed` means fix the argument or run `vox install <id>`; do not retry the same call.

## Verification

- `vox status` shows `daemon: running`.
- `vox say -o /tmp/v.wav "test"` exits 0 and `afinfo /tmp/v.wav` shows a duration above 0.
