"""Checks shared by the isolated native MSC qualification runners."""
from pathlib import Path
from collections import Counter
import hashlib
import re


def verify_compiler_selection(stderr):
    """Accept explicit monolithic or MSC GPL completion, never silent fallback."""
    paths = dict(Counter(re.findall(r'LIMEN_KK_SHADER_COMPILER path=(\S+)', stderr)))
    gpl = len(re.findall(r'^LIMEN_KK_MSC linked-stages=2 dxil-converts=0 source-compiles=0$', stderr, re.M))
    native_bodies = len(re.findall(r'LIMEN_GPL:body-source-request=1:', stderr))
    native_links = len(re.findall(r'LIMEN_GPL:linked-bodies=2:', stderr))
    verified = bool((paths.get('msc') or gpl) and not paths.get('failed') and
                    not paths.get('msl') and not native_bodies and not native_links)
    return {'verified':verified, 'paths':paths, 'msc_gpl_links':gpl,
            'msl_gpl_body_requests':native_bodies, 'msl_gpl_links':native_links}


def verify_loaded_libraries(stderr, driver, converter, mode, *, parent_pid=None):
    """Require actual dyld paths, rejecting extra copies of pinned libraries.

    A requested ICD path or driver name is not evidence of the loaded image:
    DYLD_LIBRARY_PATH can substitute a different library with the same name.
    """
    driver, converter = Path(driver).resolve(), Path(converter).resolve()
    # Compiler children inherit stderr. Two dyld writes can meet without a
    # newline; a second dyld prefix starts its own record, not a library path.
    # Keep both records so an extra wrong dependency still fails validation.
    if parent_pid is not None:
        # Worker writes can interleave inside a UUID or path, beyond repair by
        # newline splitting. Authenticate complete records from the known parent.
        pattern = re.compile(r'^dyld\[(\d+)\]: <[0-9A-Fa-f-]{36}> (/[^<>\r\n]+)$')
        paths = sorted({Path(m.group(2)).resolve() for line in stderr.splitlines()
                        if (m := pattern.fullmatch(line)) and int(m.group(1)) == parent_pid})
    else:
        stderr = re.sub(r'(?<!\n)(?=dyld\[\d+\]:)', '\n', stderr)
        paths = sorted({Path(p).resolve() for p in re.findall(
            r'^dyld\[\d+\]:\s+(?:<[^>]+>\s+)?(/[^\n]+)$', stderr, re.M)})
    expected = {
        'driver': driver / 'lib/libvulkan_kosmickrisp.dylib',
        'spirv_tools': driver / 'lib/libSPIRV-Tools.dylib',
        'loader': driver / 'loader/lib/libvulkan.dylib',
        'converter': converter,
    }
    patterns = {
        'driver': re.compile(r'^libvulkan_kosmickrisp\.dylib$'),
        'spirv_tools': re.compile(r'^libSPIRV-Tools(?:\.[0-9]+)*\.dylib$'),
        'loader': re.compile(r'^libvulkan(?:\.[0-9]+)*\.dylib$'),
        'converter': re.compile(r'^libmetalirconverter\.dylib$'),
    }
    errors, loaded = [], {}
    for name, pattern in patterns.items():
        found = [p for p in paths if pattern.match(p.name)]
        loaded[name] = [str(p) for p in found]
        required = name != 'converter' or mode == 'msc'
        target = expected[name].resolve()
        def accepted(actual):
            if actual == target:
                return True
            # The pinned loader installs both its unversioned filename and its
            # versioned install name. Accept that alias only in the same staged
            # directory and only when the bytes match the pinned target.
            return (name == 'loader' and actual.parent == target.parent and
                    actual.is_file() and target.is_file() and
                    hashlib.sha256(actual.read_bytes()).digest() ==
                    hashlib.sha256(target.read_bytes()).digest())
        if required and not any(accepted(p) for p in found):
            errors.append(f'{name}: expected dyld image missing: {target}')
        for actual in found:
            if not accepted(actual):
                errors.append(f'{name}: unexpected dyld image: {actual}')
    return {'verified': not errors, 'loaded': loaded, 'errors': errors}
