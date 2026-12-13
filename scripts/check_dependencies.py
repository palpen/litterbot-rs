"""CI-only RustSec policy. Run from the checkout root with Python 3.11+."""
import json
import subprocess
import sys
import tomllib
from pathlib import Path


def x25519_only(packages):
    """Fail closed if the reviewed DTLS/X25519 chain changes or gains any consumer."""
    chain = [
        ("curve25519-dalek", "4.1.3", "x25519-dalek"),
        ("x25519-dalek", "2.0.1", "dtls"),
        ("dtls", "0.17.3", "webrtc"),
        ("webrtc", "0.17.3", "litterbot"),
    ]
    for name, version, parent in chain:
        matching = [p for p in packages if p["name"] == name]
        consumers = {
            p["name"] for p in packages for dep in p.get("dependencies", [])
            if dep.split()[0] == name
        }
        if len(matching) != 1 or matching[0]["version"] != version or consumers != {parent}:
            return False
        if matching[0].get("source") != "registry+https://github.com/rust-lang/crates.io-index":
            return False
    return True


def check(report, packages):
    # A warning about an unmaintained package is distinct from a security flaw.
    # Require review for new warnings too. See docs/security.md for the existing ones.
    maintenance = {
        ("RUSTSEC-2026-0543", "chrono", "0.4.46"),
        ("RUSTSEC-2026-0555", "chrono-tz", "0.10.4"),
        ("RUSTSEC-2026-0441", "pin-utils", "0.1.1"),
    }
    if report["settings"]["ignore"] or not report["database"]["advisory-count"]:
        raise SystemExit("Expected a complete audit with no ignored advisories")
    failures = []
    for issue in report["vulnerabilities"]["list"]:
        advisory = issue["advisory"]["id"]
        pkg = issue["package"]
        if (advisory == "RUSTSEC-2026-0620" and pkg["name"] == "curve25519-dalek"
                and x25519_only(packages)):
            print(f"{advisory} reviewed. RustSec explicitly excludes X25519-only use.")
        else:
            failures.append(f"{advisory} in {pkg['name']} {pkg['version']}")
    for kind, warnings in report["warnings"].items():
        for warning in warnings:
            pkg = warning["package"]
            advisory = (warning.get("advisory") or {}).get("id", "")
            description = f"{kind} {pkg['name']} {pkg['version']} {advisory}"
            if kind == "unmaintained" and (advisory, pkg["name"], pkg["version"]) in maintenance:
                print(f"Tracking {description}")
            else:
                failures.append(description)
    if failures:
        raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    # cargo-audit reports known matches with exit status 1. Inspect the JSON,
    # keeping every match visible and failing on tool or database errors.
    result = subprocess.run(["cargo", "audit", "--json"], stdout=subprocess.PIPE, check=False)
    if result.returncode not in (0, 1):
        sys.exit(result.returncode)
    data = json.loads(result.stdout)
    if result.returncode and not data["vulnerabilities"]["list"]:
        raise SystemExit("cargo audit failed before it returned findings")
    check(data, tomllib.loads(Path("Cargo.lock").read_text())["package"])
