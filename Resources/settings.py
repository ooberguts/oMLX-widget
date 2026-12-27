"""Edit oMLX's settings.json. Run by engine.sh with the engine's own Python,
only while the server is stopped. Keys are written to the file, never printed.

  settings.py prepare|share-on|newkey <path/to/settings.json>
"""
import json
import os
import secrets
import sys
import time

CLIENTS = "widget-clients"


def main(op: str, path: str) -> None:
    path = os.path.realpath(path)
    new = not os.path.exists(path)
    if new:
        data = {"version": "1.0", "idle_timeout": {"idle_timeout_seconds": 900}}
    else:
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
        if not isinstance(data, dict):
            raise ValueError("not a JSON object")

    auth = data.get("auth")
    if not isinstance(auth, dict):
        auth = data["auth"] = {}
    if not auth.get("api_key"):
        auth["api_key"] = "omlx-" + secrets.token_hex(24)

    if new or op in ("share-on", "newkey"):
        auth["skip_api_key_verification"] = False
        auth["allow_unauthenticated_inference"] = False

    if op in ("share-on", "newkey"):
        keys = auth.get("sub_keys") or []
        others = [k for k in keys if k.get("name") != CLIENTS]
        ours = [k for k in keys if k.get("name") == CLIENTS and k.get("key")]
        if op == "newkey" or not ours:
            ours = [{
                "key": "omlx-sub-" + secrets.token_hex(24),
                "name": CLIENTS,
                "created_at": time.strftime("%Y-%m-%dT%H:%M:%S"),
            }]
        auth["sub_keys"] = others + ours

    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = f"{path}.{os.getpid()}.tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            json.dump(data, f, indent=2)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("prepare", "share-on", "newkey"):
        sys.exit("usage: settings.py prepare|share-on|newkey <settings.json>")
    try:
        main(sys.argv[1], sys.argv[2])
    except (OSError, ValueError) as e:
        sys.exit(f"could not update settings.json: {e}")
