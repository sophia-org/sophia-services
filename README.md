# Sophia services

`sophia-system` supplies CPU use, online logical processor count, memory and
swap to Sophia. Session starts it as a confined provider and owns its launch,
access and retry policy. It needs the public Rust SDK. It has no dependency on
Sophia's server crates or desktop devices.

The provider waits for active demand. Its first sample omits CPU use because
there is no earlier reading to compare. Each change of demand discards that
baseline, including lock and unlock. An inactive connection waits on the
service stream. The provider takes no samples until demand returns.

## Measurements

- Linux reads the sandbox's `/proc/stat` and `/proc/meminfo`. Storage wait
  counts as idle. Guest times already contribute to user and nice. Memory in
  use is total less available.
- Darwin reads Mach CPU ticks and VM page counts, plus `hw.logicalcpu` and
  `hw.memsize`. It estimates available memory from free and inactive pages.
  Procage's runtime policy does not grant `vm.swapusage`, so swap is absent.

A missing fact and a measured zero are distinct. If a sample has no facts
while the host is temporarily unavailable, the provider sends `Waiting`.
If only CPU ticks are available, it waits for a second reading first.

## Build

Use Rust 1.96 or later. The SDK dependency is pinned to
`218e952c6708e990a6296e2d6f9176a39641466c`.

```sh
cargo test --locked
cargo build --locked
```

To test an SDK commit that is not on GitHub yet, change the pin and run
`checks/fetch-local-sdk` with the path of a checkout that holds it. The helper
changes Git settings only for that fetch.

Starting the binary from a regular terminal fails by design. Session passes
the launch channel and exactly one service endpoint. On Linux this is a
named Unix socket. On Darwin this is an inherited Unix stream.

## Check the sandbox

Use a disposable Sophia worktree at `1d5b9612d` or a compatible revision.
The check requires `cargo-slot` and the platform's Sophia build dependencies.
On macOS the linker may also need the Homebrew libxkbcommon library path.

```sh
checks/sandbox /path/to/disposable/sophia
```

The script builds the provider separately, temporarily installs one test
file in the disposable Sophia checkout and removes it on exit. The test uses
Sophia's launch coordinator, Factotum, service export and process supervisor.
It launches the actual binary under Bubblewrap on Linux or Procage on macOS.
It supplies the reader count and lock transitions, checks live measurements
before and after lock and withdraws the final reader. This is a headless
test. No bar or physical login is involved.

## Full ARM64 PureDarwin guest

On the Mac use the same guest kernel, full bundle and fork checkouts as
Sophia's headless provider test. The arguments after Sophia are the
PureDarwin checkout, Procage checkout, development kernel and verified
full ARM64 bundle.

```sh
checks/puredarwin ../sophia ../PureDarwin ../procage "$KC" "$BUNDLE"
```

This builds the owner from a temporary archive of Sophia's HEAD. It boots
the development guest with a separate SDK-built provider. The check expects
two rounds of measurements, a clean exit and no VM statistics size warning.
The stock image lacks the launch support used here.

## Results on December 29, 2026

The original checks used Sophia `320ad242e` and Rust SDK `6a700d2cd`.
All three sandbox checks passed again with Sophia `1d5b9612d` and Rust SDK
`218e952c6`, including the first CPU reading after unlock.

| Host | Policy | Online CPUs | Memory total in bytes | Swap |
| --- | --- | ---: | ---: | --- |
| Linux on Crunch | Bubblewrap | 32 | 66,484,109,312 | 0 bytes |
| Mac mini | Procage 0.17.1 | 12 | 25,769,803,776 | Absent |
| PureDarwin ARM64 guest | Procage `95702b79` | 2 | 6,274,695,168 | Absent |

The full guest ran the development kernel from `5fce239` and the sandbox
compiler from `b6c30b34`. Requesting the build SDK's full VM statistics
record caused a warning on that kernel. It expected at most 62 words and
the SDK asked for 104. The provider now asks for the revision zero prefix
defined in `mach/host_info.h`. Both page counts fit in that prefix. The
warning disappeared on rerun, and the Mac check passed again.

## Licence

[BSD-3-Clause](LICENSE).
