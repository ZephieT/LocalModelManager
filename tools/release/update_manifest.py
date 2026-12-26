#!/usr/bin/env python3
"""Signs a release's packages for in-app updates and writes latest.json.

Run it on the Mac that holds the private key, after building the app and downloading
the Windows installer of the same commit:

  tools/release/update_manifest.py \
      --mac "target/release/bundle/macos/Local Model Manager.app" \
      --windows win/Local.Model.Manager_X.Y.Z_x64-setup.exe --out dist

It writes the .app.tar.gz with its .sha256 and latest.json to --out. Attach them to the
GitHub release under these names. A platform left out gets no in-app update.

The key is ~/.tauri/local-model-manager.key (--key or LMM_UPDATE_KEY for another place).
Its password comes from the login keychain (item local-model-manager-update-key), or is
asked for. Needs the Tauri CLI: `cargo tauri`, or the command in TAURI_CLI.
"""

import argparse
import base64
import datetime
import getpass
import hashlib
import json
import os
import pathlib
import plistlib
import shlex
import shutil
import subprocess
import sys
import tarfile

REPO = pathlib.Path(__file__).resolve().parents[2]
DOWNLOADS = "https://github.com/ZephieT/LocalModelManager/releases/download"
KEYCHAIN_ITEM = "local-model-manager-update-key"


def stop(message):
    sys.exit(f"error: {message}")


def key_id(encoded):
    """The key number in a public key or signature, both base64 of a minisign file."""
    try:
        line = base64.b64decode(encoded, validate=True).decode().splitlines()[1]
        return base64.b64decode(line)[2:10]
    except (ValueError, IndexError):
        return None


def password():
    if "TAURI_SIGNING_PRIVATE_KEY_PASSWORD" in os.environ:
        return os.environ["TAURI_SIGNING_PRIVATE_KEY_PASSWORD"]
    if sys.platform == "darwin":
        found = subprocess.run(["security", "find-generic-password", "-s", KEYCHAIN_ITEM, "-w"], capture_output=True, text=True)
        if found.returncode == 0:
            return found.stdout.rstrip("\n")
    return getpass.getpass("Password of the update key: ")


def sign(path, version, key, secret, pubkey):
    cli = shlex.split(os.environ.get("TAURI_CLI", "cargo tauri"))
    env = {**os.environ, "TAURI_SIGNING_PRIVATE_KEY_PATH": str(key), "TAURI_SIGNING_PRIVATE_KEY_PASSWORD": secret}
    env.pop("TAURI_SIGNING_PRIVATE_KEY", None)
    done = subprocess.run([*cli, "signer", "sign", "--app-version", version, str(path)], env=env, capture_output=True, text=True)
    sig = path.with_name(path.name + ".sig")
    if done.returncode != 0 or not sig.exists():
        stop(f"cannot sign {path.name}: {done.stderr.strip() or done.stdout.strip()}")
    signature = sig.read_text().strip()
    sig.unlink()
    if key_id(signature) != key_id(pubkey):
        stop("this key doesn't belong to the public key in tauri.conf.json; installed copies would refuse the update")
    if f"\tversion:{version}" not in base64.b64decode(signature).decode():
        stop("the signature carries no version; update the Tauri CLI to 2.13 or later")
    return signature


def pack_mac(app, version, identifier, pubkey, out):
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    if info["CFBundleShortVersionString"] != version:
        stop(f"{app.name} is version {info['CFBundleShortVersionString']}, not {version}")
    if info["CFBundleIdentifier"] != identifier:
        stop(f"{app.name} has the identifier {info['CFBundleIdentifier']}, not {identifier}")
    program = (app / "Contents/MacOS" / info["CFBundleExecutable"]).read_bytes()
    if str(pathlib.Path.home()).encode() in program:
        stop(f"{app.name} contains the path of your home folder, and so your user name; build it as docs/RELEASE.md says")
    if pubkey.encode() not in program:
        stop(f"{app.name} was built without the public key in tauri.conf.json; it could never update itself again")
    path = out / f"Local.Model.Manager_{version}_aarch64.app.tar.gz"

    def anonymous(entry):
        entry.uid = entry.gid = 0
        entry.uname = entry.gname = ""
        return entry

    # Python's tar writes no AppleDouble files, which would break the code signature.
    with tarfile.open(path, "w:gz") as tar:
        tar.add(app, arcname=app.name, filter=anonymous)
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--mac", type=pathlib.Path, help="the built .app folder")
    parser.add_argument("--windows", type=pathlib.Path, help="the NSIS installer, named as it is attached to the release")
    parser.add_argument("--out", type=pathlib.Path, required=True)
    parser.add_argument("--key", type=pathlib.Path, default=pathlib.Path(os.environ.get("LMM_UPDATE_KEY", "~/.tauri/local-model-manager.key")))
    parser.add_argument("--config", type=pathlib.Path, default=REPO / "app/src-tauri/tauri.conf.json", help="for tests")
    parser.add_argument("--base-url", help="where the packages will be, for tests")
    args = parser.parse_args()
    if not (args.mac or args.windows):
        parser.error("give --mac, --windows or both")

    config = json.loads(args.config.read_text())
    version, pubkey = config["version"], config["plugins"]["updater"]["pubkey"].strip()
    if not key_id(pubkey):
        stop("plugins.updater.pubkey in tauri.conf.json is empty or not a public key; see docs/RELEASE.md")
    key = args.key.expanduser()
    if not key.is_file():
        stop(f"no private key at {key}")
    args.out.mkdir(parents=True, exist_ok=True)

    packages = {}
    if args.mac:
        packages["darwin-aarch64"] = pack_mac(args.mac, version, config["identifier"], pubkey, args.out)
    if args.windows:
        expected = f"Local.Model.Manager_{version}_x64-setup.exe"
        if args.windows.name != expected:
            stop(f"expected the installer to be named {expected}")
        packages["windows-x86_64"] = args.windows

    secret = password()
    base = args.base_url or f"{DOWNLOADS}/v{version}"
    platforms = {}
    for target, path in packages.items():
        platforms[target] = {"signature": sign(path, version, key, secret, pubkey), "url": f"{base}/{path.name}"}
    if args.mac:
        tar = packages["darwin-aarch64"]
        (args.out / f"{tar.name}.sha256").write_text(f"{hashlib.sha256(tar.read_bytes()).hexdigest()}  {tar.name}\n")
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    manifest = {"version": version, "pub_date": now, "platforms": platforms}
    (args.out / "latest.json").write_text(json.dumps(manifest, indent=2) + "\n")

    if verifier := shutil.which("minisign"):
        for target, path in packages.items():
            check(verifier, path, platforms[target]["signature"], pubkey, args.out)
    print(f"{args.out / 'latest.json'}: {version} for {', '.join(platforms)}")


def check(verifier, path, signature, pubkey, out):
    """A second opinion from minisign, when it is installed."""
    sig = out / ".check.minisig"
    sig.write_bytes(base64.b64decode(signature))
    public = base64.b64decode(pubkey).decode().splitlines()[1]
    done = subprocess.run([verifier, "-Vm", str(path), "-x", str(sig), "-P", public], capture_output=True, text=True)
    sig.unlink()
    if done.returncode != 0:
        stop(f"minisign rejects the signature of {path.name}: {done.stderr.strip()}")


if __name__ == "__main__":
    main()
