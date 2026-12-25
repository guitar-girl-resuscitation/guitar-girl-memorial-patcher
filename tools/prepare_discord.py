"""One-time offline preparation. Keep the output outside the checkout and web root."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import subprocess
import tempfile
import zipfile

AAR = "4001d396ee59ee5883440811c965993e63b0c4b7c0010f0d164b84e8508ed978"
HEADER = "70b26b89ce0d7708e63ed05f9900de0f1e419fcae940884c1e01c34d0ac076a2"
NOTICES = "e8afa66340c225431e69768543cc34a7240f3494a9d759189fe118620ea8eebf"


def verified(archive, member, digest):
    name = "discord_social_sdk/" + member
    if archive.getinfo(name).file_size > 40 * 1024**2:
        raise ValueError("unexpected SDK member size")
    data = archive.read(name)
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError("expected Discord Social SDK 1.11.25943: " + name)
    return data


def prepare(args):
    out = args.output.resolve()
    if out.exists() or Path(__file__).resolve().parents[1] in out.parents:
        raise ValueError("choose a new private directory outside the repository")
    out.parent.mkdir(parents=True, exist_ok=True)
    sdk = args.android_sdk.resolve()
    host = platform.system().lower() + "-x86_64"
    tools = sdk / "ndk/27.3.13750724/toolchains/llvm/prebuilt" / host / "bin"
    ext = ".exe" if os.name == "nt" else ""
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp, zipfile.ZipFile(args.archive) as source:
        work = Path(tmp)
        dest = work / "payload"
        dest.mkdir()
        (work / "cdiscord.h").write_bytes(verified(source, "include/cdiscord.h", HEADER))
        (dest / "notices.txt").write_bytes(verified(source, "License-Notices.txt", NOTICES))
        raw = verified(source, "lib/release/discord_partner_sdk.aar", AAR)
        with zipfile.ZipFile(io.BytesIO(raw)) as aar:
            jars = []
            for name in ["discord_partner_sdk.jar", "libwebrtc.jar"]:
                jar = work / name
                jar.write_bytes(aar.read("libs/" + name))
                jars.append(jar)
            subprocess.run(["java", "-XX:ActiveProcessorCount=2", "-Xmx384m", "-cp",
                            sdk / "build-tools/35.0.0/lib/d8.jar", "com.android.tools.r8.D8",
                            "--release", "--min-api", "23", "--lib", sdk / "platforms/android-35/android.jar",
                            "--output", dest, *jars], check=True)
            for abi, target in [("arm64-v8a", "aarch64"), ("armeabi-v7a", "armv7a")]:
                folder = dest / abi
                folder.mkdir()
                lib = folder / "libdiscord_partner_sdk.so"
                lib.write_bytes(aar.read("jni/" + abi + "/" + lib.name))
                subprocess.run([tools / ("clang" + ext), "--target=" + target + "-linux-android" +
                                ("eabi" if target == "armv7a" else "") + "23", "-shared", "-fPIC",
                                "-Os", "-I", work, Path(__file__).with_name("discord_bridge.c"),
                                "-Wl,-z,defs,-z,max-page-size=16384", "-Wl,-soname,libggfm_discord.so",
                                "-L", folder, "-ldiscord_partner_sdk", "-o", folder / "libggfm_discord.so"], check=True)
                deps = subprocess.check_output([tools / ("llvm-readelf" + ext), "-d", lib], text=True)
                if "libc++_shared.so" in deps:
                    raise ValueError("unexpected shared C++ runtime dependency")
        hashes = {p.relative_to(dest).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
                  for p in dest.rglob("*") if p.is_file()}
        dest.rename(out)
        print(json.dumps({"discord": {"applicationId": "YOUR_DISCORD_APPLICATION_ID",
                                      "directory": str(out), "sha256": hashes}}, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--android-sdk", required=True, type=Path)
    prepare(parser.parse_args())
