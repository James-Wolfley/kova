# What's new in Kova

This changelog tracks changes after [v0.1.0](https://github.com/James-Wolfley/kova/releases/tag/v0.1.0).

## Unreleased

## [0.6.1](https://github.com/James-Wolfley/kova/releases/tag/v0.6.1) · Dev · 2026-12-21

- Ask Kova to check for updates. Say or type “Install Kova” followed by the exact version to confirm. Kova uses the same signed downloads as System → Updates.
- After restarting into an update, Kova shows the running version instead of asking you to restart again.

## [0.6.0](https://github.com/James-Wolfley/kova/releases/tag/v0.6.0) · Dev · 2026-12-21

- Quitting Kova closes Chat and the Control Panel on Linux and Windows. Windows with unsaved work stay open.

- The Control Panel no longer blames the microphone when a speech model is missing.

- Kova waits until you finish setup to enable startup at login. Closing unfinished setup stops Kova. The Control Panel tells you when switching to window-only mode needs a restart.

- The Control Panel now shows logs from the running copy of Kova. Restoring settings can't turn on diagnostic recording or detailed logging without your consent.

- Choosing to erase personal data during setup now removes chat history, worker turns, diagnostic recordings and wake replays. Setup and uninstall keep your assistant workspaces and personal skills.

- If a speech recognition model isn't supported on this computer, Kova uses Sherpa without overwriting your saved choice. If a new model fails to load, the previous one keeps working.

- Stop now cancels queued screen, clipboard and attachment reads. Kova discards late results instead of caching images or showing an error for a canceled request.

- On Linux, Kova reconnects the microphone after PipeWire restarts and falls back to the original microphone if echo cancellation stops working.

- Windows now has a Kova tray icon with the same status and controls as Linux.

- You can export a diagnostic recording even if Kova stayed muted or paused the whole time. The ZIP includes no audio from those periods.

- Kova now rejects unknown settings instead of telling the Brain they were saved. Only you can change diagnostic recording preferences.

- Setup now warns you if the installed app does not confirm that it opened.

- Kova waits until setup is finished before checking for or installing updates.

- On Windows, reopening Chat after dismissing it and changing corners now shows the full card instead of a thin strip.

- On Windows, temporary speaker muting follows the same default output as playback, even when multimedia uses a different device.

- Kova skips speech requested while the speaker is offline and discards interrupted speech when playback stalls. Windows now supports microphones and speakers that use integer PCM.

- Kokoro keeps titles like "Dr. Smith" and times like "3:15 p.m. today" together instead of starting a new sentence.

- Each private recording ZIP now shows when Kova accepted Chat or speech, suppressed duplicate replies, asked for a missing reply, or failed to deliver it. You can still export technical events separately without audio or transcripts.

- On Windows, clicking Dismiss now targets the visible Kova card or pill without taking keyboard focus from your app.

- After setup, Kova opens the installed app so you can delete the installer without closing Kova. Linux portable mode still uses the downloaded executable.

- Linux downloads now target glibc 2.35, the version shipped with Ubuntu 22.04.

- Kova ignores repeated Chat replies on the same request and asks OpenCode to stop if they keep coming.

- Voice + Chat now keeps one written answer in Chat. Kova speaks a short version without adding a second message or announcing routine progress.

- Export technical diagnostics without audio or transcripts. A separate 15-minute microphone recording includes private troubleshooting data. Both are opt-in and stay on your device until you share them.

- Choose Never, Only when asked or Any time separately for screen and clipboard access in Privacy. Kova can list displays by position and capture a specific monitor on supported desktops.

- Kova now keeps persona, output mode and other Brain settings in OpenCode session instructions instead of repeating them in every message.

- Ask Kova where to find a setting. It uses the Control Panel's search index to give menu directions without reading or changing your preferences.

- Volume, mute and stop controls stay responsive during voice tests. Audio meters pause while you search settings.

- Adjust microphone level and assistant volume in Audio devices. Live meters show quiet speech and warn about distortion without changing system or other apps’ volume.

- Kokoro leaves a shorter pause between sentences and treats dashes as word breaks. Chat and transcripts keep the original punctuation.

- Chat and the floating conversation show names without bubbles. Your name and short messages sit on the right. Wrapped text and Kova’s messages start on the left.

- Windows can use echo cancellation when the microphone supports it. Both desktops fall back to normal microphone input if echo cancellation can’t start.

- Setup uses the same “Start at login” wording on both desktops. Windows settings search now finds echo cancellation.

- Windows microphone audio and streamed speech now keep consistent timing across audio packets, including at 44.1 kHz.

- Setup, settings and imported configurations now use the same list of speech recognition engines supported by your build.

- Windows and Linux now use the same quiet-speech adjustment for Sherpa wake and stop phrases. It doesn’t change microphone volume or dictation audio.

- Live dictation now applies the same vocabulary, formatting and spacing rules as the finished text. Raw dictation keeps the original words.

- Kova keeps the answer visible while waiting for a follow-up and clears leftover speaker audio before hearing the next question.

- Windows setup now checks for microphone input when listening is enabled. As on Linux, setup speech stays out of chat and you can finish by voice or button.

- Dictation links to speech recognition settings on both desktops. Preferences explains what happens when you close the window, and shortcut counts now match.

- Setup can find an installed OpenCode V2 even when it’s closed. Choose **Start OpenCode here and connect** to start its service at installation.

- Windows now tells you if it can’t open your browser for provider sign-in. Retrying clears the error when the browser opens.

- Setup shows how to try your chosen listening mode. Click **Listen now** in General to ask a question without a wake phrase.

- A short follow-up question now fits directly below the overlay header. Scroll up to read earlier messages.

- Kova says "Waiting for wake word" when it needs a wake phrase. It shows "Thinking" between spoken replies while a request is still running.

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
