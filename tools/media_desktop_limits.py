#!/usr/bin/env python3
"""Exercise the staged desktop's actual su selection with the pinned BusyBox.

Run only in the isolated build container, with CAP_SYS_RESOURCE. The parent
keeps its original limits; each selected launch starts from PID 1's zero
realtime limit. A bare BusyBox su is the independent negative control.
"""
import argparse
import json
import os
from pathlib import Path
import re
import resource
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--init', type=Path, required=True)
    args = parser.parse_args()
    if os.geteuid() != 0 or not Path('/.dockerenv').exists():
        raise SystemExit('desktop limit gate requires its isolated root container')
    choices = re.findall(r'/bin/busybox setsid (\S+) -s /bin/sh "\$desktop_user" -c',
                         args.init.read_text())
    if not choices:
        raise SystemExit('no staged desktop user launches found')
    subprocess.run(['usermod', '-a', '-G', 'audio', 'limen'], check=True)
    parent = resource.getrlimit(resource.RLIMIT_RTPRIO)
    command = 'python3 -c "import resource,json; print(json.dumps(resource.getrlimit(resource.RLIMIT_RTPRIO)))"'

    def measure(choice):
        result = subprocess.run(['prlimit', '--rtprio=0:0', '--', '/bin/busybox',
            'setsid', choice, '-s', '/bin/sh', 'limen', '-c', command],
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=15, check=True)
        return json.loads(result.stdout.strip().splitlines()[-1])

    negative = measure('su')
    if negative != [0, 0]:
        raise SystemExit('BusyBox negative control changed; review this launch gate')
    measurements = {choice: measure(choice) for choice in set(choices)}
    if any(value != [88, 88] for value in measurements.values()):
        raise SystemExit('staged user launch loses the required audio realtime limit: ' + str(measurements))
    if resource.getrlimit(resource.RLIMIT_RTPRIO) != parent:
        raise SystemExit('desktop limit test changed its parent limit')
    print(json.dumps(dict(desktop_launches=len(choices), negative=negative,
                          selected=measurements, parent_unchanged=True)))


if __name__ == '__main__':
    main()
