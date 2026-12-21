# Kova

Dictate locally on Windows or Linux, or connect OpenCode to ask questions and run tasks. Kova can read text aloud and bring permission requests back to you.

[Download Kova](https://github.com/James-Wolfley/kova/releases) · [Installation help](docs/alpha.md) · [Report a problem](https://github.com/James-Wolfley/kova/issues)

## Install Kova

Open the newest [pre-release](https://github.com/James-Wolfley/kova/releases) and choose your platform under **Download**. Kova handles the update metadata automatically.

| Your computer | What to download | How to open it |
| --- | --- | --- |
| Windows 64-bit | `kova-windows-x64.exe` | Open the downloaded program. Kova sets up its runtime libraries for you. |
| Linux 64-bit | `kova-linux-x64` | Check the [glibc requirement and file manager steps](docs/alpha.md#linux-x64) for your version. |

Choose **Installed** for an application menu entry and optional login startup. Use **Change folders** to choose where Kova saves the application, settings, models and local chat. For **Portable**, put the download in a writable folder first. Move it and its `KovaData` folder together. Portable Kova only runs while open.

Connect to the internet during setup to download the selected models and, if requested, managed OpenCode. Local dictation works offline afterwards. **Review and install** shows the estimated disk space required.

Kova needs the Vulkan loader to open. On Windows, install the latest graphics driver for your card. On Linux, install the Vulkan loader through your software manager.

On Linux, choose **Input model** during setup. **Review and install** downloads the selected recognizer for both dictation and voice commands. You can choose Parakeet Unified English, Nemotron 3.5 ASR, Parakeet v2, Parakeet v3 or Sherpa on CPU.

Setup and Settings use the dedicated memory on the Vulkan voice device to recommend models. With integrated graphics or no detected dedicated GPU, Kova suggests Sherpa CPU and Kokoro. Linux suggests Parakeet Unified English at 2 GiB and adds Orpheus at 6 GiB. Windows uses Sherpa CPU and suggests Orpheus at 4 GiB. These are estimates. You can change either voice, and upgrades keep your choices.

To switch later, open **Listening → Speech recognition**. Select an installed model to use it immediately. For a new model, choose **Install model**, then **Use model** when the download finishes. **Auto** tries Vulkan first and falls back to CPU.

Windows may show an unknown publisher warning. [Check your download](docs/alpha.md#windows-x64) before opening it. Leave your security settings on.

## Dictate without an account

Choose **Dictation only** in setup, pick your microphone and install the listening models. Choose **Both** to keep the wake word for your assistant and use a shortcut for dictation.

1. In **Dictation**, choose **Kova mode** and record a shortcut that another app isn't using. Press it once to start. Select **Clear** to remove the shortcut. In Dictation only, you can also say your wake word. With Sherpa KWS, turn on **Recording → Start and stop dictation by voice** in any listening mode. Say "start typing", "take a note", "start dictation" or "begin dictation" and wait for the pill. This skips the assistant.
2. Speak naturally. Say "new paragraph" for a break, "stop dictation" to finish or "cancel dictation" to discard. **Dictate raw** skips cleanup and signatures.
3. Paste the result from your clipboard or choose **Keep in Kova** to leave your clipboard unchanged. **Paste** sends a paste shortcut to the original window on Windows, Hyprland and supported X11 desktops. Start with the field focused. If you switch windows, dictate multiple lines or use a recognized terminal, paste manually.

**YOLO mode** controls when Kova presses Enter after a paste. It defaults to **Never**. Choose **Only with send phrase** to finish by saying "paste and send" or "YOLO". Edit **Send phrases** to add or remove phrases, separated by commas. A matching stop phrase takes priority and finishes without sending. Choose **Always** to send after every normal paste. Kova checks window focus but can't confirm which field is active or whether it accepted the paste. Choose **Never** anywhere Enter could run a command or send something sensitive.

If you keep speaking before the confirmation pause ends, "paste and send" stays in your text. All destinations use your chosen signature layout. Line breaks inside your message or signature still require manual paste. Use **Clipboard** in editors with an embedded terminal. Kova can only check the window, and a pasted signature line break could run a command in a terminal.

Say "Stop Kova" or "Go away Kova" to silence Kova and hide the overlay. During dictation, Kova keeps any available draft in Dictation without copying, pasting or sending it. Work you already submitted can finish in the background.

Change your microphone or speaker in **System → Audio devices**. **Test dictation** keeps the result in Kova even when you normally paste into another app.

Turn on **Mute speakers for assistant** in **Assistant → Output** or **Mute speakers for dictation** in **Dictation → Recording**. Both start off. Assistant muting starts when you speak. Dictation stays quiet through pauses until you finish or cancel. Kova mutes only the default playback device and restores that same device if it was previously audible. It leaves your microphone and individual app volumes alone. People in a call can still hear you.

Use **Pause media** on either page to pause music and video independently of speaker muting. When you finish or cancel, Kova asks the player to resume only if the track Kova paused is still paused. Players must identify the track through MPRIS on Linux or Windows media sessions. For calls and other audio without playback controls, use **Mute speakers**.

The pill shows up to three lines and scrolls as you speak. Turn on **System → Diagnostics → Preview diagnostics** to see how often live text changes earlier words. Counts reset with each recording. The diagnostic log excludes your words and audio.

In **Dictation → Recording**, edit the lists for starting, stopping, canceling and deleting the last sentence. Separate phrases with commas and select **Save** beside each list. For example, use "stop dictation, finish dictation, stop typing" to finish. Say "scratch that" as its own sentence to delete the previous sentence. Choose distinct start phrases that don't include your assistant wake word.

**Listening → Live text** shows your words in the dictation pill and opens the chat overlay with a draft when you speak to the assistant. Use **Copy** beside the latest dictation or any history entry to put it on the clipboard.

The latest dictation stays in memory by default. You can opt into local history. The system clipboard may have its own history or sync settings. Turning off **Keep on clipboard** restores previous plain text after a paste when available. Images and formatting can be lost.

## Have your first conversation

1. Open Kova. If you're new to OpenCode, choose **Managed by Kova → Download and install**. If Kova finds an existing installation, choose **Connect locally** or **Start and connect**.
2. Sign in to the AI service you want to use and choose a model. If it hasn't appeared yet, select **Refresh models**.
3. In **Chat**, try "Help me plan my afternoon." You can keep typing even if you haven't set up a microphone.
4. Choose your microphone and speakers in setup. Follow the prompts to download speech recognition and a voice. Say the wake phrase shown in **Listening**, then ask a question.

To go through setup again, open **System → Preferences → Run setup**.

## Find a voice you like

Open **Voice** and choose **Kokoro** for a first try. It runs on your computer's processor. If you have a supported graphics card, try **Orpheus** too. Select **Install models** if prompted.

Under **Voice preview**, choose what you want to check:

- **Test voice** plays a sample. Type your own sentence or leave the box blank to hear an introduction. This works in **Chat Only** without turning on spoken replies.
- **Test speed** checks the selected local voice silently. Kova tries six samples and tells you whether the voice can keep up. At 2×, it takes one second to prepare two seconds of speech. Select **Stop test** to cancel.

To hear answers during a conversation, turn on spoken replies. To change how long Kova waits for a follow-up, open **Listening**.

Choose **Wake word** for a phrase before each request, **Wake word + follow-ups** for a short reply window, or **Always-on assistant** to let Gatekeeper decide when you're addressing Kova.

Choose **Both** in Dictation to keep assistant listening and dictation shortcuts available together. While dictating, you can say Kova's name or dictate a question without starting an assistant request. Starting dictation closes the follow-up window and discards pending voice decisions. Stop or cancel to resume listening. Work already sent to the Brain continues.

### Troubleshooting

Open **System → Diagnostics**. These controls are independent and off by default on new installs. Kova never uploads the exports.

- **Detailed logging** keeps up to 4,096 technical events in memory without audio or transcripts. Turn it off to freeze the log, then choose **Export diagnostics ZIP**. Turning it back on clears the previous log.
- **Start 15-minute recording** captures microphone audio even between wake words, transcripts, typed requests, device names, settings and reply delivery events. Get everyone's permission first. Mute or pause to skip audio. Choose **Stop recording**, wait for saving to finish, then choose **Export private ZIP** before starting another recording or quitting. Review `Kova export.zip` before sharing it. It's unencrypted.
- **Record diagnostics** controls the individual options for preview statistics, listening activity, the Gatekeeper dataset and wake replay. Turning it off preserves those choices and existing recordings. It doesn't stop either of the other two controls.

Exporting doesn't delete the original recording. Use **Delete recording** to remove it. Kova keeps up to five recordings and checks for recordings older than 72 hours at startup and hourly while running.

## Stay in control

- **Mute** stops microphone capture. Closing the window leaves Kova running. Select **Quit Kova** at the bottom of the sidebar to stop it completely.
- **Privacy** lets you choose whether Kova can use your screen or clipboard. Speech recognition happens on your computer. Your AI service receives requests through OpenCode and may charge for use. A remote voice service also receives the text it reads aloud.
- **Memory** lets you review and edit Kova's notes. Turning memory off keeps your saved notes.
- **Tasks** shows work in progress and requests for permission. Review each request before approving it.

## Get updates

Open **System → Updates**. Choose **Dev** for early versions or **Release** for stable versions. New alpha installations start on Dev. Switching to Release keeps your current version until a newer stable one is available.

Select **Check now**, then **Install** and confirm. Choose **Quit Kova** and reopen the app. To get future updates automatically, enable **Daily checks** and **Automatic installs**. If an update causes trouble, select **Roll back** to restore the previous version.

## Uninstall Kova

Open **System → Preferences → Uninstall Kova** on Linux or Windows.
**Keep my data** removes the application and its startup entries so you can
reinstall with the same settings, history, credentials and models. Choose
**Delete my Kova data** for a fresh start. Review the paths and estimated
sizes, then confirm deletion. Close other Kova windows first.

Save any backup you want to keep outside Kova's data folders. A full wipe
includes the local assistant workspace and managed OpenCode profile. It leaves
external projects, separate OpenCode installations, downloaded installers
and external backups alone. It doesn't delete online accounts.

## Need help?

Start with [setup and troubleshooting](docs/alpha.md). If you're stuck, [report a problem](https://github.com/James-Wolfley/kova/issues). Include the version at the bottom of the sidebar and what happened. Leave out pairing links, account details and private conversations.

Kova is available under the [MIT License](LICENSE). [Speech models and voices](docs/model-licenses.md) have separate terms.
