# nix-cache-pin

<!-- simit:badges:start -->

[![CI](https://img.shields.io/badge/CI-managed-2088ff)](.github/workflows/ci.yaml) [![Nix](https://img.shields.io/badge/Nix-managed-5277c3)](flake.nix) [![crates.io](https://img.shields.io/badge/crates.io-publishable-f46623)](https://crates.io/crates/cache-pin)

<!-- simit:badges:end -->

A [flake-parts](https://flake.parts) module that pins nixpkgs flake inputs to
the newest fully cached candidate it finds where **all** required packages have
binary cache hits.

## Problem

Nixpkgs-unstable moves fast. Updating your flake lock can leave packages
(especially in overlay-heavy sets like `pkgsRocm` or `pkgsCuda`) without cache
hits, forcing expensive local builds.

## Solution

Declare the packages you need cached, and `nix-cache-pin`:

1. Searches channel releases (`nixos-unstable`, `nixos-YY.MM`,
   `nixpkgs-unstable`, ...) and falls back to GitHub commits when the channel
   has no usable evidence; other branches scan GitHub commits directly.
2. Gates channel releases on Hydra: a release qualifies only when at least one
   required build in the channel's own jobset succeeded and none failed or are
   unfinished; for at most one release with partial Hydra evidence, targets
   Hydra has no evidence for are checked by evaluation.
3. Verifies cache hits via narinfo and updates the `flake.nix` pin to the
   newest fully-cached revision.
4. Watches optional `wishPackages` for promotion, merges requirements targeting
   the same flake input into one search, and gates revisions on exact required
   outputs from the consuming flake.

## Quick start

Add `nix-cache-pin` as a flake input and import the module:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    nix-cache-pin.url = "github:caniko/nix-cache-pin";

    # Inputs that will be pinned to cached revisions
    nixpkgs-rocm.url = "github:NixOS/nixpkgs/<some-rev>";
    nixpkgs-cuda.url = "github:NixOS/nixpkgs/<some-rev>";
  };

  outputs = inputs:
    inputs.flake-parts.lib.mkFlake {inherit inputs;} {
      imports = [inputs.nix-cache-pin.flakeModules.default];

      systems = ["x86_64-linux"];

      cache-pin = {
        nixpkgs = inputs.nixpkgs.legacyPackages.x86_64-linux;

        pins.rocm = {
          packages = ["torchWithRocm" "torchvision"];
          wishPackages = ["obs-studio-plugins.obs-backgroundremoval"];
          inputName = "nixpkgs-rocm";
          attrPrefix = "pkgsRocm";
          pythonPackages = "python313Packages";
        };

        pins.cuda = {
          packages = ["cudatoolkit" "cudnn"];
          inputName = "nixpkgs-cuda";
          attrPrefix = "cudaPackages";
          pythonPackages = null;
        };
      };
    };
}
```

Find cached revisions, verify pins, or preview an update:

```sh
nix run .#cache-pin         # update all pins
nix run .#cache-pin-rocm    # update a specific pin
nix run .#cache-pin-cuda    # update a specific pin
nix run .#cache-pin-update  # search and apply all pins as one transaction
nix run .#cache-pin -- --check-current         # verify the locked revisions
nix run .#cache-pin -- --check-current --json  # machine-readable verification
nix run .#cache-pin -- --plan                  # read-only JSON update plan
```

Plan schema v1 includes revision policy, package and wish evidence, provenance,
typed diagnostics, and aggregated fail-before-write failures. Blocked plans exit
nonzero without changing repository files.

The pin library writes human diagnostics to stderr and styles them for stderr's
terminal and `NO_COLOR` policy, independently of redirected JSON on stdout.

## Standalone CLI tools

```sh
# Check if store paths are in the binary cache
narinfo-check /nix/store/abc...-hello --cache https://cache.nixos.org
narinfo-check --config pin.json --rev <rev> --json

# Query Hydra for build status
hydra-query --config pin.json
hydra-query --hydra-url https://hydra.nixos.org --job nixpkgs/trunk/blender.x86_64-linux --json

# Evaluate nix store paths
nix-eval-store-path --flake-ref github:NixOS/nixpkgs --rev <rev> --attr blender
nix-eval-store-path --config pin.json --rev <rev> --json
```

## Presets

Available presets: `rocm`, `cuda`, `cachyos-kernel`.

```nix
cache-pin.pins.rocm = inputs.nix-cache-pin.presets.rocm // {
  inputName = "nixpkgs-rocm";
  packages = ["torchWithRocm" "torchvision" "torchaudio"];
};

cache-pin.pins.cachyos = inputs.nix-cache-pin.presets.cachyos-kernel // {
  inputName = "nix-cachyos-kernel";
  packages = ["linux-cachyos-latest-lto-zen4"];
  caches = ["https://<a kernel cache you trust>"];
};
```

The `cachyos-kernel` preset ships no binary cache; evaluation fails until you
set `caches`. The upstream Lantian cache (`attic.xuyh0120.win/lantian`) shut
down after a server compromise
([xddxdd/nix-cachyos-kernel#110](https://github.com/xddxdd/nix-cachyos-kernel/issues/110)),
`cache.garnix.io` no longer resolves, and `cache.nixos.org` does not carry
these kernels. Choose a cache you trust; any cache URL on `attic.xuyh0120.win`
is rejected. The preset still queries `hydra.lantian.pub` for build status,
never for store paths.

## Embedding in your own CLI

The pure-data `cachePinMeta` output lists configured pins without triggering
validation, even if it would fail:

```sh
nix eval --json .#cachePinMeta
# {"schemaVersion": 4, "pins": {"rocm": {"inputName": "nixpkgs-rocm", ...}, ...}}
```

Use it for dynamic per-pin subcommands, completions, help, and repo-doctor or
CI freshness checks. A `schemaVersion` bump signals a breaking change.

## Pin options

| Option                    | Type                                              | Default                       | Description                                                                     |
| ------------------------- | ------------------------------------------------- | ----------------------------- | ------------------------------------------------------------------------------- |
| `packages`                | `[str]`                                           | _required_                    | Package attr paths relative to `attrPrefix`                                     |
| `wishPackages`            | `[str]`                                           | `[]`                          | Watch for promotion to `packages` once built                                    |
| `consumerFlakeRef`        | `str?`                                            | `null`                        | Flake for evaluating consumer targets                                           |
| `consumerTargets`         | `{ name = target; }`                              | `{}`                          | Package names → derivation paths in `consumerFlakeRef`                          |
| `requiredConsumerTargets` | `{ label = target; }`                             | `{}`                          | Exact consumer derivations beyond `packages`, excluded from Hydra discovery     |
| `inputName`               | `str`                                             | _required_                    | Input to update in `flake.nix`                                                  |
| `attrPrefix`              | `str`                                             | _required_                    | Top-level nixpkgs attr set (e.g. `pkgsRocm`)                                    |
| `pythonPackages`          | `str?`                                            | `"pythonPackages"`            | Python package set; `null` for non-Python packages                              |
| `caches`                  | `[str]`                                           | `["https://cache.nixos.org"]` | Binary cache URLs to check                                                      |
| `hydraJobset`             | `str`                                             | `"nixpkgs/trunk"`             | Hydra jobset for non-channel branches; channel branches derive their own        |
| `hydraUrl`                | `str`                                             | `"https://hydra.nixos.org"`   | Hydra instance URL                                                              |
| `hydraJobPattern`         | `str`                                             | `"{jobset}/{pkg}.{arch}"`     | Hydra job URL template                                                          |
| `hydraRevInput`           | `str`                                             | `"nixpkgs"`                   | Hydra revision source: named input or `flake` URI                               |
| `flakeRef`                | `str`                                             | `"github:NixOS/nixpkgs"`      | Flake reference without revision                                                |
| `flakeOutput`             | `str`                                             | `"legacyPackages"`            | Flake output attribute to evaluate                                              |
| `arch`                    | `str?`                                            | current system                | System architecture                                                             |
| `depth`                   | `int`                                             | `15`                          | Channel releases, commits, or evals to scan                                     |
| `branch`                  | `str`                                             | `"nixpkgs-unstable"`          | Channel branch whose releases are searched; other names use the commit fallback |
| `branchFallbacks`         | `[str]`                                           | `[]`                          | Ordered alternatives if the primary branch lacks a complete hit                 |
| `skipValidation`          | `bool`                                            | `false`                       | Skip nixpkgs attr path validation                                               |
| `failFast`                | `bool`                                            | `false`                       | Exit on first cache miss                                                        |
| `lockOnly`                | `bool`                                            | `false`                       | Update only `flake.lock` transactionally; keep source URL                       |
| `verifyClosure`           | `bool`                                            | `false`                       | Require all referenced store paths in configured caches                         |
| `versionConstraints`      | `{ attr = { target?, taints?, versionAttr?; }; }` | `{}`                          | Per-package version gates                                                       |

Fail-before-write transactions cover `flake.nix`, `flake.lock`, and
`cache-pin.lock.json`. `flake.lock` is authoritative; `cache-pin.lock.json` is
derived and records each input's selected revision and individual merged
requirements. Safely delete and regenerate the manifest with `cache-pin-update`.

One search per `inputName` merges package, wish-package, consumer-target,
required-target, and version requirements when evaluator settings agree.
Conflicting settings or conflicting definitions of the same target label fail
with an actionable error. Different inputs never merge, even from the same
nixpkgs source (e.g. ROCm and CUDA).

## Wish packages

Use `wishPackages` for future requirements not yet built by Hydra or present
in your caches:

```nix
cache-pin.pins.rocm = {
  packages = ["blender" "obs-studio"];
  wishPackages = ["obs-studio-plugins.obs-backgroundremoval"];
  inputName = "nixpkgs-rocm";
  attrPrefix = "pkgsRocm";
  pythonPackages = null;
};
```

On every update, a promotion gate runs before changing the pin:

1. Query Hydra's cheap `latest-finished` endpoint for every wish in parallel,
   and check whether any wish is already cached at the currently locked
   revision.
2. If none are ready, find the normal target revision.
3. Check every wish at that revision against all configured caches.
4. Abort and name any built wishes.

Move reported names from `wishPackages` to `packages` and rerun. The lists
must be disjoint and undergo the same attribute-path validation.

## Consumer-aware targets

For packages selected through a consuming flake's host configuration, evaluate
that exact derivation instead of a bare nixpkgs attribute:

```nix
cache-pin.pins.aarch64 = {
  packages = ["rauthy" "kanidm"];
  consumerFlakeRef = ".";
  consumerTargets = {
    rauthy = "nixosConfigurations.thething-crossbow.config.services.rauthy.package";
    kanidm = "nixosConfigurations.thething-crossbow.config.services.kanidm.package";
  };
  requiredConsumerTargets.system =
    "nixosConfigurations.thething-crossbow.config.system.build.toplevel";
  inputName = "nixpkgs";
  attrPrefix = "pkgs";
  arch = "aarch64-linux";
  lockOnly = true;
};
```

`nix eval --override-input` checks each candidate with follows, overlays, and
host-specific selections. `lockOnly` merges the candidate lock graph
transactionally without changing the branch URL in `flake.nix`.

`requiredConsumerTargets` requires `consumerFlakeRef` and gates on exact outputs.
Labels must not overlap `packages`, `wishPackages`, or `consumerTargets` and
aren't treated as Hydra jobs or source package attributes.

## Current pin checks

`cache-pin --check-current` reads grouped revisions from `flake.lock` and
verifies `packages` and `requiredConsumerTargets` without searching or writing.
It evaluates consumer targets directly from the currently locked consuming flake
without `--override-input`, preserving forked or followed lock pins.

Human output lists each label, availability, and store path. `--json` emits
schema v1 with `pin`, `input`, `revision`, `allCached`, and per-result
`package`, `target`, `storePath`, `availability`, `cache`, and `error` fields.
Multiple input groups produce a report array. Missing or unknown availability
returns a nonzero status.

## Version gates

`versionConstraints` filters revisions by package version after cache checks:

```nix
cache-pin.pins.cachyos-zen4 = inputs.nix-cache-pin.presets.cachyos-kernel // {
  inputName = "nix-cachyos-kernel-zen4";
  packages = ["linux-cachyos-latest-lto-zen4"];
  caches = ["https://<a kernel cache you trust>"];
  versionConstraints."linux-cachyos-latest-lto-zen4" = {
    target = "< 7.0.8";
    taints = [">= 7.0.8"];
    versionAttr = "version";
  };
};
```

- `target` requires a matching version; `taints` rejects versions matching any listed constraint.
- `versionAttr` defaults to `version`.
- Supported operators: exact, `=`, `!=`, `<`, `<=`, `>`, `>=`, `~`, `^`,
  and comma-separated ranges.

## Wheel pins

Use upstream wheels when nixpkgs lacks a variant or would rebuild it from
source, as with PyTorch for ROCm or Intel XPU. Wheel pins record exact files and
sha256 hashes in a checked-in JSON sidecar. Derivations (such as `torch-bin`-style
packages with `autoPatchelfHook`) read it with `lib.importJSON`.

```nix
cache-pin.wheel-pins.torch-rocm = {
  indexes = ["https://download.pytorch.org/whl/rocm7.2" "https://pypi.org/simple"];
  packages = { torch = "==2.14.1"; torchvision = "==0.29.1"; torchaudio = "==2.11.0"; };
  localVersion = "rocm7.2";        # declared packages must carry +rocm7.2
  pythonVersion = "3.14";          # cp314 wheels, Requires-Python and markers
  providedExternally = ["filelock" "fsspec" "jinja2" "networkx" "numpy" "pillow" "setuptools" "sympy" "typing-extensions"];
  outputFile = "nix/wheels/rocm.json";
};
```

**Resolution.** For each declared package, choose the newest version matching its PEP 440
specifier and local label, then the best-matching wheel tag. Skip yanked or unhashed files.

**Dependencies.** Evaluate and pin the `Requires-Dist` closure for
Linux/x86_64/CPython, excluding `providedExternally`. Use PEP 658 metadata when
available (verifying SHA-256 when the index advertises a hash); otherwise
(e.g. on download.pytorch.org) read `*.dist-info/METADATA` from the remote wheel
via HTTP range requests, including ZIP64. Metadata only identifies
dependencies; Nix `fetchurl` still verifies each wheel's sha256.

**Conflicts.** Fail with the incoming requirement origin and the
already-pinned version; no backtracking.

**Upgrade flow:**

```bash
nix run .#cache-pin-wheel-pins-torch-rocm -- --check-current   # pinned / allowed / newest (blocked by constraint?)
nix run .#cache-pin-wheel-pins-torch-rocm -- --dry-run         # what an update would change
nix run .#cache-pin-wheel-pins                                 # update every wheel pin
nix flake check                                                # cache-pin-wheel-pins-<name>-coverage
```

**Coverage check.** `cache-pin-wheel-pins-<name>-coverage` runs offline and fails
for missing or noncompliant sidecars (e.g. changed constraints, added packages,
unpinned requirements, incompatible tags, or non-https URLs; plain http is
for loopback mirrors only). `--plan` prints a read-only JSON plan; `flake.wheelPinsMeta`
lists declarations.

## Concurrent mutation safety

Writers use rust-nix's nonblocking `flock` guard via the `nix` crate. Contention
fails; releasing the guard never deletes the persistent
`nix-cache-pin.mutation.lock` anchor in the Git common directory (or the
supplied directory for non-Git inputs).

Pin transactions hold one guard through staging and promotion, and nested
lock/manifest writers reuse it. Standalone declaration, lock, manifest, and
source-sidecar writers coordinate through the same lock anchor. Writers check
baseline bytes immediately before replacement and preserve the live file on
conflict. Editors can ignore the advisory lock: it is not filesystem
compare-and-swap.

The `nix` crate supplies only Unix locking. Nix CLI subprocesses still handle
flake and cache operations.

## Requirements

Generated apps provide `nix`, `git`, and `gh` (GitHub CLI) at runtime.

## CI

- GitHub Actions (`.github/workflows/ci.yaml`): formatting, `nix flake check`,
  Cargo tests, Clippy, and `harbor-ci full`.
- Woodpecker CI on Codeberg (`.woodpecker.yaml`) checks formatting and runs
  `nix flake check` for module evaluation and tests on every push and pull request.

## License

MIT OR Apache-2.0
