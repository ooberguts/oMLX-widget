# oMLX Widget

A small macOS panel for running [oMLX](https://omlx.ai), the LLM server for
Apple Silicon, and for sharing one Mac's models with your other Macs.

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
3. To share it, open the **Network** tab, turn sharing on, and press **Copy
   pairing code**.

While sharing is on, the Mac does not go to sleep on its own and announces itself
on your network. If macOS asks whether to accept incoming connections, allow it.

## The Mac that uses them

It needs only the widget and Hermes Agent.

1. Install the widget with the command above and choose **Use another Mac's
   models**.
2. Paste the pairing code and press **Connect**.
3. Pick a model and a Hermes profile, then press **Use as Hermes model**. The
   profile's `config.yaml` is backed up first.

Allow the widget to access the local network if macOS asks.

## Security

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
- **The key is rejected.** Copy a new pairing code from the host.

## Development

Building needs Apple's Command Line Tools.

```sh
./build.sh      # dist/oMLX Widget.app
./package.sh    # dist/oMLX-Widget.zip and .dmg
node --test tests/*.test.js
zsh tests/engine.test.sh                               # offline
OMLX_DMG=/path/to/oMLX.dmg zsh tests/engine.test.sh    # with a real engine
```

The app logic is in `Resources/engine.sh`, `omlxctl`, `settings.py` and
`hermes.py`; the Swift in `Sources/` stays thin.

To release, set `VERSION`, then push a matching tag such as `v2.0.0`. The release
is notarized when these repository secrets exist: `MACOS_CERT_P12` (base64),
`MACOS_CERT_PASSWORD`, `DEVELOPER_ID`, `APPLE_ID`, `APPLE_TEAM_ID` and
`APPLE_APP_PASSWORD`.

## Licence

MIT
