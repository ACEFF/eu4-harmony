"""Detect the version increase that requests publication after a PR merges."""
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib


VERSION_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
LEGACY_PRERELEASE_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-[A-Za-z0-9.-]+$")
RELEASE_BRANCH_RE = re.compile(r"^refs/heads/release/(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.x$")


def release_branch_minor(ref):
    match = RELEASE_BRANCH_RE.fullmatch(ref or "")
    if not match:
        return None
    return int(match.group(1)), int(match.group(2))


def workspace_version(text):
    value = tomllib.loads(text)["workspace"]["package"]["version"]
    if not isinstance(value, str) or not VERSION_RE.fullmatch(value):
        raise ValueError("The workspace version must be a canonical X.Y.Z version")
    return value


def version_increased(before_text, after_text):
    after_str = workspace_version(after_text)
    before_raw = tomllib.loads(before_text)["workspace"]["package"]["version"]
    if isinstance(before_raw, str) and LEGACY_PRERELEASE_RE.fullmatch(before_raw):
        # One-time transition returning a branch from a legacy prerelease to a
        # canonical X.Y.Z baseline must not request a release or fail the check.
        return False
    before = tuple(map(int, workspace_version(before_text).split(".")))
    after = tuple(map(int, after_str.split(".")))
    if after < before:
        raise ValueError("A version PR must not lower the workspace version")
    return after > before


def release_request(event_name, ref, event, commit, current_text, read_before):
    branch_minor = release_branch_minor(ref)
    version = workspace_version(current_text)
    if event_name == "workflow_dispatch":
        if ref != "refs/heads/master" and branch_minor is None:
            raise ValueError("Release preparation must select master or a release/X.Y.x branch")
        return False, version
    if event_name != "push" or branch_minor is None:
        raise ValueError("Only a version increase merged into release/X.Y.x requests publication")
    if event.get("after") != commit or not re.fullmatch(r"[a-f0-9]{40}", commit):
        raise ValueError("The push event does not select the checked-out source")
    before = event.get("before", "")
    if before == "0" * 40:
        # Creating a new release/X.Y.x branch from master never publishes on its own.
        return False, version
    if not re.fullmatch(r"[a-f0-9]{40}", before):
        raise ValueError("A version PR requires existing release branch history")
    increased = version_increased(read_before(before), current_text)
    if not increased:
        return False, version
    major, minor, _ = map(int, version.split("."))
    if (major, minor) != branch_minor:
        raise ValueError(f"Version {version} does not match release branch {ref}")
    return True, version


def main():
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
    current = Path("Cargo.toml").read_text(encoding="utf-8")
    should_publish, version = release_request(
        os.environ["GITHUB_EVENT_NAME"], os.environ["GITHUB_REF"], event,
        os.environ["GITHUB_SHA"], current,
        lambda before: subprocess.check_output(["git", "show", f"{before}:Cargo.toml"], text=True, encoding="utf-8"),
    )
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
        output.write(f"publish={str(should_publish).lower()}\nversion={version}\n")
    print(f"Version {version}: {'publication requested by version increase' if should_publish else 'preparation only; no publication requested'}")


if __name__ == "__main__":
    main()
