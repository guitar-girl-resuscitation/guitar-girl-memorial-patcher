#!/usr/bin/env python3
"""Explicit, non-destructive Android install/cold-start release smoke test."""

from __future__ import annotations

import argparse
import pathlib
import subprocess
import time


PACKAGE = "org.guitargirlresuscitation.memorial"


def run(adb: str, serial: str, *arguments: str, capture: bool = False) -> str:
    command = [adb, "-s", serial, *arguments]
    completed = subprocess.run(
        command,
        check=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        stdout=subprocess.PIPE if capture else None,
    )
    return completed.stdout.strip() if capture else ""


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("apk", type=pathlib.Path)
    parser.add_argument("--serial", required=True, help="exact adb device serial")
    parser.add_argument("--package", default=PACKAGE, help="exact verified output application ID")
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--no-streaming", action="store_true",
                        help="stage APK before package installation on flaky wireless ADB")
    parser.add_argument("--settle-seconds", type=int, default=12)
    arguments = parser.parse_args()
    package = arguments.package
    import re
    if not re.fullmatch(r"org\.guitargirlresuscitation\.memorial(?:\.[a-z][a-z0-9_]*)*", package):
        parser.error("unexpected memorial application ID")
    if not arguments.apk.is_file():
        parser.error("APK does not exist")
    if not 1 <= arguments.settle_seconds <= 60:
        parser.error("--settle-seconds must be between 1 and 60")

    install_options = ["--no-streaming"] if arguments.no_streaming else []
    run(arguments.adb, arguments.serial, "install", "-r", *install_options, str(arguments.apk))
    paths = run(
        arguments.adb, arguments.serial, "shell", "pm", "path", package, capture=True
    ).splitlines()
    if len(paths) != 1 or any(not line.startswith("package:") for line in paths):
        raise SystemExit(f"expected one installed APK: {paths!r}")
    run(arguments.adb, arguments.serial, "shell", "am", "force-stop", package)
    run(
        arguments.adb,
        arguments.serial,
        "shell",
        "monkey",
        "-p",
        package,
        "-c",
        "android.intent.category.LAUNCHER",
        "1",
    )
    time.sleep(arguments.settle_seconds)
    pid = run(arguments.adb, arguments.serial, "shell", "pidof", package, capture=True)
    if not pid:
        raise SystemExit("memorial process did not survive cold start")
    print(f"smoke test passed: {package} pid={pid}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
