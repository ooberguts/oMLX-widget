# oMLX Widget

A small macOS panel for running [oMLX](https://omlx.ai), the LLM server for
Apple Silicon, and for sharing one Mac's models with your other Macs and Windows
PCs.

**[How to connect a computer, with screenshots](docs/connect.md)** ·
**[Download for Windows](https://github.com/ooberguts/oMLX-widget/releases/latest/download/oMLX-Client-Windows-x64.exe)** ·
**[Download for Mac](https://github.com/ooberguts/oMLX-widget/releases/latest/download/oMLX-Widget.dmg)**

## Install

Paste into Terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/ooberguts/oMLX-widget/main/install.sh | zsh
```

That downloads the latest release, checks its checksum, puts **oMLX Widget** in
Applications and opens it. You do not need git, Homebrew, Python or Apple's
Command Line Tools.

Or download `oMLX-Widget.dmg` from
[Releases](https://github.com/ooberguts/oMLX-widget/releases) and drag the app to
Applications. Unless that release was notarized by Apple, macOS blocks a copy
downloaded with a browser the first time: try to open it, then go to
**System Settings > Privacy & Security** and click **Open Anyway**. The one-line
installer does not need this.

Requires Apple Silicon. Running models needs macOS 15, 26 or 27; a Mac that only
uses another Mac's models needs macOS 14 or later.

## The Mac that runs the models

1. Open the widget and choose **Run models on this Mac**. It downloads the
   official oMLX engine (about 400 MB), checks it and starts it.
2. Download a model in the **Models** tab.
3. To share it, open the **Network** tab and turn sharing on. Leave the widget
   running while you connect other computers.

While sharing is on, the Mac does not go to sleep on its own and announces itself
on your network. If macOS asks whether to accept incoming connections, allow it.

## The Mac that uses them

It needs only the widget and Hermes Agent.

1. Install the widget with the command above and choose **Use another Mac's
   models**.
2. Click **Connect** next to the other Mac. Both screens show the same 6-digit
   number. Check that they match, then press **Allow** on the Mac that runs the
   models.
3. Pick a model and a Hermes profile, then press **Use as Hermes model**. The
   profile's `config.yaml` is backed up first.

Allow the widget to access the local network if macOS asks.

If the Mac is not listed, type its address into the box and press **Connect**.
Or press **Copy pairing code** on that Mac and paste the code there instead.

## Windows PCs

A Windows PC can use a Mac's models with **oMLX Client**, a single program for
64-bit Windows 10 and 11. It does not run models.

1. Download `oMLX-Client-Windows-x64.exe` from
   [Releases](https://github.com/ooberguts/oMLX-widget/releases/latest) and put it
   in a folder of your own, such as `%LOCALAPPDATA%\Programs\oMLX Client`.
   There is no installer.
2. Run it. The program is not signed, so Windows SmartScreen shows "Windows
   protected your PC": choose **More info**, then **Run anyway**. (If your PC has
   Smart App Control turned on, it blocks unsigned programs with no such option.)
3. On the Mac, open the **Network** tab and turn sharing on. In the client, click
   **Connect** next to that Mac. Check that both show the same 6-digit number,
   then press **Allow** on the Mac.
4. Pick a model and a Hermes profile, then press **Use as Hermes model**. The
   profile's `config.yaml` is backed up first. Restart Hermes.

Allow the program through Windows Firewall on private networks if asked. If the
Mac is not listed, type its address instead, or paste its pairing code (**Copy
pairing code** on the Mac).

The client key is kept in Windows Credential Manager. Hermes needs a copy in its
`config.yaml` (and the backups of it), as it does on a Mac.

Hermes is found in `%LOCALAPPDATA%\hermes`, or in `HERMES_HOME` if you set it.
For a Hermes inside WSL the client offers a config block to copy and paste
rather than editing it.

**Updates:** the client checks the latest release when it starts and once a day.
Press **Update to ...** to install, or tick **Install updates automatically**.
The download must match GitHub's published checksum. The program replaces itself
and restarts; if the new version does not start, the old one is put back.

To remove it, press **Forget host**, then delete the program and
`%APPDATA%\oMLX Client`.

## Security

- **Click to connect** hands over the pairing code only after someone presses
  **Allow** on the host. It travels encrypted. Press Allow only if both screens
  show the same number: a different number means something else on the network
  is in the way. The host listens on port 47113 only while sharing is on and the
  widget is running.
- **Live speed** for a paired computer's speedometer is served on the same port.
  It reveals only whether the host is reading or writing and how fast, only to a
  computer that proves it holds the client key. The key is not sent.
- The pairing code carries a **client key**: it can use models but cannot open
  the admin API or change anything on the host. Treat it like a password.
  **Reset client key** disconnects every paired Mac.
- The host's main key is never part of the pairing code.
- While sharing, every request for models or settings needs a key. Traffic is
  plain HTTP, so share only on a network you trust.
- The engine is installed only if it matches GitHub's published checksum, is
  signed by the oMLX developer and passes Gatekeeper.

## Where things live

| Path | What |
|---|---|
| `~/AI/omlx/oMLX.app` | the engine |
| `~/AI/omlx/bin/omlxctl` | `start`, `stop`, `restart`, `status` |
| `~/AI/omlx/data/` | settings |
| `~/AI/models/` | downloaded models |
| `~/AI/logs/` | server logs |
| `~/Library/LaunchAgents/ai.omlx.server.plist` | starts the server at login |

## Coming from the old installer

Run the one-line install again. Your models, settings and source install keep
working. Updating oMLX from the widget switches to the official engine; the old
`~/AI/omlx/.venv` and `src` can then be deleted, as can the old widget in
`~/AI/apps`.

## Troubleshooting

- **The server does not start.** Read `~/AI/logs/omlx.err.log` and
  `~/AI/omlx/data/logs/server.log`.
- **"Something else is already using port 8000."** Quit the oMLX menu bar app or
  whatever else is listening there.
- **"Another oMLX install already owns the service."** Remove
  `~/Library/LaunchAgents/ai.omlx.server.plist`, or keep using that install.
- **The other Mac cannot find the host.** Check that sharing is on, both Macs
  are on the same network, local network access is allowed for the widget, and
  the host's firewall allows incoming connections. The pairing code works even
  when Find does not list the host.
- **Connect says to update the other Mac.** Update oMLX Widget there, open it
  and check that sharing is on. Click to connect uses port 47113.
- **The key is rejected.** Copy a new pairing code from the host.

## Development

Building needs Apple's Command Line Tools.

```sh
./build.sh      # dist/oMLX Widget.app
./package.sh    # dist/oMLX-Widget.zip and .dmg
node --test tests/*.test.js
zsh tests/engine.test.sh                               # offline
zsh tests/pairing.test.sh                              # click to connect
OMLX_DMG=/path/to/oMLX.dmg zsh tests/engine.test.sh    # with a real engine
```

The Windows client is in `windows/` (Rust). It builds and tests with
`cargo test --locked` and `cargo build --release --locked` from that folder.
With `OMLX_PYTHON` naming a Python that has PyYAML, its tests also run
`hermes.py` and compare the two edits. Its version comes from `VERSION`.

The app logic is in `Resources/engine.sh`, `omlxctl`, `settings.py` and
`hermes.py`; the Swift in `Sources/` stays thin. Click to connect is in
`Sources/pairing.swift`; `pair_relay.py` only carries its requests.

To release, set `VERSION`, then push a matching tag such as `v2.0.0`. The Mac and
Windows downloads are published together, and only if both build. The Mac app
is notarized when these repository secrets exist: `MACOS_CERT_P12` (base64),
`MACOS_CERT_PASSWORD`, `DEVELOPER_ID`, `APPLE_ID`, `APPLE_TEAM_ID` and
`APPLE_APP_PASSWORD`.

## Licence

MIT
