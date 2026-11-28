#!/usr/bin/env python3
"""
scripts/bump_version.py — Unified Version Bumper for League Voice Recorder

Usage:
    python scripts/bump_version.py 0.6.4
    python scripts/bump_version.py --patch
    python scripts/bump_version.py --minor
    python scripts/bump_version.py --major
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

CARGO_TOML = ROOT / "Cargo.toml"
CARGO_LOCK = ROOT / "Cargo.lock"
TAURI_CONF = ROOT / "tauri.conf.json"
INSTALLER_NSI = ROOT / "installer.nsi"


def get_current_version() -> str:
    content = CARGO_TOML.read_text(encoding="utf-8")
    m = re.search(r'^version\s*=\s*"([^"]+)"', content, re.MULTILINE)
    if not m:
        raise ValueError("Could not find version in Cargo.toml")
    return m.group(1)


def parse_semver(v: str) -> tuple[int, int, int]:
    clean = v.lstrip("vV").strip()
    parts = clean.split(".")
    if len(parts) != 3:
        raise ValueError(f"Version must follow semantic versioning (X.Y.Z), got: {v}")
    return int(parts[0]), int(parts[1]), int(parts[2])


def bump_version_str(current: str, part: str) -> str:
    major, minor, patch = parse_semver(current)
    if part == "--major":
        return f"{major + 1}.0.0"
    elif part == "--minor":
        return f"{major}.{minor + 1}.0"
    elif part == "--patch":
        return f"{major}.{minor}.{patch + 1}"
    else:
        parse_semver(part)
        return part.lstrip("vV").strip()


def replace_in_file(path: Path, patterns: list[tuple[str, str]], label: str) -> None:
    if not path.exists():
        return
    content = path.read_text(encoding="utf-8")
    updated = content
    for pat, repl in patterns:
        updated = re.sub(pat, repl, updated, flags=re.MULTILINE)
    if updated != content:
        path.write_text(updated, encoding="utf-8")
        print(f"  ✓ {label}")


def main():
    if len(sys.argv) < 2:
        print("Usage: python scripts/bump_version.py <X.Y.Z | --patch | --minor | --major>")
        current = get_current_version()
        print(f"Current version: {current}")
        sys.exit(1)

    arg = sys.argv[1].strip()
    current_ver = get_current_version()
    new_ver = bump_version_str(current_ver, arg)

    print(f"🚀 Bumping League Voice Recorder version: {current_ver} -> {new_ver}\n")

    semver_re = r"\d+\.\d+\.\d+"

    replace_in_file(
        CARGO_TOML,
        [(r'^(version\s*=\s*)"[^"]+"', rf'\g<1>"{new_ver}"')],
        f"Cargo.toml -> {new_ver}",
    )
    replace_in_file(
        CARGO_LOCK,
        [(r'(name\s*=\s*"league-voice-recorder"\r?\nversion\s*=\s*)"[^"]+"', rf'\g<1>"{new_ver}"')],
        f"Cargo.lock -> {new_ver}",
    )
    replace_in_file(
        TAURI_CONF,
        [(r'("version"\s*:\s*)"[^"]+"', rf'\g<1>"{new_ver}"')],
        f"tauri.conf.json -> {new_ver}",
    )
    replace_in_file(
        INSTALLER_NSI,
        [
            (r'(!define\s+APP_VERSION\s+)"[^"]+"', rf'\g<1>"{new_ver}"'),
            (rf'(\(v){semver_re}(\))', rf'\g<1>{new_ver}\g<2>'),
        ],
        f"installer.nsi -> {new_ver}",
    )
    replace_in_file(
        ROOT / "scripts" / "build_exe.bat",
        [(rf'LeagueVoiceRecorder_{semver_re}_x64-setup\.exe', f'LeagueVoiceRecorder_{new_ver}_x64-setup.exe')],
        f"scripts/build_exe.bat -> {new_ver}",
    )
    replace_in_file(
        ROOT / "AGENTS.md",
        [(rf'LeagueVoiceRecorder_{semver_re}_x64-setup\.exe', f'LeagueVoiceRecorder_{new_ver}_x64-setup.exe')],
        f"AGENTS.md -> {new_ver}",
    )
    replace_in_file(
        ROOT / "README.md",
        [(rf'LeagueVoiceRecorder_{semver_re}_x64-setup\.exe', f'LeagueVoiceRecorder_{new_ver}_x64-setup.exe')],
        f"README.md -> {new_ver}",
    )
    replace_in_file(
        ROOT / "SECURITY.md",
        [(rf'(`< ){semver_re}(`)', rf'\g<1>{new_ver}\g<2>')],
        f"SECURITY.md -> {new_ver}",
    )
    replace_in_file(
        ROOT / "ui" / "app.js",
        [(r'(LVR_CACHE\.get\("app_version",\s*)"[^"]+"(\))', rf'\g<1>"{new_ver}"\g<2>')],
        f"ui/app.js -> {new_ver}",
    )
    replace_in_file(
        ROOT / "ui" / "index.html",
        [
            (rf'(League Voice Recorder & Replay Synchronizer v){semver_re}', rf'\g<1>{new_ver}'),
            (rf'(New Version Available: v){semver_re}', rf'\g<1>{new_ver}'),
            (rf'(id="dbg-app-version">v){semver_re}', rf'\g<1>{new_ver}'),
            (rf'(id="settings-app-version"[^>]*>v){semver_re}', rf'\g<1>{new_ver}'),
        ],
        f"ui/index.html -> {new_ver}",
    )

    for web_file in [
        ROOT / "web" / "README.md",
        ROOT / "web" / "css" / "style.css",
        ROOT / "web" / "index.html",
        ROOT / "web" / "js" / "app.js",
    ]:
        replace_in_file(
            web_file,
            [
                (rf'LeagueVoiceRecorder_{semver_re}_x64-setup\.exe', f'LeagueVoiceRecorder_{new_ver}_x64-setup.exe'),
                (rf'(release-v|v){semver_re}', rf'\g<1>{new_ver}'),
            ],
            f"{web_file.relative_to(ROOT)} -> {new_ver}",
        )

    print(f"\n✅ All unified version definitions updated to v{new_ver}!")
    print("\nNext steps to commit and tag:")
    print(f'  git commit -am "chore(release): bump version to {new_ver}"')
    print(f"  git tag v{new_ver}")


if __name__ == "__main__":
    main()
