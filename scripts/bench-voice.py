"""Benchmark local Kova engines without playback. Run with a release binary."""
import argparse
import array
import json
import pathlib
import statistics
import subprocess
import sys
import tempfile
import wave

PROMPTS = [
    "The rain has stopped and the sun is coming out.",
    "I checked the calendar. Your next meeting starts in twenty minutes.",
    "Here is the plan for the afternoon. First, let's review the changes together. "
    "Then we can run the tests and see how much faster the new version is.",
]
OPTIONS = {
    "kokoro": {"voice": "af_heart"},
    "orpheus": {"voice": "tara"},
    "maya1_q8": {"description": "Warm, clear American female voice."},
    "qwen3_customvoice_q8": {"voice": "vivian"},
    "qwen3_voicedesign_q8": {"description": "Warm, clear American female voice."},
}
REFERENCE_MODELS = {"qwen3_base_q8", "fish_s2_q4_k_m", "fish_s2_q5_k_m",
                    "fish_s2_q6_k", "fish_s2_q8_0"}


def validate(path, duration):
    with wave.open(str(path)) as f:
        if (f.getframerate(), f.getsampwidth(), f.getnchannels()) != (24000, 2, 1):
            raise ValueError(f"Unexpected format in {path}")
        samples = array.array("h", f.readframes(f.getnframes()))
        if sys.byteorder != "little":
            samples.byteswap()
        if abs(len(samples) / 24000 - duration) > 0.001 or max(map(abs, samples), default=0) < 100:
            raise ValueError(f"Empty, truncated or silent audio in {path}")


def run(binary, model, repeats, root, references):
    def options(j):
        if model in REFERENCE_MODELS:
            return {"voice": references[j % len(references)]}
        return OPTIONS[model]

    jobs = [
        dict(text=text, output=str(root / f"{model}-{i}-{j}.wav"), **options(j))
        for i in range(repeats)
        for j, text in enumerate(PROMPTS)
    ]
    result = subprocess.run(
        [binary, "tts", "batch", "--model", model, "--input", "-", "--json"],
        input=json.dumps(jobs), text=True, capture_output=True, timeout=900,
    )
    if result.returncode:
        raise RuntimeError(result.stderr[-800:] or result.stdout[-800:])
    report = json.loads(result.stdout.strip().splitlines()[-1])
    files = report["files"]
    if len(files) != len(jobs):
        raise ValueError("Missing benchmark clips")
    for job, clip in zip(jobs, files):
        validate(job["output"], clip["duration_seconds"])
    speeds = [round(1 / clip["real_time_factor"], 3) for clip in files]
    print(json.dumps(dict(model=model, load_seconds=report["load_seconds"],
                          first_pcm_seconds=[round(c["first_pcm_seconds"], 3) for c in files],
                          speed_vs_realtime=speeds, median=statistics.median(speeds),
                          slowest=min(speeds))), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("models", nargs="+", choices=sorted(REFERENCE_MODELS | OPTIONS.keys()))
    parser.add_argument("--reference", action="append", help="Saved voice ID, repeat to alternate")
    parser.add_argument("--binary", default="kova")
    parser.add_argument("--repeats", type=int, default=2)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("repeats must be positive")
    with tempfile.TemporaryDirectory() as tmp:
        for model in args.models:
            run(args.binary, model, args.repeats, pathlib.Path(tmp), args.reference or ["preset:elena"])
