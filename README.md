# Kova

Kova is a voice assistant for Linux and [Windows](docs/windows.md). It connects to OpenCode and supports local speech recognition and synthesis.

Kova's source is available under the [MIT License](LICENSE). Third-party runtimes, models and voices have their own terms. Check those terms before redistribution or commercial use.

## What Kova Does

- **Background Voice Engine + Control Panel UI:** Runs quietly in the background (with optional start-at-login and a system tray icon). Opening Kova launches the Control Panel attached to the running background service; closing the window leaves Kova running.
- **Native OpenCode Brain:** Connects via `opencode pair` to any local or remote OpenCode server and hosts Kova's persistent assistant conversation inside a normal OpenCode project (default `~/.local/share/kova/assistant`, or adopt any existing folder). All history, compaction, models, browser tools, and MCP servers work the normal OpenCode way.
- **Disaggregated Project Orchestration:** Pair one or more OpenCode servers, pick default targets (Server / Project / Session / Agent / Model) in the UI or by voice, launch coding workers, and get notified aloud when workers finish or request permission.
- **Local Voice Compute:**
  - CPU Wake Word (`openWakeWord` — `hey_jarvis` default, freely swappable to a custom `kova` `.onnx` model)
  - CPU Silero VAD + Parakeet STT (`sherpa-onnx`, 0 GB VRAM) + Hex-style Vocabulary ("sounds like") corrections
  - Vulkan Orpheus 3B + SNAC 24 kHz streaming TTS (pluggable `TtsEngine` trait)

## Usage

```bash
# Launch Kova (starts the background service if needed and opens the Control Panel)
kova

# Manage the background systemd --user service
kova service start
kova service stop
kova service restart
kova service enable
kova service disable
kova service status
kova service logs -f

# Run the daemon directly in the foreground
kova daemon

# Control the running daemon (e.g. from Waybar or Hyprland keybinds)
kova ctl status --waybar
kova ctl listen-now
kova ctl mute
kova ctl toggle-mute
kova ctl overlay toggle
kova ctl new-conversation
kova ctl unmute
kova ctl speak "Hello from Kova"
kova ctl unload
kova ctl quit
```

## Choosing a voice

Check the [model licenses and credits](docs/model-licenses.md) before downloading.
Orpheus is built with Llama. The optional openWakeWord pretrained models
are for noncommercial use.

The Voice page recommends Kokoro for CPU speech and Orpheus for standard
speech on a supported GPU with at least 3 GiB of dedicated memory. Fish S2
is the high-quality option when the `s2` helper is installed and the GPU has
5 to 8 GiB, depending on quantization. These checks estimate which models
fit. They leave your selection alone. Use **Test voice** to check playback.
In Chat Only, Kova unloads the preview engine after playback.

### Optional Fish S2 setup

Built with Fish Audio. Read the [Fish Audio Research License](https://huggingface.co/rodrigomt/s2-pro-gguf/blob/a7320690b5585b03b20ed6484b55926f3015f48d/LICENSE.md).
Commercial use requires a separate written agreement. If the terms allow your use:

1. Build the optional [Windows helper](docs/windows.md#optional-fish-s2-engine)
   or run `./scripts/build-tts-engines.sh s2 --accept-fish-license` on Linux.
2. Select Fish S2 and a quantization in Voice. Open the [file list](https://huggingface.co/rodrigomt/s2-pro-gguf/tree/a7320690b5585b03b20ed6484b55926f3015f48d)
   and save `tokenizer.json` and the one GGUF shown in Voice to the displayed
   `fish-s2` directory. Create the directory if needed. Keep the original filenames.
3. Restart Kova. Choose Random Voice or a recording you have permission to use,
   then press **Test voice**. Kova never downloads Fish weights or recordings.

To measure installed models without playing audio, run:

```sh
python3 scripts/bench-voice.py --binary target/release/kova kokoro orpheus
```

The benchmark loads each engine once and renders six clips. A speed of 1.5×
means Kova generated three seconds of speech in two seconds. Check the slowest
clip as well as the median. `first_pcm_seconds` measures how long the loaded
engine took to produce the first samples. Playback can start later because
Orpheus measures how quickly audio arrives for each utterance.
With 10% headroom it can start after two chunks. On slower hardware,
Kova saves enough audio to cover the predicted shortfall through the
generation limit, plus a chunk for delivery timing. Short replies may
finish generating before playback starts. A sudden slowdown can still
cause a pause. Kova then rebuilds the buffer without changing voice or speed.

For compatible Orpheus models on CUDA and Vulkan, Kova skips
128,000 text scores per step. The sampler still sees every audio and stop
token. For single-output decoding the GPU sends just the remaining scores
to the CPU, saving 512,000 bytes per token. Set `KOVA_SNAC_FULL_TRANSFER=1`
to disable only that transfer optimization or `KOVA_SNAC_FULL_LOGITS=1`
to benchmark the original calculation and transfer.
If you have an older llama.cpp build cache, run
`./scripts/cargo clean -p llama-cpp-sys-2` once before rebuilding to pick
up the new CMake hook.

On an idle GPU, compare every retained score over 1,536 decode steps with
the full calculation. This test uses a fixed token sequence and plays no audio.

```sh
KOVA_SNAC_GGUF="$HOME/.local/share/kova/models/orpheus-3b-q4_k_m.gguf" \
  ./scripts/cargo test --release -p kova-voice --features orpheus \
  compare_snac_projection -- --ignored --nocapture
```

If Kokoro is slow on your CPU, run
`uv run --with onnx==1.23.2 scripts/optimize-kokoro.py PATH_TO_KOKORO_DIR`
against the installed `models/kokoro` directory. This creates a 114 MB
`model.matmul.onnx` beside the original. Kova verifies both files before
using the optimized model on the next load. Output samples can differ
slightly. Compare the benchmark on your machine and remove only
`model.matmul.onnx` to revert.

## Voiceover CLI

`./scripts/install.sh` installs `kova-tts` and `kova-audio-cues` globally in
`~/.agents/skills/` for OpenCode. Run `~/.local/bin/kova tts install-skill`
to restore both. Updates preserve local edits.

```sh
kova tts models --json
kova tts voices --model kokoro --json
kova tts generate --model kokoro --voice af_heart --input script.txt --output intro.wav --json
```

Rendering runs independently of the daemon and assistant settings, including in
Chat Only mode. Each command loads its own model, so use
[`kova tts batch`](skills/kova-tts/SKILL.md) for multiple clips. The CLI writes
24 kHz mono WAVs and refuses to overwrite existing files.

Configure an OpenAI-compatible server under Voice → Remote. Save multiple
server IDs with display names, then choose one for the assistant. The CLI
can use another saved ID even while a local assistant voice is active.

```sh
kova tts voices --model remote --json
kova tts generate --model remote --voice sunny --text "Welcome aboard." --output welcome.wav
```

Omit `--voice` to use the configured remote default. Only `--model remote`
sends scripts to the configured server.

## Control panel

New installations open setup automatically. Reopen it under **System → Preferences → Run setup**.

- **General** shows status and quick controls for the microphone, listening mode and replies. Open Vocabulary, Skills, Overlay or Shortcuts from the Application section.
- **Chat** holds the conversation and its handoff menu. **Tasks** shows approvals, questions, workers and recent activity.
- **Memory** lets you edit temporary notes and restore earlier revisions. Turning it off keeps the local notebook, removes its active Brain instructions and blocks memory tools. Earlier conversation history can still contain facts the Brain has seen.
- **Automatic housekeeping** is optional and starts off. By default the current Brain reviews notes after eight completed user turns and 60 quiet seconds. You can change both thresholds and turn off the extra review before Kova requests compaction. OpenCode can also compact independently. Reviews use model tokens without posting a message or speaking. Kova discards stale or invalid edits and records accepted changes in revision history. Restarting Kova or changing the schedule resets the turn count.
- **Listening** controls wake phrases, follow-ups and the ambient Gatekeeper. **Voice** controls speech engines, speakers and voice profiles.
- **OpenCode** manages connections, the Brain and project defaults.
- **System** includes settings search, appearance, model downloads, diagnostics and backups. Settings exports omit credentials and connections. Vocabulary and enabled personal skills are optional.
- **Privacy** controls context access, training data and local history.

## Brain skills and conversations

Kova installs its bundled skills in the Brain project's `.opencode/skills/` directory. These include voice engine guides, `kova-new-conversation` and `kova-skill-writer`. The default Brain refreshes bundled files on startup. Adopted projects keep existing files.

Keep your own routines in `.opencode/skills/personal/<unique-id>/SKILL.md` under the Brain project. The default location is `~/.local/share/kova/assistant/`. OpenCode discovers nested skills by their final directory name, so avoid bundled IDs. Kova never refreshes files inside `personal/`. Put machine-specific tool choices there or in the Brain project's `AGENTS.md`. In a shared project, those files follow the project's normal version control rules.

- "Kova, make a skill called shift-summary that groups my notes into finished work and open questions."
- "Start a new chat" creates a clean Brain session. "Continue this in a new chat with a handoff" saves a summary for the next user message. Earlier sessions remain in OpenCode.

The OpenCode Gatekeeper uses `/api/experimental/generate/text` for classification without creating chat sessions.

Under **Listening → Gatekeeper → Transcript processing**, choose **Verbatim** (default) or **Cleaned**. Both select the same kinds of speech. Cleaned asks the model to proofread in the same call and falls back to the selected words if the edit fails validation. Local rules without a model always use Verbatim. Compare the original and Brain input in **System → Diagnostics → Listening activity**. Chat, verbatim worker relays and capture checks use the original selection.

### Who owns a turn

- **Speech recognition** produces the transcript and applies your vocabulary. **Gatekeeper** decides respond, wait or ignore. It selects numbered excerpts. Kova copies the words from the transcript in order. Selected desktop audio is quoted separately and cannot trigger a request.
- **The daemon** builds the header from the current output mode and project defaults, including the pinned session. Voice settings come from the selected engine and persona only when speech is enabled. Screen and clipboard access require the corresponding privacy setting plus an explicit request or Chat attachment. Worker counts and approvals are available through `worker_status`.
- **The Brain** resolves references and decides what to do. To send someone your complete message, it can use `dispatch_task` with the original `relay_turn` ID. This copies recent user text without attachments, generated summaries or the runtime header.
- **OpenCode → Project defaults → Default session** pins a thread for the selected server and project. Changing the target clears the pin. With reuse enabled and no pin, the first successful dispatch sets it. A fresh chat requires an explicit `new_session` tool argument. A relay cannot create one.
- **Worker notifications** follow the delivered OpenCode inbox item, not the lifetime of a session. After the managed turn and its children finish, typing directly in that conversation does not reopen tracking.

## Kova updates

Use **System → Updates** or `kova update status` to check release support.
Daily checks and automatic installs are opt-in. This repository has no published
feed yet. See [signed releases and rollback](docs/updates.md).

## Development

Start with the [Linux build guide](docs/build.md) or [Windows build guide](docs/windows.md).

```bash
./scripts/fetch-models.sh          # Download fresh models to ~/.local/share/kova/models
./scripts/cargo test --workspace   # Build & test everything (uses .toolchain/)
./scripts/install.sh               # Build release binary and install to ~/.local/bin/kova
```
