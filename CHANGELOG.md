# What's new in Kova

This changelog tracks changes after [v0.1.0](https://github.com/James-Wolfley/kova/releases/tag/v0.1.0).

## Unreleased

## [0.2.1](https://github.com/James-Wolfley/kova/releases/tag/v0.2.1) · Dev · 2026-12-19

### Changed

- Kova now uses one Vulkan build per platform. The Vulkan loader is required at startup. Dictation and Kokoro still run on the CPU.
- Windows voice recommendations now point to the Vulkan driver that works with the public download.

## [0.2.0](https://github.com/James-Wolfley/kova/releases/tag/v0.2.0) · Dev · 2026-12-19

### Added

- Say "start typing", "take a note", "start dictation" or "begin dictation" without waking the assistant. Turn on **Start dictation by voice** under **Dictation → Recording** with Sherpa KWS and wake word listening.
- Customize the phrases for starting, stopping, canceling and deleting the last sentence. Separate alternatives with commas.
- The dictation pill grows to three lines and keeps recent words in view. Optional preview diagnostics count revisions without logging your words.
- **YOLO mode** accepts comma-separated send phrases. New setups include "paste and send" and "YOLO".
- Dictate locally on Windows and Linux without an OpenCode account. Use a shortcut or wake word, see words in the overlay and say "stop dictation" to finish.
- Copy, paste or keep a draft in Kova. You can remove filler words, speak punctuation, add a signature and choose whether Enter follows a paste automatically or only on a spoken cue.
- **Listening → Live text** shows a draft in Chat as you speak to the assistant. Dictation shows your words in the pill and accepts multiple stop phrases separated by commas.
- Agents and scripts can read clipboard text aloud and transcribe local WAV files.

### Changed

- Save confirmations float briefly over the window so buttons and text fields stay in place.
- Choose your microphone and speaker in **System → Audio devices**. In Dictation, **YOLO mode** controls when Kova presses Enter after paste. **Keep in Kova** leaves your clipboard unchanged.

<!-- Add user-visible changes here under Added, Changed, Fixed, Removed or Security.
Link the relevant issue or pull request. Keep newer releases first. -->
