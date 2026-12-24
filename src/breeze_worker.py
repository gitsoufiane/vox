"""Breeze TTS 2 worker for vox: keeps the model loaded and answers one request at a time.

Args: <model dir>. Stdin: one JSON object per line: voice, instruct, ref_text, text.
Stdout frames: u32 LE tag, then payload. Tag n>0: n float32 samples. 0: done.
ERROR: u32 length and a UTF-8 message. READY: u32 process id. SIGUSR1 cancels.
"""

import json
import os
import signal
import struct
import sys

ERROR, READY = 0xFFFFFFFF, 0xFFFFFFFE
cancelled = False


def cancel(*_):
    global cancelled
    cancelled = True


def send(out, tag, payload=b""):
    out.write(struct.pack("<I", tag) + payload)
    out.flush()


def reference(model, model_dir, voice, instruct, ref_text):
    """A designed voice differs on every call, so design it once and clone that clip."""
    path = os.path.join(model_dir, "voices", voice + ".wav")
    if not os.path.exists(path):
        import mlx.core as mx
        import numpy as np
        from mlx_audio.audio_io import write as write_wav

        os.makedirs(os.path.dirname(path), exist_ok=True)
        parts = model.generate(text=ref_text, instruct=instruct, cfg_scale=4, seed=7)
        audio = mx.concatenate([r.audio for r in parts])
        write_wav(path + ".tmp", np.array(audio), model.sample_rate, format="wav")
        os.replace(path + ".tmp", path)
    return path


def main():
    global cancelled
    # mlx-audio prints to stdout; keep the real one for frames only, before importing it.
    out = os.fdopen(os.dup(1), "wb")
    os.dup2(2, 1)
    import numpy as np
    from mlx_audio.tts import load

    signal.signal(signal.SIGUSR1, cancel)
    model_dir = sys.argv[1]
    model = load(model_dir)
    send(out, READY, struct.pack("<I", os.getpid()))

    for line in sys.stdin:
        cancelled = False
        try:
            req = json.loads(line)
            ref = reference(
                model, model_dir, req["voice"], req["instruct"], req["ref_text"]
            )
            for r in model.generate(
                text=req["text"],
                ref_audio=ref,
                ref_text=req["ref_text"],
                stream=True,
                streaming_interval=0.5,
            ):
                if cancelled:
                    break
                pcm = np.asarray(r.audio, dtype="<f4")
                if pcm.size:
                    send(out, pcm.size, pcm.tobytes())
            send(out, 0)
        except Exception as e:
            # The exception type only: the message can quote the text, which can be a secret.
            msg = type(e).__name__.encode()
            send(out, ERROR, struct.pack("<I", len(msg)) + msg)


main()
