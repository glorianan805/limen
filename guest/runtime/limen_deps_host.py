"""Select the package installer ABI without changing the native Linux Wine.

XNA 4's pinned redistributable is an x86 MSI with x86 managed assemblies.
Native ARM64 msiexec cannot load Microsoft's x86 fusion into its own process
and silently leaves those assemblies out of the GAC. Run this known package
through the bundled PE32 msiexec; Wine's integrated FEX bridge executes it.
"""
from pathlib import Path


def installer_arguments(arguments):
    result = list(arguments)
    if not result or Path(result[0].replace('\\', '/')).name.lower() != 'msiexec':
        return result
    for index, argument in enumerate(result[:-1]):
        if argument.lower() == '/i' and Path(result[index + 1].replace('\\', '/')).name.lower() == 'xnafx40_redist.msi':
            result[0] = r'C:\windows\syswow64\msiexec.exe'
            break
    return result
