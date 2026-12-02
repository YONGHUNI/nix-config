//! Experimental Gram-only P2P-GO Direct backend. The upstream STA stays under NM.
use super::*;

const WPA: &str = "fi.w1.wpa_supplicant1";
const ROOT: &str = "/fi/w1/wpa_supplicant1";
const DEVICE: &str = "fi.w1.wpa_supplicant1.Interface.P2PDevice";
const PREFIX: &str = "p2p-wlp0s20-";
const ACTIVE: &str = "p2p_active";
const OWNER: &str = "p2p-owner";
const IDENTITY: &str = "p2p-identity";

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
fn guard(expected: Option<&str>) -> Result<()> {
    guard_ok(false,None)?;
    let active = set_members(ACTIVE)?;
    if !set_members("shared")?.is_empty() || !set_members("owned_forward")?.is_empty() ||
        active.iter().map(String::as_str).collect::<Vec<_>>() != expected.into_iter().collect::<Vec<_>>() {
        return Err(err("P2P Direct firewall state changed"));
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
fn report_direct(c: &Config, iface: &str, ssid: &str, ch: Channel) -> Result<()> {
    let stations = run(&["iw","dev",iface,"station","dump"])?.lines()
        .filter(|l| l.split_whitespace().collect::<Vec<_>>() == ["authorized:","yes"]).count();
    if stations > 1 { return Err(err("More than one authorized P2P station")); }
    let channel = format!("channel {} ({} MHz), width: {} MHz, center1: {} MHz",ch.number,ch.freq,ch.width,ch.center);
    let status = format!("{{\"mode\":\"direct\",\"backend\":\"p2p\",\"ssid\":{},\"ip\":{},\"channel\":{},\"internet\":\"off\",\"stations\":{stations}}}",
        json(ssid),json(&c.host),json(&channel));
    if fs::read_to_string(path("status.json")).ok().as_deref()!=Some(&status) {
        write(&path("status.tmp"),&status,0o644)?;
        fs::rename(path("status.tmp"),path("status.json"))?;
    }
    Ok(())
}
pub(super) fn start(c: &Config) -> Result<()> {
    if c.wifi != "wlp0s20f3" { return Err(err("P2P prototype supports only the Gram Wi-Fi interface")); }
    if path("owned").exists() || path(OWNER).exists() || path("owned-legacy").exists() ||
        ap_exists() || !candidates()?.is_empty() {
        return Err(err("Existing hotspot or P2P interface; stop it before starting P2P Direct"));
    }
    guard(None)?;
    if !local_session()? { return Err(err("No local desktop session")); }
    routes(c,None)?;
    wait_ap_cooldown()?;
    let service = owner()?;
    let parent = iface_path(&service,&c.wifi)?;
    // Record ownership intent before the asynchronous request. Cleanup uses the
    // same D-Bus owner and the unique new interface; never delete a foreign GO.
    write(&path(OWNER),&service,0o600)?;
    mark("owned")?;
    run(&["busctl","--system","--timeout=5s","call",&service,&parent,DEVICE,
        "GroupAdd","a{sv}","5","persistent","b","false","frequency","i","5220",
        "ht40","b","true","vht","b","true","max_oper_chwidth","i","80"])?;
    let deadline = Instant::now()+Duration::from_secs(15);
    let (iface,ssid,ch,group) = loop {
        let names = candidates()?;
        if names.len()>1 { return Err(err("Ambiguous P2P group ownership")); }
        if let Some(name) = names.first() {
            if let (Ok((ssid,ch)),Ok(group)) = (go_info(name),group_path(&service,name)) {
                break (name.clone(),ssid,ch,group);
            }
        }
        if Instant::now()>=deadline { return Err(err("P2P GO startup timed out")); }
        thread::sleep(Duration::from_millis(250));
    };
    let index = ifindex(&iface)?;
    write(&path(IDENTITY),&format!("{iface}\n{index}\n{group}\n"),0o600)?;
    if ch.freq!=5220 || ch.width!=80 || ch.center!=5210 {
        return Err(err("GO did not start on requested 5 GHz 80 MHz channel"));
    }
    let secret = quoted(&run(&["busctl","--system","--timeout=5s","get-property",&service,
        &group,"fi.w1.wpa_supplicant1.Group","Passphrase"])?, "s")?;
    if !(8..=63).contains(&secret.len()) || !secret.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(err("Unsupported generated P2P passphrase"));
    }
    fs::write(format!("/proc/sys/net/ipv6/conf/{iface}/disable_ipv6"),"1\n")?;
    set_forward(&iface,"0\n")?;
    run(&["ip","addr","add",&format!("{}/24",c.host),"dev",&iface])?;
    let range = format!("--dhcp-range={},{},255.255.255.0,12h",c.client,c.client);
    let bind = format!("--interface={iface}");
    let mut dhcp = spawn(&["dnsmasq","--conf-file=/dev/null","--keep-in-foreground","--port=0",
        &bind,"--except-interface=lo","--bind-interfaces",&range,"--dhcp-option=option:router",
        "--dhcp-option=option:dns-server","--leasefile-ro","--log-dhcp"])?;
    thread::sleep(Duration::from_millis(500));
    if dhcp.try_wait()?.is_some() { return Err(err("P2P DHCP failed to start")); }
    element(ACTIVE,&iface)?;
    guard(Some(&iface))?;
    write(&path("qr.txt"),&format!("WIFI:T:WPA;S:{ssid};P:{secret};;"),0o640)?;
    run(&["chgrp","wheel",path("qr.txt").to_str().unwrap()])?;
    report_direct(c,&iface,&ssid,ch)?;
    eprintln!("P2P Direct GO ready on {iface}: 5 GHz 80 MHz");
    run(&["systemd-notify","--ready"])?;
    loop {
        // Deliberately independent of upstream link state. No sharing is enabled.
        thread::sleep(Duration::from_secs(2));
        if dhcp.try_wait()?.is_some() { return Err(err("P2P DHCP exited")); }
        guard(Some(&iface))?;
        if !local_session()? { return Ok(()); }
        if ifindex(&iface)?!=index || group_path(&service,&iface)?!=group {
            return Err(err("P2P group identity changed"));
        }
        let (actual_ssid,actual_ch)=go_info(&iface)?;
        if actual_ssid!=ssid || actual_ch!=ch { return Err(err("P2P GO configuration changed")); }
        routes(c,Some(&iface))?;
        report_direct(c,&iface,&ssid,ch)?;
    }
}
pub(super) fn cleanup(c: &Config) -> Result<()> {
    // Only act on a group requested by this backend. Keep all access denied
    // even if wpa_supplicant or cleanup fails. Retain markers on errors.
    if !path(OWNER).exists() { return Ok(()); }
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
        go_info(iface)?;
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
    #[test] fn dbus_scalar() {
        assert_eq!(quoted("s \":1.42\"\n","s").unwrap(),":1.42");
        assert_eq!(quoted("o \"/a/b\"\n","o").unwrap(),"/a/b");
        assert!(quoted("s \"a\\nb\"","s").is_err());
        assert!(quoted("s \"\"","s").is_err());
        assert!(quoted("s \"a\"","o").is_err());
    }
}
