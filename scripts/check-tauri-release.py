#!/usr/bin/env python3
"""Refuse a Tauri release tag whose version is not above every released version.

release.yml runs this before it builds. A published Tauri release becomes
Latest at once and is offered to every Tauri user, and its number must not be
shared with a GPUI release (installer/README.md, "Publishing the last Tauri
release").

    python3 scripts/check-tauri-release.py v<version>
"""
import subprocess
import sys

from auto_release import TAG_PREFIX, version_from_tag, version_key


def problem(tag, tags):
    """Why `tag` cannot be released, or None. `tags` may include `tag` itself."""
    version = None if tag.startswith(TAG_PREFIX) else version_from_tag(tag)
    if version is None:
        return f"{tag} is not a Tauri release tag (v<version>)"
    others = [t for t in tags if t != tag and version_from_tag(t)]
    newest = max(others, key=lambda t: version_key(version_from_tag(t)), default=None)
    if newest and version_key(version) <= version_key(version_from_tag(newest)):
        return f"{tag} is not above {newest}: pick a version higher than every v* and app-v* tag"
    return None


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: check-tauri-release.py v<version>")
    listed = subprocess.run(["git", "tag", "--list"], capture_output=True, text=True, check=True).stdout.split()
    found = problem(sys.argv[1], listed)
    if found:
        sys.exit(f"::error::{found}")
    print(f"{sys.argv[1]} is above every released version")
