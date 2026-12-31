# Sophia services

`sophia-system` supplies CPU use, online logical processor count, memory and
swap to Sophia. `sophia-battery` reports charge, flow, external power and
the host's time estimate. `sophia-volume` reports sound devices, level and
mute, and changes them when Session asks. Session launches each separately
and grants it only its own service. All use the public Rust SDK and run
headless.

The system provider waits for active demand. Its first sample omits CPU use because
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

## Battery

Use `sophia-battery` for a revision 2 battery provider. The program takes
no arguments. It samples only while demand is active. It checks once per
second, reports changes at the next permitted opportunity and refreshes
an unchanged reading after eight seconds. Losing demand discards the
previous reading. Session withdraws the facts on lock and when the last
reader leaves.

On Linux the provider reads only the files Session selected under
`/sys/class/power_supply`. It combines host batteries by energy, converting
charge to energy with the reported voltage where necessary. A single pack
can also supply a charge ratio or percentage. When packs cannot be
weighted, their combined charge is absent. A device battery never counts.
A time estimate comes only from a host time file for the current direction.

On macOS the provider uses IOKit power-source dictionaries. It checks
access to `com.apple.PowerManagement.control` before interpreting an empty
list. That one lookup also reaches other power management operations and
belongs only to the battery launch. The provider uses the time-to-empty
or time-to-full key of the same internal battery and converts minutes to
seconds. It leaves missing, negative and zero estimates absent.

A confirmed empty list means `Unsupported`. A read failure means `Waiting`,
which allows recovery within the connection.

## Volume

Use `sophia-volume` for a revision 3 volume provider. It takes no arguments,
opens no audio stream and reads only while demand is active. It refreshes an
unchanged reading after eight seconds. It performs each change once and
answers `Done`, `Refused` or `Failed`. A new level keeps the balance between
channels and never goes above the normal maximum.

- Linux speaks the PulseAudio protocol, which PipeWire also serves, to the one
  socket named by `PULSE_SERVER`. Monitor sources are not listed as
  microphones. If the server goes away, the provider sends `Waiting` and tries
  again once per second.
- macOS uses Core Audio device properties and needs a lookup of
  `com.apple.audio.audiohald`. A device without a settable volume or mute is
  reported that way.
- FreeBSD uses `/dev/mixerN` and `hw.snd.default_unit`. One default serves both
  directions, so the facts are marked linked. The system announces no changes,
  so the provider compares four times per second while someone is reading.
  FreeBSD stores levels in hundredths. Sophia cannot launch this provider
  confined yet.

Two tests need devices and are ignored by default. The first writes back only
the values that it just read. The second really changes the sound, so it
refuses to run unless `SIMULATED_SOUND` is set. On Linux, this script starts a
private PipeWire with simulated devices and sets it:

```sh
cargo test --bin sophia-volume the_host_accepts_its_own_values -- --ignored
checks/with-simulated-sound cargo test --bin sophia-volume -- --ignored
```

On FreeBSD, build with `--bin sophia-volume` or `--bin sophia-network`, because the
other providers do not support it. Set `SIMULATED_SOUND` only in a guest with two emulated sound cards.

## Network

`sophia-network` reports whether the computer is connected, by wire or Wi-Fi, and
how fast data moves. It needs revision 4 of the services contract. **Only Linux can
start it from a Sophia profile so far**, with Sophia `e11ff81ea` or later. macOS
follows once Sophia has its own sandbox there. FreeBSD's launcher is separate work.

- It reads the interface that carries the preferred default route. Behind a VPN it
  reads the wired or Wi-Fi interface that the VPN uses, if one has a default route.
- It has no speed on the first reading, after a change of connection or after a
  counter goes down. macOS starts its counters again at 4 GB, so one second is then
  left out.
- On Linux it uses only the socket named in `SOPHIA_SERVICE_HOST_FD`, and will not
  start without it. **Wi-Fi 7
  cards show as connected, without a kind**, because the kernel does not answer the
  older wireless query for them.
- A connection over a bridge, a bond or a modem shows as connected, without a kind.
  So does one over a few USB Ethernet adapters on Linux, whose drivers also serve
  modems and phones, and one over a FreeBSD card that you added to a group.
- If macOS has both a wired and a Wi-Fi route behind a VPN, it does not say which one
  the VPN uses. The figures are then those of the VPN itself.
- It sends nothing, and never publishes or logs an address, a route or the name of
  an interface or network.

Two checks do not need Sophia. The first prints what it finds on this computer, on
macOS and FreeBSD. The second needs Linux, and uses a private network, so your own
connection is not touched.

```sh
cargo test --bin sophia-network show_this_host -- --ignored --nocapture
unshare -rn cargo test --offline --bin sophia-network private_network -- --ignored
```

## Build

Use Rust 1.96 or later. The SDK dependency is pinned to
`0993ca2ed2b45d734fe958a9c2bbc5a703887fa9`.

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

Use a disposable Sophia worktree with the Linux battery grants
(`009e4b5f8`) or Darwin provider selection (`b154f3582`), as appropriate.
Both now also need the `volume` service from task t110.
It also needs the `network` grant, which is in Sophia `e11ff81ea` and later. On macOS
that grant waits for a sandbox that can allow single sysctls, so the network checks
fail there.
The check requires `cargo-slot` and the platform's Sophia build dependencies.
On macOS the linker may also need the Homebrew libxkbcommon library path.

```sh
checks/sandbox /path/to/disposable/sophia
```

The script builds the providers, temporarily installs one test
file in the disposable Sophia checkout and removes it on exit. The test uses
Sophia's launch coordinator, Factotum, service export and process supervisor.
It launches each binary in Sophia's Linux namespaces or under Procage on macOS.
It supplies the reader count and lock transitions, checks live measurements
before and after lock and withdraws the final reader. This is a headless
test. No bar or physical login is involved. Set `BATTERY_EXPECT=available`
on a laptop or `BATTERY_EXPECT=unsupported` on a host without a battery to
require that outcome. Run once with the charger connected and once without.
The Linux check uses Session's own power file selection code.

On Linux the script then runs Sophia's test of `sophia-volume` against simulated
sound. A sandboxed reader sets the level, mutes and switches devices, and waits
for each change to show. On macOS the check
uses the Mac's own speakers from the sandbox. It sets only the level and default
device that they already have.

## Full ARM64 PureDarwin guest

On the Mac use the same guest kernel, full bundle and fork checkouts as
Sophia's headless provider test. The arguments after Sophia are the
PureDarwin checkout, Procage checkout, development kernel and verified
full ARM64 bundle.

```sh
checks/puredarwin ../sophia ../PureDarwin ../procage "$KC" "$BUNDLE"
```

This checks only `sophia-system`. The development guest launcher has a
fixed profile and refuses the additional battery grant.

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

## Battery checks on December 30, 2026

These were supervised headless runs with the Rust SDK above. The x13
used Bubblewrap with the Session grant from `009e4b5f8`. The M1 Air used
Procage 0.17.1 with the battery-only Mach rule. Each run included a fresh
reading after unlock and withdrawal at the last reader.

| Host | Charger | Charge | Flow | Host estimate |
| --- | --- | ---: | --- | --- |
| x13 | Connected | 99.1% | Holding | Absent |
| x13 | Disconnected | 99.0% | Discharging | Absent |
| M1 Air | Connected | 62% | Charging | 5,400 seconds to full |
| M1 Air | Disconnected | 65% | Discharging | Absent |

Crunch and the Mac mini both reported `Unsupported`. A separate macOS
test denied the Mach lookup and observed a read failure. The existing
system provider passed again in the full ARM64 development guest.

## Network checks on December 30, 2026

The rows that name Sophia's launcher or session ran unpublished Sophia changes.

| Host | Setting | Result |
| --- | --- | --- |
| Mac mini, macOS 27.3.1, on Wi-Fi | `sandbox-exec` with only the three permitted groups of names | A 20 MB download agreed with the host's own counters |
| Mac mini, macOS 27.3.1, on Wi-Fi | Sophia's launcher and Procage 0.17.1 with one filter added | Live speeds before and after a lock, with no false peak. The other providers could not read the interfaces or routes |
| FreeBSD 15.2 guest, wired | Ordinary user | A 10 MB download agreed to the byte. Losing the route showed no connection, and its return no false peak. IPv6 alone read correctly. A tunnel, a tap device, WireGuard and a bonded link showed as connected, without a kind |
| Void Linux, wired | A sandbox with no network of its own and only the inherited socket | A 10 MB download agreed with the host's own counters |
| Void Linux, wired | Sophia's launcher and Bubblewrap, with the one socket from Session | Live speeds before and after a lock, with no false peak |
| QEMU guest, Linux | A full Sophia session with Lom's bar | The bar showed no connection, then a connection without speeds, then live speeds, then no connection again as a route came and went |
| Void Linux, private network | Made-up interfaces | Losing and regaining the connection, IPv6 alone, a tunnel, and a route with two gateways read correctly |

Not tested: Wi-Fi as the main connection on Linux or FreeBSD, a real VPN, a mobile
modem, and losing the connection on macOS.

## Licence

[BSD-3-Clause](LICENSE).
