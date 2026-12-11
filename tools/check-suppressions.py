import datetime
import pathlib
import re
import sys
import tomllib

WARN_DAYS = 14
CLEAR_STEPS = (
    "recheck each advisory; if it is fixed upstream, remove it from deny.toml and .cargo/audit.toml, "
    "and if it still applies, move its 'by YYYY-MM-DD' date in deny.toml to a later day"
)


def load_ignores(config_path):
    try:
        config = tomllib.loads(config_path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as error:
        raise SystemExit(f"{config_path} is not valid TOML: {error}") from error
    return config.get("advisories", {}).get("ignore", [])


def entry_name(entry):
    if isinstance(entry, str):
        return entry
    if isinstance(entry, dict) and (name := entry.get("id") or entry.get("crate")):
        return str(name)
    raise SystemExit(f"an ignore entry names no advisory and no crate: {entry!r}")


def load_suppressions(deny_config):
    if not deny_config.is_file():
        raise SystemExit(f"no deny.toml at {deny_config}")
    return [
        (entry_name(entry), entry.get("reason", "") if isinstance(entry, dict) else "")
        for entry in load_ignores(deny_config)
    ]


def audit_ids(audit_config):
    if not audit_config.is_file():
        return set()
    return {entry_name(entry) for entry in load_ignores(audit_config)}


def main():
    today = datetime.date.today()
    root = pathlib.Path(__file__).resolve().parent.parent
    suppressions = load_suppressions(root / "deny.toml")
    expired_ids = []
    soon_ids = []
    soonest_days = WARN_DAYS
    undated_ids = []
    for advisory_id, reason in suppressions:
        recheck_date = re.search(r"by (\d{4}-\d{2}-\d{2})", reason)
        if recheck_date is None:
            undated_ids.append(advisory_id)
            continue
        try:
            recheck_day = datetime.date.fromisoformat(recheck_date.group(1))
        except ValueError as error:
            raise SystemExit(
                f"{advisory_id}: {recheck_date.group(1)} is not a calendar date; "
                "write the recheck date as by YYYY-MM-DD in deny.toml"
            ) from error
        days_left = (recheck_day - today).days
        if days_left < 0:
            expired_ids.append(advisory_id)
        elif days_left <= WARN_DAYS:
            soon_ids.append(advisory_id)
            soonest_days = min(soonest_days, days_left)
    if undated_ids:
        raise SystemExit(
            "no recheck date in the reason, so nobody is told when to look again: "
            + ", ".join(undated_ids)
            + "; add 'by YYYY-MM-DD' to the reason of each in deny.toml"
        )
    if expired_ids:
        raise SystemExit(
            "past the recheck date, so the suppression must be decided again: "
            + ", ".join(expired_ids)
            + "; "
            + CLEAR_STEPS
        )

    advisory_ids = {name for name, _ in suppressions if name.startswith("RUSTSEC-")}
    ignored_ids = audit_ids(root / ".cargo" / "audit.toml")
    if ignored_ids != advisory_ids:
        raise SystemExit(
            ".cargo/audit.toml ignores differ from deny.toml; only in audit.toml: "
            + ", ".join(sorted(ignored_ids - advisory_ids))
            + "; only in deny.toml: "
            + ", ".join(sorted(advisory_ids - ignored_ids))
        )

    if soon_ids:
        print(
            f"WARNING: recheck date due within {WARN_DAYS} days (soonest in {soonest_days}): "
            + ", ".join(soon_ids)
            + "; "
            + CLEAR_STEPS,
            file=sys.stderr,
        )


if __name__ == "__main__":
    main()
