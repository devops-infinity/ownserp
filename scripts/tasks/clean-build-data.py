#!/usr/bin/env python3
"""Clean what a Rust project no longer needs out of its target/ folder.

It removes raw coverage files, the files of versions older than the newest release tag,
builds that a newer build replaced, builds nothing has used for days, and then the oldest
builds until the folder is under its limit. It leaves every other folder alone, and it
does nothing to the builds while cargo works in the project.

Shared task of the standardizing-dev-scripts kit. Change it there, then run kit.py sync.
"""

import argparse
import fcntl
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DAY = 86400
GIGABYTE = 1 << 30
REPLACED_BUILD_DAYS = 2
DEPTH = 4
LOCKS = (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock")
FOLDER_VARIABLES = ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR")
BUILD_PROGRAMS = ("cargo", "rustc", "rustdoc", "clippy-driver")
RELEASE_FOLDER = re.compile(r"distrib|dist-manifests|release-signature|registry(-.+)?")
VERSIONED_FOLDERS = ("package", "semver-checks")
UNIT_HASH = re.compile(r"[0-9a-f]{16}")
VERSION = re.compile(r"(?<![0-9.])(\d+)\.(\d+)\.(\d+)(?![0-9])")
PACKED_VERSION = re.compile(r"-(\d+)_(\d+)_(\d+)-")
RELEASE_TAG = re.compile(r"v(\d+)\.(\d+)\.(\d+)")
SAME_BUILD = (
    "rustc",
    "features",
    "declared_features",
    "target",
    "profile",
    "path",
    "rustflags",
    "config",
    "compile_kind",
)
COVERAGE = "raw coverage files"
RELEASES = "files of earlier versions"
BUILDS = "old builds"
TEST_FILES = "old temporary files of tests"
EVERYTHING = "all build data"


class Stop(Exception):
    pass


class Unit:
    def __init__(
        self, paths, used, fingerprint=None, name="", own_hash=None, package=""
    ):
        self.paths = paths
        self.used = used
        self.is_finished = fingerprint is not None
        fingerprint = fingerprint or {}
        self.needs = [need[3] for need in fingerprint.get("deps", [])]
        self.own_hash = own_hash
        self.package = package
        self.key = (
            package,
            name,
            *(json.dumps(fingerprint.get(key)) for key in SAME_BUILD),
        )
        self.is_replaced = True
        self.order = 0


class Removals:
    def __init__(self, target):
        self.device = target.stat().st_dev
        self.chosen = {}

    def add(self, reason, *paths):
        for path in paths:
            if path.lstat().st_dev == self.device:
                self.chosen.setdefault(path, reason)

    def sizes(self):
        """Space per reason. A file inside a folder that goes too counts for the first reason only."""
        found, counted = {}, set()
        for path, reason in self.chosen.items():
            found[reason] = found.get(reason, 0) + size_of(path, counted)
        return found

    def carry_out(self):
        problems = []
        for path in self.chosen:
            try:
                remove(path)
            except FileNotFoundError:
                continue
            except OSError as error:
                problems.append(f"{path}: {error.strerror}")
        return problems


def say(tag, text):
    sys.stderr.write(f"[{tag}] {text}\n")
    sys.stderr.flush()


def in_gigabytes(size):
    if size >= GIGABYTE:
        return f"{size / GIGABYTE:.1f} GB"
    return f"{size / (1 << 20):.1f} MB"


def children(folder):
    try:
        with os.scandir(folder) as entries:
            return sorted(entries, key=lambda entry: entry.name)
    except (FileNotFoundError, NotADirectoryError, PermissionError):
        return []


def subfolders(folder):
    return [
        Path(entry.path)
        for entry in children(folder)
        if entry.is_dir(follow_symlinks=False)
    ]


def files_below(folder):
    waiting = [folder]
    while waiting:
        for entry in children(waiting.pop()):
            if entry.is_dir(follow_symlinks=False):
                waiting.append(entry.path)
            elif entry.is_file(follow_symlinks=False):
                yield entry


def statuses(path):
    status = path.lstat()
    if not stat.S_ISDIR(status.st_mode):
        return [status]
    found = []
    for entry in files_below(path):
        try:
            found.append(entry.stat(follow_symlinks=False))
        except FileNotFoundError:
            continue
    return found


def size_of(path, counted=None):
    """Space that comes back when the path goes: a file with a second link stays."""
    counted = set() if counted is None else counted
    try:
        files = {
            status.st_ino: status.st_blocks * 512
            for status in statuses(path)
            if status.st_nlink == 1 and status.st_ino not in counted
        }
    except FileNotFoundError:
        return 0
    counted.update(files)
    return sum(files.values())


def folder_size(folder):
    blocks = {status.st_ino: status.st_blocks for status in statuses(folder)}
    return sum(blocks.values()) * 512


def last_change(path):
    times = [status.st_mtime for status in statuses(path)]
    return max(times, default=path.lstat().st_mtime)


def remove(path):
    if path.is_symlink() or not path.is_dir():
        path.unlink()
        return
    # Cargo trusts a unit as long as its fingerprint is there, also when a stopped removal left half of it.
    fingerprint = path / "fingerprint"
    if fingerprint.is_dir() and not fingerprint.is_symlink():
        shutil.rmtree(fingerprint)
    shutil.rmtree(path)


def target_folder():
    if not (ROOT / "Cargo.toml").is_file():
        raise Stop(f"{ROOT} holds no Cargo.toml, so nothing was cleaned")
    target = ROOT / "target"
    for name in FOLDER_VARIABLES:
        if os.environ.get(name) and Path(ROOT, os.environ[name]) != target:
            raise Stop(f"{name} names another folder, so no build data was cleaned")
    if target.is_symlink():
        raise Stop("target is a link, so it is left alone")
    if not target.is_dir():
        return None
    return target


def is_inside(path, folder):
    return path == str(folder) or path.startswith(f"{folder}{os.sep}")


def linux_programs():
    for process in Path("/proc").iterdir():
        if not process.name.isdigit():
            continue
        try:
            name = (process / "comm").read_text().strip()
            if name.startswith(BUILD_PROGRAMS):
                words = (process / "cmdline").read_bytes().decode(errors="replace")
                yield name, [os.readlink(process / "cwd"), *words.split("\0")]
        except OSError:
            continue


def other_programs():
    listing = subprocess.run(
        ["lsof", "-a", "-d", "cwd", "-c", f"/^({'|'.join(BUILD_PROGRAMS)})/", "-Fcn"],
        capture_output=True,
        text=True,
        check=False,
    )
    name = ""
    for line in listing.stdout.splitlines():
        if line.startswith("c"):
            name = line[1:]
        elif line.startswith("n"):
            yield name, [line[1:]]


def programs_at_work():
    """Names of the build programs that run in this project, tests included."""
    source = linux_programs() if Path("/proc/self/cwd").exists() else other_programs()
    try:
        return sorted(
            {name for name, places in source if any(is_inside(p, ROOT) for p in places)}
        )
    except FileNotFoundError:
        return ["a program that cannot be named without lsof"]


def hold_locks(profiles):
    """Take the locks of cargo, so a build that starts now waits. None when one is taken."""
    held = []
    for profile in profiles:
        for name in LOCKS:
            try:
                lock = os.open(profile / name, os.O_RDWR | os.O_NOFOLLOW)
            except OSError:
                continue
            held.append(lock)
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                for taken in held:
                    os.close(taken)
                return None
    return held


def is_profile(folder):
    return any((folder / name).exists() for name in (".fingerprint", *LOCKS))


def find_folders(folder, depth=0):
    """Split a target folder into cargo's profile folders and everything else."""
    profiles, others = [], []
    for child in subfolders(folder):
        if is_profile(child):
            profiles.append(child)
            continue
        inner = ([], [])
        if child.name not in VERSIONED_FOLDERS and depth < DEPTH:
            inner = find_folders(child, depth + 1)
        if inner[0]:
            profiles += inner[0]
            others += inner[1]
        else:
            others.append(child)
    return profiles, others


def read_unseen(path):
    """Cargo's own reading dates a unit through the access time, so this one leaves it as it was."""
    before = path.stat()
    file = os.open(path, os.O_RDONLY | getattr(os, "O_NOATIME", 0))
    with os.fdopen(file, encoding="utf-8") as stream:
        text = stream.read()
    if path.stat().st_atime_ns != before.st_atime_ns:
        os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))
    return text


def read_unit(package, folder, paths):
    used, names = 0, []
    for entry in children(folder):
        status = entry.stat(follow_symlinks=False)
        used = max(used, status.st_atime, status.st_mtime)
        names.append(entry.name)
    for name in names:
        if not name.endswith(".json"):
            continue
        try:
            fingerprint = json.loads(read_unseen(folder / name))
            text = read_unseen(folder / name[:-5]).strip()
            own_hash = int.from_bytes(bytes.fromhex(text), "little")
            return Unit(paths, used, fingerprint, name, own_hash, package)
        except (OSError, ValueError, AttributeError, TypeError, IndexError):
            return Unit(paths, used, {}, name, package=package)
    return Unit(paths, used)


def units_by_package(profile):
    """The layout of cargo since build/PACKAGE/HASH holds a whole unit."""
    for package in subfolders(profile / "build"):
        for folder in subfolders(package):
            if UNIT_HASH.fullmatch(folder.name):
                yield read_unit(package.name, folder / "fingerprint", [folder])


def hash_in(name):
    stem = name.split(".")[0]
    found = stem[-16:]
    return found if stem[-17:-16] == "-" and UNIT_HASH.fullmatch(found) else None


def units_by_kind(profile):
    """The earlier layout, which the oldest supported Rust still writes: .fingerprint, deps, build."""
    owned = {}
    for part in ("deps", "build"):
        for entry in children(profile / part):
            if hash_in(entry.name) and not entry.is_symlink():
                owned.setdefault(hash_in(entry.name), []).append(Path(entry.path))
    for folder in subfolders(profile / ".fingerprint"):
        paths = owned.pop(hash_in(folder.name), [])
        yield read_unit(folder.name[:-17], folder, [folder, *paths])
    for paths in owned.values():
        yield Unit(paths, 0)


def units_by_hash(units):
    found = {}
    for unit in units:
        if unit.is_finished:
            found.setdefault(unit.own_hash, []).append(unit)
    return found


def needed_by(unit, by_hash):
    return [needed for need in unit.needs for needed in by_hash.get(need, ())]


def project_packages():
    """Packages that Cargo.lock lists without a source are code of this project."""
    try:
        lock = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
    except OSError:
        return None
    entries = lock.split("[[package]]")[1:]
    names = (re.search(r'^name = "(.+)"$', entry, re.MULTILINE) for entry in entries)
    return {
        name[1]
        for name, entry in zip(names, entries)
        if name and not re.search(r"^source = ", entry, re.MULTILINE)
    }


def mark_replaced(units, by_hash, packages):
    """A unit is still needed when the newest build of some project code uses it."""
    newest = {}
    for unit in units:
        is_project_code = packages is None or unit.package in packages
        if is_project_code and unit.used >= newest.get(unit.key, unit).used:
            newest[unit.key] = unit
    waiting = list(newest.values())
    while waiting:
        unit = waiting.pop()
        if unit.is_replaced:
            unit.is_replaced = False
            waiting += needed_by(unit, by_hash)


def date_by_users(units, by_hash):
    """A unit counts as used when a unit that needs it was, and it goes after that one."""
    users = dict.fromkeys(units, 0)
    for unit in units:
        for needed in needed_by(unit, by_hash):
            users[needed] += 1
    waiting = [unit for unit in units if not users[unit]]
    order = 0
    while waiting:
        unit = waiting.pop()
        unit.order = order = order + 1
        for needed in needed_by(unit, by_hash):
            needed.used = max(needed.used, unit.used)
            users[needed] -= 1
            if not users[needed]:
                waiting.append(needed)


def date_by_change(units):
    """Without one fingerprint in a profile, cargo writes a form that only its dates tell about."""
    for unit in units:
        unit.used = max(last_change(path) for path in unit.paths)
        unit.is_finished = True


def incremental_caches(profile):
    for folder in subfolders(profile / "incremental"):
        yield Unit([folder], last_change(folder), {})


def read_units(profiles):
    """The units of all profiles together, because a cross build needs units of the host."""
    by_profile, packages = {}, project_packages()
    for profile in profiles:
        units = [*units_by_package(profile), *units_by_kind(profile)]
        if not any(unit.is_finished for unit in units):
            date_by_change(units)
        for unit in units:
            unit.key = (profile, *unit.key)
        by_profile[profile] = units
    units = [unit for found in by_profile.values() for unit in found]
    by_hash = units_by_hash(units)
    mark_replaced(units, by_hash, packages)
    date_by_users(units, by_hash)
    for profile, found in by_profile.items():
        found += incremental_caches(profile)
    return by_profile


def choose_builds(profiles, stale_days, removals):
    """Pick the builds that go in any case, and give back the rest with the oldest first."""
    now, kept = time.time(), []
    for profile, units in read_units(profiles).items():
        left = []
        for unit in units:
            days = (now - unit.used) / DAY
            is_old = days > stale_days or (
                unit.is_replaced and days > REPLACED_BUILD_DAYS
            )
            if is_old or not unit.is_finished:
                removals.add(BUILDS, *unit.paths)
            else:
                left.append(unit)
        if not left:
            removals.add(BUILDS, *leftovers(profile, now - stale_days * DAY))
        kept += left
    return sorted(kept, key=lambda unit: (not unit.is_replaced, unit.used, unit.order))


def leftovers(profile, limit):
    return [
        Path(entry.path)
        for entry in children(profile)
        if entry.is_file(follow_symlinks=False)
        and entry.name not in LOCKS
        and entry.stat(follow_symlinks=False).st_mtime < limit
    ]


def newest_release():
    try:
        listing = subprocess.run(
            ["git", "-C", str(ROOT), "tag", "--list", "v[0-9]*"],
            capture_output=True,
            text=True,
            check=False,
        )
    except FileNotFoundError:
        return None
    tags = (RELEASE_TAG.fullmatch(line) for line in listing.stdout.split())
    return max((as_version(tag) for tag in tags if tag), default=None)


def as_version(match):
    return tuple(int(part) for part in match.groups())


def version_in(name):
    match = PACKED_VERSION.search(name) or VERSION.search(name)
    return as_version(match) if match else None


def folder_version(folder):
    if version_in(folder.name):
        return version_in(folder.name)
    names = [Path(entry.path) for entry in children(folder)]
    for path in names:
        if path.name.endswith("dist-manifest.json"):
            try:
                manifest = json.loads(path.read_text(encoding="utf-8"))
                tag = RELEASE_TAG.fullmatch(str(manifest.get("announcement_tag")))
            except (OSError, ValueError, AttributeError):
                continue
            if tag:
                return as_version(tag)
    return max(filter(None, (version_in(path.name) for path in names)), default=None)


def choose_other_folders(folders, stale_days, removals):
    newest, limit = newest_release(), time.time() - stale_days * DAY
    waiting = list(folders)
    while waiting:
        path = waiting.pop()
        if path.is_dir() and path.name in (*VERSIONED_FOLDERS, "cache"):
            waiting += [
                Path(entry.path)
                for entry in children(path)
                if not entry.is_symlink() and entry.name not in LOCKS
            ]
            continue
        is_release = bool(RELEASE_FOLDER.fullmatch(path.name))
        version = folder_version(path) if is_release else version_in(path.name)
        if newest and version and version < newest:
            removals.add(RELEASES, path)
        elif not is_release and not version and last_change(path) < limit:
            removals.add(TEST_FILES if path.name == "tmp" else BUILDS, path)


def choose_over_limit(target, kept, limit_gb, removals):
    if limit_gb is None:
        return
    size = folder_size(target) - sum(removals.sizes().values())
    for unit in kept:
        if size <= limit_gb * GIGABYTE:
            return
        size -= sum(size_of(path) for path in unit.paths)
        removals.add(BUILDS, *unit.paths)


def clean_coverage(target, removals):
    if any(name.startswith("cargo-llvm-cov") for name in programs_at_work()):
        say("INFO", "a coverage run is going on, so its raw files stay")
        return
    removals.add(
        COVERAGE,
        *(
            Path(entry.path)
            for entry in files_below(target)
            if entry.name.endswith(".profraw")
        ),
    )


def choose_all(target, options, removals):
    """Returns the locks of cargo, which stay taken until the removal is over."""
    working = programs_at_work()
    profiles, others = find_folders(target)
    locks = None if working else hold_locks(profiles)
    if locks is None:
        named = f" ({', '.join(working)})" if working else ""
        say(
            "WARNING",
            f"a build of this project is running{named}, so the old builds stay until the next run",
        )
        return []
    if options.everything:
        removals.add(
            EVERYTHING,
            *(Path(entry.path) for entry in children(target) if not entry.is_symlink()),
        )
        return locks
    kept = choose_builds(profiles, options.stale_days, removals)
    choose_other_folders(others, options.stale_days, removals)
    choose_over_limit(target, kept, options.limit_gb, removals)
    return locks


def report(sizes, before, after, options):
    parts = ", ".join(
        f"{reason} {in_gigabytes(size)}" for reason, size in sizes.items()
    )
    if options.dry_run and parts:
        say("INFO", f"would clean {parts} from target/, which holds {before}")
    elif parts:
        shown_at_once = "PLAN" if os.environ.get("DEVKIT_VERB") else "SUCCESS"
        say(shown_at_once, f"cleaned target/: {parts}; {before} before, {after} now")
    elif not options.coverage_only:
        say("INFO", f"nothing old to clean; target/ holds {before}")


def clean(options):
    target = target_folder()
    if target is None:
        if not options.coverage_only:
            say("INFO", "there is no target/ folder, so there is nothing to clean")
        return 0
    removals = Removals(target)
    clean_coverage(target, removals)
    locks = [] if options.coverage_only else choose_all(target, options, removals)
    sizes, before = removals.sizes(), in_gigabytes(folder_size(target))
    problems = [] if options.dry_run else removals.carry_out()
    report(sizes, before, in_gigabytes(folder_size(target)), options)
    for lock in locks:
        os.close(lock)
    if problems:
        say("WARNING", f"{len(problems)} entries could not be removed: {problems[0]}")
    return 1 if problems else 0


def size_limit(text):
    if text == "off":
        return None
    if not re.fullmatch(r"\d{1,6}", text):
        raise argparse.ArgumentTypeError(
            f"it takes a whole number of gigabytes or off, not {text}"
        )
    return int(text)


def day_count(text):
    if not re.fullmatch(r"\d{1,5}", text):
        raise argparse.ArgumentTypeError(f"it takes a whole number of days, not {text}")
    return int(text)


def main():
    parser = argparse.ArgumentParser(
        description="Clean old build data out of target/.", allow_abbrev=False
    )
    parser.add_argument(
        "--limit-gb",
        type=size_limit,
        metavar="N|off",
        help="then remove the oldest builds until target/ is this small",
    )
    parser.add_argument(
        "--stale-days",
        type=day_count,
        default=7,
        metavar="N",
        help="remove what nothing has used for this many days (default 7)",
    )
    parser.add_argument(
        "--coverage-only",
        action="store_true",
        help="remove the raw coverage files and nothing else",
    )
    parser.add_argument(
        "--everything", action="store_true", help="empty target/ for a cold build"
    )
    parser.add_argument(
        "--dry-run", action="store_true", help="say what would go and change nothing"
    )
    try:
        return clean(parser.parse_args())
    except Stop as stop:
        say("INFO", str(stop))
        return 0
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    sys.exit(main())
