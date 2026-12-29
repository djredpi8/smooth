//! Connection, Wi-Fi networks, Bluetooth.
use crate::{btaudio, Post};
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;
use windows::core::*;
use windows::Devices::Bluetooth::*;
use windows::Devices::Enumeration::*;
use windows::Devices::Radios::*;
use windows::Networking::Connectivity::*;
use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::WiFi::*;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Wifi {
    pub ssid: String,
    /// 0–100.
    pub signal: u32,
    pub secure: bool,
    pub known: bool,
    pub connected: bool,
    /// What Windows calls it; not always the name of the network.
    pub profile: String,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Bluetooth {
    pub name: String,
    pub address: String,
    /// The same for everything Windows knows about this device.
    pub container: Option<GUID>,
    /// Headphones and speakers are connected when sound can go there, whatever else holds the link.
    pub connected: bool,
    /// It can be connected and let go from here.
    pub sound: bool,
    pub battery: Option<u8>,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Net {
    pub online: bool,
    /// Name of the connection; the network's name on Wi-Fi.
    pub name: String,
    pub wireless: bool,
    /// 0–4.
    pub bars: u8,
    /// `None`: this computer has no such radio.
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub networks: Vec<Wifi>,
    /// Windows wants the location permission before it lists networks.
    pub blocked: bool,
    /// The network that is being joined.
    pub joining: Option<String>,
    /// The network that could not be joined last time.
    pub failed: Option<String>,
    pub devices: Vec<Bluetooth>,
    /// The address of the device that is being connected (`true`) or let go.
    pub linking: Option<(String, bool)>,
    /// The device with which that did not work last time.
    pub unlinked: Option<String>,
}
#[derive(Clone, Debug)]
pub enum Cmd {
    Refresh,
    /// Look around for networks and devices.
    Scan,
    WifiPower(bool),
    BluetoothPower(bool),
    Connect(String, Option<String>),
    /// See whether joining a network has worked.
    Check(Join),
    Disconnect,
    /// Connect a device for sound, or let it go.
    Link(String, bool),
    /// See whether that has worked.
    Linked(Link),
}
/// An attempt to join a network.
#[derive(Clone, Debug)]
pub struct Join {
    ssid: String,
    /// Its password has just been typed and may be wrong.
    fresh: bool,
    attempt: u32,
    /// So many looks are left.
    left: u8,
}
#[derive(Clone, Debug)]
pub struct Link {
    address: String,
    on: bool,
    /// Whether a driver took the request.
    asked: bool,
    attempt: u32,
    left: u8,
}

/// What a look at a network that is being joined means.
#[derive(Debug, PartialEq)]
enum Verdict {
    Joined,
    Wait,
    Failed,
    /// Something else was asked for in the meantime, so nobody is told. A password nobody has seen working is forgotten.
    Dropped,
    Stale,
}
/// `now`: the attempt that counts, and the network it is about while it lasts.
fn verdict(j: &Join, connected: bool, now: (u32, Option<&str>)) -> Verdict {
    match (connected, j.attempt == now.0) {
        (true, true) => Verdict::Joined,
        (false, true) if j.left > 0 => Verdict::Wait,
        (false, true) => Verdict::Failed,
        // A newer attempt at the same network has a password of its own.
        (false, false) if now.1 != Some(&j.ssid) => Verdict::Dropped,
        _ => Verdict::Stale,
    }
}

fn radio(kind: RadioKind) -> Option<Radio> {
    Radio::GetRadiosAsync().ok()?.join().ok()?.into_iter().find(|r| r.Kind().is_ok_and(|k| k == kind))
}
fn power(kind: RadioKind, on: bool) {
    let _ = Radio::RequestAccessAsync().and_then(|a| a.join());
    if let Some(r) = radio(kind) {
        let _ = r.SetStateAsync(if on { RadioState::On } else { RadioState::Off }).and_then(|a| a.join());
    }
}

fn status(n: &mut Net) {
    (n.online, n.name, n.wireless, n.bars) = (false, String::new(), false, 0);
    let Ok(p) = NetworkInformation::GetInternetConnectionProfile() else { return };
    n.online = p.GetNetworkConnectivityLevel().is_ok_and(|l| l == NetworkConnectivityLevel::InternetAccess);
    n.wireless = p.IsWlanConnectionProfile().unwrap_or(false);
    n.name = p.ProfileName().map(|s| s.to_string()).unwrap_or_default();
    n.bars = p.GetSignalBars().and_then(|b| b.Value()).unwrap_or(4).min(4);
}

struct Wlan {
    handle: HANDLE,
    interface: GUID,
}
impl Wlan {
    fn open() -> Option<Wlan> {
        unsafe {
            let (mut v, mut h) = (0, HANDLE::default());
            if WlanOpenHandle(2, None, &mut v, &mut h) != 0 {
                return None;
            }
            let mut l = std::ptr::null_mut();
            let mut w = Wlan { handle: h, interface: GUID::zeroed() };
            if WlanEnumInterfaces(h, None, &mut l) != 0 || l.is_null() {
                return None;
            }
            let found = (*l).dwNumberOfItems > 0;
            if found {
                w.interface = (*l).InterfaceInfo[0].InterfaceGuid;
            }
            WlanFreeMemory(l as _);
            found.then_some(w)
        }
    }
    fn list(&self) -> std::result::Result<Vec<Wifi>, u32> {
        unsafe {
            let mut l = std::ptr::null_mut();
            let r = WlanGetAvailableNetworkList(self.handle, &self.interface, 0, None, &mut l);
            if r != 0 || l.is_null() {
                return Err(r);
            }
            let mut out: Vec<Wifi> = vec![];
            for n in std::slice::from_raw_parts((*l).Network.as_ptr(), (*l).dwNumberOfItems as usize) {
                let s = &n.dot11Ssid;
                let ssid = String::from_utf8_lossy(&s.ucSSID[..(s.uSSIDLength as usize).min(32)]).into_owned();
                if ssid.is_empty() {
                    continue;
                }
                let w = Wifi {
                    ssid,
                    signal: n.wlanSignalQuality,
                    secure: n.bSecurityEnabled.as_bool(),
                    known: n.dwFlags & 2 != 0,
                    connected: n.dwFlags & 1 != 0,
                    profile: crate::util::text(&n.strProfileName),
                };
                match out.iter_mut().find(|o| o.ssid == w.ssid) {
                    Some(o) => {
                        o.signal = o.signal.max(w.signal);
                        o.known |= w.known;
                        // Two different ones can have the same name. Better to ask for a password in vain.
                        o.secure |= w.secure;
                        if o.profile.is_empty() {
                            o.profile = w.profile;
                        }
                        o.connected |= w.connected;
                    }
                    None => out.push(w),
                }
            }
            WlanFreeMemory(l as _);
            out.sort_by_key(|w| (!w.connected, !w.known, std::cmp::Reverse(w.signal)));
            Ok(out)
        }
    }
    /// `None` when it could not even be tried, `Some(true)` when with a new password.
    fn connect(&self, ssid: &str, password: Option<&str>) -> Option<bool> {
        let list = self.list().unwrap_or_default();
        // Gone since the list was shown.
        let w = list.iter().find(|w| w.ssid == ssid)?;
        let save = |xml: String, replace: bool| unsafe {
            let mut why = 0;
            WlanSetProfile(self.handle, &self.interface, 0, &HSTRING::from(xml), None, replace, None, &mut why) == 0
        };
        let name = match password {
            Some(p) => {
                // Windows says at once when it cannot be a password, for one that is too short.
                if !save(profile(ssid, p), true) {
                    return None;
                }
                ssid
            }
            None if w.known => &w.profile,
            None if !w.secure => {
                save(profile(ssid, ""), false);
                ssid
            }
            None => return None,
        };
        let name = HSTRING::from(name);
        let c = WLAN_CONNECTION_PARAMETERS { wlanConnectionMode: wlan_connection_mode_profile, strProfile: PCWSTR(name.as_ptr()), dot11BssType: dot11_BSS_type_any, ..Default::default() };
        if unsafe { WlanConnect(self.handle, &self.interface, &c, None) } != 0 {
            if password.is_some() {
                self.forget(ssid);
            }
            return None;
        }
        Some(password.is_some())
    }
    fn forget(&self, profile: &str) {
        unsafe {
            WlanDeleteProfile(self.handle, &self.interface, &HSTRING::from(profile), None);
        }
    }
}
impl Drop for Wlan {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.handle, None);
        }
    }
}
fn profile(ssid: &str, password: &str) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let security = if password.is_empty() {
        "<authEncryption><authentication>open</authentication><encryption>none</encryption><useOneX>false</useOneX></authEncryption>".to_string()
    } else {
        format!("<authEncryption><authentication>WPA2PSK</authentication><encryption>AES</encryption><useOneX>false</useOneX></authEncryption><sharedKey><keyType>passPhrase</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>", esc(password))
    };
    // Anybody can put up an open network with the same name, so those are never joined unasked.
    let mode = if password.is_empty() { "manual" } else { "auto" };
    let s = esc(ssid);
    format!("<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\"><name>{s}</name><SSIDConfig><SSID><name>{s}</name></SSID></SSIDConfig><connectionType>ESS</connectionType><connectionMode>{mode}</connectionMode><MSM><security>{security}</security></MSM></WLANProfile>")
}

fn paired() -> Vec<Bluetooth> {
    const CONNECTED: &HSTRING = h!("System.Devices.Aep.IsConnected");
    const CONTAINER: &HSTRING = h!("System.Devices.Aep.ContainerId");
    const ADDRESS: &HSTRING = h!("System.Devices.Aep.DeviceAddress");
    const BATTERY: &HSTRING = h!("{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2");
    let ask = |selector: Result<HSTRING>| -> Result<Vec<Bluetooth>> {
        let props: windows_collections::IIterable<HSTRING> = vec![CONNECTED.clone(), CONTAINER.clone(), ADDRESS.clone()].into();
        let all = DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(&selector?, &props)?.join()?;
        Ok(all
            .into_iter()
            .filter_map(|d| {
                let p = d.Properties().ok()?;
                let connected = p.Lookup(CONNECTED).ok().and_then(|v| v.cast::<windows::Foundation::IReference<bool>>().ok()?.Value().ok()).unwrap_or(false);
                let container = p.Lookup(CONTAINER).ok().and_then(|v| v.cast::<windows::Foundation::IReference<GUID>>().ok()?.Value().ok());
                let address = p.Lookup(ADDRESS).ok().and_then(|v| v.cast::<windows::Foundation::IReference<HSTRING>>().ok()?.Value().ok()).unwrap_or_default().to_string();
                Some(Bluetooth { name: d.Name().ok()?.to_string(), address, container, connected, sound: false, battery: None })
            })
            .collect())
    };
    let mut out = ask(BluetoothDevice::GetDeviceSelectorFromPairingState(true)).unwrap_or_default();
    for d in ask(BluetoothLEDevice::GetDeviceSelectorFromPairingState(true)).unwrap_or_default() {
        match out.iter_mut().find(|o| o.name == d.name) {
            Some(o) => o.connected |= d.connected,
            None => out.push(d),
        }
    }
    let ends = if out.is_empty() { vec![] } else { btaudio::ends() };
    for d in &mut out {
        if let Some(on) = btaudio::active(&ends, d.container, &d.address) {
            (d.sound, d.connected) = (true, on);
        }
    }
    // Battery levels hang on a driver-level device with a similar name.
    if out.iter().any(|d| d.connected) {
        let levels = || -> Result<Vec<(String, u8)>> {
            let props: windows_collections::IIterable<HSTRING> = vec![BATTERY.clone()].into();
            let all = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(h!("System.Devices.DeviceInstanceId:~<\"BTH\""), &props, DeviceInformationKind::Device)?.join()?;
            Ok(all
                .into_iter()
                .filter_map(|d| {
                    let v = d.Properties().ok()?.Lookup(BATTERY).ok()?.cast::<windows::Foundation::IReference<u8>>().ok()?.Value().ok()?;
                    Some((d.Name().ok()?.to_string(), v))
                })
                .collect())
        };
        for (name, v) in levels().unwrap_or_default() {
            if let Some(d) = out.iter_mut().find(|d| d.connected && name.starts_with(&d.name)) {
                d.battery = Some(v.min(100));
            }
        }
    }
    out.retain(|d| !d.name.is_empty());
    out.sort_by_key(|d| (!d.connected, d.name.to_lowercase()));
    out
}

pub fn start(post: Post<Net>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let own = tx.clone();
    crate::util::thread("network", move || {
        let send = own.clone();
        let _ = NetworkInformation::NetworkStatusChanged(&NetworkStatusChangedEventHandler::new(move |_| {
            let _ = send.send(Cmd::Refresh);
            Ok(())
        }));
        for kind in [RadioKind::WiFi, RadioKind::Bluetooth] {
            if let Some(r) = radio(kind) {
                let send = own.clone();
                let _ = r.StateChanged(&windows::Foundation::TypedEventHandler::new(move |_, _| {
                    let _ = send.send(Cmd::Refresh);
                    Ok(())
                }));
                // Keep it: the event dies with the object.
                std::mem::forget(r);
            }
        }
        let mut net = Net::default();
        let mut last = None;
        // Counts what was asked for, so that a late look at an earlier attempt says nothing about this one.
        let (mut joins, mut links) = (0, 0);
        let mut cmd = Cmd::Refresh;
        loop {
            let scan = matches!(cmd, Cmd::Scan);
            match cmd {
                Cmd::WifiPower(on) => {
                    joins += 1;
                    (net.joining, net.failed) = (None, None);
                    power(RadioKind::WiFi, on)
                }
                Cmd::BluetoothPower(on) => {
                    links += 1;
                    (net.linking, net.unlinked) = (None, None);
                    power(RadioKind::Bluetooth, on)
                }
                Cmd::Connect(ssid, pw) => {
                    joins += 1;
                    (net.joining, net.failed) = (None, None);
                    match Wlan::open().and_then(|w| w.connect(&ssid, pw.as_deref())) {
                        Some(fresh) => {
                            net.joining = Some(ssid.clone());
                            later(&own, 1000, Cmd::Check(Join { ssid, fresh, attempt: joins, left: 15 }));
                        }
                        None => net.failed = Some(ssid),
                    }
                }
                Cmd::Check(j) => {
                    if let Some(w) = Wlan::open() {
                        let on = w.list().is_ok_and(|l| l.iter().any(|w| w.ssid == j.ssid && w.connected));
                        let v = verdict(&j, on, (joins, net.joining.as_deref()));
                        // A wrong password must not stay, or nobody would be asked for the right one.
                        if j.fresh && matches!(v, Verdict::Failed | Verdict::Dropped) {
                            w.forget(&j.ssid);
                        }
                        match v {
                            Verdict::Wait => later(&own, 1000, Cmd::Check(Join { left: j.left - 1, ..j })),
                            Verdict::Joined | Verdict::Failed => {
                                net.joining = None;
                                net.failed = (v == Verdict::Failed).then_some(j.ssid);
                                later(&own, 0, Cmd::Scan);
                            }
                            Verdict::Dropped | Verdict::Stale => {}
                        }
                    } else if j.attempt == joins {
                        // The adapter was pulled out.
                        net.joining = None;
                    }
                }
                Cmd::Disconnect => unsafe {
                    joins += 1;
                    net.joining = None;
                    if let Some(w) = Wlan::open() {
                        WlanDisconnect(w.handle, &w.interface, None);
                    }
                    later(&own, 1000, Cmd::Scan);
                },
                Cmd::Link(address, on) => {
                    links += 1;
                    net.unlinked = None;
                    let device = net.devices.iter().find(|d| d.address == address);
                    net.linking = device.map(|_| (address.clone(), on));
                    if let Some(container) = device.map(|d| d.container) {
                        let (send, attempt) = (own.clone(), links);
                        // The driver answers when it is done, which takes seconds for headphones that are away.
                        crate::util::thread("bluetooth", move || {
                            let asked = btaudio::set(container, &address, on);
                            let _ = send.send(Cmd::Linked(Link { address, on, asked, attempt, left: 8 }));
                        });
                    }
                }
                Cmd::Linked(l) if l.attempt == links => {
                    net.devices = paired();
                    let done = net.devices.iter().any(|d| d.address == l.address && d.connected == l.on);
                    if !done && l.asked && l.left > 0 {
                        later(&own, 1000, Cmd::Linked(Link { left: l.left - 1, ..l }));
                    } else {
                        net.linking = None;
                        net.unlinked = (!done).then_some(l.address);
                    }
                }
                _ => {}
            }
            status(&mut net);
            let on = |k| radio(k).map(|r| r.State().is_ok_and(|s| s == RadioState::On));
            (net.wifi, net.bluetooth) = (on(RadioKind::WiFi), on(RadioKind::Bluetooth));
            if scan {
                if let Some(w) = Wlan::open() {
                    unsafe { WlanScan(w.handle, &w.interface, None, None, None) };
                    match w.list() {
                        Ok(l) => (net.networks, net.blocked) = (l, false),
                        Err(e) => net.blocked = e == ERROR_ACCESS_DENIED.0,
                    }
                }
                net.devices = if net.bluetooth == Some(true) { paired() } else { vec![] };
            }
            if last.as_ref() != Some(&net) {
                last = Some(net.clone());
                post(net.clone());
            }
            cmd = match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            };
        }
    });
    tx
}
fn later(tx: &Sender<Cmd>, ms: u64, c: Cmd) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        let _ = tx.send(c);
    });
}

#[cfg(test)]
mod tests {
    use super::{verdict, Join, Verdict};

    #[test]
    fn only_the_last_attempt_counts() {
        let j = |left| Join { ssid: "a".into(), fresh: true, attempt: 1, left };
        assert_eq!(verdict(&j(3), true, (1, Some("a"))), Verdict::Joined);
        assert_eq!(verdict(&j(3), false, (1, Some("a"))), Verdict::Wait);
        assert_eq!(verdict(&j(0), false, (1, Some("a"))), Verdict::Failed);
        // Another network was chosen, or none.
        assert_eq!(verdict(&j(3), false, (2, Some("b"))), Verdict::Dropped);
        assert_eq!(verdict(&j(3), false, (2, None)), Verdict::Dropped);
        // The same one with another password, which must not be forgotten.
        assert_eq!(verdict(&j(0), false, (2, Some("a"))), Verdict::Stale);
        assert_eq!(verdict(&j(0), true, (2, Some("b"))), Verdict::Stale);
    }
    #[test]
    fn names_cannot_break_the_profile() {
        let p = super::profile("a<b>&\"c", "p&<w");
        assert!(p.contains("<name>a&lt;b&gt;&amp;&quot;c</name>") && p.contains("<keyMaterial>p&amp;&lt;w</keyMaterial>"));
        let open = super::profile("open", "");
        assert!(!open.contains("sharedKey") && open.contains(">manual<") && p.contains(">auto<"));
    }
}
