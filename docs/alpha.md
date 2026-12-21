# Install Kova on the Dev channel

For [local dictation](../README.md#dictate-without-an-account), choose **Dictation only** in setup. You can skip the conversation steps below.
For the OpenCode assistant, choose **Assistant** or **Both**.
Use a test project and review requests for permission before approving them.
Provider usage may cost money.

## Windows x64

1. Choose **Windows x64** under **Download** on the [release page](https://github.com/James-Wolfley/kova/releases). The file is `kova-windows-x64.exe`. Update your graphics driver first.
2. In PowerShell, open your download folder and run `Get-FileHash .\kova-windows-x64.exe`. Compare the result with the SHA-256 value beside the download on GitHub. Ignore upper and lower case. Stop if the value is missing or different.
3. Open the program. Choose **Installed** to add Kova to the Start menu or **Portable** to keep it with its data. For portable use, move the download to a writable folder before starting setup.
4. Choose when Kova should run. Check your microphone on **Listening and voice**, review the downloads and licenses, then select **Install**. Select **Continue to Kova** when verification finishes.

Windows may warn about the unsigned publisher. Keep security protections enabled. If Windows blocks the app, stop there. If it reports a missing Visual C++ runtime, install [Microsoft's x64 runtime](https://aka.ms/vs/17/release/vc_redist.x64.exe) and reopen Kova.

## Linux x64

New Linux builds target glibc 2.35 or newer and need the Vulkan loader. Releases v0.2.0 through v0.4.0 require glibc 2.44 or newer. Check the release notes for your version and your distribution's package manager for glibc or libc6 and for vulkan-loader or libvulkan1.

1. Choose **Linux x64** under **Download** on the [release page](https://github.com/James-Wolfley/kova/releases). The file is `kova-linux-x64`.
2. Use a checksum app such as **GtkHash** to open the downloaded program. Choose **Hash** and compare its SHA-256 value with GitHub's. Stop if it differs or is missing.
3. Right-click `kova-linux-x64`, choose **Properties → Permissions** and allow it to run as a program. Double-click it and choose **Run**.
4. Choose an installed or portable setup. On **Listening and voice**, check the recommended models and test your microphone. Review the download sizes and licenses before selecting **Install**.

To read the bundled license and third-party notices, run `./kova-linux-x64 licenses` in your download folder.

## Try a conversation

1. Follow setup. If Kova finds OpenCode, check the address before connecting. Otherwise choose **Managed by Kova** for a private installation.
2. Connect your provider, choose a model and type "What can you help me with?" in **Chat**. Check that a reply appears.
3. Allow microphone access, select your input and output devices and download the speech models you want. Review the model terms first.
4. In **Assistant → Voice preview**, select **Test voice** to hear your selected voice or **Test speed** to check it silently. A preview works even in Chat Only. Choose spoken replies to hear answers during conversations.
5. Use the wake phrase shown in setup, ask a question, then try a follow-up. Mute Kova and reopen the panel to check that it stays muted.

## Get the next alpha

Open **System → Updates**. Fresh alpha installs start on **Dev**. Choose **Switch to Dev** if you see Release. Select **Check now**, then **Install** and confirm. Select **Quit Kova** in the sidebar and reopen the app. For automatic updates, enable **Daily checks** and **Automatic installs**.

Switching to **Release** waits for a newer stable version. To undo an update, use **Roll back**.

## Troubleshooting

- **No AI models listed?** Check your sign-in and choose **Refresh models**. To reconnect, open **System → Preferences → Run setup**.
- **Kova can't hear you?** Check **Mute** and the microphone in **System → Audio devices**. On Windows, open **Settings → Privacy & security → Microphone** and check access for desktop apps.
- **No sound?** Check your speaker in **System → Audio devices**, then select **Test voice** in **Assistant**. If the preview plays but replies are silent, check whether you selected **Chat Only**.
- **Test speed unavailable?** Choose Kokoro or Orpheus, select **Install models** and wait for the download to finish. Remote voices don't have a speed test.

## Report a problem

[Open an issue](https://github.com/James-Wolfley/kova/issues) with your Kova version, OS, GPU, driver, voice, steps and expected result. Mention whether typed chat and voice preview worked separately. Remove tokens, pairing links, personal paths and conversation text from screenshots or logs.
