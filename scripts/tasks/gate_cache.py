#!/usr/bin/env python3
"""Run a gate command only for the work that has not passed on the same inputs.

Example:
  python3 gate_cache.py --name test --units files --alias @/=. \\
    -- bunx vitest run --reporter=default --reporter=./scripts/vitest-pass-reporter.mjs {units}
"""

import argparse
import hashlib
import json
import os
import posixpath
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

STORE_VERSION = 1
CODE_FILE = re.compile(r"\.(?:[cm]?[jt]s|[jt]sx)$")
TEST_FILE = r"(?:[._](?:test|spec)\.|(?:^|/)__tests__/.*\.)(?:[cm]?[jt]s|[jt]sx)$"
TEST_HELPER = re.compile(
    r"(?:[._](?:test|spec)\.|__tests__/|test-support/|(?:^|/)(?:vitest|jest)\.)"
)
TREE_CALLS = r"readdirSync|readdir\(|globSync|Bun\.Glob|ls-files|execFileSync\(\s*[\"'](?:rg|git)[\"']"
DYNAMIC_IMPORT = re.compile(
    r"(?<![\w.])(?:import|require)\(\s*(?:`[^`]*\$\{|[A-Za-z_])|import\.meta\.glob|require\.context"
)
IMPORT_SPECIFIER = re.compile(
    r"(?:\bfrom\s*|\bimport\s*\(?\s*|\brequire\s*\(\s*)[\"']([^\"'\n]+)[\"']"
)
QUOTED_PATH = re.compile(r"([\"'`])((?:\.{1,2}/|@/)?[\w@()\[\]./-]{2,200})\1")
ROOT_DIR_PATH = re.compile(r"<rootDir>/?([^\"'`]*)")
MOCK_FILE = re.compile(r"(?:^|/)__mocks__/")
RUST_INCLUDE = re.compile(r"include(?:_str|_bytes)?!\s*\(\s*\"([^\"]+)\"")
SUFFIXES = [
    "",
    ".ts",
    ".tsx",
    ".mts",
    ".js",
    ".mjs",
    ".cjs",
    ".json",
    "/index.ts",
    "/index.tsx",
    "/index.js",
]
DEFAULT_SHARED = [
    r"(?:^|/)(?:bun\.lockb?|package-lock\.json|pnpm-lock\.yaml|yarn\.lock|Cargo\.lock)$",
    r"(?:^|/)(?:package\.json|Cargo\.toml|rust-toolchain(?:\.toml)?|\.swcrc|nest-cli\.json)$",
    r"(?:^|/)(?:bunfig\.toml|\.nvmrc|\.node-version|\.tool-versions|\.config/nextest\.toml)$",
    r"(?:^|/)__mocks__/",
    r"(?:^|/)tsconfig[^/]*\.json$",
    r"(?:^|/)(?:eslint|vitest|jest|vite|next|babel|swc|playwright)[^/]*\.config\.[cm]?[jt]s$",
    r"(?:^|/)(?:\.cargo/|patches/|clippy\.toml$|rustfmt\.toml$)",
    r"\.d\.[cm]?ts$",
]
REPORT_ARGUMENT = r"^--(?:reporter|outputFile|output-file|json-summary)"
ALL_UNITS = "{units}"
ALL_PACKAGES = "{packages}"
WHOLE_RUN_DROPS = {ALL_UNITS, "--runTestsByPath"}
DRY_RUN_SHOWN = 200
CONFIG_FILE = re.compile(
    r"(?:^|/)(?:(?:eslint|vitest|jest|vite|babel)[^/]*\.config\.[cm]?[jt]s|[^/]*setup[^/]*\.[cm]?[jt]s)$"
)
STEP_UNIT = "step"


class GateError(Exception):
    pass


def git(root, *args):
    done = subprocess.run(
        ["git", "-C", root, *args], capture_output=True, text=True, check=False
    )
    if done.returncode != 0:
        raise GateError("git {} failed: {}".format(" ".join(args), done.stderr.strip()))
    return done.stdout


def digest(parts):
    total = hashlib.sha256()
    for part in parts:
        total.update(part.encode() if isinstance(part, str) else part)
        total.update(b"\0")
    return total.hexdigest()


def snapshot(root):
    hashes = {}
    listed = git(root, "ls-files", "-z", "--cached", "--others", "--exclude-standard")
    for path in listed.split("\0"):
        absolute = os.path.join(root, path)
        if not path:
            continue
        if os.path.islink(absolute):
            hashes[path] = digest(["link", os.readlink(absolute)])
        elif os.path.isdir(absolute):
            hashes[path] = digest(["submodule", git(absolute, "rev-parse", "HEAD")])
        elif os.path.isfile(absolute):
            kind = "program" if os.access(absolute, os.X_OK) else "file"
            with open(absolute, "rb") as handle:
                hashes[path] = digest([kind, handle.read()])
    return hashes


def read_text(root, path):
    with open(os.path.join(root, path), encoding="utf-8", errors="replace") as handle:
        return handle.read()


def existing(hashes, base):
    bases = [base]
    stem, extension = posixpath.splitext(base)
    if extension in (".js", ".jsx", ".mjs", ".cjs"):
        bases.append(stem)
    for candidate in bases:
        for suffix in SUFFIXES:
            if candidate + suffix in hashes:
                return candidate + suffix
    return None


def resolve(hashes, source, specifier, aliases):
    for prefix, folder in aliases:
        if specifier.startswith(prefix):
            return existing(
                hashes,
                posixpath.normpath(posixpath.join(folder, specifier[len(prefix) :])),
            )
    beside = posixpath.normpath(posixpath.join(posixpath.dirname(source), specifier))
    if beside == ".":
        beside = "index"
    if specifier in (".", "..") or specifier.startswith(("./", "../")):
        return existing(hashes, beside)
    return existing(hashes, specifier) or (beside if beside in hashes else None)


def loose_json(text):
    text = re.sub(
        r"(\"(?:\\.|[^\"\\])*\")|//[^\n]*|/\*.*?\*/",
        lambda m: m.group(1) or "",
        text,
        flags=re.DOTALL,
    )
    return json.loads(re.sub(r",(\s*[}\]])", r"\1", text))


def tsconfig_chain(root, hashes, prefix):
    waiting = [
        path
        for path in hashes
        if path.startswith(prefix)
        and re.fullmatch(r"tsconfig[^/]*\.json", path[len(prefix) :])
    ]
    seen = {}
    while waiting:
        path = waiting.pop()
        if path in seen:
            continue
        try:
            config = loose_json(read_text(root, path))
            seen[path] = config.get("compilerOptions", {})
            parents = config.get("extends", [])
        except (ValueError, AttributeError):
            continue
        for parent in [parents] if isinstance(parents, str) else parents:
            if parent.startswith("."):
                target = posixpath.normpath(
                    posixpath.join(posixpath.dirname(path), parent)
                )
                found = existing(hashes, target)
                if found:
                    waiting.append(found)
    return seen


def tsconfig_aliases(root, hashes, prefix):
    found = []
    for path, options in tsconfig_chain(root, hashes, prefix).items():
        base = posixpath.join(posixpath.dirname(path), options.get("baseUrl", "."))
        for key, targets in (options.get("paths") or {}).items():
            if targets:
                folder = posixpath.normpath(
                    posixpath.join(base, targets[0].split("*")[0])
                )
                found.append((key.split("*")[0], "" if folder == "." else folder))
    return found


def workspace_packages(root, hashes):
    found = {}
    for path in hashes:
        if posixpath.basename(path) == "package.json" and "/" in path:
            try:
                name = json.loads(read_text(root, path)).get("name")
            except (ValueError, AttributeError):
                continue
            if name:
                found[name] = posixpath.dirname(path)
    return found


class ImportGraph:
    def __init__(self, root, hashes, aliases, tree_pattern, prefix=""):
        self.root = root
        self.prefix = prefix
        self.hashes = hashes
        self.aliases = aliases
        self.tree_calls = re.compile(tree_pattern)
        self.packages = workspace_packages(root, hashes)
        self.known = {}

    def package_files(self, specifier):
        parts = specifier.split("/")
        name = "/".join(parts[:2]) if specifier.startswith("@") else parts[0]
        folder = self.packages.get(name)
        return (
            {path for path in self.hashes if under(path, folder)} if folder else set()
        )

    def edges(self, path):
        if path not in self.known:
            self.known[path] = self.scan(path)
        return self.known[path]

    def scan(self, path):
        if not CODE_FILE.search(path):
            return set(), False
        text = read_text(self.root, path)
        found = set()
        wide = bool(DYNAMIC_IMPORT.search(text)) or bool(
            TEST_HELPER.search(path) and self.tree_calls.search(text)
        )
        local = (".", *[prefix for prefix, _ in self.aliases])
        for match in IMPORT_SPECIFIER.finditer(text):
            specifier = match.group(1)
            if not specifier.startswith(local):
                found |= self.package_files(specifier)
                continue
            target = resolve(self.hashes, path, specifier, self.aliases)
            if target is None:
                wide = True
            else:
                found.add(target)
        for match in QUOTED_PATH.finditer(text):
            specifier = match.group(2)
            target = resolve(self.hashes, path, specifier, self.aliases)
            if target is None and self.prefix:
                target = existing(
                    self.hashes, posixpath.normpath(self.prefix + specifier)
                )
            if target is not None:
                found.add(target)
        found |= self.root_dir_files(path, text)
        snapshot_file = posixpath.join(
            posixpath.dirname(path), "__snapshots__", posixpath.basename(path) + ".snap"
        )
        if snapshot_file in self.hashes:
            found.add(snapshot_file)
        found.discard(path)
        return found, wide

    def root_dir_files(self, path, text):
        if "<rootDir>" not in text:
            return set()
        folder = posixpath.dirname(path)
        declared = re.search(r"[\"']?rootDir[\"']?\s*:\s*[\"']([^\"']+)[\"']", text)
        bases = [
            folder,
            posixpath.join(folder, declared.group(1))
            if declared
            else posixpath.join(folder, "src"),
        ]
        found = set()
        for match in ROOT_DIR_PATH.finditer(text):
            for base in bases:
                target = existing(
                    self.hashes,
                    posixpath.normpath(posixpath.join(base, match.group(1) or ".")),
                )
                if target:
                    found.add(target)
        return found

    def closure(self, path):
        seen = {path}
        waiting = [path]
        wide = False
        while waiting:
            found, is_wide = self.edges(waiting.pop())
            wide = wide or is_wide
            for target in found:
                if target not in seen:
                    seen.add(target)
                    waiting.append(target)
        return sorted(seen), wide


def under(path, folder):
    return folder == "" or path == folder or path.startswith(folder + "/")


def cargo_packages(root):
    done = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        cwd=os.getcwd(),
        capture_output=True,
        text=True,
        check=False,
    )
    if done.returncode != 0:
        raise GateError(f"cargo metadata failed: {done.stderr.strip()}")
    real_root = os.path.realpath(root)

    def folder_of(path):
        relative = os.path.relpath(os.path.realpath(path), real_root)
        return "" if relative == "." else relative.replace(os.sep, "/")

    packages = {}
    for package in json.loads(done.stdout)["packages"]:
        for item in package["dependencies"]:
            if item.get("path") and folder_of(item["path"]).startswith(".."):
                raise GateError(
                    "a path dependency lies outside the repository: {}".format(
                        item["path"]
                    )
                )
        packages[package["name"]] = {
            "folder": folder_of(os.path.dirname(package["manifest_path"])),
            "needs": [
                folder_of(item["path"])
                for item in package["dependencies"]
                if item.get("path")
            ],
        }
    return packages


def cargo_folders(packages, name):
    by_folder = {item["folder"]: item for item in packages.values()}
    seen = set()
    waiting = [packages[name]["folder"]]
    while waiting:
        folder = waiting.pop()
        if folder in seen:
            continue
        seen.add(folder)
        waiting.extend(by_folder.get(folder, {}).get("needs", []))
    return seen


def cargo_inputs(root, hashes, folders):
    files = {path for path in hashes if any(under(path, folder) for folder in folders)}
    for path in [item for item in files if item.endswith(".rs")]:
        for match in RUST_INCLUDE.finditer(read_text(root, path)):
            target = posixpath.normpath(
                posixpath.join(posixpath.dirname(path), match.group(1))
            )
            if target in hashes:
                files.add(target)
    return sorted(files)


def output_of(root, command):
    done = subprocess.run(
        command, cwd=root, shell=True, capture_output=True, text=True, check=False
    )
    if done.returncode != 0:
        raise GateError(f"the key command failed: {command}")
    return done.stdout.strip()


def runtime_versions(root, hashes):
    found = []
    for tool in ("node", "bun"):
        if any(
            posixpath.basename(path) == "package.json" for path in hashes
        ) and shutil.which(tool):
            found.append(output_of(root, tool + " --version"))
    return found


def matches(pattern, path, prefix):
    if pattern.search(path):
        return True
    return (
        bool(prefix)
        and path.startswith(prefix)
        and bool(pattern.search(path[len(prefix) :]))
    )


def shared_parts(root, hashes, options, graph):
    patterns = [re.compile(item) for item in DEFAULT_SHARED + options.shared]
    script = os.path.relpath(os.path.realpath(__file__), os.path.realpath(root))
    ignored = [re.compile(item) for item in [REPORT_ARGUMENT, *options.ignore_argument]]
    parts = [options.name, options.prefix]
    parts += [
        item for item in options.command if not any(p.search(item) for p in ignored)
    ]
    parts += ["{}={}".format(name, os.environ.get(name, "")) for name in options.env]
    parts += [output_of(root, command) for command in options.key_command]
    if options.units == "cargo":
        parts += [output_of(root, "rustc -V"), output_of(root, "cargo -V")]
    else:
        parts += runtime_versions(root, hashes)
    shared = {
        path
        for path in hashes
        if path == script or any(matches(p, path, options.prefix) for p in patterns)
    }
    if graph is not None:
        followed = [
            item
            for item in shared
            if CONFIG_FILE.search(item)
            or MOCK_FILE.search(item)
            or posixpath.basename(item) == "package.json"
        ]
        for path in followed:
            files, wide = (
                graph.closure(path)
                if CODE_FILE.search(path)
                else (graph.root_dir_files(path, read_text(root, path)), False)
            )
            shared.update(files)
            if wide:
                parts.append(
                    digest(f"{item} {hashes[item]}" for item in sorted(hashes))
                )
    return parts + [f"{path} {hashes[path]}" for path in sorted(shared)]


def chosen_files(hashes, options):
    match = re.compile(options.match)
    skip = options.exclude if options.exclude is not None else r"^e2e/"
    skip = re.compile(skip) if skip else None

    def is_unit(path):
        if not path.startswith(options.prefix):
            return False
        local = path[len(options.prefix) :]
        return bool(match.search(local)) and not (skip and skip.search(local))

    files = sorted(path for path in hashes if is_unit(path))
    if not options.only:
        return files
    with open(options.only, encoding="utf-8") as handle:
        listed = [line.strip() for line in handle if line.strip()]
    return [options.prefix + item for item in listed if options.prefix + item in hashes]


def file_aliases(root, hashes, options):
    given = []
    for item in options.alias:
        if "=" not in item:
            raise GateError(f"--alias needs PREFIX=FOLDER, such as @/=. ; got {item}")
        prefix, folder = item.split("=", 1)
        joined = posixpath.normpath(posixpath.join(options.prefix, folder))
        given.append((prefix, "" if joined == "." else joined))
    return given + tsconfig_aliases(root, hashes, options.prefix)


def unit_keys(root, options):
    hashes = snapshot(root)
    graph = None
    if options.units == "files":
        graph = ImportGraph(
            root,
            hashes,
            file_aliases(root, hashes, options),
            options.tree_match,
            options.prefix,
        )
    shared = digest(shared_parts(root, hashes, options, graph))

    def listed(paths):
        return [f"{path} {hashes[path]}" for path in paths]

    if options.units == "step":
        wanted = re.compile(options.inputs)
        skip = re.compile(options.exclude) if options.exclude else None
        inputs = sorted(
            p
            for p in hashes
            if matches(wanted, p, options.prefix)
            and not (skip and matches(skip, p, options.prefix))
        )
        if not inputs:
            raise GateError(
                f"--inputs matches no file, so nothing can be proven: {options.inputs}"
            )
        return {STEP_UNIT: digest([shared, *listed(inputs)])}
    if options.units == "cargo":
        packages = cargo_packages(root)
        return {
            name: digest(
                [
                    shared,
                    *listed(cargo_inputs(root, hashes, cargo_folders(packages, name))),
                ]
            )
            for name in sorted(packages)
        }
    if graph is None:
        raise GateError(f"unknown unit kind: {options.units}")
    tree = digest(listed(sorted(hashes)))
    keys = {}
    for unit in chosen_files(hashes, options):
        files, wide = graph.closure(unit)
        keys[unit] = digest([shared, tree] if wide else [shared, *listed(files)])
    return keys


def store_path(root, name):
    folder = os.path.join(
        git(root, "rev-parse", "--absolute-git-dir").strip(), "gate-cache"
    )
    return os.path.join(folder, re.sub(r"[^\w.-]", "_", name) + ".json")


def read_store(path):
    try:
        with open(path, encoding="utf-8") as handle:
            stored = json.load(handle)
        passes = stored["passes"] if stored.get("version") == STORE_VERSION else {}
        return {
            unit: entry for unit, entry in passes.items() if isinstance(entry, dict)
        }
    except (OSError, ValueError, KeyError, AttributeError):
        return {}


def write_store(path, passes):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    handle, temporary = tempfile.mkstemp(dir=os.path.dirname(path))
    with os.fdopen(handle, "w", encoding="utf-8") as stream:
        json.dump({"version": STORE_VERSION, "passes": passes}, stream)
    os.replace(temporary, path)


def pending_units(keys, passes, max_age_days, now):
    oldest = now - max_age_days * 86400
    return [
        unit
        for unit, key in keys.items()
        if passes.get(unit, {}).get("key") != key or passes[unit].get("at", 0) < oldest
    ]


def expand(command, units):
    expanded = []
    for part in command:
        if part == ALL_UNITS:
            expanded.extend(units)
        elif part == ALL_PACKAGES:
            for unit in units:
                expanded.extend(["-p", unit])
        else:
            expanded.append(part)
    return expanded


def command_for(options, pending, is_whole):
    if options.units == "files":
        local = [os.path.relpath(unit, options.prefix or ".") for unit in pending]
        if is_whole and any("pass-reporter" in part for part in options.command):
            return [part for part in options.command if part not in WHOLE_RUN_DROPS]
        return expand(options.command, local)
    if is_whole and options.units == "cargo":
        return expand(
            [
                "--workspace" if part == ALL_PACKAGES else part
                for part in options.command
            ],
            pending,
        )
    return expand(options.command, pending)


def run_command(root, command, env):
    child = subprocess.Popen(command, cwd=root, env=env)
    previous = {}

    def forward(number, _frame):
        child.send_signal(number)

    for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        previous[number] = signal.signal(number, forward)
    try:
        return child.wait()
    finally:
        for number, handler in previous.items():
            signal.signal(number, handler)


def passed_units(root, passed_file, pending, code):
    if not os.path.exists(passed_file):
        return pending if code == 0 else []
    real_root = os.path.realpath(root)

    def unit_of(item):
        return (
            os.path.relpath(os.path.realpath(item), real_root)
            if os.path.isabs(item)
            else item
        )

    with open(passed_file, encoding="utf-8") as handle:
        lines = [line.strip() for line in handle if line.strip()]
    failed = {unit_of(line[1:]) for line in lines if line.startswith("-")}
    partial = {unit_of(line[1:]) for line in lines if line.startswith("?")}
    passed = {unit_of(line) for line in lines if line[0] not in "-?"} - partial
    if code != 0 and not failed:
        return []
    return [unit for unit in pending if unit in passed and unit not in failed]


def forget(path, units):
    stored = read_store(path)
    for unit in units:
        stored.pop(unit, None)
    write_store(path, stored)


def gate(options, root):
    keys = unit_keys(root, options)
    if not keys:
        raise GateError(
            "no unit matched, so nothing can be proven; check --match and --only"
        )
    path = store_path(root, options.prefix + options.name)
    fresh = (
        options.fresh or os.environ.get("GATE_FRESH") or os.environ.get("VERIFY_FRESH")
    )
    passes = {} if fresh else read_store(path)
    pending = pending_units(keys, passes, options.max_age_days, time.time())
    print(
        f"[INFO] {options.name}: {len(keys) - len(pending)} of {len(keys)} "
        f"passed before on the same inputs, so {len(pending)} run now",
        file=sys.stderr,
    )
    if options.dry_run:
        print("\n".join(pending[:DRY_RUN_SHOWN]))
        if len(pending) > DRY_RUN_SHOWN:
            print(
                f"[INFO] {len(pending) - DRY_RUN_SHOWN} more not shown",
                file=sys.stderr,
            )
        return 0
    if not pending:
        return 0
    forget(path, pending)
    with tempfile.TemporaryDirectory() as work:
        units_file = os.path.join(work, "units")
        passed_file = os.path.join(work, "passed")
        with open(units_file, "w", encoding="utf-8") as handle:
            handle.write("\n".join(pending) + "\n")
        env = dict(os.environ, GATE_UNITS_FILE=units_file, GATE_PASSED_FILE=passed_file)
        command = command_for(
            options, pending, len(pending) == len(keys) and not options.only
        )
        code = run_command(os.getcwd(), command, env)
        passed = passed_units(root, passed_file, pending, code)
    if passed:
        after = unit_keys(root, options)
        stored = read_store(path)
        now = time.time()
        for unit in passed:
            if after.get(unit) == keys[unit]:
                stored[unit] = {"key": keys[unit], "at": now}
        write_store(path, stored)
    return code if code >= 0 else 128 - code


def parse(argv):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--name", required=True, help="step name; its passes are stored apart"
    )
    parser.add_argument("--units", choices=["step", "files", "cargo"], default="step")
    parser.add_argument(
        "--inputs", default=".", help="step units: regex of the files the step reads"
    )
    parser.add_argument(
        "--match",
        default=TEST_FILE,
        help="file units: regex of the files that are units",
    )
    parser.add_argument(
        "--exclude",
        help="regex of files that are not units or not step inputs; file units default to ^e2e/",
    )
    parser.add_argument("--only", help="file units: a list file that limits the units")
    parser.add_argument(
        "--alias",
        action="append",
        default=[],
        help="import alias as PREFIX=FOLDER, such as @/=.",
    )
    parser.add_argument(
        "--tree-match",
        default=TREE_CALLS,
        help="test code matching this is keyed to the whole tree",
    )
    parser.add_argument(
        "--shared",
        action="append",
        default=[],
        help="regex of extra files every unit depends on",
    )
    parser.add_argument(
        "--env",
        action="append",
        default=[],
        help="environment variable that changes the result",
    )
    parser.add_argument(
        "--key-command",
        action="append",
        default=[],
        help="command whose output joins the key",
    )
    parser.add_argument(
        "--ignore-argument",
        action="append",
        default=[],
        help="regex of command arguments left out of the key",
    )
    parser.add_argument("--max-age-days", type=float, default=7)
    parser.add_argument(
        "--fresh",
        action="store_true",
        help="run every unit; GATE_FRESH=1 does the same",
    )
    parser.add_argument(
        "--dry-run", action="store_true", help="print the units that would run"
    )
    if "--" not in argv and not {"-h", "--help"} & set(argv):
        parser.error(
            "put the command after --, also with --dry-run, because the command is part of the key"
        )
    split = argv.index("--") if "--" in argv else len(argv)
    options = parser.parse_args(argv[:split])
    options.command = argv[split + 1 :]
    return options


def main(argv):
    options = parse(argv)
    try:
        root = git(os.getcwd(), "rev-parse", "--show-toplevel").strip()
        options.prefix = git(os.getcwd(), "rev-parse", "--show-prefix").strip()
        return gate(options, root)
    except (GateError, OSError, ValueError, re.error) as error:
        print(f"[ERROR] {options.name}: {error}", file=sys.stderr)
        return 5


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
