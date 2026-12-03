# Gram wireless iPad display

## Scope and operation

The LG Gram uses KDE Plasma Wayland, a KRFB virtual output (`Virtual-iPad`, 1920x1440 at a target 60 Hz, forced KDE scale 1.5), Sunshine (KWin capture, VAAPI encoding, audio disabled) and Moonlight on the iPad. This 4:3 resolution provides 2,764,800 pixels (49.4% of the original 2732x2048 pixel count) and a logical workspace of 1280x960. It favors text clarity over the initial 1664x1248 proposal while retaining a substantially lower pixel count than native resolution. Actual graphics performance at the new resolution remains to be measured. The network supervisor is independent of the display capture path.

| Mode | Network | Internet sharing |
| --- | --- | --- |
| Existing Wi-Fi (`wifi`) | Both devices on existing LAN | Provided by LAN |
| Dedicated Hotspot (`direct`) | Gram P2P group owner | Disabled |
| Hotspot + Internet (`shared`) | Gram P2P group owner plus upstream STA | Conditional IPv4 forwarding through upstream Wi-Fi |

The Gram selects P2P for both hotspot modes. Other configurations retain the hostapd default; either Gram backend can be set back to hostapd declaratively. P2P is experimental and currently specific to `wlp0s20f3` and the existing NixOS iptables firewall backend.

From an active local Plasma session:

```bash
ipad-display start shared
ipad-display start direct
ipad-display start wifi
ipad-display stop
ipad-display info
ipad-display status
ipad-display logs
```

Start selects one mode and stops the prior stream. Use the tray to select the next mode, toggle the display, show the hotspot QR code or copy the Moonlight host address. In hotspot mode, join `DIRECT-GD-Gram-Display` and connect Moonlight to `10.42.0.1`. Pair in Sunshine's local web UI as necessary. Direct mode does not advertise a default gateway or DNS server. Shared mode advertises the Gram gateway and public DNS servers; it can start without upstream connectivity.

The Connection details menu separates upstream STA SSID, IPv4, primary channel/frequency from the P2P SSID, host IPv4, observed channel geometry and authorized station count. STA width/center are not currently displayed. A station count is not a streaming-session count. `route-available` describes route and forwarding eligibility, not a successful Internet probe.

## Channel policy and concurrency

NetworkManager retains control of the managed STA; wpa_supplicant creates a separate P2P-GO interface on the same physical radio. Same-channel concurrency (SCC) can avoid cross-channel scheduling; multi-channel concurrency (MCC) allows different primary channels/bands when the driver supports it. The policy prefers width/band first and an eligible upstream primary within a tier, not SCC at any cost.

The supervisor reads the current PHY's `iw phy ... channels` capabilities; it does not set the regulatory domain. Disabled, No IR, passive-scan, No IBSS and radar-detection entries are excluded. Supported candidates are deliberately restricted:

1. 5 GHz 80 MHz, non-DFS blocks 36–48 and 149–161, requiring VHT80 on all four subchannels.
2. 5 GHz 40 MHz, aligned pairs in those blocks with 20 MHz eligibility and complementary HT40 directions.
3. 5 GHz 20 MHz, those blocks plus channel 165.
4. 2.4 GHz 20 MHz, channels 1–13 (subject to actual capabilities).

Within a tier, prefer the upstream primary when eligible; otherwise favor channel 44/149 or 1/6/11. No DFS, 6 GHz, 160 MHz or channel 14 is attempted. Missing capability for the requested width is not permission. This is a restricted driver-capability policy, not a database of national laws or universal regulatory certification.

The plan allows at most two attempts per tier (prefer a different center for the second), eight in total. A 90-second retry admission budget and 120-second systemd startup timeout bound the process; slow attempts can exhaust the budget before the lowest tier is reached. The driver is queried again before retries. Actual primary, width, center, SSID and credentials are checked before activating DHCP or forwarding. Retry only after explicit rejection or confirmed cancellation, or a verified GO with mismatched geometry, and verified cleanup. Ambiguous ownership or incomplete cleanup aborts rather than guessing.

An upstream disconnect does not intentionally destroy the P2P group. The supervisor polls every two seconds (plus command execution time), checks GO identity/configuration and routing, and pauses or restores sharing as appropriate. Unexpected GO geometry or identity changes stop the service; live channel switching is not implemented.

## Ownership, credentials and network isolation

- Root-only systemd service and state directory (`/var/lib/ipad-hotspot`); a stable random 24-hex-character P2P password is stored locally in a mode-0600 file. A small sd-bus helper sends the passphrase on stdin rather than argv/environment. Runtime QR material is readable by local wheel users; treat it as a credential. Never publish it, paired-client state, or unredacted credential logs.
- A unique D-Bus owner, persistent group object, interface index, group object and expected credentials support ownership checks. Startup refuses pre-existing groups/interfaces; cleanup removes the recorded group only, retaining markers when ownership/cleanup is uncertain. No blanket removal of other applications' groups.
- The independent nftables guard works alongside the existing NixOS firewall. Its active and shared sets authorize the current GO; local access is restricted to DHCP, streaming ports and selected ICMP, with an expected client address (`10.42.0.2`) and host address (`10.42.0.1`). More than one authorized station stops P2P. IPv6 is disabled on the GO.
- Shared mode restricts forwarding and masquerade to the physical upstream STA, denies listed private/reserved destination ranges, and checks forwarded routes to two public IPv4 addresses. It never enables global IPv4 forwarding or rewrites VPN routes/DNS. Only STA forwarding that it enabled is eligible for restoration/reset. Route overlap checks protect the hotspot subnet. These are scoped guardrails, not a full network-security audit or proof of end-to-end reachability.
- NetworkManager leaves the GO unmanaged. The pinned Nixpkgs udev restart rule is narrowly adjusted to avoid restarting the shared supplicant on GO/AP creation and removal. Recheck this workaround when updating Nixpkgs.
- Local active wheel users can start/stop only the named mode services through polkit. The user tray/monitor/Sunshine services remain separate from the root hotspot service. A restart or suspend may require restarting the display.

## Verification and diagnostics

```bash
nix shell nixpkgs#iw -c iw dev
nix shell nixpkgs#iw -c iw dev wlp0s20f3 link
sudo journalctl -b -u ipad-hotspot-shared.service --no-pager
journalctl --user -b -u sunshine.service --no-pager
systemctl show ipad-hotspot-shared.service -p MainPID -p NRestarts -p CPUUsageNSec -p MemoryCurrent -p MemoryPeak
systemctl --user show sunshine.service ipad-virtual-monitor.service -p Id -p MainPID -p NRestarts -p CPUUsageNSec -p MemoryCurrent -p MemoryPeak
```

The Rust package runs its unit tests in the Nix check phase. Synthetic regulatory tests cover 256 availability masks × 4 width policies × 2 upstream states (2,048 combinations), plus empty candidates, channel geometry, retry ordering, restrictions, ownership-related parsing and forwarding decisions. These are not national regulatory profiles.

For root-controlled hardware diagnostics only, `IPAD_P2P_TEST_TIER` accepts `5g80`, `5g40`, `5g20`, or `2g20`. It only filters legal candidates. Separately, `IPAD_P2P_TEST_REJECT_80=1` simulates rejection of a verified 80 MHz GO before network activation, requiring eligible 80 and 40 MHz candidates. The two controls cannot be combined. Both are unset during normal operation; retain them for repeatable hardware tests. Example temporary override:

```bash
ipad-display stop
sudo mkdir -p /run/systemd/system/ipad-hotspot-shared.service.d
printf '[Service]\nEnvironment=IPAD_P2P_TEST_TIER=5g40\n' | sudo tee /run/systemd/system/ipad-hotspot-shared.service.d/90-test-tier.conf
sudo systemctl daemon-reload
ipad-display start shared
# After the test:
ipad-display stop
sudo rm -f /run/systemd/system/ipad-hotspot-shared.service.d/90-test-tier.conf
sudo systemctl daemon-reload
ipad-display start shared
```

### Gram test record (December 2, 2026)

The following historical tests used the original 2732x2048 virtual output.

NixOS 26.05.20261122.0dc498b, kernel 6.18.64, Intel UHD 620, Plasma/KWin 6.6.6, KRFB 26.04.3, PipeWire 1.6.6. Build and switch of runtime commit `b03a941` passed.

| Test | Result |
| --- | --- |
| 5 GHz 80/40/20 MHz and 2.4 GHz 20 MHz | Each tier created and accepted an iPad station on Gram |
| Automatic fallback | Two verified 80 MHz GOs intentionally rejected; cleanup verified and 40 MHz GO accepted a station; normal policy restored |
| MCC (2.4 GHz STA / 5 GHz GO) | Short-run streaming and coexistence observed |
| STA disconnect/reconnect | GO and station retained; sharing route paused/restored |
| Offline Direct and Shared cold start | Both GO modes accepted station; Shared route restored on reconnect |
| STA/P2P CLI reporting | Compared against actual iw channel geometry in MCC and SCC |
| SCC endurance | 32 min 41 s measurement, zero service restarts or logged stream disconnects; see below |

The automatic fallback exercise is a simulated rejection of real GOs, not an injected driver failure or verified D-Bus timeout. Endurance was on matching channel 44 / 80 MHz / center 5210 MHz, with normal desktop use, not a maximum-throughput stress test.

SCC measurement window 11:55:35–12:28:16 PST; uninterrupted association timestamps and service PIDs, current Sunshine session connected since 11:53:34. P2P association age at endpoint: 2,105 s.

| Metric | Initial | Final |
| --- | ---: | ---: |
| Aggregate service memory (MiB) | 270.12 | 273.59 |
| P2P TX packets | 16,054 | 283,929 |
| P2P TX retries | 6 | 210 |
| P2P TX failures | 0 | 0 |
| STA TX failures / beacon loss | 0 / 0 | 0 / 0 |

P2P TX delta 362,988,922 bytes (~346.17 MiB, ~1.48 Mbps mean), 204 retries per 267,875 TX packets (~0.076%). Mean service cgroup CPU utilization relative to one logical CPU: hotspot 3.27%, Sunshine 3.61%, KRFB 13.77%. Memory peaks unchanged; this short test does not establish absence of leaks. PHY rate snapshots (866.7 Mbps P2P) are not application throughput. Retry counters are not end-to-end frame loss.

## Known limitations and follow-up

- Pending: visual inspection of both tray submenus, actual iPad Internet/DNS access through Shared (disable cellular), 30-minute MCC endurance, foreign regulatory-domain hardware tests. Route availability is not Internet access. Do not claim those tests passed.
- Intermittent initial Moonlight disconnect/resume and an Initial Ping Timeout observed, including with P2P retained. Cause unknown; subsequent sessions can remain stable.
- After a long desktop uptime, high Render/3D load persisted even with only KRFB running; reboot removed the symptom. Cause not identified, and reboot is not a permanent fix. Static streaming after reboot had low Render/3D load, but full-screen 1080p60 video in the native-resolution virtual output still caused GPU saturation/frame drops. These are separate observations, not a demonstrated Wi-Fi defect.
- More detailed Wi-Fi telemetry, event-driven supervision, channel-switch policy, rendering/capture and battery optimization belong to follow-up work. No claim of universal hardware compatibility or continuous maximum-quality video performance.

## Review checklist before merge

- [x] Gram build/switch of runtime implementation; package unit checks enabled.
- [x] Four width/band tier tests and verified teardown/fallback; SCC endurance.
- [x] Source review of channel selection, retry/cleanup, credential handling, guard and tray reporting.
- [ ] Confirm actual tray appearance and iPad Internet access.
- [ ] Final build of PR head and review of the diff; merge only after owner approval.
