# Connect your computer to oMLX

One Mac runs the AI model. Your computer uses it through Hermes, over the same
network. You need one pairing code, and you only paste it once.

[Get the code](#on-the-mac-that-runs-the-model) ·
[Windows PC](#on-a-windows-pc) ·
[Another Mac](#on-another-mac) ·
[Fix a problem](#if-something-doesnt-work)

## On the Mac that runs the model

1. Open **oMLX Widget** and choose the **Network** tab.
2. Turn sharing on. If the button says **Share on my network**, press it and wait
   a few seconds while the server restarts. If it says **Sharing on**, leave it.
3. Press **Copy pairing code**. The code starts with `omlx://`. Send it privately
   to the person connecting.

Treat the code like a password. Anyone on your network who has it can use your
models. It can't change settings on the Mac.

<img src="img/mac-host.png" width="380" alt="The Network tab on the host Mac, with sharing on and the Copy pairing code button">

## On a Windows PC

You need 64-bit Windows 10 or 11, with Hermes already installed.

1. **[Download oMLX Client for Windows](https://github.com/ooberguts/oMLX-widget/releases/latest/download/oMLX-Client-Windows-x64.exe)**
   and put it in a folder of your own, such as Documents. There is no installer.
2. Open `oMLX-Client-Windows-x64.exe`. If Windows warns you, choose **More
   info**, then **Run anyway**. The warning appears because the program isn't
   signed. If there is no **Run anyway** button, your PC's security settings are
   blocking it. On a work PC, ask IT.
3. Paste the pairing code and press **Connect**. If the firewall asks, allow
   private networks. **Find hosts** shows whether your PC can see the Mac, but
   you still need the code.

   <img src="img/win-find.png" width="440" alt="The Windows client before pairing, with the pairing code box and one Mac found on the network">

4. Pick the model called **local**. It always points to whichever model the Mac is
   serving.
5. Press **Test** and wait for "local answered." The first try can take a minute
   if the model has to load.
6. Choose your Hermes profile and press **Use as Hermes model**. For the default
   profile, press the button a second time to confirm. Your old settings are
   backed up first.
7. Restart Hermes and send a message.

   <img src="img/win-done.png" width="440" alt="The Windows client connected, with the model tested and Hermes configured">

**Is Hermes inside WSL?** The client can't edit it there. It shows a block of
settings to copy into your Hermes config instead.

## On another Mac

You need an Apple Silicon Mac (M1 or later) with macOS 14 or later, and Hermes
already installed.

1. Open Terminal, paste this line and press Return:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/ooberguts/oMLX-widget/main/install.sh | zsh
   ```

2. Choose **Use another Mac's models**. If you don't see that choice, open the
   **Network** tab and press **Use another Mac's models instead** twice.
3. Paste the pairing code and press **Connect**. If macOS asks about finding
   devices on your local network, choose **Allow**.
4. Pick **local**, press **Test**, and wait for the tick.
5. Choose your Hermes profile and press **Use as Hermes model**. For the default
   profile, press the button a second time to confirm. Your old settings are
   backed up first.
6. Restart Hermes and send a message.

<img src="img/mac-client.png" width="380" alt="The widget on a second Mac, paired with the host and set as the Hermes model">

## If something doesn't work

| Problem | What to do |
|---|---|
| It can't reach the host | Check that the Mac is on, someone is logged in, and sharing is on. Both computers must be on the same network. Guest Wi-Fi and VPNs often block this. |
| The key was rejected | The host's key was reset. Ask for a new pairing code and paste that in. |
| "That isn't a pairing code" | Copy the whole code again, including `omlx://` at the start. |
| Find hosts shows nothing | Paste the code anyway. Some networks hide computers from each other but still let them connect. |
| The test is slow | The Mac may be answering someone else's request first. |
| No Hermes profile is listed | Open Hermes once so it creates its settings, then press **Refresh**. |
| You want to disconnect everyone | On the host Mac, open **Network** and press **Reset client key** twice. Every paired computer then needs the new code. |

Messages travel over your network unencrypted, so only connect on a network you
trust.

Screenshots use sample data. The Windows app was captured on a Mac, so its window
may look slightly different on your PC.
