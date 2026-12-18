---
name: kova-tts
description: Generate local speech audio with Kova for voiceovers, narration, game dialogue, spoken prompts, or saved voices. Use when the user wants speech files, an audio preview, or a list of installed TTS models and voices.
---

# Kova voiceovers

Load `kova-audio-cues` before directing emotion, reactions, pauses or expressive
delivery. It explains which cues work with each local or remote model.

Use `kova` or `"$HOME/.local/bin/kova"` if the agent shell has a minimal PATH.
Render directly in the project. This works in Chat Only mode and does not play
audio or change the assistant voice.

```sh
kova tts models --json
kova tts voices --model kokoro --json
kova tts generate --model kokoro --voice af_heart --text "Welcome aboard." --output audio/intro.wav --json
```

Choose an installed model by its exact ID. Check `controls` and `voices` first.
If a remote server is configured, `kova tts voices --model remote --json`
lists its saved labels, IDs and default. Use `--model remote --voice <id>` for
remote requests, matching the requested name to the ID. Omit `--voice` for the
server profile's default. Remote synthesis sends the script to that server.
Keep local requests local.
If the requested model is missing, report the missing assets rather than substituting
another voice. For a quick draft, prefer Kokoro on CPU when installed.

- Use `--input script.txt` instead of `--text` for scripts, or `--input -` for stdin.
- Kokoro supports `--speed` from 0.5 to 2. Orpheus, Fish and Maya1 accept `--expressive`.
- Maya1 and Qwen3 VoiceDesign take `--description "Warm, quiet narrator"` instead of a voice ID.
- Qwen3 supports `--language`. Fish and Qwen3 Base use locally saved reference voices.
  Use a personal clone only when the user asks for it.

For a preview, render one short line to a new WAV. For dialogue or long narration,
split at natural pauses and reuse the model with `kova tts batch --model kokoro --input clips.json --json`:

```json
[
  {"text":"Are we there yet?", "voice":"af_heart", "output":"audio/01.wav"},
  {"text":"Almost.", "voice":"af_bella", "speed":0.95, "output":"audio/02.wav"}
]
```

Paths are relative to the working directory. Use fresh filenames because existing
files are protected. Run GPU batches sequentially to avoid duplicate model loads.
Use the returned `files[].duration_seconds` for timing edits. Report the output
paths and voice choices. Convert WAVs with ffmpeg if another format is needed.
