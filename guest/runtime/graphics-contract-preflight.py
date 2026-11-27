#!/usr/bin/env python3
"""Fail closed unless a probed backend satisfies a candidate Vulkan contract."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tomllib


def version(value: str) -> tuple[int, int, int]:
    parts = value.split(".")
    if len(parts) not in (2, 3):
        raise ValueError(f"invalid Vulkan version {value!r}")
    parsed = tuple(int(part) for part in parts)
    return parsed if len(parsed) == 3 else (*parsed, 0)


def rejection_reasons(
    contract: dict[str, object],
    backend: dict[str, object] | None,
) -> list[str]:
    if backend is None:
        return ["backend-not-reported"]
    if backend.get("available") is not True:
        return ["backend-unavailable"]
    vulkan = backend.get("vulkan")
    if not isinstance(vulkan, dict):
        return ["vulkan-not-reported"]

    reasons: list[str] = []
    minimum = contract.get("minimum_vulkan_api")
    observed_api = vulkan.get("api_version")
    if not isinstance(minimum, str) or not isinstance(observed_api, str):
        reasons.append("vulkan-api-unavailable")
    elif version(observed_api) < version(minimum):
        reasons.append(f"vulkan-api:{observed_api}<{minimum}")

    for contract_name, observed_name, label in (
        ("vulkan_features", "features", "feature"),
        ("vulkan_extensions", "extensions", "extension"),
        ("vulkan_properties", "properties", "property"),
        ("backend_features", "features", "backend-feature"),
    ):
        required = contract.get(contract_name, [])
        if not isinstance(required, list) or any(not isinstance(item, str) for item in required):
            reasons.append(f"invalid-contract-{contract_name}")
            continue
        source = backend if contract_name == "backend_features" else vulkan
        observed = source.get(observed_name, []) if isinstance(source, dict) else []
        observed_set = set(observed) if isinstance(observed, list) else set()
        reasons.extend(
            f"missing-{label}:{item}" for item in required if item not in observed_set
        )

    required_limits = contract.get("minimum_vulkan_limits", {})
    observed_limits = vulkan.get("limits", {})
    if not isinstance(required_limits, dict):
        reasons.append("invalid-contract-minimum_vulkan_limits")
    else:
        observed_limits = observed_limits if isinstance(observed_limits, dict) else {}
        for name, minimum_value in sorted(required_limits.items()):
            observed_value = observed_limits.get(name)
            if not isinstance(minimum_value, int) or isinstance(minimum_value, bool):
                reasons.append(f"invalid-limit:{name}")
            elif not isinstance(observed_value, int) or isinstance(observed_value, bool):
                reasons.append(f"missing-limit:{name}")
            elif observed_value < minimum_value:
                reasons.append(f"limit:{name}:{observed_value}<{minimum_value}")
    return reasons


def load_capabilities(path: Path | None, probe: Path) -> dict[str, object]:
    if path is not None:
        return json.loads(path.read_text())
    result = subprocess.run(
        (str(probe), "--format", "json"),
        check=True,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=30,
    )
    return json.loads(result.stdout)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--catalogue", type=Path, required=True)
    parser.add_argument("--contract", required=True)
    parser.add_argument("--backend", required=True)
    parser.add_argument("--probe", type=Path, default=Path("/usr/local/bin/limen-probe"))
    parser.add_argument("--capabilities-json", type=Path)
    args = parser.parse_args()

    with args.catalogue.open("rb") as stream:
        catalogue = tomllib.load(stream)
    contracts = catalogue.get("qualification_contracts", {})
    contract = contracts.get(args.contract) if isinstance(contracts, dict) else None
    if not isinstance(contract, dict):
        print(f"LIMEN_GRAPHICS_CONTRACT_FAILED:{args.contract}:unknown-contract")
        return 1

    try:
        capabilities = load_capabilities(args.capabilities_json, args.probe)
    except (OSError, subprocess.SubprocessError, json.JSONDecodeError) as error:
        print(f"LIMEN_GRAPHICS_CONTRACT_FAILED:{args.contract}:probe:{error}")
        return 1
    backends = capabilities.get("backends", {})
    backend = backends.get(args.backend) if isinstance(backends, dict) else None
    reasons = rejection_reasons(contract, backend if isinstance(backend, dict) else None)
    if reasons:
        print(
            f"LIMEN_GRAPHICS_CONTRACT_FAILED:{args.contract}:"
            + ",".join(reasons)
        )
        return 1
    print(f"LIMEN_GRAPHICS_CONTRACT_OK:{args.contract}:{args.backend}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
