#!/usr/bin/env python3
"""Find the released file of a program that fits this machine, check it, and unpack it.

It reads the files that cargo-dist puts on a GitHub release: PROGRAM-TARGET.tar.gz,
sha256.sum, sha256.sum.minisig, and TARGET-dist-manifest.json.

Shared task of the standardizing-dev-scripts kit. Change it there, then run kit.py sync.
"""

import argparse
import base64
import binascii
import hashlib
import json
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.request
from pathlib import Path
from urllib.parse import urlsplit

EXIT_FAILURE = 1
CHECKSUMS = "sha256.sum"
SIGNATURE = "sha256.sum.minisig"
VERSION = re.compile(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?")
CHECKSUM_LINE = re.compile(r"([0-9a-f]{64}) [ *](\S+)")
MAX_BYTES = 1 << 30
SECONDS = 900

FIELD = 2**255 - 19
ORDER = 2**252 + 27742317777372353535851937790883648493
CURVE = -121665 * pow(121666, -1, FIELD) % FIELD
ROOT = pow(2, (FIELD - 1) // 4, FIELD)


class Stop(Exception):
    pass


def say(tag, text):
    sys.stderr.write(f"[{tag}] {text}\n")


def add_points(left, right):
    a = (left[1] - left[0]) * (right[1] - right[0]) % FIELD
    b = (left[1] + left[0]) * (right[1] + right[0]) % FIELD
    c = 2 * left[3] * right[3] * CURVE % FIELD
    d = 2 * left[2] * right[2] % FIELD
    e, f, g, h = b - a, d - c, d + c, b + a
    return e * f % FIELD, g * h % FIELD, f * g % FIELD, e * h % FIELD


def multiply_point(factor, point):
    total = (0, 1, 1, 0)
    while factor:
        if factor & 1:
            total = add_points(total, point)
        point = add_points(point, point)
        factor >>= 1
    return total


def same_point(left, right):
    return not (
        (left[0] * right[2] - right[0] * left[2]) % FIELD
        or (left[1] * right[2] - right[1] * left[2]) % FIELD
    )


def read_point(data):
    number = int.from_bytes(data, "little")
    sign, y = number >> 255, number & (2**255 - 1)
    if y >= FIELD:
        return None
    square = (y * y - 1) * pow(CURVE * y * y + 1, -1, FIELD) % FIELD
    x = pow(square, (FIELD + 3) // 8, FIELD)
    if (x * x - square) % FIELD:
        x = x * ROOT % FIELD
    if (x * x - square) % FIELD or (x == 0 and sign):
        return None
    if x & 1 != sign:
        x = FIELD - x
    return x, y, 1, x * y % FIELD


BASE = read_point((4 * pow(5, -1, FIELD) % FIELD).to_bytes(32, "little"))


def ed25519_accepts(public_key, message, signature):
    """Check a signature as RFC 8032, section 5.1.7 says."""
    key, commitment = read_point(public_key), read_point(signature[:32])
    factor = int.from_bytes(signature[32:], "little")
    if key is None or commitment is None or factor >= ORDER:
        return False
    digest = hashlib.sha512(signature[:32] + public_key + message).digest()
    challenge = int.from_bytes(digest, "little") % ORDER
    right = add_points(commitment, multiply_point(challenge, key))
    return same_point(multiply_point(factor, BASE), right)


def decoded_line(line, size):
    try:
        data = base64.b64decode(line, validate=True)
    except (binascii.Error, ValueError):
        data = b""
    if len(data) != size:
        raise Stop("a minisign key or signature is not in the form minisign writes")
    return data


def signature_fits(key_text, message, signature_text):
    key_lines, lines = key_text.splitlines(), signature_text.splitlines()
    comment = "trusted comment: "
    if len(key_lines) < 2 or len(lines) < 4 or not lines[2].startswith(comment):
        raise Stop("a minisign key or signature is not in the form minisign writes")
    key = decoded_line(key_lines[1], 42)
    signed, over_comment = decoded_line(lines[1], 74), decoded_line(lines[3], 64)
    if signed[:2] not in (b"ED", b"Ed") or signed[2:10] != key[2:10]:
        return False
    if signed[:2] == b"ED":
        message = hashlib.blake2b(message).digest()
    note = signed[10:] + lines[2][len(comment) :].encode()
    return ed25519_accepts(key[10:], message, signed[10:]) and ed25519_accepts(
        key[10:], note, over_comment
    )


def check_address(url):
    parts = urlsplit(url)
    is_local = parts.scheme == "http" and parts.hostname in ("127.0.0.1", "::1")
    if parts.scheme != "https" and not is_local:
        raise Stop(f"{url} is no https address")


def read_with_curl(url, target):
    command = ["curl", "--fail", "--location", "--silent", "--show-error"]
    command += ["--proto-redir", "=https,http" if url.startswith("http:") else "=https"]
    command += ["--retry", "3", "--connect-timeout", "20", "--max-time", str(SECONDS)]
    command += ["--max-filesize", str(MAX_BYTES), "--output", str(target)]
    command += ["--write-out", "%{http_code} %{url_effective}", "--", url]
    result = subprocess.run(
        command, capture_output=True, text=True, stdin=subprocess.DEVNULL, check=False
    )
    status, _, landed = result.stdout.partition(" ")
    if status == "404":
        return None
    if result.returncode:
        raise Stop(f"could not download {url}: {result.stderr.strip()}")
    return landed


def read_with_python(url, target):
    try:
        with (
            urllib.request.urlopen(url, timeout=60) as answer,
            target.open("wb") as file,
        ):
            shutil.copyfileobj(answer, file)
            return answer.geturl()
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return None
        raise Stop(f"could not download {url}: {error}") from None
    except OSError as error:
        raise Stop(f"could not download {url}: {error}") from None


def download(url, target):
    """Save url as target and return the address it landed on, or None for a 404."""
    check_address(url)
    read = read_with_curl if shutil.which("curl") else read_with_python
    landed = read(url, target)
    if landed is None:
        target.unlink(missing_ok=True)
    return landed


def listed_checksums(text):
    lines = (CHECKSUM_LINE.fullmatch(line.strip()) for line in text.splitlines())
    return {line[2]: line[1] for line in lines if line}


def latest_version(releases, folder):
    landed = download(f"{releases}/latest", folder / "latest.html")
    found = VERSION.fullmatch((landed or "").rpartition("/v")[2])
    if not found:
        raise Stop(f"{releases} names no latest release")
    return found[0]


def needed_glibc(releases, version, target, folder):
    file = folder / "manifest.json"
    address = f"{releases}/download/v{version}/{target}-dist-manifest.json"
    if download(address, file) is None:
        return None
    try:
        systems = json.loads(file.read_text(encoding="utf-8"))["systems"].values()
        asked = [
            system["build_environment"]["linux"]["glibc_version"] for system in systems
        ]
        return max((int(entry["major"]), int(entry["series"])) for entry in asked)
    except (ValueError, KeyError, TypeError, AttributeError):
        return None


def runs_here(options, version, target, folder):
    if not target.endswith("-linux-gnu"):
        return True
    needed = needed_glibc(options.releases, version, target, folder)
    have = tuple(int(part) for part in re.findall(r"\d+", options.glibc)[:2])
    if needed is None or not have:
        return False
    if have < needed:
        say("INFO", f"{target} needs glibc {needed[0]}.{needed[1]}, so it is left out")
    return have >= needed


def find(options, folder):
    sums = folder / CHECKSUMS
    version = options.version
    base = f"{options.releases}/download"
    if not version or download(f"{base}/v{version}/{CHECKSUMS}", sums) is None:
        version = latest_version(options.releases, folder)
        if download(f"{base}/v{version}/{CHECKSUMS}", sums) is None:
            raise Stop(f"release {version} has no {CHECKSUMS}")
    names = listed_checksums(sums.read_text(encoding="utf-8"))
    for target in options.target:
        listed = f"{options.program}-{target}.tar.gz" in names
        if listed and runs_here(options, version, target, folder):
            print(version, target)
            return
    raise Stop(
        f"release {version} has no file for {' or '.join(options.target)} that runs here"
    )


def check_signature(key_file, folder):
    message = (folder / CHECKSUMS).read_bytes()
    text = (folder / SIGNATURE).read_text(encoding="utf-8")
    if not signature_fits(key_file.read_text(encoding="utf-8"), message, text):
        raise Stop(f"the signature of {CHECKSUMS} does not fit {key_file}")


def unpack_program(archive, member, target):
    with tarfile.open(archive, "r:gz") as files:
        try:
            entry = files.getmember(member)
        except KeyError:
            entry = None
        source = files.extractfile(entry) if entry and entry.isfile() else None
        if source is None:
            raise Stop(f"{archive.name} holds no {member}")
        with source, target.open("wb") as file:
            shutil.copyfileobj(source, file)
    target.chmod(0o755)


def get(options, folder):
    target = options.target[0]
    name = f"{options.program}-{target}"
    archive = f"{name}.tar.gz"
    base = f"{options.releases}/download/v{options.version}"
    for file in (CHECKSUMS, SIGNATURE, archive):
        say("INFO", f"downloading {file}")
        if download(f"{base}/{file}", folder / file) is None:
            raise Stop(f"release {options.version} has no {file}")
    check_signature(options.public_key, folder)
    listed = listed_checksums((folder / CHECKSUMS).read_text(encoding="utf-8"))
    with (folder / archive).open("rb") as file:
        found = hashlib.file_digest(file, "sha256").hexdigest()
    if listed.get(archive) != found:
        raise Stop(f"the checksum of {archive} is not the one that {CHECKSUMS} lists")
    say("SUCCESS", f"the signature and the checksum of {archive} are right")
    program = options.folder / options.program
    unpack_program(folder / archive, f"{name}/{options.program}", program)
    print(program)


def main():
    parser = argparse.ArgumentParser(description=__doc__.partition("\n")[0])
    parser.add_argument("action", choices=("find", "get"))
    parser.add_argument("--releases", required=True, help="https://.../releases")
    parser.add_argument("--program", required=True)
    parser.add_argument(
        "--version", default="", help="find takes the latest without it"
    )
    parser.add_argument("--target", action="append", required=True, help="best first")
    parser.add_argument("--glibc", default="", help="find: the glibc of this machine")
    parser.add_argument("--public-key", type=Path, help="get: the minisign public key")
    parser.add_argument("--folder", type=Path, help="get: where the program goes")
    options = parser.parse_args()
    if options.action == "get" and not (
        options.version and options.public_key and options.folder
    ):
        parser.error("get needs --version, --public-key, and --folder")
    if options.version and not VERSION.fullmatch(options.version):
        parser.error(f"{options.version} is no version")
    options.releases = options.releases.rstrip("/")
    with tempfile.TemporaryDirectory(prefix="fetch-release.") as folder:
        {"find": find, "get": get}[options.action](options, Path(folder))
    return 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        raise SystemExit(main())
    except (Stop, OSError, tarfile.TarError) as problem:
        say("FAILED", str(problem))
        raise SystemExit(EXIT_FAILURE) from None
    except KeyboardInterrupt:
        raise SystemExit(130) from None
