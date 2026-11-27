#!/usr/bin/env python3
"""Exercise failure capture with real sparse-status rejection and native output."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_host_common import verify_loaded_libraries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("driver", "converter", "fixture", "output"):
        parser.add_argument("--" + name, required=True, type=Path)
    args = parser.parse_args()
    driver, converter, fixture, output = (getattr(args, name).resolve()
        for name in ("driver", "converter", "fixture", "output"))
    output.mkdir(parents=True, exist_ok=False)
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("DYLD_", "VK_", "MESA_", "LIMEN_", "DXIL_"))}
    env.update(DYLD_LIBRARY_PATH=f"{driver}/lib:{driver}/loader/lib",
               DYLD_PRINT_LIBRARIES="1",
               VK_DRIVER_FILES=str(driver / "icd.d/kosmickrisp_mesa_icd.aarch64.json"),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_SHADER_COMPILER="msc",
               MESA_SHADER_CACHE_DISABLE="true", LIMEN_KK_METAL_CACHE_DIR="0")
    results = []
    for tag, variant, strict in (("native", "ordinary", True),
                                 ("strict-rejection", "status", True),
                                 ("fallback", "status", False)):
        dumps = output / tag / "limen-diagnostics" / "dumps"
        dumps.mkdir(parents=True)
        run_env = dict(env, LIMEN_KK_MSC_DUMP_DIR=str(dumps),
                       LIMEN_KK_MSC_COMPARE=str(int(strict)))
        shader = fixture / f"r32-uniform-{variant}.spv"
        command = [str(fixture / "msc-sparse-texel-rebind"), str(shader),
                   "0", "0", str(int(variant == "status"))]
        proc = subprocess.run(command, env=run_env, capture_output=True, text=True, timeout=60)
        (output / tag / "stdout").write_text(proc.stdout)
        (output / tag / "stderr").write_text(proc.stderr)
        libraries = verify_loaded_libraries(proc.stderr, driver, converter, "msc")
        records = []
        for path in dumps.glob("*/*/failure.json"):
            record = json.loads(path.read_text())
            source = path.with_name("shader.spv")
            assert source.read_bytes() == shader.read_bytes(), path
            assert record["entry_point"] == "main", record
            assert record.get("completed") is True, record
            assert record["reason"] == "native sparse residency status unsupported by converter", record
            assert record["push_constant_ranges"] and record["descriptor_sets"], record
            assert path.with_name("shader.nir").stat().st_size > 0, path
            records.append({"record": str(path.relative_to(output)), "reason": record["reason"],
                            "shader_sha256": hashlib.sha256(source.read_bytes()).hexdigest()})
        assert libraries["verified"], libraries
        if tag == "native":
            assert proc.returncode == 0 and not records, proc.stdout
            assert "LIMEN_KK_SHADER_COMPILER path=msc" in proc.stderr
        elif strict:
            assert proc.returncode != 0 and records, proc.stdout
            assert "LIMEN_KK_SHADER_COMPILER path=failed" in proc.stderr
        else:
            assert proc.returncode == 0 and records, proc.stdout
            assert "LIMEN_KK_SHADER_COMPILER path=msl" in proc.stderr
        results.append(dict(tag=tag, exit=proc.returncode, records=records, libraries=libraries))
    (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    print(json.dumps({"passed": True, "processes": len(results),
                      "failure_records": sum(len(r["records"]) for r in results)}))


if __name__ == "__main__":
    main()
