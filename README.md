# Kova

Talk to OpenCode on Windows or Linux. Ask a question aloud, read the answer in Chat or have Kova read it to you. When a task needs your permission, Kova brings the question back to you.

[Download Kova](https://github.com/James-Wolfley/kova/releases) · [Installation help](docs/alpha.md) · [Report a problem](https://github.com/James-Wolfley/kova/issues)

## Install Kova

Open the [downloads page](https://github.com/James-Wolfley/kova/releases) and look under **Assets**. During the alpha, choose the newest version marked **Pre-release**.

| Your computer | What to download | How to open it |
| --- | --- | --- |
| Windows 64-bit | `kova-windows-x64-vulkan.zip` | Right-click the ZIP, choose **Extract All**, then open **Kova** in the extracted folder. Keep the files together. |
| Linux 64-bit | `kova-linux-x86_64` | Follow the [file manager steps](docs/alpha.md#linux-x64). This build requires glibc 2.44 or newer. |

Windows may show an unknown publisher warning. [Check your download](docs/alpha.md#windows-x64) before opening it. Leave your security settings on.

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

## Stay in control

- **Mute** stops microphone capture. Closing the window leaves Kova running. Select **Quit Kova** at the bottom of the sidebar to stop it completely.
- **Privacy** lets you choose whether Kova can use your screen or clipboard. Speech recognition happens on your computer. Your AI service receives requests through OpenCode and may charge for use. A remote voice service also receives the text it reads aloud.
- **Memory** lets you review and edit Kova's notes. Turning memory off keeps your saved notes.
- **Tasks** shows work in progress and requests for permission. Review each request before approving it.

## Get updates

Open **System → Updates**. Choose **Dev** for early versions or **Release** for stable versions. New alpha installations start on Dev. Switching to Release keeps your current version until a newer stable one is available.

Select **Check now**, then **Install** and confirm. Choose **Quit Kova** and reopen the app. To get future updates automatically, enable **Daily checks** and **Automatic installs**. If an update causes trouble, select **Roll back** to restore the previous version.

## Need help?

Start with [setup and troubleshooting](docs/alpha.md). If you're stuck, [report a problem](https://github.com/James-Wolfley/kova/issues). Include the version at the bottom of the sidebar and what happened. Leave out pairing links, account details and private conversations.

Kova is available under the [MIT License](LICENSE). [Speech models and voices](docs/model-licenses.md) have separate terms.
