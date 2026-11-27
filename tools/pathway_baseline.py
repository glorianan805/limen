"""Read-only readiness checks; historical profiles aren't assumed to be baselines."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path

from pathway_measurement import LAYERS, compare


def capture_build_provenance(components: dict, root: Path) -> dict:
    """Save exact ordered builder text only when its recorded hash still matches.

    No current patch directory is substituted for an old build's patch set.
    Paths must stay inside this checkout's cache, including through symlinks.
    """
    documents = {}
    errors = []
    cache = (root / 'build').resolve()

    def visit(value: dict, prefix: str = '') -> None:
        for name, item in value.items():
            key = f'{prefix}.{name}' if prefix else name
            if isinstance(item, dict):
                visit(item, key)
                continue
            if not isinstance(item, str):
                continue
            if name.endswith('_build_lock') and '\n' in item:
                documents[key] = {
                    'sha256': hashlib.sha256(item.encode()).hexdigest(),
                    'text': item,
                    'source': 'captured launch identity',
                }
            elif Path(name).name in {'build.lock', 'build.inputs'}:
                path = (root / name).resolve()
                if not path.is_relative_to(cache):
                    errors.append(f'{key}: build metadata outside checkout cache')
                    continue
                try:
                    raw = path.read_bytes()
                    digest = hashlib.sha256(raw).hexdigest()
                    if digest != item:
                        errors.append(f'{key}: metadata changed after launch identity')
                        continue
                    text = raw.decode('utf-8')
                except (OSError, UnicodeError) as error:
                    errors.append(f'{key}: {error}')
                    continue
                documents[key] = {
                    'sha256': digest,
                    'text': text,
                    'source': name,
                }

    visit(components)
    return {'documents': documents, 'errors': errors}


def baseline_audit(run: dict) -> dict:
    """Report gaps without converting inclusive costs into exclusive layer time.

    This command doesn't register a baseline. Full attribution needs separate
    FEX/Wine/translator collectors and application-frame correlation, which
    the current profiler does not implement.
    """
    identity = run['comparison_identity']
    encoded = json.dumps(identity, sort_keys=True, separators=(',', ':')).encode()
    errors = compare(run, run, [])['errors']
    # Compare is deliberately more permissive for exploratory runs than a
    # baseline: unknown power or missing preflight must fail here.
    machine = identity.get('machine', {})
    if machine.get('power_source') != 'AC Power' or machine.get('power_mode') != 0:
        errors.append('AC Power and powermode 0 not verified')
    if not identity.get('settings', {}).get('require_foreground'):
        errors.append('strict foreground guard not recorded')
    if not run.get('baseline_preflight'):
        errors.append('baseline idle-GPU/free-space preflight not recorded in run')

    components = identity.get('components', {})
    provenance = run.get('build_provenance', {})
    if not provenance.get('documents'):
        errors.append('ordered builder metadata not captured')
    errors.extend(provenance.get('errors', []))
    if not components.get('guest_loaded', {}).get('libraries'):
        errors.append('guest loaded-library identities missing')

    layers = run.get('measurements', {}).get('layers', {})
    coverage = {
        layer: layers.get(layer, {
            'exclusive_ms_per_frame': None,
            'reason': 'collector absent',
        })
        for layer in LAYERS
    }
    missing = [name for name, row in coverage.items()
               if row.get('exclusive_ms_per_frame') is None]
    # The existing guest_app_translator bucket does not separately identify
    # translated application execution, FEX, Wine or the API translator.
    required_collectors = [
        'application-frame identity and clock correlation across layers',
        'separate frame-correlated guest app/FEX/Wine/translator CPU stacks',
        'frame-correlated GPU and transport/driver exclusive costs',
    ]
    return {
        'run_id': run.get('run_id'),
        'backend': run.get('backend'),
        'identity_sha256': hashlib.sha256(encoded).hexdigest(),
        'baseline_ready': False,
        'qualification_errors': errors,
        'exclusive_layer_coverage': coverage,
        'missing_exclusive_layers': missing,
        'required_collectors': required_collectors,
        'reason': 'full application-frame attribution is not implemented',
        'identity_semantics': 'canonical object keys; array/patch order retained',
    }
