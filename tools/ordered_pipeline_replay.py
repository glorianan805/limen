#!/usr/bin/env python3
"""Prepare first-seen Fossilize stream order; never claim a full call trace.

Steam's deduplicated DB cannot recover repeat calls or original caller IDs.
The exact-device replayer requires a successful vkCreateDevice profile, not
the partial robust-access subset in a normal Fossilize application record.
"""
import argparse
import hashlib
import json
from pathlib import Path
from msc_address_inventory import archive


def prepare(database, output, device_recording=None):
    data, records = archive(database)
    applications = [doc.get('applicationInfo') for tag, _, doc, _ in records if tag == 0]
    if len(applications) != 1 or not applications[0]:
        raise ValueError('replay requires one identified application per database')
    keys = [(tag, key) for tag, key, _, _ in records if tag in (6, 7)]
    if not keys or len(set(keys)) != len(keys):
        raise ValueError('pipeline records must be nonempty and unique')
    bound = None
    if device_recording is not None:
        directory = device_recording.resolve()
        if database.resolve() != directory / 'recording.foz':
            raise ValueError('device recording must own this exact database')
        receipt = json.loads((directory / 'complete.json').read_text())
        profile_data = (directory / 'profile.json').read_bytes()
        profile = json.loads(profile_data)
        app = applications[0]
        actual_app = dict(name=app['applicationName'], engine=app['engineName'],
                          version=app['applicationVersion'], engine_version=app['engineVersion'],
                          api_version=app['apiVersion'])
        if (receipt.get('origin') != 'limen-fossilize-device-capture-v1'
                or receipt.get('association') != 'successful-vkCreateDevice'
                or receipt.get('closed') is not True
                or receipt.get('database_bytes') != len(data)
                or receipt.get('database_entries') != len(records)
                or receipt.get('profile_bytes') != len(profile_data)
                or receipt.get('pid') != profile.get('process', {}).get('pid')
                or profile.get('origin') != 'limen-vkCreateDevice-capture-v1'
                or profile.get('complete') is not True or profile.get('vkCreateDevice_result') != 0
                or profile.get('application') != actual_app):
            raise ValueError('recording/profile association is incomplete or mismatched')
        bound = dict(profile_sha256=hashlib.sha256(profile_data).hexdigest(),
                     receipt_sha256=hashlib.sha256((directory / 'complete.json').read_bytes()).hexdigest(),
                     device_token=receipt['device_token'], profile_admission='required again by native replay parser')
    output.mkdir(parents=True, exist_ok=False)
    (output / 'order.tsv').write_text(''.join(f'{tag}\t{key}\n' for tag, key in keys))
    result = dict(schema=1, database_sha256=hashlib.sha256(data).hexdigest(),
                  application=applications[0], pipelines=len(keys),
                  order='first-seen-database-records', full_call_order=False,
                  captured_device=bound,
                  limitation='Deduplicated first-seen order; repeat calls and original caller threads are unavailable.')
    (output / 'manifest.json').write_text(json.dumps(result, indent=2) + '\n')
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('database', type=Path)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--device-recording', type=Path, help='Closed per-device directory with profile.json and complete.json')
    a = p.parse_args()
    print(json.dumps(prepare(a.database, a.output, a.device_recording), indent=2))


if __name__ == '__main__':
    main()
