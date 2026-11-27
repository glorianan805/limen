"""Name the processes using the GPU, from the AGX driver's per-client counters.

Quiet measurements require an idle GPU, but "Device Utilization %" alone
doesn't say who is busy. Each AGXDeviceUserClient records its creator and
accumulated GPU time; two samples give each process's share of the interval.
Read-only: it never signals, stops or changes another process.
"""
import argparse
import json
import plistlib
import re
import subprocess
import time

CREATOR = re.compile(r"pid (\d+), (.*)")


def gpu_times(clients):
    """Sum accumulated GPU nanoseconds per (pid, name) from ioreg plist dicts."""
    totals = {}
    for client in clients:
        match = CREATOR.fullmatch(client.get("IOUserClientCreator", ""))
        if not match:
            continue
        key = (int(match.group(1)), match.group(2))
        used = sum(entry.get("accumulatedGPUTime", 0) for entry in client.get("AppUsage", []))
        totals[key] = totals.get(key, 0) + used
    return totals


def sample():
    output = subprocess.check_output(
        ["ioreg", "-a", "-r", "-c", "AGXDeviceUserClient", "-d", "1"])
    return gpu_times(plistlib.loads(output)), time.monotonic_ns()


def device_utilization():
    output = subprocess.check_output(["ioreg", "-r", "-c", "IOAccelerator", "-l"], text=True)
    values = re.findall(r'"Device Utilization %"\s*=\s*(\d+)', output)
    return max(map(int, values)) if values else None


def busy_clients(before, after, elapsed_ns, minimum_percent=0.5):
    """Processes whose GPU time grew by at least minimum_percent of the interval.

    Clients that closed between samples drop out; their time isn't counted.
    """
    rows = []
    for key, used in after.items():
        delta = used - before.get(key, used)
        percent = 100.0 * delta / elapsed_ns if elapsed_ns else 0.0
        if percent >= minimum_percent:
            rows.append(dict(pid=key[0], name=key[1], gpu_percent=round(percent, 1)))
    return sorted(rows, key=lambda row: row["gpu_percent"], reverse=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--seconds", type=float, default=5.0)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    before, start = sample()
    time.sleep(args.seconds)
    after, end = sample()
    result = dict(device_utilization_percent=device_utilization(),
                  seconds=args.seconds,
                  clients=busy_clients(before, after, end - start))
    if args.json:
        print(json.dumps(result, indent=2))
        return
    print(f"Device Utilization: {result['device_utilization_percent']}%")
    for row in result["clients"]:
        print(f"{row['gpu_percent']:6.1f}%  {row['pid']:>7}  {row['name']}")


if __name__ == "__main__":
    main()
