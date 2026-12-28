"""Exercise signed packages on fresh GitHub-hosted VMs only. No public feed changes."""
import base64
import datetime
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import tarfile
import tempfile
import time
from urllib.parse import urlparse


WINDOWS = os.name == "nt"
ARTIFACTS = Path("release-artifacts").resolve()
OLD = {
    "deb": ("amd64.deb", "c1d50f19de63851779137def1e870e5bf50cbc0bdff0ed884b82f66c4108d610"),
    "appimage": ("amd64.AppImage", "3dd3b72b26887b1d98cca1e6a1f2828713812afb11fc2c465de839ea94ad24fd"),
    "nsis": ("x64-setup.exe", "227496054831165599c1b5b23c49e6e89fb8e358e5b642714a1e97ec6dfe3c95"),
}


def run(*args, **kwargs):
    subprocess.run(args, check=True, timeout=150, **kwargs)


def previous(root, kind):
    suffix, digest = OLD[kind]
    file = root / f"Dial_0.2.0_{suffix}"
    if not file.exists():
        url = f"https://github.com/peipeitu/dial/releases/download/v0.2.0/{file.name}"
        run("curl", "-fsSL", "--proto", "=https", "--retry", "3", "-o", file, url)
    if hashlib.sha256(file.read_bytes()).hexdigest() != digest:
        raise ValueError("Unexpected v0.2.0 package")
    return file


def trusted_key(deb):
    # The digest-pinned v0.2.0 ar archive has a 60-byte data.tar.gz header.
    data = deb.read_bytes()
    start = data.index(b"data.tar.gz ") + 60
    with tarfile.open(fileobj=io.BytesIO(data[start:]), mode="r:gz") as archive:
        binary = archive.extractfile("usr/bin/dial").read()
    offset = binary.index(base64.b64encode(b"untrusted comment:")[:20])
    key = binary[offset:offset + 152]
    if hashlib.sha256(key).hexdigest() != "40301bb3328c29ef171df4bb8ef6b6bfcfb53e2c10d5528d902625efc51311d7":
        raise ValueError("Unexpected v0.2.0 updater public key")
    return key.decode("ascii")


def prepare_feed(root):
    key = trusted_key(previous(root, "deb"))
    version = json.loads(Path("package.json").read_text())["version"]
    args = ["--artifacts", ARTIFACTS, "--tag", "v" + version]
    run("node", "scripts/verify-updater-signatures.js", *args,
        env=dict(os.environ, AI_USAGE_UPDATER_PUBLIC_KEY=key))
    run("node", "scripts/write-latest-json.js", *args, "--release-notes", root / "notes.md")
    return json.loads((ARTIFACTS / "latest.json").read_text(encoding="utf-8"))


def install(kind, package, root, version):
    print(f"Installing {kind} {version}")
    if kind == "nsis":
        run(package, "/S", *([] if version == "0.2.0" else ["/UPDATE"]))
        exe = Path(os.environ["LOCALAPPDATA"]) / "Dial" / "dial.exe"
        actual = subprocess.check_output([
            "powershell", "-NoProfile", "-Command",
            "(Get-Item -LiteralPath $env:DIAL_BINARY).VersionInfo.ProductVersion"
        ], text=True, env=dict(os.environ, DIAL_BINARY=str(exe))).strip()
        assert actual in (version, version + ".0"), actual
        return exe
    if kind == "deb":
        run("sudo", "-n", "dpkg", "-i", package)
        assert subprocess.check_output(["dpkg-query", "-W", "-f=${Version}", "dial"]).decode() == version
        return Path("/usr/bin/dial")
    exe = root / "Dial.AppImage"
    shutil.copyfile(package, exe)
    exe.chmod(0o755)
    assert exe.read_bytes() == package.read_bytes()
    return exe


def seed(home, config):
    config.mkdir(parents=True, exist_ok=False)
    settings = dict(activeProvider="codex", enabledProviders=["codex"], codexHome=str(home),
                    language="en", theme="dark", accentColor="blue", chartDays=7, autoRefreshEnabled=False)
    (config / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
    home.mkdir()
    (home / "mode.txt").write_text("alpha")
    claims = base64.urlsafe_b64encode(b'{"sub":"Alpha"}').decode().rstrip("=")
    login = {"tokens": {"account_id": "test", "id_token": f"demo.{claims}.demo"}}
    (home / "auth.json").write_text(json.dumps(login))
    now = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=1)
    log = home / "sample.jsonl"
    log.write_text(json.dumps({"type": "event_msg", "timestamp": now.isoformat(),
                              "payload": {"type": "token_count", "info": {"total_token_usage": {"total_tokens": 842}}}}))
    with sqlite3.connect(home / "state_5.sqlite") as db:
        db.execute("""CREATE TABLE threads(id,title,source,model_provider,model,cwd,archived,
                    tokens_used,rollout_path,created_at,updated_at,created_at_ms,updated_at_ms,preview)""")
        db.execute("""INSERT INTO threads VALUES ('fixture','sample','cli','openai','test','',0,
                    842,?,?,?,NULL,NULL,'')""", (str(log), int(now.timestamp()), int(now.timestamp())))
    db.close()
    return settings


def launch(exe, env, config, home, upgraded):
    proc = subprocess.Popen([exe], env=env, start_new_session=not WINDOWS)
    try:
        for _ in range(120):
            if proc.poll() is not None:
                raise RuntimeError(f"Dial exited early with {proc.returncode}")
            time.sleep(0.5)
            history = config / "usage-history.json"
            if not history.exists():
                continue
            data = json.loads(history.read_text(encoding="utf-8"))
            days = data["codex"][str(home)]["dailyTokens"]
            assert 842 in days.values()
            snapshots = list(data.get("codexAccounts", {}).values())
            if upgraded:
                if not snapshots:
                    continue
                assert len(snapshots) == 1 and snapshots[0]["lifetimeTokens"] == 12345
                assert (home / "calls.txt").read_text().splitlines() == ["alpha"]
            else:
                assert not snapshots and not (home / "calls.txt").exists()
            time.sleep(1)
            assert proc.poll() is None
            print("Preserved local 842 and separate account 12345" if upgraded else "v0.2.0 recorded 842 local tokens")
            return
        raise TimeoutError(f"History not ready. CLI called: {(home / 'calls.txt').exists()}")
    finally:
        if proc.poll() is None:
            if WINDOWS:
                run("taskkill", "/pid", str(proc.pid), "/t", "/f")
            else:
                os.killpg(proc.pid, signal.SIGTERM)
            proc.wait(timeout=15)


def trial(root, kind, feed):
    profile = root / kind
    profile.mkdir()
    home = profile / "codex"
    env = dict(os.environ, CODEX_HOME=str(home), PATH=str(root) + os.pathsep + os.environ["PATH"])
    if WINDOWS:
        config = Path(env["APPDATA"]) / "ai-usage"
    else:
        env.update(HOME=str(profile), XDG_CONFIG_HOME=str(profile / "config"), APPIMAGE_EXTRACT_AND_RUN="1")
        config = profile / "config" / "ai-usage"
    settings = seed(home, config)
    old = install(kind, previous(root, kind), profile, "0.2.0")
    launch(old, env, config, home, False)
    backup = profile / "backup"
    shutil.copytree(config, backup)
    # Prove that the new binary kept the old daily total without rescanning the input.
    (home / "sample.jsonl").rename(profile / "removed.jsonl")
    (home / "state_5.sqlite").rename(profile / "removed.sqlite")
    platforms = feed["platforms"]
    target = "windows-x86_64" if WINDOWS else "linux-x86_64"
    entry = platforms.get(target + "-" + kind, platforms[target])
    name = Path(urlparse(entry["url"]).path).name
    assert name == f"Dial_{feed['version']}_{OLD[kind][0]}"
    package, = ARTIFACTS.rglob(name)
    assert Path(str(package) + ".sig").read_text().strip() == entry["signature"]
    new = install(kind, package, profile, feed["version"])
    launch(new, env, config, home, True)
    saved = json.loads((config / "settings.json").read_text(encoding="utf-8"))
    assert settings.items() <= saved.items()
    assert not (config / "usage-history.v2.json").exists()
    # Windows Roaming AppData and RUNNER_TEMP can be on separate volumes.
    preserved = Path(tempfile.mkdtemp(dir=config.parent, prefix="dial-preserved-"))
    config.rename(preserved / config.name)
    shutil.copytree(backup, config)
    for file in backup.rglob("*"):
        if file.is_file():
            assert (config / file.relative_to(backup)).read_bytes() == file.read_bytes()
    print(f"PASS {kind} settings, legacy history, separate snapshot and byte-for-byte backup restoration")


if __name__ == "__main__":
    if (os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("DIAL_RUNNER") != "github-hosted" or not __debug__
            or os.environ.get("GITHUB_REPOSITORY") != "peipeitu/dial"):
        raise SystemExit("Run only in Dial's disposable GitHub-hosted upgrade job")
    root = Path(tempfile.mkdtemp(dir=os.environ["RUNNER_TEMP"], prefix="dial-upgrade-"))
    run("rustc", "--edition=2021", "tests/desktop/mock_cli.rs", "-o", root / ("codex.exe" if WINDOWS else "codex"))
    feed = prepare_feed(root)
    for kind in (["nsis"] if WINDOWS else ["deb", "appimage"]):
        trial(root, kind, feed)
