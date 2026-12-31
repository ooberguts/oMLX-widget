# Connect your computer to oMLX

One Mac runs the AI model. Your computer uses it through Hermes, over the same
network. Click the Mac in the list, check that both screens show the same number,
and press **Allow** on the Mac.

Both computers need version 2.2.0 or later.

[Get the Mac ready](#on-the-mac-that-runs-the-model) ·
[Windows PC](#on-a-windows-pc) ·
[Another Mac](#on-another-mac) ·
[Speed and tokens](#see-speed-and-tokens) ·
[Fix a problem](#if-something-doesnt-work)

## On the Mac that runs the model

1. Open **oMLX Widget** and choose the **Network** tab.
2. Turn sharing on. If the button says **Share on my network**, press it and wait
   a few seconds while the server restarts. If it says **Sharing on**, leave it.
3. Leave the widget open while you connect the other computer.

<img src="img/mac-host.png" width="380" alt="The Network tab on the host Mac, with sharing on">

When a computer asks to connect, this appears. Press **Allow** only if the other
screen shows the same number.

<img src="img/mac-allow.png" width="320" alt="The prompt on the Mac: Office PC wants to use this Mac's models, with a six-digit number, Don't Allow and Allow">

## On a Windows PC

You need 64-bit Windows 10 or 11, with Hermes already installed.

1. **[Download oMLX Client for Windows](https://github.com/ooberguts/oMLX-widget/releases/latest/download/oMLX-Client-Windows-x64.exe)**
   and put it in a folder of your own, such as Documents. There is no installer.
2. Open `oMLX-Client-Windows-x64.exe`. If Windows warns you, choose **More
   info**, then **Run anyway**. The warning appears because the program isn't
   signed. If there is no **Run anyway** button, your PC's security settings are
   blocking it. On a work PC, ask IT.
3. Your Mac appears by itself after a few seconds. Press **Connect** next to it.
   If the firewall asks, allow private networks.

   <img src="img/win-find.png" width="440" alt="The Windows app listing two Macs, each with a Connect button">

   The number appears here and on the Mac. If they match, press **Allow** on the
   Mac.

   <img src="img/win-number.png" width="440" alt="The Windows app showing a six-digit number to compare with the Mac">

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
3. Press **Connect** next to the other Mac. If macOS asks about finding devices on
   your local network, choose **Allow**.

   The number appears here and on the other Mac. If they match, press **Allow**
   there.

   <img src="img/mac-number.png" width="380" alt="The widget showing a six-digit number to compare with the host Mac">

4. Pick **local**, press **Test**, and wait for the tick.
5. Choose your Hermes profile and press **Use as Hermes model**. For the default
   profile, press the button a second time to confirm. Your old settings are
   backed up first.
6. Restart Hermes and send a message.

<img src="img/mac-client.png" width="380" alt="The widget on a second Mac, paired with the host and set as the Hermes model">

## See speed and tokens

You need version 2.3.0 or later. On Windows, look at the **Usage** card. On a Mac,
open the **Monitor** tab.

- **The dial** shows how fast the model is writing right now, in tokens per second.
  On Windows (2.4.0 or later), the needle is the current speed and the end of the
  dial is the best average held for 5 seconds. On a Mac, the end is the fastest
  speed seen so far. It grows when you beat it. **Average** covers the time since
  the Mac's server started. **Reset max** starts the maximum again.
- The live needle needs oMLX Widget 2.3.0 or later open on the Mac that runs the
  model. Without it, the dial shows the average.
- **In** is what was sent to the model, including the part it had already read and
  could reuse. **Out** is what the model wrote.
- Everything above covers every computer using that Mac. The token counts change
  when a reply finishes.
- On Windows (2.4.0 or later), **This PC's tokens** is different: it counts only
  Hermes on this PC, over its whole life. It includes earlier chats that Hermes
  still has, and keeps the count when chats are deleted. Hermes inside WSL isn't
  counted.

On Windows:

<img src="img/windows-speed.png" width="380" alt="The Usage card on Windows: the needle at the current speed, and a dial that ends at the best average">

<img src="img/windows-tokens.png" width="380" alt="This PC's tokens: today, the last 7 days and lifetime, with a bar for each of the last 30 days">

On a Mac:

<img src="img/mac-usage.png" width="380" alt="The Usage card in the widget, with a speed dial and tokens in and out">

## If something doesn't work

**On Windows, press "Copy details" under the error.** It copies a short report of
what was tried, with no key in it, to send to whoever is helping you.

| Problem | What to do |
|---|---|
| It can't reach the host | Check that the Mac is on, someone is logged in, and sharing is on. Both computers must be on the same network. Guest Wi-Fi and VPNs often block this. |
| The key was rejected | The host's key was reset. Forget the host, then connect again. |
| "That isn't a pairing code or an address" | Copy the whole code again, including `omlx://` at the start, or type the Mac's address. |
| The Mac isn't listed | On Windows, press **Search harder**. Or type the Mac's address, such as `192.168.1.23`, and press **Connect**. In Windows' network settings, the network should be marked Private. |
| It says to update and open oMLX Widget | On the Mac, update the widget to 2.2.0 or later, open it, and check that sharing is on. |
| Clicking doesn't work at all | On the Mac, press **Copy pairing code**, send the code privately, and paste it into the box on the other computer. Treat it like a password. |
| The test is slow | The Mac may be answering someone else's request first. |
| No Hermes profile is listed | Open Hermes once so it creates its settings, then press **Refresh**. |
| You want to disconnect everyone | On the host Mac, open **Network** and press **Reset client key** twice. Every computer then needs to connect again. |

The pairing step is encrypted, but messages to the model are not, so only connect
on a network you trust.

Screenshots use sample data. The Windows app was captured on a Mac, so its window
may look slightly different on your PC.
