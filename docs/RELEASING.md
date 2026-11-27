# Releasing

This procedure applies to the public source export. It prepares GitHub release
drafts; publication is a separate maintainer action.

## Release policy

Commit and pull-request checks run formatting, Clippy, CPU tests, guest policy
tests, native view checks, dependency advisories and a scanned source export.
They do not build a Linux distribution, sign code or create releases.

The Release workflow accepts existing tags:

| Tag | Channel | GitHub release |
| --- | --- | --- |
| `v0.2.0-alpha.1` | Alpha | Draft prerelease |
| `v0.2.0-beta.1` | Beta | Draft prerelease |
| `v0.2.0` | Stable | Draft normal release |

Versions use [SemVer precedence](https://semver.org/): alpha.10 follows alpha.2,
beta follows alpha, and the stable version follows its prereleases. Leading
zeroes, other prerelease names and build metadata are rejected. A manual run
requires an existing Alpha tag at the selected commit. Create a new tag for a
failed candidate; do not move tags or replace published assets.

Configure a ruleset denying tag updates and deletions for `v*`. Require reviewed
changes to workflow files. Do not grant release write access to pull-request
jobs. All external actions are pinned to reviewed commit SHAs.

## GitHub settings and credentials

Create an environment named `release` with at least one required reviewer,
prevent self-review where another reviewer is available, and disable
administrator bypass. Allow `v*` tags. If using manual Alpha runs from a branch,
allow only a protected release branch too; the manual tag must resolve to its
checked-out commit. Environment protections are settings, not YAML.

Store these **secrets only in that environment**:

- `LIMEN_RUNTIME_MANIFEST_SIGNING_KEY`
- `LIMEN_UPDATE_SIGNING_KEY`
- `LIMEN_DEVELOPER_ID_P12`
- `LIMEN_DEVELOPER_ID_PASSWORD`
- `LIMEN_NOTARY_KEY_P8`
- `LIMEN_NOTARY_KEY_ID`
- `LIMEN_NOTARY_ISSUER_ID`
- `LIMEN_MSC_SDK_URL`

Use independent Ed25519 runtime and update keys. The runtime seed uses the
existing manifest tool's base64 32-byte format. P12 and P8 files are base64
encoded before being entered as secrets. The P8 key belongs to App Store
Connect; use its Key ID and Issuer ID. Do not supply Apple ID passwords.

Create these repository **variables**:

- `LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY`
- `LIMEN_RUNTIME_MANIFEST_KEY_ID`
- `LIMEN_UPDATE_PUBLIC_KEY`
- `LIMEN_UPDATE_KEY_ID`
- `LIMEN_CODESIGN_IDENTITY`
- `LIMEN_MSC_SDK_SHA256`
- `LIMEN_RELEASE_INPUTS_URL`
- `LIMEN_RELEASE_INPUTS_SHA256`

Public keys are base64, not filesystem paths. Set the signing identity to the
imported Developer ID Application certificate's 40-digit SHA-1 fingerprint,
so personal certificate labels do not appear in environment logs. The runtime and update
public keys must match the respective signing seeds.

The converter URL must provide a private, access-controlled HTTPS download
(for example, a short-lived signed object URL). Its SHA-256 pins the complete
normalized SDK tar.gz. Archive members are rooted directly at the SDK directory,
including `LICENSE-EA1844.txt`, `bin/`, `lib/`, `include/` and `docs/`.
The SDK verifier then checks every pinned file, both library slices and Apple's
signature. Never cache or upload the SDK. The accepted converter library is
unchanged, unthinned and retains Apple's signature. EA1844 §§2A–2E cover
service-provider use on Apple hardware, shader-conversion distribution and
the prohibition on modifying the library; review the SDK's bundled licence
before provisioning GitHub as a service provider.

The temporary signing keychain is added to the runner's search list and removed
in an always-run cleanup step, which restores the original list. API credentials
are deleted with it. GitHub discards the ephemeral runner after the job.

## Prepared source and notice input

Before the first build, prepare a reviewed, hash-pinned HTTPS tar.gz containing:

```text
initramfs-limen
initrd-notices/inventory.json
initrd-notices/...
sources/<corresponding-source archive or numbered part>
source-delivery.json
```

Use the existing pinned initrd, or regenerate it with
`scripts/build-runtime-initrd` and qualify that replacement. The notice inventory
must have schema 1, kind `alpine-initrd`, complete notices and exactly one
`initrd/initramfs-limen` artifact with the selected bytes' SHA-256 and size.
The Alpine notice collector must have its matching APK, packaging and source
inputs; a checksum alone is insufficient.

`source-delivery.json` has schema 1,
`corresponding_source_delivery_complete: true`, and a `files` object mapping
every other archive member's relative name to its `sha256` and byte `size`.
Only set the completion field after reviewing exact upstream revisions,
submodules, local patches, generated source inputs, required build scripts and
licences against the selected binaries. This record is the maintainer's review;
the workflow verifies its hashes, not legal conclusions.

The sources directory must contain actual corresponding-source archives,
including relevant upstream and distribution sources. The Limen source archive
generated from the release tag supplements them. Package sources by component
so each complete archive is smaller than 2 GiB; the scanner must inspect complete
source archives. Keep source filenames distinct from
`Limen.dmg`, `runtime-inputs.json` and other generated assets.

The existing Alpine collector reports an unresolved matching-kernel-packaging
gap. Resolve that gap before marking an input complete. Release planning
rejects incomplete input before expensive builds.

## Build stages and runtime reuse

Linux jobs run natively on `ubuntu-24.04-arm`. Kernel, Mesa/Venus/Zink, FEX,
coherent Proton/Wine/DXVK/VKD3D-Proton, Neptune PE components, fixture/tool
components, prewarm tools, filesystem tools and initrd inputs are independent
jobs. The coherent Proton recipe remains one component; its cold-build time
and peak disk usage require first-run measurement.

A native x64 `ubuntu-24.04` job exports the existing Debian x86 compatibility
root. ARM64 assembly consumes that archive and package inventory as data; it
never runs an amd64 container. PE cross-compilation runs in ARM64 containers.
The final guest recipe and signatures are shared with local builds.

Assembly builds the pinned zstd 1.5.7 encoder with `scripts/build-zstd-host`
and prepends `build/runtime/zstd-host/bin` to PATH. Canonical seed archives
use GNU tar, level 9, a 128 MiB window and one worker. Do not substitute the
runner's system encoder: exact bytes matter when the app reconstructs an
update. The app bundles the reviewed ARM64 macOS encoder at the same version.

The optional symbols archive is a separate asset, never part of a player's
download. Keep its index alongside the matching signed manifest. Full runtime
assets and optional large deltas are split into verified 64 MiB parts below
GitHub's 2 GiB asset limit. An immutable HTTPS mirror may provide the same
part bytes and hashes; changing hosts must not change trust or verification.
The signed runtime receipt also binds the symbols archive; unchanged-runtime
reuse downloads and verifies that archive with its notices. An older receipt
without the symbols identity cannot qualify for reuse.

To prepare an optional delta, set `LIMEN_RUNTIME_DELTA_BASE_PACKAGE` to the
exact reviewed previous full package when running `scripts/build-runtime-package`.
Pass the resulting delta and the previous package to the staging tool's
`--delta` and `--delta-base` options. The publisher requires that same base
to recreate and verify the delta, and the app requirement must include it
through `LIMEN_RUNTIME_DELTA_PACKAGE`. Keep the full download available:
missing references, insufficient reconstruction space or corrupt deltas use
the full package. The hosted workflow does not yet select a previous package
automatically; do not claim a tag has delta assets unless its staged receipt
actually contains them.

For a staged chunk/delta requirement, use `LIMEN_RUNTIME_REQUIREMENT` and
`LIMEN_RUNTIME_VERIFY_PACKAGE` together. The latter is the matching local
full package, checked against the requirement before recording provenance;
it does not override URLs or hashes in the reviewed record.

Component caches contain completed outputs and hash receipts. Keys include
their source pins, patches, recipes and common toolchain inputs. Assembly
checks all receipts and output hashes. No restore-prefix matches are used.
Tag-scoped GitHub caches cannot generally be shared with a different tag:
the signed complete-runtime reuse path is the primary cross-release saving.

Before rebuilding, planning examines the newest published signed runtime
receipt. If its conservative Linux input digest, trust and prepared-input hash
match, it downloads the existing parts, verifies the production signature,
part/package hashes and GitHub attestation, and reuses those bytes. UI-only
changes do not rebuild Linux. Changes to shared core, packaging or conservative
input dependencies can request a rebuild. An app using reused data keeps the
original immutable runtime download URLs.

The macOS release job uses the Apple-silicon `xcode-27` preview image because
the accepted CGL recipe requires SDK 27.0. It checks the SDK, installs the
hash-pinned LLVM 23.1.1 and 15.0.7 Homebrew formulae, builds the host libraries
and app, signs, submits using `notarytool --key`, and staples both app and DMG.
No converter bytes are modified.

Each hosted build job stops after 350 minutes. Disk cleanup applies only to
ephemeral hosted runners. Do not use these runner cleanup commands locally.
Cold Proton and complete macOS builds are not yet measured against the hosted
time/storage allowance. A timeout or insufficient disk is a failed candidate,
not permission to silently substitute components.

The current local Proton build uses roughly 4 GB of sources, 17 GB of build
products and a 6.8 GiB SDK image. The hosted Proton stage therefore requires
32 GiB free after cleanup and fails early below that. GitHub's advertised
14 GB alone is insufficient: qualification must demonstrate actual available
space or reduce the coherent build's peak working set before this target is
considered complete.

## First release

1. Repository creation, the initial commit and publication are maintainer
   operations.
2. Configure the environment, tag ruleset, variables and secrets above. For a
   private staging repository, confirm Enterprise Cloud support for required
   reviewers and artifact attestations before enabling releases.
3. Resolve and stage the source/notice bundle, then enter its pinned URL and
   hash. Provision the exact private converter SDK and public-key variables.
4. Run the source checks on public main. Review successful CPU/native checks
   and the public export scan.
5. From the reviewed public checkout, create an annotated Alpha tag and push
   that tag explicitly:
   `git tag -a v0.2.0-alpha.1 -m 'Limen 0.2.0 alpha 1'`, then
   `git push origin refs/tags/v0.2.0-alpha.1`.
   These are maintainer commands; automation does not move tags.
6. Approve the protected jobs after checking the commit and workflow diff.
   Record runner image, CPU/RAM, free disk before/after each component and
   elapsed time. The first hosted run is qualification, not a published release.
7. Download the draft assets. Verify `SHA256SUMS`, production runtime/feed
   signatures, Developer ID signature, stapled tickets and attestations:
   `gh attestation verify Limen.dmg --repo OWNER/REPO`.
   Reassemble runtime parts in their signed requirement order before verifying
   the complete package's attestation.
8. Complete local acceptance below and review sources, notices and SBOM.
   Edit the public release notes, then publish the existing draft manually.
   Keep Alpha/Beta marked prerelease; Stable remains a normal release.

Draft assets include DMG, runtime parts, signed runtime input/requirement
records, signed channel feed, SHA-256 checksums, SPDX dependency inventory,
host/guest/kernel/initrd notices and source archives. The SPDX inventory uses
NOASSERTION where a reviewed SPDX licence expression is unavailable; original
licence texts remain in the notice archives. A draft is not source-delivery
or gameplay approval.

The release privacy gate verifies the signed runtime receipt and each part's
size/hash, then scans the complete runtime package and every other asset.
Compressed runtime fragments are not mistaken for standalone archives.

## Local acceptance

Hosted Apple-silicon runners cannot boot Limen's VM. Before publication, use an
isolated local test installation and disposable disk, and record:

- Fresh setup from the draft runtime URLs and an interrupted/resumed download.
- Runtime signature rejection and changed-package rejection; an unchanged
  runtime upgrade retains installed games and settings.
- Correct desktop, Steam and live route matrix frames, input, resize and normal
  shutdown. Capture actual loader paths with one explicit Vulkan ICD.
- User-played menu-to-gameplay, audio, save/relaunch and graphics changes.
- Stable default, Beta/Alpha opt-in, settings persistence, manual update check,
  bad-signature rejection, a signed newer-version download revealed in
  Finder, and rejection of a DMG whose bytes differ from the signed feed.
- Gatekeeper acceptance and ticket validation on a clean Mac.

Never share personal disks or accounts with a runner. If a dedicated
self-hosted Mac is later added, keep it free of personal data, use only
explicit dispatch/tag events, and never attach it to fork pull requests.

Update downloads remain user initiated. Settings > General > Updates selects
Stable (default), Beta or Alpha; early channels also accept later stable
versions according to SemVer. Check at startup defaults Off. Feeds are immutable
per-release `stable.json`, `beta.json` or `alpha.json` assets with detached
Ed25519 signatures. The checker discovers published releases and verifies the
selected feed. It records the highest verified version per selected channel
in `app-updates/history.json` under Application Support and refuses any later
signed offer below it, so a release list that hides newer releases cannot
steer the app back to an older one. Hiding all newer releases is not detected.
Never withdraw a published release without publishing a higher version: apps
that saw it refuse lower offers. When someone chooses Download, the app
fetches the DMG itself into the private (0700) `app-updates/` folder, checks
the signed size and SHA-256, and only then reveals it in Finder; a mismatch
deletes the file and shows an error. It never opens or installs the image.
Feeds expire after 180 days (`FEED_LIFETIME_DAYS` in `tools/github_release.py`):
publish at least one new tag per channel within that time (the quarterly
security refresh release does this), or apps behind the latest release cannot
update from the app.

## GitHub limits checked 2026-10-24

| Resource | Current documented allowance |
| --- | --- |
| Public Linux ARM64 standard runner | 4 vCPU, 16 GB RAM, 14 GB advertised SSD |
| Private Linux ARM64 standard runner | 2 vCPU, 8 GB RAM, 14 GB advertised SSD |
| Standard Apple-silicon macOS runner | 3 M1 vCPU, 7 GB RAM, 14 GB advertised SSD |
| Hosted job execution | 6 hours maximum |
| Cache | 10 GB per repository by default; unused caches evict after 7 days |
| Workflow artifacts | Shared plan storage; Free 500 MB, Pro 1 GB, Team 2 GB, Enterprise 50 GB; upload action limit 500 artifacts/job |
| Release assets | Each file strictly below 2 GiB; up to 1,000 assets/release |
| Nested virtualization on macOS ARM64 | Unsupported |
| Linux ARM64 private availability | Available since 2026-01-29; private jobs consume included/billed minutes |
| Signing protections in private repos | Required reviewers and attestations require the appropriate Enterprise plan |

Standard hosted execution is free for public repositories. Budget artifact and
cache storage separately; public execution does not remove service quotas.
For private execution, current overage rates are $0.005/Linux ARM64 minute,
$0.006/Linux x64 minute and $0.062/macOS minute. A provisional cold-release
budget of 900 Linux ARM64 minutes, 15 x64 minutes and 180 macOS minutes is
$15.75 before included minutes and storage. An app-only release with 15 ARM64
minutes and 180 macOS minutes is about $11.24. These are planning assumptions,
not measured Limen build times.

Primary references: [runner specifications](https://docs.github.com/en/actions/reference/runners/github-hosted-runners),
[ARM64 private availability](https://github.blog/changelog/2026-01-29-arm64-standard-runners-are-now-available-in-private-repositories/),
[runner images](https://github.com/actions/runner-images),
[ARM Linux image](https://github.com/actions/partner-runner-images/blob/main/images/arm-ubuntu-24-image.md),
[Actions limits](https://docs.github.com/en/actions/reference/limits),
[cache restrictions](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching),
[release limits](https://docs.github.com/en/repositories/releasing-projects-on-github/about-releases),
[pricing](https://docs.github.com/en/billing/reference/actions-runner-pricing),
[environment protection](https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/manage-environments),
[attestations](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/use-artifact-attestations),
[converter product](https://developer.apple.com/metal/shader-converter/).
