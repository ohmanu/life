//! Red (F6): tu Wi-Fi, las redes cercanas, la calidad de la conexión, los dispositivos de casa y
//! los arreglos que se hacen en este PC. Todo se lee desde el PC; del router solo se lee lo que
//! da por UPnP, sin contraseña y sin escribir nada en él.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    NetworkManagement::{IpHelper::*, Ndis::NET_LUID_LH, WiFi::*},
    Networking::WinSock::{AF_INET, SOCKADDR_INET},
};

/* ---------- red local ---------- */

/// Interfaz por la que sale el tráfico (la de la ruta por defecto).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Local {
    pub alias: String,
    pub indice: u32,
    pub ip: String,
    pub prefijo: u8,
    pub puerta: String,
    /// GUID de la interfaz, para saber si es la del Wi-Fi.
    #[serde(skip)]
    pub guid: Option<[u8; 16]>,
}

#[cfg(windows)]
fn ipv4(s: &SOCKADDR_INET) -> Option<Ipv4Addr> {
    unsafe {
        if s.si_family != AF_INET {
            return None;
        }
        Some(Ipv4Addr::from(s.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()))
    }
}

#[cfg(windows)]
fn guid_bytes(g: &windows_sys::core::GUID) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..4].copy_from_slice(&g.data1.to_le_bytes());
    b[4..6].copy_from_slice(&g.data2.to_le_bytes());
    b[6..8].copy_from_slice(&g.data3.to_le_bytes());
    b[8..].copy_from_slice(&g.data4);
    b
}

#[cfg(windows)]
pub fn local() -> Option<Local> {
    unsafe {
        let mut t: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
        if GetIpForwardTable2(AF_INET, &mut t) != 0 || t.is_null() {
            return None;
        }
        let filas = std::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize);
        let mejor = filas
            .iter()
            .filter(|r| r.DestinationPrefix.PrefixLength == 0)
            .filter_map(|r| ipv4(&r.NextHop).filter(|g| !g.is_unspecified()).map(|g| (r.InterfaceIndex, g, r.Metric)))
            .min_by_key(|x| x.2);
        FreeMibTable(t as _);
        let (indice, puerta, _) = mejor?;

        let mut u: *mut MIB_UNICASTIPADDRESS_TABLE = std::ptr::null_mut();
        let mut ip = None;
        if GetUnicastIpAddressTable(AF_INET, &mut u) == 0 && !u.is_null() {
            let filas = std::slice::from_raw_parts((*u).Table.as_ptr(), (*u).NumEntries as usize);
            ip = filas.iter().filter(|r| r.InterfaceIndex == indice).find_map(|r| ipv4(&r.Address).map(|a| (a, r.OnLinkPrefixLength)));
            FreeMibTable(u as _);
        }
        let (ip, prefijo) = ip?;

        let mut luid: NET_LUID_LH = std::mem::zeroed();
        let mut alias = String::new();
        let mut guid = None;
        if ConvertInterfaceIndexToLuid(indice, &mut luid) == 0 {
            let mut buf = [0u16; 257];
            if ConvertInterfaceLuidToAlias(&luid, buf.as_mut_ptr(), buf.len()) == 0 {
                alias = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]);
            }
            let mut g: windows_sys::core::GUID = std::mem::zeroed();
            if ConvertInterfaceLuidToGuid(&luid, &mut g) == 0 {
                guid = Some(guid_bytes(&g));
            }
        }
        Some(Local { alias, indice, ip: ip.to_string(), prefijo, puerta: puerta.to_string(), guid })
    }
}

#[cfg(not(windows))]
pub fn local() -> Option<Local> {
    None
}

/* ---------- ping y DNS ---------- */

/// Un ping ICMP; el tiempo de ida y vuelta en ms, o None si no contesta.
#[cfg(windows)]
pub fn ping(ip: Ipv4Addr, espera_ms: u32) -> Option<f64> {
    unsafe {
        let h: HANDLE = IcmpCreateFile();
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let datos = [0x4cu8; 32];
        let mut resp = vec![0u8; std::mem::size_of::<ICMP_ECHO_REPLY>() + datos.len() + 64];
        let t0 = Instant::now();
        let n = IcmpSendEcho(
            h,
            u32::from_ne_bytes(ip.octets()),
            datos.as_ptr() as _,
            datos.len() as u16,
            std::ptr::null(),
            resp.as_mut_ptr() as _,
            resp.len() as u32,
            espera_ms,
        );
        let total = t0.elapsed().as_secs_f64() * 1000.0;
        IcmpCloseHandle(h);
        if n == 0 {
            return None;
        }
        let r = &*(resp.as_ptr() as *const ICMP_ECHO_REPLY);
        // RoundTripTime va en ms enteros: por debajo de 1 ms se usa el tiempo medido.
        (r.Status == 0).then(|| if r.RoundTripTime == 0 { total.min(1.0) } else { r.RoundTripTime as f64 })
    }
}

#[cfg(not(windows))]
pub fn ping(_ip: Ipv4Addr, _espera_ms: u32) -> Option<f64> {
    None
}

/// Tiempo en resolver un nombre preguntando al servidor DNS (sin la caché de Windows).
#[cfg(windows)]
pub fn dns_ms(nombre: &str) -> Option<f64> {
    use windows_sys::Win32::NetworkManagement::Dns::*;
    let w: Vec<u16> = nombre.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut res: *mut DNS_RECORDA = std::ptr::null_mut();
        let t0 = Instant::now();
        let r = DnsQuery_W(w.as_ptr(), DNS_TYPE_A, DNS_QUERY_BYPASS_CACHE, std::ptr::null_mut(), &mut res, std::ptr::null_mut());
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if !res.is_null() {
            DnsFree(res as _, DnsFreeRecordList);
        }
        (r == 0).then_some(ms)
    }
}

#[cfg(not(windows))]
pub fn dns_ms(_nombre: &str) -> Option<f64> {
    None
}

fn mediana(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    Some(v[v.len() / 2])
}

/// Medida de un minuto: latencia al router y a internet, pérdida y DNS.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Medida {
    pub ts: String,
    pub router_ms: Option<f64>,
    pub inet_ms: Option<f64>,
    pub perdida: f64,
    pub dns_ms: Option<f64>,
    pub senal: Option<u32>,
    pub rx: Option<f64>,
}

pub const INTERNET: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);

/// Cuatro pings al router y cuatro a internet (1.1.1.1), y una consulta DNS.
pub fn medir(local: &Local) -> Medida {
    let puerta: Option<Ipv4Addr> = local.puerta.parse().ok();
    let (mut r, mut i) = (Vec::new(), Vec::new());
    let mut perdidos = 0;
    for _ in 0..4 {
        match puerta.and_then(|g| ping(g, 1000)) {
            Some(ms) => r.push(ms),
            None => perdidos += 1,
        }
        if let Some(ms) = ping(INTERNET, 1500) {
            i.push(ms);
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Medida {
        ts: crate::gmail::utc(chrono::Utc::now()),
        router_ms: mediana(&mut r),
        inet_ms: mediana(&mut i),
        perdida: perdidos as f64 / 4.0 * 100.0,
        dns_ms: dns_ms("www.cloudflare.com"),
        senal: None,
        rx: None,
    }
}

/* ---------- Wi-Fi ---------- */

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Wifi {
    pub ssid: String,
    pub perfil: String,
    pub bssid: String,
    pub senal: u32,
    pub rssi: Option<i32>,
    pub canal: u32,
    pub banda: String,
    pub rx_mbps: f64,
    pub tx_mbps: f64,
    pub radio: String,
    pub descripcion: String,
    /// Es la interfaz por la que sale el tráfico (si no, vas por cable).
    pub principal: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Cercana {
    pub ssid: String,
    pub bssid: String,
    pub canal: u32,
    pub banda: String,
    pub senal: u32,
    pub rssi: i32,
    pub tuya: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct WifiEstado {
    pub wifi: Option<Wifi>,
    pub cercanas: Vec<Cercana>,
    /// Windows 11 exige el permiso de ubicación para ver nombres de red y redes cercanas.
    pub sin_permiso: bool,
    /// Hay adaptador Wi-Fi.
    pub adaptador: bool,
}

fn mac(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(":")
}

/// Canal y banda a partir de la frecuencia central en kHz.
pub fn canal_de(khz: u32) -> (u32, &'static str) {
    let mhz = khz / 1000;
    match mhz {
        2484 => (14, "2,4 GHz"),
        2401..=2483 => ((mhz - 2407) / 5, "2,4 GHz"),
        5150..=5925 => ((mhz - 5000) / 5, "5 GHz"),
        5926..=7125 => ((mhz - 5950) / 5, "6 GHz"),
        _ => (0, ""),
    }
}

pub fn banda_de_canal(c: u32) -> &'static str {
    if c == 0 { "" } else if c <= 14 { "2,4 GHz" } else { "5 GHz" }
}

fn radio(phy: i32) -> &'static str {
    match phy {
        4 => "802.11a",
        5 => "802.11b",
        6 => "802.11g",
        7 => "802.11n",
        8 => "802.11ac",
        9 => "802.11ad",
        10 => "802.11ax",
        11 => "802.11be",
        _ => "",
    }
}

#[cfg(windows)]
pub fn wifi(local: Option<&Local>, escanear: bool) -> WifiEstado {
    const ACCESO_DENEGADO: u32 = 5;
    let mut out = WifiEstado::default();
    unsafe {
        let mut ver = 0u32;
        let mut h: HANDLE = std::ptr::null_mut();
        if WlanOpenHandle(2, std::ptr::null(), &mut ver, &mut h) != 0 {
            return out;
        }
        let mut lista: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(h, std::ptr::null(), &mut lista) != 0 || lista.is_null() {
            WlanCloseHandle(h, std::ptr::null());
            return out;
        }
        let ifs = std::slice::from_raw_parts((*lista).InterfaceInfo.as_ptr(), (*lista).dwNumberOfItems as usize);
        out.adaptador = !ifs.is_empty();
        // La interfaz conectada (estado 1 = conectada); si hay varias, la que lleva el tráfico.
        let elegida = ifs
            .iter()
            .filter(|i| i.isState == 1)
            .max_by_key(|i| local.and_then(|l| l.guid).is_some_and(|g| g == guid_bytes(&i.InterfaceGuid)));
        if let Some(inf) = elegida.or(ifs.first()) {
            let g = &inf.InterfaceGuid;
            let descripcion = String::from_utf16_lossy(&inf.strInterfaceDescription[..inf.strInterfaceDescription.iter().position(|&c| c == 0).unwrap_or(0)]);
            if escanear {
                // Pide una búsqueda nueva; la lista se actualiza en unos segundos (la de ahora sirve).
                let _ = WlanScan(h, g, std::ptr::null(), std::ptr::null(), std::ptr::null());
            }
            let mut tam = 0u32;
            let mut dato: *mut core::ffi::c_void = std::ptr::null_mut();
            let mut tipo = 0;
            if inf.isState == 1 {
                let r = WlanQueryInterface(h, g, wlan_intf_opcode_current_connection, std::ptr::null(), &mut tam, &mut dato, &mut tipo);
                if r == ACCESO_DENEGADO {
                    out.sin_permiso = true;
                }
                if r == 0 && !dato.is_null() {
                    let c = &*(dato as *const WLAN_CONNECTION_ATTRIBUTES);
                    let a = &c.wlanAssociationAttributes;
                    let ssid = String::from_utf8_lossy(&a.dot11Ssid.ucSSID[..(a.dot11Ssid.uSSIDLength as usize).min(32)]).to_string();
                    let perfil = String::from_utf16_lossy(&c.strProfileName[..c.strProfileName.iter().position(|&x| x == 0).unwrap_or(0)]);
                    let mut w = Wifi {
                        ssid,
                        perfil,
                        bssid: mac(&a.dot11Bssid),
                        senal: a.wlanSignalQuality,
                        rx_mbps: a.ulRxRate as f64 / 1000.0,
                        tx_mbps: a.ulTxRate as f64 / 1000.0,
                        radio: radio(a.dot11PhyType).into(),
                        descripcion: descripcion.clone(),
                        principal: local.and_then(|l| l.guid).is_some_and(|lg| lg == guid_bytes(g)),
                        ..Default::default()
                    };
                    // Sin permiso de ubicación, Windows da el SSID y el BSSID vacíos.
                    if w.ssid.is_empty() && a.dot11Bssid.iter().all(|&b| b == 0) {
                        out.sin_permiso = true;
                    }
                    WlanFreeMemory(dato);
                    dato = std::ptr::null_mut();
                    if WlanQueryInterface(h, g, wlan_intf_opcode_channel_number, std::ptr::null(), &mut tam, &mut dato, &mut tipo) == 0 && !dato.is_null() {
                        w.canal = *(dato as *const u32);
                        w.banda = banda_de_canal(w.canal).into();
                        WlanFreeMemory(dato);
                        dato = std::ptr::null_mut();
                    }
                    if WlanQueryInterface(h, g, wlan_intf_opcode_rssi, std::ptr::null(), &mut tam, &mut dato, &mut tipo) == 0 && !dato.is_null() {
                        w.rssi = Some(*(dato as *const i32));
                        WlanFreeMemory(dato);
                    }
                    out.wifi = Some(w);
                }
            }
            let mut bss: *mut WLAN_BSS_LIST = std::ptr::null_mut();
            let r = WlanGetNetworkBssList(h, g, std::ptr::null(), dot11_BSS_type_any, 0, std::ptr::null(), &mut bss);
            if r == ACCESO_DENEGADO {
                out.sin_permiso = true;
            }
            if r == 0 && !bss.is_null() {
                let e = std::slice::from_raw_parts((*bss).wlanBssEntries.as_ptr(), (*bss).dwNumberOfItems as usize);
                let mia = out.wifi.as_ref().map(|w| w.bssid.clone());
                for b in e {
                    let (canal, banda) = canal_de(b.ulChCenterFrequency);
                    let bssid = mac(&b.dot11Bssid);
                    out.cercanas.push(Cercana {
                        ssid: String::from_utf8_lossy(&b.dot11Ssid.ucSSID[..(b.dot11Ssid.uSSIDLength as usize).min(32)]).to_string(),
                        tuya: mia.as_deref() == Some(bssid.as_str()),
                        bssid,
                        canal,
                        banda: banda.into(),
                        senal: b.uLinkQuality,
                        rssi: b.lRssi,
                    });
                }
                WlanFreeMemory(bss as _);
            }
        }
        WlanFreeMemory(lista as _);
        WlanCloseHandle(h, std::ptr::null());
    }
    out.cercanas.sort_by(|a, b| b.rssi.cmp(&a.rssi));
    out
}

#[cfg(not(windows))]
pub fn wifi(_local: Option<&Local>, _escanear: bool) -> WifiEstado {
    WifiEstado::default()
}

/* ---------- dispositivos ---------- */

/// Lo que se sabe de un dispositivo tras un barrido (sin lo que pones a mano).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Visto {
    pub mac: String,
    pub ip: String,
    pub nombre: Option<String>,
    pub fabricante: Option<String>,
    /// Servicios que anuncia por mDNS (`_ipp._tcp`, `_googlecast._tcp`…), separados por espacios.
    pub servicios: String,
    pub modelo: Option<String>,
    /// Tipo de dispositivo UPnP (`urn:schemas-upnp-org:device:MediaRenderer:1`…).
    pub tipo_upnp: Option<String>,
    /// MAC aleatoria (administrada localmente): móviles, tablets y portátiles modernos.
    pub privado: bool,
    /// MAC del repetidor por el que se conecta (None si llega directo al router).
    pub via: Option<String>,
}

pub fn es_privada(mac: &str) -> bool {
    u8::from_str_radix(mac.get(0..2).unwrap_or("00"), 16).is_ok_and(|b| b & 0x02 != 0)
}

/// Direcciones de la red local (sin la de red ni la de difusión); como mucho una /22.
pub fn rango(local: &Local) -> Vec<Ipv4Addr> {
    let Ok(ip) = local.ip.parse::<Ipv4Addr>() else { return vec![] };
    let pre = local.prefijo.clamp(22, 30) as u32;
    let mask = u32::MAX << (32 - pre);
    let base = u32::from(ip) & mask;
    let n = 1u32 << (32 - pre);
    (1..n - 1).map(|i| Ipv4Addr::from(base + i)).filter(|a| *a != ip).collect()
}

/// Un ping corto a cada dirección (en paralelo) para que todos salgan en la tabla ARP.
pub fn despertar(dirs: &[Ipv4Addr]) {
    let trozos: Vec<Vec<Ipv4Addr>> = dirs.chunks(dirs.len().div_ceil(48).max(1)).map(|c| c.to_vec()).collect();
    let hilos: Vec<_> = trozos
        .into_iter()
        .map(|c| std::thread::spawn(move || for a in c { let _ = ping(a, 350); }))
        .collect();
    for h in hilos {
        let _ = h.join();
    }
}

/// Tabla ARP de la interfaz: IP → MAC.
#[cfg(windows)]
pub fn arp(local: &Local) -> Vec<(Ipv4Addr, String)> {
    let dentro: std::collections::HashSet<Ipv4Addr> = rango(local).into_iter().collect();
    let mut out = Vec::new();
    unsafe {
        let mut t: *mut MIB_IPNET_TABLE2 = std::ptr::null_mut();
        if GetIpNetTable2(AF_INET, &mut t) != 0 || t.is_null() {
            return out;
        }
        for r in std::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize) {
            // 2 sondeo · 3 retraso · 4 caducada · 5 alcanzable (sin las fijas de difusión).
            if r.InterfaceIndex != local.indice || !(2..=5).contains(&r.State) || r.PhysicalAddressLength != 6 {
                continue;
            }
            let m = &r.PhysicalAddress[..6];
            if m.iter().all(|&b| b == 0) || m.iter().all(|&b| b == 0xff) {
                continue;
            }
            if let Some(ip) = ipv4(&r.Address).filter(|a| dentro.contains(a) || a.to_string() == local.puerta) {
                out.push((ip, mac(m)));
            }
        }
        FreeMibTable(t as _);
    }
    out
}

#[cfg(not(windows))]
pub fn arp(_local: &Local) -> Vec<(Ipv4Addr, String)> {
    vec![]
}

/// Nombre por resolución inversa (NetBIOS, LLMNR, mDNS o el DNS del router).
#[cfg(windows)]
pub fn nombre_de(ip: Ipv4Addr) -> Option<String> {
    use windows_sys::Win32::Networking::WinSock::*;
    unsafe {
        let mut wsa: WSADATA = std::mem::zeroed();
        WSAStartup(0x0202, &mut wsa);
        let mut sa: SOCKADDR_IN = std::mem::zeroed();
        sa.sin_family = AF_INET;
        sa.sin_addr.S_un.S_addr = u32::from_ne_bytes(ip.octets());
        let mut buf = [0u16; 1025];
        let r = GetNameInfoW(&sa as *const _ as *const SOCKADDR, std::mem::size_of::<SOCKADDR_IN>() as i32, buf.as_mut_ptr(), buf.len() as u32, std::ptr::null_mut(), 0, NI_NAMEREQD as i32);
        if r != 0 {
            return None;
        }
        let s = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]);
        limpiar_nombre(&s)
    }
}

#[cfg(not(windows))]
pub fn nombre_de(_ip: Ipv4Addr) -> Option<String> {
    None
}

/// Quita el dominio (`.home`, `.local`, `.lan`…) y descarta nombres que son una IP.
pub fn limpiar_nombre(s: &str) -> Option<String> {
    let s = s.trim().trim_end_matches('.');
    if s.is_empty() || s.parse::<Ipv4Addr>().is_ok() {
        return None;
    }
    let corto = s.split('.').next().unwrap_or(s);
    (!corto.is_empty()).then(|| corto.to_string())
}

/* ---------- mDNS ---------- */

pub const SERVICIOS_MDNS: &[&str] = &[
    "_googlecast._tcp.local", "_airplay._tcp.local", "_raop._tcp.local", "_ipp._tcp.local", "_printer._tcp.local",
    "_pdl-datastream._tcp.local", "_hap._tcp.local", "_spotify-connect._tcp.local", "_device-info._tcp.local",
    "_smb._tcp.local", "_companion-link._tcp.local", "_sonos._tcp.local", "_amzn-wplay._tcp.local", "_androidtvremote2._tcp.local",
    "_homekit._tcp.local", "_matter._tcp.local", "_workstation._tcp.local", "_rdlink._tcp.local", "_sleep-proxy._udp.local",
];

fn nombre_dns(n: &str, out: &mut Vec<u8>) {
    for l in n.split('.').filter(|l| !l.is_empty()) {
        out.push(l.len() as u8);
        out.extend_from_slice(l.as_bytes());
    }
    out.push(0);
}

/// Consulta PTR de varios servicios en un paquete (respuesta por unicast: bit QU).
pub fn consulta_mdns(servicios: &[&str]) -> Vec<u8> {
    let mut p = vec![0, 0, 0, 0, 0, servicios.len() as u8, 0, 0, 0, 0, 0, 0];
    for s in servicios {
        nombre_dns(s, &mut p);
        p.extend_from_slice(&[0, 12, 0x80, 1]);
    }
    p
}

fn leer_nombre(p: &[u8], mut i: usize) -> Option<(String, usize)> {
    let mut partes = Vec::new();
    let mut fin = None;
    let mut saltos = 0;
    loop {
        let l = *p.get(i)? as usize;
        if l == 0 {
            i += 1;
            break;
        }
        if l & 0xc0 == 0xc0 {
            let o = ((l & 0x3f) << 8) | *p.get(i + 1)? as usize;
            if fin.is_none() {
                fin = Some(i + 2);
            }
            saltos += 1;
            if saltos > 20 {
                return None;
            }
            i = o;
            continue;
        }
        partes.push(String::from_utf8_lossy(p.get(i + 1..i + 1 + l)?).to_string());
        i += 1 + l;
    }
    Some((partes.join("."), fin.unwrap_or(i)))
}

/// Lo que dice una respuesta mDNS: servicios (PTR), nombres de instancia y claves TXT útiles.
#[derive(Default, Debug, Clone)]
pub struct Anuncio {
    pub servicios: Vec<String>,
    pub instancias: Vec<String>,
    pub txt: HashMap<String, String>,
}

pub fn leer_mdns(p: &[u8]) -> Option<Anuncio> {
    if p.len() < 12 {
        return None;
    }
    let qd = u16::from_be_bytes([p[4], p[5]]) as usize;
    let rr = (u16::from_be_bytes([p[6], p[7]]) + u16::from_be_bytes([p[8], p[9]]) + u16::from_be_bytes([p[10], p[11]])) as usize;
    let mut i = 12;
    for _ in 0..qd {
        let (_, j) = leer_nombre(p, i)?;
        i = j + 4;
    }
    let mut a = Anuncio::default();
    for _ in 0..rr {
        let (dueño, j) = leer_nombre(p, i)?;
        let tipo = u16::from_be_bytes([*p.get(j)?, *p.get(j + 1)?]);
        let len = u16::from_be_bytes([*p.get(j + 8)?, *p.get(j + 9)?]) as usize;
        let d = j + 10;
        p.get(d..d + len)?;
        match tipo {
            12 => {
                if let Some((dest, _)) = leer_nombre(p, d) {
                    let serv = dueño.trim_end_matches(".local").to_string();
                    if !a.servicios.contains(&serv) {
                        a.servicios.push(serv.clone());
                    }
                    let inst = dest.strip_suffix(&format!(".{dueño}")).unwrap_or(&dest).to_string();
                    if !inst.is_empty() && !a.instancias.contains(&inst) {
                        a.instancias.push(inst);
                    }
                }
            }
            16 => {
                let mut k = d;
                while k < d + len {
                    let l = p[k] as usize;
                    if let Some(kv) = p.get(k + 1..k + 1 + l) {
                        let s = String::from_utf8_lossy(kv);
                        if let Some((c, v)) = s.split_once('=') {
                            let c = c.to_ascii_lowercase();
                            if matches!(c.as_str(), "fn" | "md" | "model" | "ty" | "usb_mfg" | "usb_mdl" | "mfg" | "manufacturer") && !v.is_empty() {
                                a.txt.entry(c).or_insert_with(|| v.to_string());
                            }
                        }
                    }
                    k += 1 + l;
                }
            }
            _ => {}
        }
        i = d + len;
    }
    Some(a)
}

/// Pregunta por mDNS y junta lo que contesta cada IP en `espera`.
pub fn mdns(desde: Ipv4Addr, espera: Duration) -> HashMap<Ipv4Addr, Anuncio> {
    let mut out: HashMap<Ipv4Addr, Anuncio> = HashMap::new();
    let Ok(s) = UdpSocket::bind(SocketAddrV4::new(desde, 0)) else { return out };
    let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
    let destino = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    for trozo in SERVICIOS_MDNS.chunks(10) {
        let _ = s.send_to(&consulta_mdns(trozo), destino);
    }
    let fin = Instant::now() + espera;
    let mut buf = [0u8; 9000];
    while Instant::now() < fin {
        if let Ok((n, std::net::SocketAddr::V4(de))) = s.recv_from(&mut buf) {
            if let Some(a) = leer_mdns(&buf[..n]) {
                let e = out.entry(*de.ip()).or_default();
                for x in a.servicios {
                    if !e.servicios.contains(&x) {
                        e.servicios.push(x);
                    }
                }
                for x in a.instancias {
                    if !e.instancias.contains(&x) {
                        e.instancias.push(x);
                    }
                }
                for (k, v) in a.txt {
                    e.txt.entry(k).or_insert(v);
                }
            }
        }
    }
    out
}

/* ---------- SSDP / UPnP ---------- */

#[derive(Default, Debug, Clone)]
pub struct Ssdp {
    pub location: Option<String>,
    pub st: Vec<String>,
    pub server: Option<String>,
}

pub fn ssdp(desde: Ipv4Addr, espera: Duration) -> HashMap<Ipv4Addr, Ssdp> {
    let mut out: HashMap<Ipv4Addr, Ssdp> = HashMap::new();
    let Ok(s) = UdpSocket::bind(SocketAddrV4::new(desde, 0)) else { return out };
    let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
    let destino = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
    for st in ["ssdp:all", "urn:schemas-upnp-org:device:InternetGatewayDevice:1"] {
        let m = format!("M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {st}\r\n\r\n");
        let _ = s.send_to(m.as_bytes(), destino);
    }
    let fin = Instant::now() + espera;
    let mut buf = [0u8; 4096];
    while Instant::now() < fin {
        if let Ok((n, std::net::SocketAddr::V4(de))) = s.recv_from(&mut buf) {
            let txt = String::from_utf8_lossy(&buf[..n]);
            let e = out.entry(*de.ip()).or_default();
            for l in txt.lines() {
                let Some((k, v)) = l.split_once(':') else { continue };
                let v = v.trim().to_string();
                match k.trim().to_ascii_lowercase().as_str() {
                    "location" if e.location.is_none() => e.location = Some(v),
                    "st" | "nt" if !e.st.contains(&v) => e.st.push(v),
                    "server" if e.server.is_none() => e.server = Some(v),
                    _ => {}
                }
            }
        }
    }
    out
}

/// Primer valor de una etiqueta XML (sin espacio de nombres).
pub fn etiqueta(xml: &str, nombre: &str) -> Option<String> {
    let a = format!("<{nombre}>");
    let i = xml.find(&a)? + a.len();
    let j = xml[i..].find(&format!("</{nombre}>"))? + i;
    let v = xml[i..j].trim().replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'");
    (!v.is_empty()).then_some(v)
}

#[derive(Default, Debug, Clone)]
pub struct Descripcion {
    pub nombre: Option<String>,
    pub fabricante: Option<String>,
    pub modelo: Option<String>,
    pub tipo: Option<String>,
    pub xml: String,
}

/// La descripción UPnP de un dispositivo, solo si está en la misma IP que contestó.
pub async fn descripcion(cliente: &reqwest::Client, ip: Ipv4Addr, location: &str) -> Option<Descripcion> {
    let u: reqwest::Url = location.parse().ok()?;
    if u.scheme() != "http" || u.host_str()? != ip.to_string() {
        return None;
    }
    let xml = cliente.get(u).send().await.ok()?.text().await.ok()?;
    let xml: String = xml.chars().take(200_000).collect();
    Some(Descripcion {
        nombre: etiqueta(&xml, "friendlyName"),
        fabricante: etiqueta(&xml, "manufacturer"),
        modelo: etiqueta(&xml, "modelName"),
        tipo: etiqueta(&xml, "deviceType"),
        xml,
    })
}

/// Lo que el router cuenta por UPnP IGD (solo lectura).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Router {
    pub nombre: Option<String>,
    pub fabricante: Option<String>,
    pub modelo: Option<String>,
    pub estado: Option<String>,
    pub encendido_s: Option<u64>,
    pub ip_publica: Option<String>,
    pub recibidos: Option<u64>,
    pub enviados: Option<u64>,
    pub bajada_max: Option<u64>,
    pub subida_max: Option<u64>,
    pub leido: String,
}

/// URL de control de un servicio en la descripción.
fn control(xml: &str, servicio: &str, base: &reqwest::Url) -> Option<reqwest::Url> {
    let i = xml.find(servicio)?;
    let resto = &xml[i..];
    let fin = resto.find("</service>").unwrap_or(resto.len());
    let c = etiqueta(&resto[..fin], "controlURL")?;
    base.join(&c).ok()
}

async fn soap(cliente: &reqwest::Client, url: &reqwest::Url, servicio: &str, accion: &str) -> Option<String> {
    let cuerpo = format!(
        "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{accion} xmlns:u=\"{servicio}\"/></s:Body></s:Envelope>"
    );
    let r = cliente
        .post(url.clone())
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", format!("\"{servicio}#{accion}\""))
        .body(cuerpo)
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.text().await.ok()
}

/// Lee el router por UPnP IGD a partir de su descripción.
pub async fn router_upnp(cliente: &reqwest::Client, location: &str, d: &Descripcion) -> Option<Router> {
    let base: reqwest::Url = location.parse().ok()?;
    let base = etiqueta(&d.xml, "URLBase").and_then(|b| b.parse().ok()).unwrap_or(base);
    let mut r = Router {
        nombre: d.nombre.clone(),
        fabricante: d.fabricante.clone(),
        modelo: d.modelo.clone(),
        leido: crate::gmail::utc(chrono::Utc::now()),
        ..Default::default()
    };
    for serv in ["urn:schemas-upnp-org:service:WANIPConnection:1", "urn:schemas-upnp-org:service:WANIPConnection:2", "urn:schemas-upnp-org:service:WANPPPConnection:1"] {
        if let Some(u) = control(&d.xml, serv, &base) {
            if let Some(x) = soap(cliente, &u, serv, "GetStatusInfo").await {
                r.estado = etiqueta(&x, "NewConnectionStatus");
                r.encendido_s = etiqueta(&x, "NewUptime").and_then(|v| v.parse().ok());
            }
            if let Some(x) = soap(cliente, &u, serv, "GetExternalIPAddress").await {
                r.ip_publica = etiqueta(&x, "NewExternalIPAddress");
            }
            break;
        }
    }
    let ci = "urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1";
    if let Some(u) = control(&d.xml, ci, &base) {
        if let Some(x) = soap(cliente, &u, ci, "GetTotalBytesReceived").await {
            r.recibidos = etiqueta(&x, "NewTotalBytesReceived").and_then(|v| v.parse().ok());
        }
        if let Some(x) = soap(cliente, &u, ci, "GetTotalBytesSent").await {
            r.enviados = etiqueta(&x, "NewTotalBytesSent").and_then(|v| v.parse().ok());
        }
        if let Some(x) = soap(cliente, &u, ci, "GetCommonLinkProperties").await {
            r.bajada_max = etiqueta(&x, "NewLayer1DownstreamMaxBitRate").and_then(|v| v.parse().ok());
            r.subida_max = etiqueta(&x, "NewLayer1UpstreamMaxBitRate").and_then(|v| v.parse().ok());
        }
    }
    Some(r)
}

/* ---------- fabricantes (tabla OUI del IEEE) ---------- */

pub const OUI_URL: &str = "https://standards-oui.ieee.org/oui/oui.csv";

/// Del CSV del IEEE a líneas `AABBCC\tFabricante` (unos 1,5 MB).
pub fn compactar_oui(csv: &str) -> String {
    let mut out = String::new();
    for l in csv.lines().skip(1) {
        // Registry,Assignment,Organization Name,Organization Address
        let mut c = l.splitn(3, ',');
        let (_, Some(a), Some(resto)) = (c.next(), c.next(), c.next()) else { continue };
        let nombre = if let Some(r) = resto.strip_prefix('"') { r.split('"').next().unwrap_or("") } else { resto.split(',').next().unwrap_or("") };
        if a.len() == 6 && !nombre.trim().is_empty() {
            out.push_str(a);
            out.push('\t');
            out.push_str(nombre.trim());
            out.push('\n');
        }
    }
    out
}

pub fn cargar_oui(txt: &str) -> HashMap<String, String> {
    txt.lines().filter_map(|l| l.split_once('\t')).map(|(a, n)| (a.to_ascii_uppercase(), n.to_string())).collect()
}

pub fn fabricante(oui: &HashMap<String, String>, mac: &str) -> Option<String> {
    let k: String = mac.chars().filter(|c| c.is_ascii_hexdigit()).take(6).collect::<String>().to_ascii_uppercase();
    oui.get(&k).map(|n| abreviar_fabricante(n))
}

/// «Samsung Electronics Co.,Ltd» → «Samsung Electronics».
pub fn abreviar_fabricante(n: &str) -> String {
    let mut s = n.trim().to_string();
    for suf in [" Co.,Ltd.", " Co.,Ltd", " Co., Ltd.", " Co., Ltd", ", Inc.", " Inc.", " Inc", " Corporation", " Corp.", " Ltd.", " Ltd", " GmbH", " S.A.", " LLC", " Limited", " Technologies", " Technology"] {
        if let Some(x) = s.strip_suffix(suf) {
            s = x.trim_end_matches(',').trim().to_string();
        }
    }
    s
}

/* ---------- barrido completo ---------- */

/// Barrido: despierta la red, lee la tabla ARP y pregunta nombres por mDNS, SSDP/UPnP y DNS.
pub async fn barrer(local: &Local, oui: &HashMap<String, String>, clientes: &[crate::router::Cliente]) -> (Vec<Visto>, Option<Router>) {
    let l = local.clone();
    let desde: Ipv4Addr = local.ip.parse().unwrap_or(Ipv4Addr::UNSPECIFIED);
    // mDNS y SSDP a la vez que los pings.
    let h_mdns = tokio::task::spawn_blocking(move || mdns(desde, Duration::from_secs(3)));
    let h_ssdp = tokio::task::spawn_blocking(move || ssdp(desde, Duration::from_secs(3)));
    let tabla = tokio::task::spawn_blocking(move || {
        despertar(&rango(&l));
        arp(&l)
    })
    .await
    .unwrap_or_default();
    let anuncios = h_mdns.await.unwrap_or_default();
    let respuestas = h_ssdp.await.unwrap_or_default();

    let ips: Vec<Ipv4Addr> = tabla.iter().map(|x| x.0).collect();
    let nombres: HashMap<Ipv4Addr, String> = tokio::task::spawn_blocking(move || {
        let hilos: Vec<_> = ips.into_iter().map(|ip| std::thread::spawn(move || (ip, nombre_de(ip)))).collect();
        hilos.into_iter().filter_map(|h| h.join().ok()).filter_map(|(ip, n)| n.map(|n| (ip, n))).collect()
    })
    .await
    .unwrap_or_default();

    let cliente = reqwest::Client::builder().timeout(Duration::from_secs(3)).build().ok();
    let mut descs: HashMap<Ipv4Addr, (String, Descripcion)> = HashMap::new();
    if let Some(c) = &cliente {
        for (ip, s) in &respuestas {
            if let Some(loc) = &s.location {
                if let Some(d) = descripcion(c, *ip, loc).await {
                    descs.insert(*ip, (loc.clone(), d));
                }
            }
        }
    }
    let puerta: Option<Ipv4Addr> = local.puerta.parse().ok();
    let mut router = None;
    if let (Some(c), Some(g)) = (&cliente, puerta) {
        if let Some((loc, d)) = descs.get(&g) {
            if d.xml.contains("WANIPConnection") || d.xml.contains("WANPPPConnection") || d.xml.contains("InternetGatewayDevice") {
                router = router_upnp(c, loc, d).await;
            }
        }
    }

    // Un repetidor Wi-Fi contesta con su propia MAC por todo lo que cuelga de él: si una MAC sale
    // en varias IP, cada una es un aparato distinto. El repetidor es la IP que el router conoce con
    // esa misma MAC o, si no, la única que tiene panel web; lo demás cuelga de él (`via`) y lleva
    // la MAC real que da el router por su IP o, sin ella, «mac@ip».
    let mut grupos: HashMap<String, Vec<Ipv4Addr>> = HashMap::new();
    for (ip, m) in &tabla {
        grupos.entry(m.clone()).or_default().push(*ip);
    }
    grupos.retain(|_, ips| ips.len() > 1);
    let del_router = |ip: Ipv4Addr| clientes.iter().find(|c| c.ip == ip.to_string());
    let mut repetidores: HashMap<String, Ipv4Addr> = HashMap::new();
    for (m, ips) in &grupos {
        let rep = match ips.iter().find(|ip| del_router(**ip).is_some_and(|c| &c.mac == m)) {
            Some(ip) => Some(*ip),
            None => {
                let ips = ips.clone();
                let web: Vec<Ipv4Addr> = tokio::task::spawn_blocking(move || {
                    ips.into_iter()
                        .map(|ip| std::thread::spawn(move || (ip, std::net::TcpStream::connect_timeout(&(ip, 80).into(), Duration::from_millis(600)).is_ok())))
                        .filter_map(|h| h.join().ok())
                        .filter(|x| x.1)
                        .map(|x| x.0)
                        .collect()
                })
                .await
                .unwrap_or_default();
                (web.len() == 1).then(|| web[0])
            }
        };
        if let Some(ip) = rep {
            repetidores.insert(m.clone(), ip);
        }
    }
    let en_arp: std::collections::HashSet<String> = tabla.iter().map(|x| x.1.clone()).collect();
    let mut vistos = Vec::new();
    for (ip, m) in tabla {
        let compartida = grupos.contains_key(&m);
        let es_repetidor = repetidores.get(&m) == Some(&ip);
        let cli = del_router(ip);
        // MAC real de lo que va por el repetidor (si el router la da y no es la de otro aparato).
        let real = cli.filter(|c| compartida && !es_repetidor && c.mac != m && !en_arp.contains(&c.mac)).map(|c| c.mac.clone());
        let propia = real.clone().unwrap_or_else(|| m.clone());
        let nombre_router = cli.filter(|c| c.mac == propia || es_repetidor).and_then(|c| c.nombre.clone());
        let via = (compartida && !es_repetidor).then(|| m.clone());
        let a = anuncios.get(&ip);
        let d = descs.get(&ip).map(|x| &x.1);
        let txt = |k: &str| a.and_then(|a| a.txt.get(k).cloned());
        let nombre = txt("fn")
            .or_else(|| d.and_then(|d| d.nombre.clone()))
            .or_else(|| a.and_then(|a| a.instancias.iter().find(|i| !i.contains('@')).cloned()))
            .or_else(|| nombres.get(&ip).cloned())
            .or(nombre_router);
        let modelo = txt("md").or_else(|| txt("model")).or_else(|| txt("ty")).or_else(|| d.and_then(|d| d.modelo.clone()))
            .filter(|m| m.chars().any(char::is_alphabetic));
        let fab = d
            .and_then(|d| d.fabricante.clone())
            .or_else(|| txt("usb_mfg").or_else(|| txt("mfg")).or_else(|| txt("manufacturer")))
            .or_else(|| if compartida && real.is_none() { None } else { fabricante(oui, &propia) });
        vistos.push(Visto {
            privado: (!compartida || real.is_some()) && es_privada(&propia),
            ip: ip.to_string(),
            nombre,
            fabricante: fab,
            servicios: a.map(|a| a.servicios.join(" ")).unwrap_or_default(),
            modelo,
            tipo_upnp: d.and_then(|d| d.tipo.clone()),
            mac: if real.is_some() || !compartida || es_repetidor { propia } else { format!("{m}@{ip}") },
            via,
        });
    }
    (vistos, router)
}

/* ---------- prueba de velocidad ---------- */

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Velocidad {
    pub bajada_mbps: f64,
    pub subida_mbps: f64,
    pub reposo_ms: Option<f64>,
    pub carga_ms: Option<f64>,
    pub ts: String,
}

/// Prueba contra los servidores públicos de Cloudflare (unos 35 MB), midiendo la latencia
/// al router con la línea cargada para ver si hay cola (bufferbloat).
pub async fn velocidad(puerta: Option<Ipv4Addr>) -> Result<Velocidad, String> {
    let cliente = reqwest::Client::builder().timeout(Duration::from_secs(60)).build().map_err(|e| e.to_string())?;
    let reposo = tokio::task::spawn_blocking(move || {
        let mut v: Vec<f64> = (0..5).filter_map(|_| puerta.and_then(|g| ping(g, 1000))).collect();
        mediana(&mut v)
    })
    .await
    .map_err(|e| e.to_string())?;

    let midiendo = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let m2 = midiendo.clone();
    let h_carga = tokio::task::spawn_blocking(move || {
        let mut v = Vec::new();
        while m2.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(ms) = puerta.and_then(|g| ping(g, 1000)) {
                v.push(ms);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        mediana(&mut v)
    });

    let bytes_bajada: u64 = 25_000_000;
    let t0 = Instant::now();
    let r = cliente
        .get(format!("https://speed.cloudflare.com/__down?bytes={bytes_bajada}"))
        .send()
        .await
        .map_err(|e| format!("No se pudo hacer la prueba de bajada: {e}"))?;
    let b = r.bytes().await.map_err(|e| e.to_string())?;
    let bajada = b.len() as f64 * 8.0 / t0.elapsed().as_secs_f64() / 1e6;

    let cuerpo = vec![0u8; 10_000_000];
    let t1 = Instant::now();
    cliente
        .post("https://speed.cloudflare.com/__up")
        .body(cuerpo)
        .send()
        .await
        .map_err(|e| format!("No se pudo hacer la prueba de subida: {e}"))?;
    let subida = 10_000_000.0 * 8.0 / t1.elapsed().as_secs_f64() / 1e6;

    midiendo.store(false, std::sync::atomic::Ordering::Relaxed);
    let carga = h_carga.await.map_err(|e| e.to_string())?;
    Ok(Velocidad { bajada_mbps: bajada, subida_mbps: subida, reposo_ms: reposo, carga_ms: carga, ts: crate::gmail::utc(chrono::Utc::now()) })
}

/* ---------- arreglos en este PC ---------- */

/// Arreglos posibles. Los de administrador piden permiso a Windows cada vez.
pub fn necesita_admin(accion: &str) -> Option<bool> {
    match accion {
        "dns_cache" | "renovar" | "reconectar" => Some(false),
        "adaptador" | "dns_rapido" | "dns_auto" | "ahorro" | "winsock" => Some(true),
        _ => None,
    }
}

/// Escapa un texto para meterlo entre comillas simples de PowerShell.
fn ps(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Script de PowerShell de cada arreglo.
pub fn script(accion: &str, local: &Local, wifi: Option<&Wifi>) -> Option<String> {
    let alias = ps(&local.alias);
    Some(match accion {
        "dns_cache" => "Clear-DnsClientCache".into(),
        "renovar" => format!("ipconfig /renew {alias} | Out-Null"),
        "reconectar" => {
            let w = wifi?;
            format!("netsh wlan disconnect interface={alias} | Out-Null; Start-Sleep -Seconds 2; netsh wlan connect name={} interface={alias} | Out-Null", ps(&w.perfil))
        }
        "adaptador" => format!("Restart-NetAdapter -Name {alias} -Confirm:$false"),
        "dns_rapido" => format!("Set-DnsClientServerAddress -InterfaceAlias {alias} -ServerAddresses ('1.1.1.1','1.0.0.1')"),
        "dns_auto" => format!("Set-DnsClientServerAddress -InterfaceAlias {alias} -ResetServerAddresses"),
        "ahorro" => format!("Disable-NetAdapterPowerManagement -Name {alias} -NoRestart -Confirm:$false"),
        "winsock" => "netsh winsock reset | Out-Null".into(),
        _ => return None,
    })
}

fn codificado(s: &str) -> String {
    use base64_lite::encode;
    let utf16: Vec<u8> = s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    encode(&utf16)
}

/// Ejecuta el script; con `admin`, Windows pide permiso (si lo cancelas, falla).
pub fn ejecutar(s: &str, admin: bool) -> Result<(), String> {
    let mut c = std::process::Command::new("powershell");
    c.arg("-NoProfile").arg("-NonInteractive").arg("-ExecutionPolicy").arg("Bypass");
    if admin {
        let interior = codificado(&format!("$ErrorActionPreference='Stop'; {s}"));
        c.arg("-Command").arg(format!(
            "$p = Start-Process powershell -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-EncodedCommand','{interior}'; exit $p.ExitCode"
        ));
    } else {
        c.arg("-EncodedCommand").arg(codificado(&format!("$ErrorActionPreference='Stop'; {s}")));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let o = c.output().map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&o.stderr);
        if admin && (err.contains("cancel") || err.contains("cancelad")) {
            Err("Cancelado en el aviso de Windows.".into())
        } else if admin {
            Err("Windows no lo permitió o se canceló.".into())
        } else {
            Err(err.lines().find(|l| !l.trim().is_empty()).unwrap_or("Falló.").chars().take(200).collect())
        }
    }
}

/// Base64 mínimo (para -EncodedCommand), sin dependencias.
mod base64_lite {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    pub fn encode(b: &[u8]) -> String {
        let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= c.len() {
                    s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canales_por_frecuencia() {
        assert_eq!(canal_de(2_412_000), (1, "2,4 GHz"));
        assert_eq!(canal_de(2_437_000), (6, "2,4 GHz"));
        assert_eq!(canal_de(5_180_000), (36, "5 GHz"));
        assert_eq!(canal_de(5_955_000), (1, "6 GHz"));
    }

    #[test]
    fn mac_privada() {
        assert!(es_privada("da:a1:19:00:00:01"));
        assert!(!es_privada("50:42:89:56:34:49"));
    }

    #[test]
    fn rango_de_una_24() {
        let l = Local { ip: "192.168.1.139".into(), prefijo: 24, ..Default::default() };
        let r = rango(&l);
        assert_eq!(r.len(), 253);
        assert_eq!(r[0], Ipv4Addr::new(192, 168, 1, 1));
        assert!(!r.contains(&Ipv4Addr::new(192, 168, 1, 139)));
    }

    #[test]
    fn nombres_limpios() {
        assert_eq!(limpiar_nombre("DESKTOP-ABC.home."), Some("DESKTOP-ABC".into()));
        assert_eq!(limpiar_nombre("192.168.1.4"), None);
    }

    #[test]
    fn oui_compacto() {
        let csv = "Registry,Assignment,Organization Name,Organization Address\nMA-L,504289,\"Zhejiang Dahua Technology Co., Ltd.\",\"No.1199\"\nMA-L,F4F5D8,Google Inc.,1600 Amphitheatre\n";
        let t = cargar_oui(&compactar_oui(csv));
        assert_eq!(fabricante(&t, "f4:f5:d8:00:11:22").as_deref(), Some("Google"));
        assert_eq!(fabricante(&t, "50:42:89:56:34:49").as_deref(), Some("Zhejiang Dahua"));
    }

    #[test]
    fn mdns_ida_y_vuelta() {
        // Respuesta con un PTR comprimido y un TXT con fn=.
        let mut p = vec![0, 0, 0x84, 0, 0, 0, 0, 2, 0, 0, 0, 0];
        let serv = p.len();
        nombre_dns("_googlecast._tcp.local", &mut p);
        p.extend_from_slice(&[0, 12, 0, 1, 0, 0, 0, 120]);
        let mut d = vec![4];
        d.extend_from_slice(b"Nest");
        d.extend_from_slice(&[0xc0, serv as u8]);
        p.extend_from_slice(&(d.len() as u16).to_be_bytes());
        let inst = p.len();
        p.extend_from_slice(&d);
        p.extend_from_slice(&[0xc0, inst as u8, 0, 16, 0, 1, 0, 0, 0, 120]);
        let t = b"\x0efn=Cocina mini";
        p.extend_from_slice(&(t.len() as u16).to_be_bytes());
        p.extend_from_slice(t);
        let a = leer_mdns(&p).unwrap();
        assert_eq!(a.servicios, vec!["_googlecast._tcp"]);
        assert_eq!(a.instancias, vec!["Nest"]);
        assert_eq!(a.txt.get("fn").map(String::as_str), Some("Cocina mini"));
    }

    #[test]
    fn base64_y_comillas() {
        assert_eq!(base64_lite::encode(b"hola"), "aG9sYQ==");
        assert_eq!(ps("Wi-Fi 'casa'"), "'Wi-Fi ''casa'''");
    }

    /// Lectura real de la red: `cargo test red_real -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn red_real() {
        let l = local().expect("sin red");
        println!("local: {} {} /{} puerta {}", l.alias, l.ip, l.prefijo, l.puerta);
        let w = wifi(Some(&l), false);
        println!("wifi: adaptador={} sin_permiso={} {:?}", w.adaptador, w.sin_permiso, w.wifi.as_ref().map(|w| (w.senal, w.canal, &w.banda, w.rx_mbps, w.principal)));
        println!("cercanas: {}", w.cercanas.len());
        println!("medida: {:?}", medir(&l));
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let (v, r) = rt.block_on(barrer(&l, &HashMap::new(), &[]));
        for x in &v {
            println!("{} {} via={:?} privado={} nombre={:?} fab={:?} serv={} modelo={:?} upnp={:?}", x.ip, x.mac, x.via, x.privado, x.nombre, x.fabricante, x.servicios, x.modelo, x.tipo_upnp);
        }
        println!("router: {r:?}");
    }
}
