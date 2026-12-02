//! Experimental Gram-only P2P-GO backend. The upstream STA stays under NM.
use super::*;

const WPA: &str = "fi.w1.wpa_supplicant1";
const ROOT: &str = "/fi/w1/wpa_supplicant1";
const DEVICE: &str = "fi.w1.wpa_supplicant1.Interface.P2PDevice";
const PREFIX: &str = "p2p-wlp0s20-";
const ACTIVE: &str = "p2p_active";
const OWNER: &str = "p2p-owner";
const IDENTITY: &str = "p2p-identity";
const PERSISTENT: &str = "p2p-persistent";

fn quoted(output: &str, kind: &str) -> Result<String> {
    let prefix = format!("{kind} \"");
    let value = output.trim().strip_prefix(&prefix)
        .and_then(|s| s.strip_suffix('"')).ok_or_else(|| err("Unexpected D-Bus reply"))?;
    if value.is_empty() || value.contains(['"', '\\', '\n', '\r']) {
        return Err(err("Unsupported D-Bus string"));
    }
    Ok(value.to_owned())
}
fn owner() -> Result<String> {
    quoted(&run(&["busctl","--system","--timeout=5s","call","org.freedesktop.DBus",
        "/org/freedesktop/DBus","org.freedesktop.DBus","GetNameOwner","s",WPA])?, "s")
}
fn iface_path(service: &str, iface: &str) -> Result<String> {
    quoted(&run(&["busctl","--system","--timeout=5s","call",service,ROOT,WPA,
        "GetInterface","s",iface])?, "o")
}
fn group_path(service: &str, iface: &str) -> Result<String> {
    let obj = iface_path(service,iface)?;
    let group = quoted(&run(&["busctl","--system","--timeout=5s","get-property",service,
        &obj,DEVICE,"Group"])?, "o")?;
    if group == "/" { return Err(err("P2P group not ready")); }
    Ok(group)
}
fn configured_ssid(c: &Config) -> Result<String> {
    let ssid = format!("DIRECT-GD-{}", c.ssid);
    if ssid.len()>32 { return Err(err("P2P SSID exceeds 32 bytes")); }
    Ok(ssid)
}
fn valid_secret(secret: &str) -> bool {
    secret.len()==24 && secret.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn persistent_password() -> Result<String> {
    let file = Path::new(STATE).join("p2p-password");
    if !file.exists() {
        let mut bytes = [0u8;12];
        fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let temporary = Path::new(STATE).join("p2p-password.tmp");
        write(&temporary,&secret,0o600)?;
        fs::File::open(&temporary)?.sync_all()?;
        fs::rename(temporary,&file)?;
        fs::File::open(STATE)?.sync_all()?;
    }
    let secret = fs::read_to_string(&file)?;
    if !valid_secret(&secret) { return Err(err("Invalid stored P2P password; inspect root-only state")); }
    fs::set_permissions(&file,fs::Permissions::from_mode(0o600))?;
    Ok(secret)
}
fn device_address(reply: &str) -> Result<String> {
    let words: Vec<_> = reply.split_whitespace().collect();
    if words.len()!=8 || words[..2]!=["ay","6"] { return Err(err("Unexpected P2P device address")); }
    let octets: Vec<String> = words[2..].iter().map(|v| v.parse::<u8>().map(|n| format!("{n:02x}")))
        .collect::<std::result::Result<_,_>>()?;
    Ok(octets.join(":"))
}
fn persistent_groups(service: &str, parent: &str) -> Result<Vec<String>> {
    let output = run(&["busctl","--system","--timeout=5s","get-property",service,parent,DEVICE,"PersistentGroups"])?;
    let mut words=output.split_whitespace();
    if words.next()!=Some("ao") { return Err(err("Unexpected persistent group list")); }
    let count: usize=words.next().ok_or_else(|| err("Missing group count"))?.parse()?;
    let prefix=format!("{parent}/PersistentGroups/");
    let groups: Vec<String> = words.map(|w| {
        let p=w.strip_prefix('"').and_then(|s| s.strip_suffix('"')).ok_or_else(|| err("Invalid group path"))?;
        if !p.strip_prefix(&prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            return Err(err("Unexpected group object path"));
        }
        Ok(p.to_owned())
    }).collect::<Result<_>>()?;
    if groups.len()!=count { return Err(err("Incomplete persistent group list")); }
    Ok(groups)
}
fn register(service: &str, parent: &str, ssid: &str, secret: &str) -> Result<String> {
    let address = device_address(&run(&["busctl","--system","--timeout=5s","get-property",
        service,parent,DEVICE,"DeviceAddress"])?)?;
    let helper=env::current_exe()?.with_file_name("p2p-register");
    let mut child=Command::new(helper).args([service,parent,ssid,&address])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut stdin=child.stdin.take().ok_or_else(|| err("P2P registration pipe unavailable"))?;
    let sent=stdin.write_all(secret.as_bytes());
    drop(stdin);
    let output=child.wait_with_output()?;
    sent?;
    if !output.status.success() { return Err(err("Persistent P2P registration failed")); }
    let group=String::from_utf8(output.stdout)?.trim().to_owned();
    let prefix=format!("{parent}/PersistentGroups/");
    if !group.strip_prefix(&prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return Err(err("Unexpected registered group path"));
    }
    Ok(group)
}
fn passphrase(service: &str, group: &str) -> Result<String> {
    // Do not propagate a D-Bus error payload that could contain credentials.
    let reply = run(&["busctl","--system","--timeout=5s","get-property",service,
        group,"fi.w1.wpa_supplicant1.Group","Passphrase"]).map_err(|_| err("Cannot verify P2P passphrase"))?;
    quoted(&reply,"s")
}
fn valid_iface(iface: &str) -> bool {
    iface.strip_prefix(PREFIX).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
fn candidates() -> Result<Vec<String>> {
    let mut result = Vec::new();
    for entry in fs::read_dir("/sys/class/net")? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if valid_iface(&name) { result.push(name); }
    }
    Ok(result)
}
fn ifindex(iface: &str) -> Result<u32> {
    Ok(fs::read_to_string(format!("/sys/class/net/{iface}/ifindex"))?.trim().parse()?)
}
fn go_info(iface: &str) -> Result<(String, Channel)> {
    let info = run(&["iw","dev",iface,"info"])?;
    if !info.lines().any(|l| l.trim()=="type P2P-GO") {
        return Err(err("Interface is not a P2P GO"));
    }
    let ssid = info.lines().find_map(|l| l.trim().strip_prefix("ssid "))
        .ok_or_else(|| err("Missing GO SSID"))?;
    if !ssid.starts_with("DIRECT-") || ssid.len()>32 ||
        !ssid.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)) {
        return Err(err("Unsupported GO SSID"));
    }
    Ok((ssid.to_owned(),parse_channel(&info)?))
}
// Deliberately limit wide 5 GHz candidates to these non-DFS blocks.
const BLOCKS_80: [[u32;4];2] = [[5180,5200,5220,5240],[5745,5765,5785,5805]];
const PREFERRED: [u32;2] = [5220,5745];

// Unlike `iw phy info`, `iw phy channels` exposes per-channel width
// capabilities on a separate line. Missing width data is not permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChannelCapabilities {
    number: u32,
    freq: u32,
    blocked: bool,
    width20: bool,
    ht40_plus: bool,
    ht40_minus: bool,
    width80: bool,
}
fn channel_capabilities(info: &str) -> Vec<ChannelCapabilities> {
    let mut channels = Vec::<ChannelCapabilities>::new();
    let mut current: Option<usize> = None;
    for line in info.lines() {
        let line = line.trim();
        if line.starts_with("Band ") {
            current = None;
            continue;
        }
        if line.starts_with('*') {
            current = None;
            let mut words = line.split_whitespace();
            if words.next() != Some("*") { continue; }
            let Some(freq) = words.next().and_then(|s| {
                s.strip_suffix(".0").unwrap_or(s).parse::<u32>().ok()
            }) else { continue };
            if words.next() != Some("MHz") { continue; }
            let Some(number) = words.next().and_then(|s| {
                s.strip_prefix('[')?.strip_suffix(']')?.parse::<u32>().ok()
            }) else { continue };
            // Limit this prototype to the existing 2.4 and 5 GHz bands.
            if !(2400..2500).contains(&freq) && !(5000..5900).contains(&freq) {
                continue;
            }
            let flags = line.to_ascii_lowercase();
            channels.push(ChannelCapabilities {
                number, freq,
                blocked: flags.contains("disabled"),
                width20: false, ht40_plus: false, ht40_minus: false, width80: false,
            });
            current = Some(channels.len() - 1);
            continue;
        }
        let Some(index) = current else { continue };
        let ch = &mut channels[index];
        let lower = line.to_ascii_lowercase();
        if ["disabled", "no ir", "no-ir", "passive scan", "passive-scan",
            "no ibss", "radar detection"].iter().any(|flag| lower == *flag) {
            ch.blocked = true;
        }
        if let Some(widths) = lower.strip_prefix("channel widths:") {
            let tokens: Vec<_> = widths.split_whitespace().collect();
            ch.width20 = tokens.contains(&"20mhz");
            ch.ht40_plus = tokens.contains(&"ht40+");
            ch.ht40_minus = tokens.contains(&"ht40-");
            ch.width80 = tokens.contains(&"vht80");
        }
    }
    channels
}
fn allowed_80_frequencies(channels: &[ChannelCapabilities]) -> Vec<u32> {
    channels.iter()
        .filter(|ch| !ch.blocked && ch.width80)
        .map(|ch| ch.freq).collect()
}
fn center_80(freq: u32) -> Option<u32> {
    BLOCKS_80.iter().find(|block| block.contains(&freq)).map(|b| b[0]+30)
}
fn choose_frequency(upstream: Option<Channel>, allowed: &[u32]) -> Option<u32> {
    let usable=|freq| BLOCKS_80.iter().any(|block|
        block.contains(&freq) && block.iter().all(|f| allowed.contains(f)));
    if let Some(ch)=upstream {
        if usable(ch.freq) { return Some(ch.freq); }
    }
    PREFERRED.into_iter().find(|f| usable(*f))
}
fn choose_channel(upstream: Option<Channel>, allowed: &[u32]) -> Option<Channel> {
    let freq = choose_frequency(upstream, allowed)?;
    let center = center_80(freq)?;
    // The existing policy only selects the two supported 5 GHz 80 MHz blocks.
    Some(Channel { number: (freq - 5000) / 5, freq, width: 80, center })
}
// Generate candidates in descending width and band preference.
// Keep DFS excluded and restrict 5 GHz to the established non-DFS blocks
// plus channel 165 at 20 MHz. Exclude 2.4 GHz channel 14.
fn channel_candidates(upstream: Option<Channel>, caps: &[ChannelCapabilities]) -> Vec<Channel> {
    let mut candidates = Vec::new();
    let allowed80 = allowed_80_frequencies(caps);
    if let Some(ch) = choose_channel(upstream, &allowed80) {
        candidates.push(ch);
    }

    let mut order5 = Vec::new();
    if let Some(ch) = upstream { order5.push(ch.freq); }
    order5.extend(PREFERRED);
    order5.extend(BLOCKS_80.into_iter().flatten());
    order5.push(5825);
    let usable20 = |freq: u32, number: u32| {
        caps.iter().find(|ch| ch.freq == freq && ch.number == number &&
            !ch.blocked && ch.width20)
    };
    for width in [80, 40, 20] {
        for &freq in &order5 {
            if freq != 5825 && !BLOCKS_80.iter().any(|b| b.contains(&freq)) {
                continue;
            }
            let number = (freq - 5000) / 5;
            let center = match width {
                80 => {
                    let Some(block) = BLOCKS_80.iter().find(|b| b.contains(&freq)) else { continue };
                    if !block.iter().all(|f| allowed80.contains(f)) { continue; }
                    block[0] + 30
                }
                40 => {
                    let Some(block) = BLOCKS_80.iter().find(|b| b.contains(&freq)) else { continue };
                    let Some(pair) = block.chunks_exact(2).find(|p| p.contains(&freq)) else { continue };
                    let Some(lower) = usable20(pair[0], (pair[0] - 5000) / 5) else { continue };
                    let Some(upper) = usable20(pair[1], (pair[1] - 5000) / 5) else { continue };
                    // Conservative: both subchannels must be usable and
                    // support their corresponding HT40 direction.
                    if !lower.ht40_plus || !upper.ht40_minus { continue; }
                    pair[0] + 10
                }
                20 => {
                    if usable20(freq, number).is_none() { continue; }
                    freq
                }
                _ => unreachable!(),
            };
            let ch = Channel { number, freq, width, center };
            if !candidates.contains(&ch) { candidates.push(ch); }
        }
    }

    let mut order24 = Vec::new();
    if let Some(ch) = upstream { order24.push(ch.freq); }
    order24.extend([2412, 2437, 2462]);
    order24.extend((2412..=2472).step_by(5));
    for freq in order24 {
        if !(2412..=2472).contains(&freq) || (freq - 2412) % 5 != 0 {
            continue;
        }
        let number = (freq - 2412) / 5 + 1;
        if usable20(freq, number).is_none() { continue; }
        let ch = Channel { number, freq, width: 20, center: freq };
        if !candidates.contains(&ch) { candidates.push(ch); }
    }
    candidates
}
const GO_RETRY_BUDGET: Duration = Duration::from_secs(90);

// At most two attempts in each tier. Prefer a different center frequency
// for the second attempt, rather than exhausting every primary in one block.
fn attempt_plan(candidates: &[Channel]) -> Vec<Channel> {
    let mut plan = Vec::new();
    for (five_ghz, width) in [(true,80),(true,40),(true,20),(false,20)] {
        let tier: Vec<_> = candidates.iter().copied()
            .filter(|ch| (ch.freq >= 5000) == five_ghz && ch.width == width).collect();
        if let Some(first) = tier.first().copied() {
            plan.push(first);
            if let Some(second) = tier.iter().skip(1).find(|ch| ch.center != first.center)
                .or_else(|| tier.get(1)) {
                plan.push(*second);
            }
        }
    }
    plan
}
// Root-controlled service test restriction. Never adds a candidate or
// changes the regulatory domain; the normal policy is unchanged when unset.
fn restrict_test_candidates(mut channels: Vec<Channel>, tier: Option<&str>) -> Result<Vec<Channel>> {
    let Some(tier) = tier else { return Ok(channels) };
    let (five_ghz, width) = match tier {
        "5g80" => (true,80),
        "5g40" => (true,40),
        "5g20" => (true,20),
        "2g20" => (false,20),
        _ => return Err(err("Invalid IPAD_P2P_TEST_TIER")),
    };
    channels.retain(|ch| (ch.freq >= 5000) == five_ghz && ch.width == width);
    if channels.is_empty() { return Err(err("No regulatory-eligible candidate for requested test tier")); }
    Ok(channels)
}
// Exercise actual owned GO teardown and the normal retry loop without
// changing radio regulations or injecting failures into wpa_supplicant.
fn test_reject_80(value: Option<&str>, tier: Option<&str>) -> Result<bool> {
    match value {
        None => Ok(false),
        Some("1") if tier.is_none() => Ok(true),
        Some("1") => Err(err("Cannot combine GO rejection test with test tier restriction")),
        Some(_) => Err(err("Invalid IPAD_P2P_TEST_REJECT_80")),
    }
}
fn group_width_flags(width: u32) -> Result<(&'static str, &'static str)> {
    match width {
        80 => Ok(("true","true")),
        40 => Ok(("true","false")),
        20 => Ok(("false","false")),
        _ => Err(err("Unsupported GO width")),
    }
}
fn select_channels(c: &Config) -> Result<Vec<Channel>> {
    let phy=fs::canonicalize(format!("/sys/class/net/{}/phy80211",c.wifi))?;
    let name=phy.file_name().and_then(|s| s.to_str()).ok_or_else(|| err("Missing Wi-Fi phy name"))?;
    if !name.strip_prefix("phy").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) {
        return Err(err("Unexpected Wi-Fi phy name"));
    }
    let info=run(&["iw","phy",name,"channels"])?;
    let upstream=upstream_channel(c)?;
    let caps = channel_capabilities(&info);
    let candidates = channel_candidates(upstream, &caps);
    eprintln!("P2P GO candidates: 5 GHz 80 MHz={}, 40 MHz={}, 20 MHz={}; 2.4 GHz 20 MHz={}",
        candidates.iter().filter(|ch| ch.width == 80).count(),
        candidates.iter().filter(|ch| ch.width == 40).count(),
        candidates.iter().filter(|ch| ch.freq >= 5000 && ch.width == 20).count(),
        candidates.iter().filter(|ch| ch.freq < 2500).count());
    if candidates.is_empty() {
        return Err(err("No supported non-DFS GO channel; use another display backend"));
    }
    Ok(candidates)
}
fn set_members(set: &str) -> Result<Vec<String>> {
    let output = run(&["nft","list","set","inet",TABLE,set])?;
    let Some((_,tail)) = output.split_once("elements =") else { return Ok(vec![]) };
    let inside = tail.split_once('{').and_then(|(_,s)| s.split_once('}')).map(|(s,_)| s)
        .ok_or_else(|| err("Unexpected nft set output"))?;
    let mut members = Vec::new();
    for item in inside.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        members.push(item.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
            .ok_or_else(|| err("Unexpected nft interface name"))?.to_owned());
    }
    Ok(members)
}
fn exact_members(set: &str, expected: Option<&str>) -> Result<bool> {
    Ok(set_members(set)?.iter().map(String::as_str).collect::<Vec<_>>() ==
        expected.into_iter().collect::<Vec<_>>())
}
fn guard(c: &Config, expected: Option<&str>, sharing: bool) -> Result<()> {
    guard_ok(false,None)?; // No hostapd or legacy authorization may be present.
    if !exact_members(ACTIVE,expected)? ||
        !exact_members("shared",if sharing { expected } else { None })? ||
        !exact_members("owned_forward",if path("wifi-forward").exists() { Some(&c.wifi) } else { None })? {
        return Err(err("P2P firewall state changed"));
    }
    Ok(())
}
fn forwarding_enabled(iface: &str) -> Result<bool> {
    Ok(fs::read_to_string(sysctl(iface,"forwarding"))?.trim()=="1")
}
fn prepare_forwarding(c: &Config, iface: &str) -> Result<()> {
    // Restrict forwarding into the physical STA before enabling its sysctl.
    // Never enable global IP forwarding, or change VPN routes or DNS.
    if !forwarding_enabled(&c.wifi)? {
        element("owned_forward",&c.wifi)?;
        mark("wifi-forward")?;
        set_forward(&c.wifi,"1\n")?;
    }
    set_forward(iface,"1\n")?;
    Ok(())
}
fn route_uses_wifi(route: &str, wifi: &str) -> bool {
    let words: Vec<_> = route.split_whitespace().collect();
    words.windows(2).any(|w| w==["dev",wifi]) &&
        !words.iter().any(|w| ["unreachable","blackhole","prohibit","local","broadcast","multicast"].contains(w))
}
fn upstream_ready(c: &Config, iface: &str) -> bool {
    if !matches!(upstream_channel(c),Ok(Some(_))) ||
        !forwarding_enabled(iface).unwrap_or(false) {
        return false;
    }
    // Test forwarded route lookups, not a host-originated route. A full-tunnel
    // VPN must never become the egress interface for the display client.
    ["1.1.1.1","1.0.0.1"].iter().all(|dst| {
        run(&["ip","-4","route","get",dst,"from",&c.client,"iif",iface])
            .is_ok_and(|route| route_uses_wifi(&route,&c.wifi))
    })
}
fn should_restore_forwarding(shared: bool, upstream: bool, owned: bool, forwarding: bool) -> bool {
    shared && upstream && owned && !forwarding
}
fn update_sharing(c: &Config, iface: &str, shared: bool, active: &mut bool) -> Result<()> {
    let upstream=shared && upstream_ready(c,iface);
    let forwarding=shared && forwarding_enabled(&c.wifi).unwrap_or(false);
    // Close the forwarding permission before attempting to repair a sysctl.
    if *active && !(upstream && forwarding) {
        clear("shared")?;
        *active=false;
        guard(c,Some(iface),false)?;
        eprintln!("P2P internet sharing paused");
    }
    if should_restore_forwarding(shared,upstream,path("wifi-forward").exists(),forwarding) {
        // NetworkManager may reset STA forwarding on reconnect. Only restore
        // a setting that this service originally enabled and still owns.
        guard(c,Some(iface),false)?;
        if let Err(e)=set_forward(&c.wifi,"1\n") {
            eprintln!("Unable to restore owned STA forwarding; sharing remains paused: {e}");
            return Ok(());
        }
        eprintln!("Restored owned STA IPv4 forwarding");
    }
    if !*active && shared && upstream_ready(c,iface) &&
        forwarding_enabled(&c.wifi).unwrap_or(false) {
        guard(c,Some(iface),false)?;
        element("shared",iface)?;
        *active=true;
        guard(c,Some(iface),true)?;
        eprintln!("P2P internet sharing route available");
    }
    Ok(())
}
fn routes(c: &Config, iface: Option<&str>) -> Result<()> {
    for line in run(&["ip","-4","route","show","table","all"])?.lines() {
        if iface.is_some_and(|i| line.split_whitespace().collect::<Vec<_>>().windows(2).any(|w| w==["dev",i])) {
            continue;
        }
        if route_overlap(line,c.host.parse()?) { return Err(err("P2P subnet overlaps another route")); }
    }
    Ok(())
}
fn report(c: &Config, iface: &str, ssid: &str, ch: Channel, shared: bool, sharing: bool) -> Result<()> {
    let stations = run(&["iw","dev",iface,"station","dump"])?.lines()
        .filter(|l| l.split_whitespace().collect::<Vec<_>>() == ["authorized:","yes"]).count();
    if stations > 1 { return Err(err("More than one authorized P2P station")); }
    let channel = format!("channel {} ({} MHz), width: {} MHz, center1: {} MHz",ch.number,ch.freq,ch.width,ch.center);
    let status = format!("{{\"mode\":{},\"backend\":\"p2p\",\"ssid\":{},\"ip\":{},\"channel\":{},\"internet\":{},\"stations\":{stations}}}",
        json(if shared {"shared"} else {"direct"}),json(ssid),json(&c.host),json(&channel),
        json(if !shared {"off"} else if sharing {"route-available"} else {"paused"}));
    if fs::read_to_string(path("status.json")).ok().as_deref()!=Some(&status) {
        write(&path("status.tmp"),&status,0o644)?;
        fs::rename(path("status.tmp"),path("status.json"))?;
    }
    Ok(())
}
// Only retry explicit rejection, confirmed cancellation, or a fully verified
// GO with the wrong geometry. Ambiguous ownership and other failures abort.
type StartedGo = (String, String, Channel, String, u32, String);

fn explicit_group_rejection(message: &str) -> bool {
    message.contains("Failed to reinvoke a persistent group") ||
        message.contains("Invalid arguments") || message.contains("InvalidArgs")
}
fn cancel_pending(service: &str, parent: &str, persistent: &str) -> Result<bool> {
    if owner()?.as_str() != service ||
        persistent_groups(service,parent)? != vec![persistent.to_owned()] ||
        candidates()?.len() > 1 {
        return Err(err("P2P ownership changed; refusing retry"));
    }
    Ok(run(&["busctl","--system","--timeout=5s","call",service,parent,DEVICE,"Cancel"]).is_ok())
}

fn try_start_group(c: &Config, service: &str, parent: &str, selected: Channel,
    ssid_expected: &str, secret_expected: &str) -> Result<Option<StartedGo>> {
    if owner()?.as_str() != service || !persistent_groups(service,parent)?.is_empty() ||
        !candidates()?.is_empty() || ap_exists() || path("owned").exists() ||
        path(OWNER).exists() || path(PERSISTENT).exists() || path(IDENTITY).exists() ||
        path("owned-legacy").exists() || path("wifi-forward").exists() {
        return Err(err("P2P startup ownership precondition failed"));
    }
    guard(c,None,false)?;
    if !local_session()? { return Err(err("No local desktop session")); }
    routes(c,None)?;
    let frequency_arg = selected.freq.to_string();
    let width_arg = selected.width.to_string();
    let (ht40,vht) = group_width_flags(selected.width)?;
    // Record ownership intent before the asynchronous request.
    write(&path(OWNER),service,0o600)?;
    mark("owned")?;
    let persistent = register(service,parent,ssid_expected,secret_expected)?;
    write(&path(PERSISTENT),&persistent,0o600)?;
    if persistent_groups(service,parent)? != vec![persistent.clone()] {
        return Err(err("Persistent group registry changed during startup"));
    }
    if let Err(e) = run(&["busctl","--system","--timeout=5s","call",service,parent,DEVICE,
        "GroupAdd","a{sv}","5","persistent_group_object","o",&persistent,"frequency","i",&frequency_arg,
        "ht40","b",ht40,"vht","b",vht,"max_oper_chwidth","i",&width_arg]) {
        let rejected = explicit_group_rejection(&e.to_string());
        let cancelled = cancel_pending(service,parent,&persistent)?;
        // Cancel reports failure if no formation is pending. A synchronous
        // explicit rejection is retryable only when no interface appeared.
        if !cancelled && !(rejected && candidates()?.is_empty()) {
            return Err(err("GroupAdd failed with unconfirmed cancellation; refusing retry"));
        }
        eprintln!("P2P GO request rejected or cancelled");
        return Ok(None);
    }
    let deadline = Instant::now()+Duration::from_secs(15);
    let (iface,ssid,ch,group) = loop {
        let names = candidates()?;
        if names.len()>1 { return Err(err("Ambiguous P2P group ownership")); }
        if let Some(name) = names.first() {
            if let (Ok((ssid,ch)),Ok(group)) = (go_info(name),group_path(service,name)) {
                break (name.clone(),ssid,ch,group);
            }
        }
        if Instant::now()>=deadline {
            if !cancel_pending(service,parent,&persistent)? {
                return Err(err("P2P GO startup timed out; cancellation unconfirmed"));
            }
            eprintln!("P2P GO startup timed out and was cancelled");
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(250));
    };
    if owner()?.as_str() != service ||
        persistent_groups(service,parent)? != vec![persistent.clone()] {
        return Err(err("P2P registry changed during GO startup"));
    }
    let index = ifindex(&iface)?;
    let secret = passphrase(service,&group)?;
    if ssid!=ssid_expected || secret!=secret_expected {
        return Err(err("P2P GO credentials do not match persistent configuration"));
    }
    // Never record an interface as ours until its credentials are verified.
    write(&path(IDENTITY),&format!("{iface}\n{index}\n{group}\n"),0o600)?;
    if ch != selected {
        eprintln!("P2P GO geometry mismatch: requested {:?}, observed {:?}",selected,ch);
        return Ok(None);
    }
    Ok(Some((iface,ssid,ch,group,index,secret)))
}

pub(super) fn start(c: &Config, shared: bool) -> Result<()> {
    if c.wifi != "wlp0s20f3" { return Err(err("P2P prototype supports only the Gram Wi-Fi interface")); }
    if path("owned").exists() || path(OWNER).exists() || path("owned-legacy").exists() ||
        ap_exists() || !candidates()?.is_empty() {
        return Err(err("Existing hotspot or P2P interface; stop it before starting P2P Direct"));
    }
    guard(c,None,false)?;
    if !local_session()? { return Err(err("No local desktop session")); }
    routes(c,None)?;
    wait_ap_cooldown()?;
    let test_tier = match env::var("IPAD_P2P_TEST_TIER") {
        Ok(value) => Some(value),
        Err(env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
    };
    let reject_value = match env::var("IPAD_P2P_TEST_REJECT_80") {
        Ok(value) => Some(value),
        Err(env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
    };
    let reject_80 = test_reject_80(reject_value.as_deref(),test_tier.as_deref())?;
    let allowed = restrict_test_candidates(select_channels(c)?,test_tier.as_deref())?;
    if reject_80 {
        if !allowed.iter().any(|ch| ch.width == 80) ||
            !allowed.iter().any(|ch| ch.width == 40 && ch.freq >= 5000) {
            return Err(err("GO rejection test requires eligible 80 and 40 MHz candidates"));
        }
        eprintln!("P2P GO test: reject verified 80 MHz groups before network activation");
    }
    if let Some(tier) = &test_tier {
        eprintln!("P2P GO test restriction: {tier}, {} eligible candidates",allowed.len());
    }
    let plan = attempt_plan(&allowed);
    let service = owner()?;
    let parent = iface_path(&service,&c.wifi)?;
    let ssid_expected = configured_ssid(c)?;
    let secret_expected = persistent_password()?;
    let deadline = Instant::now()+GO_RETRY_BUDGET;
    let mut started = None;
    for (i,selected) in plan.iter().copied().enumerate() {
        if i != 0 {
            wait_ap_cooldown()?;
            if Instant::now() >= deadline {
                eprintln!("P2P GO retry time budget exhausted");
                break;
            }
            // Recheck the current driver regulatory state before every retry.
            if !select_channels(c)?.contains(&selected) {
                eprintln!("Skipping GO candidate no longer available: {} MHz / {} MHz",selected.freq,selected.width);
                continue;
            }
        }
        eprintln!("P2P GO startup selection: {} MHz, width {} MHz (attempt {}/{})",
            selected.freq,selected.width,i+1,plan.len());
        let go = try_start_group(c,&service,&parent,selected,&ssid_expected,&secret_expected)?;
        // Only reject a successfully created, ownership-verified GO.
        // The same cleanup path handles a real geometry mismatch.
        let go = if reject_80 && selected.width == 80 && go.is_some() {
            eprintln!("P2P GO test: simulated rejection of verified {} MHz / 80 MHz GO",selected.freq);
            None
        } else { go };
        match go {
            Some(go) => { started = Some(go); break; }
            None => {
                // No DHCP or forwarding has started. Reuse the ownership-
                // checked cleanup path and fail closed if any state remains.
                cleanup(c)?;
                if owner()?.as_str()!=service ||
                    !persistent_groups(&service,&parent)?.is_empty() ||
                    !candidates()?.is_empty() || path(OWNER).exists() ||
                    path("owned").exists() || path(PERSISTENT).exists() || path(IDENTITY).exists() {
                    return Err(err("P2P retry cleanup incomplete; refusing next candidate"));
                }
                guard(c,None,false)?;
                eprintln!("P2P GO retry cleanup verified: no remaining interface or persistent group");
            }
        }
    }
    let (iface,ssid,ch,group,index,secret) = started
        .ok_or_else(|| err("P2P GO candidate attempts exhausted; use another display backend"))?;
    fs::write(format!("/proc/sys/net/ipv6/conf/{iface}/disable_ipv6"),"1\n")?;
    set_forward(&iface,"0\n")?;
    run(&["ip","addr","add",&format!("{}/24",c.host),"dev",&iface])?;
    let range = format!("--dhcp-range={},{},255.255.255.0,12h",c.client,c.client);
    let bind = format!("--interface={iface}");
    let router = if shared {format!("--dhcp-option=option:router,{}",c.host)} else {"--dhcp-option=option:router".into()};
    let dns = if shared {"--dhcp-option=option:dns-server,1.1.1.1,1.0.0.1"} else {"--dhcp-option=option:dns-server"};
    let mut dhcp = spawn(&["dnsmasq","--conf-file=/dev/null","--keep-in-foreground","--port=0",
        &bind,"--except-interface=lo","--bind-interfaces",&range,&router,
        dns,"--leasefile-ro","--log-dhcp"])?;
    thread::sleep(Duration::from_millis(500));
    if dhcp.try_wait()?.is_some() { return Err(err("P2P DHCP failed to start")); }
    element(ACTIVE,&iface)?;
    if shared { prepare_forwarding(c,&iface)?; }
    let mut sharing_active=false;
    guard(c,Some(&iface),false)?;
    update_sharing(c,&iface,shared,&mut sharing_active)?;
    write(&path("qr.txt"),&format!("WIFI:T:WPA;S:{ssid};P:{secret};;"),0o640)?;
    run(&["chgrp","wheel",path("qr.txt").to_str().unwrap()])?;
    report(c,&iface,&ssid,ch,shared,sharing_active)?;
    eprintln!("P2P {} GO ready on {iface}: {} GHz {} MHz, channel {}",
        if shared {"Shared"} else {"Direct"},if ch.freq>=5000 {"5"} else {"2.4"},ch.width,ch.number);
    run(&["systemd-notify","--ready"])?;
    loop {
        // Local display lifetime is independent of the upstream. Poll route
        // and sharing state without reconfiguring the upstream connection.
        thread::sleep(Duration::from_secs(2));
        if dhcp.try_wait()?.is_some() { return Err(err("P2P DHCP exited")); }
        guard(c,Some(&iface),sharing_active)?;
        if !local_session()? { return Ok(()); }
        if ifindex(&iface)?!=index || group_path(&service,&iface)?!=group {
            return Err(err("P2P group identity changed"));
        }
        let (actual_ssid,actual_ch)=go_info(&iface)?;
        if actual_ssid!=ssid || actual_ch!=ch { return Err(err("P2P GO configuration changed")); }
        routes(c,Some(&iface))?;
        update_sharing(c,&iface,shared,&mut sharing_active)?;
        report(c,&iface,&ssid,ch,shared,sharing_active)?;
    }
}
pub(super) fn cleanup(c: &Config) -> Result<()> {
    // Only act on a group requested by this backend. Keep all access denied
    // even if wpa_supplicant or cleanup fails. Retain markers on errors.
    if !path(OWNER).exists() { return Ok(()); }
    let share_closed = clear("shared").is_ok();
    let closed = clear(ACTIVE).is_ok();
    if !closed { eprintln!("Unable to close P2P access set; attempting immediate owned GO teardown"); }
    remove("status.json"); remove("qr.txt"); remove("status.tmp");
    let service = fs::read_to_string(path(OWNER))?;
    if !service.starts_with(':') { return Err(err("Invalid recorded D-Bus owner")); }
    let recorded = fs::read_to_string(path(IDENTITY)).ok();
    if recorded.is_none() && owner().ok().as_deref()==Some(service.as_str()) && candidates()?.is_empty() {
        // Cancel a possible pending GroupAdd before checking for a late interface.
        let parent = iface_path(&service,&c.wifi)?;
        let _ = run(&["busctl","--system","--timeout=5s","call",&service,&parent,DEVICE,"Cancel"]);
        thread::sleep(Duration::from_secs(2));
    }
    let names = candidates()?;
    if names.len()>1 { return Err(err("Ambiguous P2P group; access closed, inspect manually")); }
    if let Some(iface)=names.first() {
        if owner()?.as_str()!=service.as_str() {
            return Err(err("D-Bus owner changed; access closed, inspect P2P group manually"));
        }
        let group = group_path(&service,iface)?;
        let (ssid,_) = go_info(iface)?;
        if recorded.is_none() && (ssid!=configured_ssid(c)? ||
            passphrase(&service,&group)?!=persistent_password()?) {
            return Err(err("Unverified P2P group; refusing to disconnect"));
        }
        if let Some(saved)=recorded {
            if saved!=format!("{iface}\n{}\n{group}\n",ifindex(iface)?) {
                return Err(err("P2P group identity changed; access closed"));
            }
        }
        let obj=iface_path(&service,iface)?;
        if let Err(e) = run(&["busctl","--system","--timeout=5s","call",&service,&obj,DEVICE,"Disconnect"]) {
            // If D-Bus teardown fails, take only the verified owned interface down.
            let _ = run(&["ip","link","set",iface,"down"]);
            return Err(e);
        }
        for _ in 0..20 {
            if candidates()?.is_empty() { break; }
            thread::sleep(Duration::from_millis(250));
        }
    }
    if !candidates()?.is_empty() { return Err(err("P2P interface cleanup incomplete; inspect manually")); }
    if !closed { clear(ACTIVE)?; }
    if !share_closed { clear("shared")?; }
    if path("wifi-forward").exists() {
        if fs::read_to_string("/proc/sys/net/ipv4/ip_forward")?.trim()=="0" &&
            sysctl(&c.wifi,"forwarding").exists() {
            set_forward(&c.wifi,"0\n")?;
        }
        clear("owned_forward")?;
        remove("wifi-forward");
    }
    // Remove only our registry object, not other P2P applications' groups.
    // A changed unique D-Bus owner means our old registry no longer exists.
    if owner().ok().as_deref()==Some(service.as_str()) {
        let parent=iface_path(&service,&c.wifi)?;
        let groups=persistent_groups(&service,&parent)?;
        match fs::read_to_string(path(PERSISTENT)) {
            Ok(saved) => {
                if groups.contains(&saved) {
                    run(&["busctl","--system","--timeout=5s","call",&service,&parent,DEVICE,
                        "RemovePersistentGroup","o",&saved])?;
                    if persistent_groups(&service,&parent)?.contains(&saved) {
                        return Err(err("Persistent group cleanup incomplete"));
                    }
                }
            }
            Err(e) if e.kind()==io::ErrorKind::NotFound && groups.is_empty() => (),
            Err(e) if e.kind()==io::ErrorKind::NotFound => {
                return Err(err("Unrecorded persistent group; inspect manually"));
            }
            Err(e) => return Err(e.into()),
        }
    }
    remove(PERSISTENT);
    write(&path("last-ap-stop-ms"),&boot_millis()?.to_string(),0o600)?;
    remove(IDENTITY); remove("owned"); remove(OWNER);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn interface_names() {
        assert!(valid_iface("p2p-wlp0s20-0"));
        assert!(valid_iface("p2p-wlp0s20-12"));
        assert!(!valid_iface("p2p-wlp0s20-"));
        assert!(!valid_iface("p2p-wlp0s20-foo"));
        assert!(!valid_iface("wlp0s20f3"));
    }
    #[test] fn startup_channel_policy() {
        let all=[5180,5200,5220,5240,5745,5765,5785,5805];
        let upstream=|freq| Some(Channel {number:0,freq,width:80,center:0});
        assert_eq!(choose_frequency(None,&all),Some(5220));
        assert_eq!(choose_frequency(upstream(2432),&all),Some(5220));
        assert_eq!(choose_frequency(upstream(5200),&all),Some(5200));
        assert_eq!(choose_frequency(upstream(5785),&all),Some(5785));
        assert_eq!(choose_frequency(upstream(5660),&all),Some(5220));
        assert_eq!(choose_frequency(upstream(5825),&all),Some(5220));
        assert_eq!(choose_frequency(upstream(5220),&all[4..]),Some(5745));
        assert_eq!(choose_frequency(upstream(5785),&all[..4]),Some(5220));
        assert_eq!(choose_frequency(None,&[5180,5200,5220]),None);
        assert_eq!(choose_frequency(None,&[]),None);
        assert_eq!(center_80(5200),Some(5210));
        assert_eq!(center_80(5785),Some(5775));
        assert_eq!(center_80(5825),None);
    }
    #[test] fn selected_channel_geometry() {
        let all=[5180,5200,5220,5240,5745,5765,5785,5805];
        assert_eq!(choose_channel(None,&all),Some(Channel {
            number:44, freq:5220, width:80, center:5210
        }));
        assert_eq!(choose_channel(None,&all[4..]),Some(Channel {
            number:149, freq:5745, width:80, center:5775
        }));
        let upstream=Channel { number:40, freq:5200, width:20, center:5200 };
        assert_eq!(choose_channel(Some(upstream),&all),Some(Channel {
            number:40, freq:5200, width:80, center:5210
        }));
        assert_eq!(choose_channel(None,&all[..3]),None);
        assert_eq!(choose_channel(None,&[]),None);
    }
    #[test] fn regulatory_flags() {
        let info = "Band 2:\n\
            * 5180 MHz [36]\n\
            Maximum TX power: 22.0 dBm\n\
            Channel widths: 20MHz HT40+ VHT80\n\
            * 5200 MHz [40] (disabled)\n\
            * 5220 MHz [44]\n\
            No IR\n\
            Channel widths: 20MHz HT40+ VHT80\n\
            * 5240 MHz [48]\n\
            Channel widths: 20MHz HT40-\n\
            * 5260 MHz [52]\n\
            Radar detection\n\
            Channel widths: 20MHz HT40+ VHT80\n\
            * 5745 MHz [149]\n\
            Channel widths: 20MHz HT40+ VHT80";
        assert_eq!(allowed_80_frequencies(&channel_capabilities(info)), vec![5180,5745]);
        let channels = channel_capabilities(info);
        assert_eq!(channels[0], ChannelCapabilities {
            number:36, freq:5180, blocked:false,
            width20:true, ht40_plus:true, ht40_minus:false, width80:true
        });
        assert!(channels[1].blocked);
        assert!(channels[2].blocked);
        assert!(!channels[3].width80);
        assert!(channels[3].ht40_minus);
        assert!(channels[4].blocked);
    }
    #[test] fn regulatory_widths_and_missing_data() {
        let info = "Band 1:\n\
            * 2412 MHz [1]\n\
            Channel widths: 20MHz HT40+\n\
            * 2437 MHz [6]\n\
            Passive scan\n\
            Channel widths: 20MHz HT40+ HT40-\n\
            * 2462 MHz [11]\n\
            No IBSS\n\
            Channel widths: 20MHz HT40-\n\
            Band 2:\n\
            * 5180.0 MHz [36]\n\
            Channel widths: 20MHz\n\
            * 5200 MHz [40]\n\
            * 5220 MHz [44]\n\
            Channel widths: VHT80\n\
            Band 4:\n\
            * 5955 MHz [1]\n\
            Channel widths: 20MHz VHT80";
        let channels = channel_capabilities(info);
        assert_eq!(channels.len(), 6);
        assert!(channels[0].width20 && channels[0].ht40_plus);
        assert!(channels[1].blocked && channels[2].blocked);
        assert!(channels[3].width20 && !channels[3].width80);
        assert!(!channels[4].width20 && !channels[4].width80);
        assert!(!channels[5].width20 && channels[5].width80);
        assert_eq!(allowed_80_frequencies(&channel_capabilities(info)), vec![5220]);
        assert!(allowed_80_frequencies(&[]).is_empty());
    }
    #[test] fn candidate_priority_and_geometry() {
        let caps = channel_capabilities(
            "Band 2:\n\
            * 5180 MHz [36]\nChannel widths: 20MHz HT40+ VHT80\n\
            * 5200 MHz [40]\nChannel widths: 20MHz HT40- VHT80\n\
            * 5220 MHz [44]\nChannel widths: 20MHz HT40+ VHT80\n\
            * 5240 MHz [48]\nChannel widths: 20MHz HT40- VHT80\n\
            * 5825 MHz [165]\nChannel widths: 20MHz\n\
            Band 1:\n\
            * 2412 MHz [1]\nChannel widths: 20MHz\n\
            * 2437 MHz [6]\nChannel widths: 20MHz\n\
            * 2484 MHz [14]\nChannel widths: 20MHz");
        let candidates = channel_candidates(None, &caps);
        assert_eq!(candidates.len(), 15);
        assert_eq!(candidates[0], Channel {number:44,freq:5220,width:80,center:5210});
        assert_eq!(candidates[4], Channel {number:44,freq:5220,width:40,center:5230});
        assert_eq!(candidates[8], Channel {number:44,freq:5220,width:20,center:5220});
        assert!(candidates.contains(&Channel {number:165,freq:5825,width:20,center:5825}));
        assert_eq!(candidates[13], Channel {number:1,freq:2412,width:20,center:2412});
        assert_eq!(candidates[14], Channel {number:6,freq:2437,width:20,center:2437});
        let upstream = Channel {number:40,freq:5200,width:20,center:5200};
        assert_eq!(channel_candidates(Some(upstream), &caps)[0],
            Channel {number:40,freq:5200,width:80,center:5210});
    }
    #[test] fn candidate_restricted_widths() {
        let mut caps = channel_capabilities(
            "Band 2:\n\
            * 5180 MHz [36]\nChannel widths: 20MHz HT40+\n\
            * 5200 MHz [40]\nChannel widths: 20MHz HT40-\n\
            * 5220 MHz [44]\nNo IR\nChannel widths: 20MHz HT40+ VHT80\n\
            * 5240 MHz [48]\nChannel widths: 20MHz HT40- VHT80\n\
            * 5260 MHz [52]\nRadar detection\nChannel widths: 20MHz\n\
            Band 1:\n\
            * 2437 MHz [6]\nChannel widths: 20MHz");
        let candidates = channel_candidates(None, &caps);
        assert_eq!(candidates[0], Channel {number:36,freq:5180,width:40,center:5190});
        assert_eq!(candidates.len(), 6);
        assert!(candidates.iter().all(|ch| ch.width != 80 && ch.freq != 5220 && ch.freq != 5260));
        caps[1].ht40_minus = false;
        assert!(channel_candidates(None, &caps).iter().all(|ch| ch.width == 20));
        let only24 = channel_candidates(None, &caps[5..]);
        assert_eq!(only24, vec![Channel {number:6,freq:2437,width:20,center:2437}]);
        assert!(channel_candidates(None, &[]).is_empty());
    }
    #[test] fn retry_plan_and_width_flags() {
        let make = |freq: u32, width: u32, center: u32| Channel {
            number: if freq>=5000 {(freq-5000)/5} else {(freq-2412)/5+1},
            freq,width,center
        };
        let a=make(5220,80,5210);
        let b=make(5180,80,5210);
        let c=make(5745,80,5775);
        let d=make(5220,40,5230);
        let e=make(5220,20,5220);
        let f=make(2437,20,2437);
        let g=make(2412,20,2412);
        assert_eq!(attempt_plan(&[a,b,c,d,e,f,g]),vec![a,c,d,e,f,g]);
        assert_eq!(attempt_plan(&[a,b,d,e,f]),vec![a,b,d,e,f]);
        assert_eq!(attempt_plan(&[d,e,f]),vec![d,e,f]);
        assert!(attempt_plan(&[]).is_empty());
        assert_eq!(group_width_flags(80).unwrap(),("true","true"));
        assert_eq!(group_width_flags(40).unwrap(),("true","false"));
        assert_eq!(group_width_flags(20).unwrap(),("false","false"));
        assert!(group_width_flags(160).is_err());
        assert!(explicit_group_rejection("Call failed: Failed to reinvoke a persistent group"));
        assert!(!explicit_group_rejection("Connection timed out"));
    }
    #[test] fn test_tier_restriction() {
        let a=Channel {number:44,freq:5220,width:80,center:5210};
        let b=Channel {number:44,freq:5220,width:40,center:5230};
        let c=Channel {number:44,freq:5220,width:20,center:5220};
        let d=Channel {number:6,freq:2437,width:20,center:2437};
        let all=vec![a,b,c,d];
        assert_eq!(restrict_test_candidates(all.clone(),None).unwrap(),all);
        for (tier,expected) in [("5g80",a),("5g40",b),("5g20",c),("2g20",d)] {
            assert_eq!(restrict_test_candidates(all.clone(),Some(tier)).unwrap(),vec![expected]);
        }
        assert!(restrict_test_candidates(vec![a],Some("5g40")).is_err());
        assert!(restrict_test_candidates(all.clone(),Some("")).is_err());
        assert!(restrict_test_candidates(all,Some("unknown")).is_err());
    }
    #[test] fn reject_80_test_option() {
        assert!(!test_reject_80(None,None).unwrap());
        assert!(!test_reject_80(None,Some("5g40")).unwrap());
        assert!(test_reject_80(Some("1"),None).unwrap());
        assert!(test_reject_80(Some("1"),Some("5g80")).is_err());
        assert!(test_reject_80(Some("0"),None).is_err());
        assert!(test_reject_80(Some(""),None).is_err());
    }
    // Synthetic capability profiles, not national regulatory databases.
    // Exhaust every availability mask for the two supported 80 MHz blocks
    // under four width policies and two upstream states.
    #[test] fn regulatory_candidate_matrix() {
        let frequencies = [5180u32,5200,5220,5240,5745,5765,5785,5805];
        let upstream = Channel {number:40,freq:5200,width:20,center:5200};
        for mask in 0usize..256 {
            for max_width in [80u32,40,20,0] {
                let mut info = String::from("Band 2:\n");
                for (i,&freq) in frequencies.iter().enumerate() {
                    let number = (freq-5000)/5;
                    info.push_str(&format!("* {freq} MHz [{number}]\n"));
                    if mask & (1usize << i) == 0 {
                        // Rotate through blocked reasons while retaining width
                        // information to ensure it cannot override a restriction.
                        info.push_str(["No IR\n","Radar detection\n","Disabled\n"][i%3]);
                    }
                    info.push_str("Channel widths:");
                    if max_width >= 20 { info.push_str(" 20MHz"); }
                    if max_width >= 40 {
                        info.push_str(if i%2==0 {" HT40+"} else {" HT40-"});
                    }
                    if max_width >= 80 { info.push_str(" VHT80"); }
                    info.push('\n');
                }
                info.push_str("Band 1:\n* 2412 MHz [1]\nChannel widths: 20MHz\n");
                info.push_str("* 2437 MHz [6]\nChannel widths: 20MHz\n");
                info.push_str("* 2462 MHz [11]\nNo IR\nChannel widths: 20MHz\n");
                info.push_str("* 2472 MHz [13] (disabled)\n");
                let caps = channel_capabilities(&info);
                let expected80 = if max_width >= 80 {
                    [0x0fusize,0xf0].iter().filter(|&&b| mask & b == b).count()*4
                } else {0};
                let expected40 = if max_width >= 40 {
                    [0x03usize,0x0c,0x30,0xc0].iter().filter(|&&b| mask & b == b).count()*2
                } else {0};
                let expected20 = if max_width >= 20 {mask.count_ones() as usize} else {0};
                for sta in [None,Some(upstream)] {
                    let candidates = channel_candidates(sta,&caps);
                    assert_eq!(candidates.iter().filter(|ch| ch.width==80).count(),expected80);
                    assert_eq!(candidates.iter().filter(|ch| ch.width==40).count(),expected40);
                    assert_eq!(candidates.iter().filter(|ch| ch.freq>=5000 && ch.width==20).count(),expected20);
                    assert_eq!(candidates.iter().filter(|ch| ch.freq<2500).count(),2);
                    let expected_first = if expected80>0 {(true,80)}
                        else if expected40>0 {(true,40)}
                        else if expected20>0 {(true,20)} else {(false,20)};
                    let tier = |ch: &Channel| (ch.freq>=5000,ch.width);
                    assert_eq!(tier(&candidates[0]),expected_first);
                    let plan = attempt_plan(&candidates);
                    assert_eq!(plan[0],candidates[0]);
                    assert!(plan.len()<=8);
                    for (i,ch) in candidates.iter().enumerate() {
                        assert!(!candidates[..i].contains(ch));
                        if ch.freq>=5000 {
                            let pos = frequencies.iter().position(|f| *f==ch.freq).unwrap();
                            assert_ne!(mask & (1usize<<pos),0);
                            assert_eq!(ch.number,(ch.freq-5000)/5);
                            let expected_center = match ch.width {
                                80 => frequencies[(pos/4)*4]+30,
                                40 => frequencies[(pos/2)*2]+10,
                                20 => ch.freq,
                                _ => unreachable!(),
                            };
                            assert_eq!(ch.center,expected_center);
                        } else {
                            assert!([2412,2437].contains(&ch.freq));
                            assert_eq!(ch.width,20);
                            assert_eq!(ch.center,ch.freq);
                        }
                    }
                    for ch in &plan { assert!(candidates.contains(ch)); }
                    for t in [(true,80),(true,40),(true,20),(false,20)] {
                        let n = candidates.iter().filter(|ch| tier(ch)==t).count();
                        assert_eq!(plan.iter().filter(|ch| tier(ch)==t).count(),n.min(2));
                    }
                }
            }
        }
    }
    #[test] fn regulatory_no_eligible_go() {
        let info = "Band 1:\n\
            * 2412 MHz [1]\nNo IR\nChannel widths: 20MHz\n\
            * 2437 MHz [6] (disabled)\n\
            * 2462 MHz [11]\n\
            Band 2:\n\
            * 5180 MHz [36]\nNo IR\nChannel widths: 20MHz HT40+ VHT80\n\
            * 5260 MHz [52]\nRadar detection\nChannel widths: 20MHz\n\
            Band 4:\n\
            * 5955 MHz [1]\nChannel widths: 20MHz VHT80";
        let candidates = channel_candidates(None,&channel_capabilities(info));
        assert!(candidates.is_empty());
        assert!(attempt_plan(&candidates).is_empty());
    }
    #[test] fn restore_only_owned_forwarding() {
        for shared in [false,true] {
            for upstream in [false,true] {
                for owned in [false,true] {
                    for forwarding in [false,true] {
                        assert_eq!(should_restore_forwarding(shared,upstream,owned,forwarding),
                            (shared,upstream,owned,forwarding)==(true,true,true,false));
                    }
                }
            }
        }
    }
    #[test] fn forwarded_route() {
        assert!(route_uses_wifi("1.1.1.1 from 10.42.0.2 via 192.168.1.1 dev wlp0s20f3","wlp0s20f3"));
        assert!(!route_uses_wifi("1.1.1.1 from 10.42.0.2 dev homewg","wlp0s20f3"));
        assert!(!route_uses_wifi("local 1.1.1.1 dev wlp0s20f3","wlp0s20f3"));
        assert!(!route_uses_wifi("unreachable 1.1.1.1 dev wlp0s20f3","wlp0s20f3"));
        assert!(!route_uses_wifi("1.1.1.1 dev wlp0s20f30","wlp0s20f3"));
    }
    #[test] fn credentials() {
        assert!(valid_secret("0123456789abcdef01234567"));
        assert!(!valid_secret("0123456789abcdef0123456"));
        assert!(!valid_secret("0123456789abcdef0123456G"));
        assert_eq!(device_address("ay 6 148 230 247 228 144 253").unwrap(),"94:e6:f7:e4:90:fd");
        assert!(device_address("ay 6 1 2 3 4 5 256").is_err());
        assert!(device_address("ay 5 1 2 3 4 5").is_err());
    }
    #[test] fn dbus_scalar() {
        assert_eq!(quoted("s \":1.42\"\n","s").unwrap(),":1.42");
        assert_eq!(quoted("o \"/a/b\"\n","o").unwrap(),"/a/b");
        assert!(quoted("s \"a\\nb\"","s").is_err());
        assert!(quoted("s \"\"","s").is_err());
        assert!(quoted("s \"a\"","o").is_err());
    }
}
