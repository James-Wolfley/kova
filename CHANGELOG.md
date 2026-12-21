# What's new in Kova

This changelog tracks changes after [v0.1.0](https://github.com/James-Wolfley/kova/releases/tag/v0.1.0).

## Unreleased

## [0.5.0](https://github.com/James-Wolfley/kova/releases/tag/v0.5.0) · Dev · 2026-12-20

- Hear the full start sound before Kova mutes your speakers. Recording still starts immediately.
- Choose whether to mute speakers, pause media, or do both while speaking to the assistant or recording dictation. All four switches start off. Kova skips players that don't identify the track and resumes playback only if the same track is still paused.
- Mute speakers affects only the default playback device on Linux and Windows. Your microphone and individual app volumes stay unchanged.

- Uninstall Kova from **System → Preferences** on Linux and Windows. Keep your data for a reinstall or review and permanently remove local Kova data, including downloaded models and saved credentials.

- Download `kova-windows-x64.exe` or `kova-linux-x64`. Windows setup handles the runtime libraries automatically. Both downloads include the license and third-party notices.
- Choose installed or portable setup on Windows and Linux. Change folders for the app, settings, models and chat, then review estimated disk space before downloading. Closing unfinished setup stops the processes it started.
- Windows shows the Kova icon in File Explorer, the title bar and the taskbar.

## [0.4.0](https://github.com/James-Wolfley/kova/releases/tag/v0.4.0) · Dev · 2026-12-20

- Say "I'm done Kova" to submit a voice request without waiting for silence. Kova keeps the phrase in reported speech like "Tell Sam I'm done Kova". You can change the phrase or clear it in settings.

- Kova checks spoken dictation commands while you pause. Keep talking within 700 milliseconds to retract "paste and send".

- Read replies and follow Kova's progress while dictating in the same panel. Replies arrive silently during dictation. Finish or cancel the draft separately.
- Click a long question to expand it. Scroll up to read earlier messages and select the new message count to return to incoming replies. At the bottom, replies appear one at a time.

- Long dictation segments no longer cut off a spoken command at the buffer boundary.

- Automatic paste now puts your signature on a new line when you turn off the same-line setting.

- "Scratch that" deletes the previous sentence even when Kova transcribes the command and surrounding sentences together.

- Dismissing Kova also silences replies that were just about to start playing.

- Kova listens for the final syllable in "Go away Kova" with a separate keyword score. Wake sensitivity and voice matching stay unchanged.

- Say "Stop Kova" or "Go away Kova" to silence Kova and clear the overlay, even during dictation. Any available draft stays in Dictation without pasting or sending. The default list now contains just these two phrases.

- Kova keeps more of the beginning of a wake phrase after quiet pauses and checks more possible pronunciations to reduce missed wakes.
- Kova disables subagents for the Brain. Project sessions keep their own permissions.
- Kova checks whether the active Brain model can see images before taking a screenshot. If it can't, Kova explains why in chat and the overlay. "Take a screen shot" now works too.
- Starting a project creates an empty folder under `~/Projects`, opens an OpenCode session and checks its lead model. Kova sends a first task only when requested. The project handles Git and setup.

## [0.3.1](https://github.com/James-Wolfley/kova/releases/tag/v0.3.1) · Dev · 2026-12-19

- When a model rejects a request, the overlay and chat suggest starting a new conversation before trying again.
- Chat shows provider errors beside failed messages. Retry a failed text request, edit a message, or revert the conversation to an earlier turn. Undo a revert before sending again. Files stay unchanged.
- Kova now shows failed Brain requests in chat, the overlay and the control panel, including the provider's HTTP status when available.

## [0.3.0](https://github.com/James-Wolfley/kova/releases/tag/v0.3.0) · Dev · 2026-12-19

- Dictation takes priority over Always-on assistant. Starting dictation closes follow-ups and drops pending voice requests. Listening resumes when you finish or cancel.
- Windows setup now points to Assistant for voice settings.
- Linux release notices include the licenses for transcribe.cpp, ggml, miniz and Silero VAD.

- Start dictation by voice in Always-on assistant with Sherpa KWS. Assigned shortcuts now have a Clear button.

- Renamed Ambient listening to Always-on assistant. Removed quiet testing so voice requests work normally. System > Diagnostics has one recording switch and separate controls for preview statistics, listening history, the Gatekeeper dataset and local development wake replay.
- One Match my voice switch covers wake phrases and always-on speech. Gatekeeper settings appear only when the always-on assistant can use them.

- Continuous dictation can double-check a short, misheard "scratch that" against the previous phrase and the keyword detector. Raw dictation skips this check.

- Scroll up in the overlay without new replies pulling you back down. Dismiss hides the assistant until the next turn. Cancel stops the current response or discards active dictation.

- Setup and Settings recommend models based on dedicated GPU memory. Fresh installs select Orpheus when there is room for it alongside speech recognition. Integrated graphics default to Sherpa CPU and Kokoro. Upgrades keep your choices.
- On Linux, choose Parakeet Unified English, Nemotron 3.5 ASR, Parakeet v2, Parakeet v3 or Sherpa CPU during setup or in Listening.
- Local developer builds can save the last 30 seconds of microphone audio and a transcript after a successful wake. Public builds leave this recorder out.
- Assistant brings personality, voice and OpenCode settings together. Choose Default, Concise, Warm, Playful or Custom for both chat and spoken replies. Previous personalities stay active until you change them.
- On Linux, Kova boosts quiet echo-cancelled audio for Sherpa wake words and dictation start phrases. Microphone volume and recorded speech stay unchanged.
- In continuous dictation, pause about a second before and after "scratch that" to delete the last sentence. Stop, cancel and send phrases still wait for the full pause.
- Find licenses and credits on the About page, just above Privacy in the sidebar.
- Kova now flags repeated checks that show no worker progress and tells the Brain to wait for automatic updates. Voice settings guidance distinguishes sending dictation always, only with a phrase, or never.
- Adjust pause tolerance and maximum recording time by voice or in the Control Panel. Wake commands and Assistant mode have separate settings that take effect immediately.
- Wake-word commands and follow-ups now go straight to the Brain after local stop and sign-off checks. Only Assistant mode uses Gatekeeper.
- Kova and active workers can inspect recent Kova diagnostic events without asking you to copy logs. The tool filters out transcript fields and private error details.
- Ask Kova to change Control Panel preferences, select a voice, install models and check download progress.
- Corrections sent by voice or from Tasks reach a busy worker before its next model call. Ask Kova to queue separate work for later.
- Kova tracks each assignment separately across background notifications and restarts, even when several share a chat.
- Kova remembers dispatched work across restarts, checks for missed results after reconnecting and retries completion notices until the Brain accepts them.
- The overlay fits the latest interaction. Scroll up for earlier messages without making the overlay taller.
- You can now ask Kova to match your voice before waking or starting dictation by voice. This uses your local voice samples and is off by default.
- New installs play a chime when recording starts and stops. Linux also turns on PipeWire echo cancellation. Your saved choices stay the same.
- New setups use your Brain server and model for Gatekeeper. You can choose a different model or keep the checks local.

- Browse for a backup ZIP or config.toml, or paste a settings folder. Kova checks the path as you edit it.
- Try your own words with installed voices. Expressive speech appears once Orpheus is installed. The retired speech engine and voice cloning have been removed for licensing reasons.
- Monkey Speak now applies to chat and spoken explanations. The overlay shows your words, marks the message sent and reveals Kova's reply section by section.

- Install Kova in your Linux applications menu or keep it portable beside its KovaData folder. Installed copies can use separate folders for the app, settings, models and chat.
- Restore preferences from a settings folder or ZIP. Back up local chat text separately or include it with your settings.
- Hear Kokoro and Orpheus samples before downloading models. Test installed voices to see how fast they run on your computer.
- Provider sign-in now shows progress and links to the OpenCode guide. Find About and Licenses and credits beside Privacy.

- Linux setup detects the running OpenCode app even when an older copy is also installed. Check the connection before installing and choose whether Kova can send work to projects.
- Reuse previous settings or save a ZIP before starting fresh. Setup shows speech download sizes, downloads models together and lets you retry failed steps.
- Start and stop dictation by voice with one switch. It defaults to off.
- Linux setup now lets you try the microphone and hear 34 voice samples before installing. Choose whether Kova closes with its window or runs in the background at login.
- Choose Monkey Speak in Voice for a very enthusiastic jungle companion.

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
