//! Panel web del router ZTE H3600 (Digi) con la cuenta «user»: leer el Wi-Fi y cambiar, solo cuando
//! se pide, canal automático, ancho de canal, potencia y encendido de cada banda.
//!
//! Cómo habla el panel (V9.0.0P12_DIGI):
//! - Entrar: `GET ?_type=loginData&_tag=login_entry` da `sess_token` (JSON) y la cookie `SID`;
//!   `GET …login_token` da un número; `POST …login_entry` con `Password = sha256(clave + número)`,
//!   `Username`, `_sessionTOKEN` y `action=login`. Bien si responde `login_need_refresh`.
//! - Leer: antes de cada `menuData` hay que pedir su `menuView`, o responde `SessionTimeout`.
//! - Cambiar: `POST` del formulario con `IF_ACTION=Apply…&_sessionTOKEN=…` (el token sale de la página
//!   principal, `_sessionTmpToken`) y la cabecera `Check` = RSA PKCS#1 v1.5 (clave pública del panel)
//!   del sha256 en hexadecimal del cuerpo, en base64.
//! - Salir siempre al acabar: el panel admite pocas sesiones a la vez.

use std::collections::HashMap;
use std::time::Duration;

use base64::Engine;
use rsa::pkcs8::DecodePublicKey;
use sha2::{Digest, Sha256};

const CLAVE_PANEL: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAodPTerkUVCYmv28SOfRV
7UKHVujx/HjCUTAWy9l0L5H0JV0LfDudTdMNPEKloZsNam3YrtEnq6jqMLJV4ASb
1d6axmIgJ636wyTUS99gj4BKs6bQSTUSE8h/QkUYv4gEIt3saMS0pZpd90y6+B/9
hZxZE/RKU8e+zgRqp1/762TB7vcjtjOwXRDEL0w71Jk9i8VUQ59MR1Uj5E8X3WIc
fYSK5RWBkMhfaTRM6ozS9Bqhi40xlSOb3GBxCmliCifOJNLoO9kFoWgAIw5hkSIb
GH+4Csop9Uy8VvmmB+B3ubFLN35qIa5OG5+SDXn4L7FeAA5lRiGxRi8tsWrtew8w
nwIDAQAB
-----END PUBLIC KEY-----";

type Inst = HashMap<String, String>;

pub struct Sesion {
    cli: reqwest::Client,
    base: String,
}

fn hex_sha256(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Como `encodeURIComponent`.
fn uri(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Entidades XML, también las numéricas (el panel escribe los espacios como `&#32;`).
fn desescapar_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut resto = s;
    while let Some(i) = resto.find('&') {
        out.push_str(&resto[..i]);
        let tras = &resto[i..];
        let Some(fin) = tras.find(';').filter(|&f| f <= 10) else {
            out.push('&');
            resto = &tras[1..];
            continue;
        };
        let ent = &tras[1..fin];
        let c = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\x27'),
            "amp" => Some('&'),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match c {
            Some(c) => {
                out.push(c);
                resto = &tras[fin + 1..];
            }
            None => {
                out.push('&');
                resto = &tras[1..];
            }
        }
    }
    out.push_str(resto);
    out
}

/// Instancias de una respuesta `menuData` (todas las `<Instance>`, de cualquier grupo).
pub fn instancias(xml: &str) -> Vec<Inst> {
    let mut out = Vec::new();
    for trozo in xml.split("<Instance>").skip(1) {
        let cuerpo = trozo.split("</Instance>").next().unwrap_or("");
        let mut m = Inst::new();
        for par in cuerpo.split("<ParaName>").skip(1) {
            let Some((k, resto)) = par.split_once("</ParaName>") else { continue };
            let v = resto.split_once("<ParaValue>").and_then(|(_, r)| r.split_once("</ParaValue>")).map(|(v, _)| v).unwrap_or("");
            m.insert(k.trim().to_string(), desescapar_xml(v));
        }
        out.push(m);
    }
    out
}

fn error_xml(xml: &str) -> Option<String> {
    let e = xml.split_once("<IF_ERRORSTR>")?.1.split_once("</IF_ERRORSTR>")?.0;
    (e != "SUCC").then(|| e.to_string())
}

/// `_sessionTmpToken = "\x33\x30…"` de la página principal.
pub fn token_de_pagina(html: &str) -> Option<String> {
    let s = html.split_once("_sessionTmpToken = \"")?.1.split_once('"')?.0;
    let mut out = String::new();
    let mut it = s.split("\\x");
    out.push_str(it.next().unwrap_or(""));
    for p in it {
        let (h, resto) = p.split_at(p.len().min(2));
        out.push(u8::from_str_radix(h, 16).ok()? as char);
        out.push_str(resto);
    }
    (!out.is_empty()).then_some(out)
}

fn firma(cuerpo: &str) -> Result<String, String> {
    let clave = rsa::RsaPublicKey::from_public_key_pem(CLAVE_PANEL).map_err(|e| e.to_string())?;
    let mut rng = rand_core::OsRng;
    let cif = clave.encrypt(&mut rng, rsa::Pkcs1v15Encrypt, hex_sha256(cuerpo).as_bytes()).map_err(|e| e.to_string())?;
    Ok(base64::engine::general_purpose::STANDARD.encode(cif))
}

pub async fn entrar(host: &str, usuario: &str, clave: &str) -> Result<Sesion, String> {
    let cli = reqwest::Client::builder()
        .cookie_store(true)
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let base = format!("http://{host}/");
    let red = |e: reqwest::Error| format!("El router no responde: {e}");
    cli.get(&base).send().await.map_err(red)?;
    let j: serde_json::Value = cli.get(format!("{base}?_type=loginData&_tag=login_entry")).send().await.map_err(red)?.json().await.map_err(|_| "Este router no es un ZTE H3600 o su panel cambió.".to_string())?;
    let sess = j["sess_token"].as_str().unwrap_or("").to_string();
    if j["lockingTime"].as_i64().unwrap_or(0) > 0 {
        return Err(format!("El router tiene el acceso bloqueado {} s por intentos fallidos.", j["lockingTime"]));
    }
    let t = cli.get(format!("{base}?_type=loginData&_tag=login_token")).send().await.map_err(red)?.text().await.map_err(red)?;
    let num = t.split_once('>').and_then(|(_, r)| r.split_once('<')).map(|(n, _)| n.trim().to_string()).ok_or("Respuesta rara del router al entrar.")?;
    let r: serde_json::Value = cli
        .post(format!("{base}?_type=loginData&_tag=login_entry"))
        .form(&[("Password", hex_sha256(&format!("{clave}{num}"))), ("Username", usuario.to_string()), ("_sessionTOKEN", sess), ("action", "login".into())])
        .send()
        .await
        .map_err(red)?
        .json()
        .await
        .map_err(|_| "Respuesta rara del router al entrar.".to_string())?;
    if r["login_need_refresh"].as_bool() != Some(true) {
        let m = r["loginErrMsg"].as_str().filter(|s| !s.is_empty()).unwrap_or("usuario o contraseña incorrectos, o hay otra sesión abierta en el panel");
        return Err(format!("El router no deja entrar: {m}."));
    }
    Ok(Sesion { cli, base })
}

impl Sesion {
    async fn texto(&self, q: &str) -> Result<String, String> {
        let url = format!("{}?{q}&_={}", self.base, chrono::Utc::now().timestamp_millis());
        self.cli.get(url).send().await.map_err(|e| e.to_string())?.text().await.map_err(|e| e.to_string())
    }

    /// Instancias de un `menuData`, pidiendo antes su vista.
    pub async fn datos(&self, vista: &str, tag: &str) -> Result<Vec<Inst>, String> {
        self.texto(&format!("_type=menuView&_tag={vista}&Menu3Location=0")).await?;
        let x = self.texto(&format!("_type=menuData&_tag={tag}")).await?;
        if let Some(e) = error_xml(&x) {
            return Err(format!("El router no da {tag}: {e}"));
        }
        Ok(instancias(&x))
    }

    /// Envía un formulario como el botón «Aplicar» del panel.
    async fn aplicar(&self, vista: &str, tag: &str, campos: &[(&str, String)]) -> Result<(), String> {
        let principal = self.cli.get(&self.base).send().await.map_err(|e| e.to_string())?.text().await.map_err(|e| e.to_string())?;
        let token = token_de_pagina(&principal).ok_or("No se encontró el token de sesión del panel.")?;
        self.texto(&format!("_type=menuView&_tag={vista}&Menu3Location=0")).await?;
        let mut cuerpo = String::from("IF_ACTION=Apply");
        for (k, v) in campos {
            cuerpo.push('&');
            cuerpo.push_str(k);
            cuerpo.push('=');
            cuerpo.push_str(&uri(v));
        }
        cuerpo.push_str("&_sessionTOKEN=");
        cuerpo.push_str(&token);
        let x = self
            .cli
            .post(format!("{}?_type=menuData&_tag={tag}", self.base))
            .header("Check", firma(&cuerpo)?)
            .header("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")
            .body(cuerpo)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .text()
            .await
            .map_err(|e| e.to_string())?;
        match error_xml(&x) {
            Some(e) => Err(format!("El router rechazó el cambio: {e}")),
            None => Ok(()),
        }
    }

    pub async fn salir(&self) {
        if let Ok(p) = self.cli.get(&self.base).send().await {
            if let Some(t) = p.text().await.ok().and_then(|h| token_de_pagina(&h)) {
                let _ = self.cli.post(format!("{}?_type=loginData&_tag=logout_entry", self.base)).form(&[("IF_LogOff", "1".to_string()), ("_sessionTOKEN", t)]).send().await;
            }
        }
    }
}

// ── Lo que se lee ─────────────────────────────────────────────────────────

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Radio {
    pub inst: String,
    /// «2.4GHz» o «5GHz».
    pub banda: String,
    pub encendida: bool,
    pub auto: bool,
    pub canal: u32,
    pub ancho: String,
    pub potencia: String,
    /// Todo lo que el panel devuelve de la radio: se reenvía tal cual al cambiar una cosa.
    pub campos: HashMap<String, String>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Vecina {
    pub ssid: String,
    pub canal: u32,
    pub senal: i32,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Panel {
    pub ts: String,
    pub modelo: String,
    pub firmware: String,
    pub radios: Vec<Radio>,
    /// Redes encendidas: (nombre, banda).
    pub redes: Vec<(String, String)>,
    pub clientes_wifi: usize,
    pub vecinas: Vec<Vecina>,
    pub band_steering: bool,
    /// Listas de canales por banda y ancho, como las da el panel.
    pub listas: Vec<(String, String, String)>,
    pub propuestas: Vec<Propuesta>,
    /// Clientes que conoce el router (Wi-Fi y cable), con su MAC real aunque vayan por un repetidor.
    #[serde(default)]
    pub clientes: Vec<Cliente>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Cliente {
    pub ip: String,
    /// En minúsculas con dos puntos, como las de la tabla ARP.
    pub mac: String,
    pub nombre: Option<String>,
}

/// MAC del panel («AA-BB-…» o «aa:bb:…») en el formato de LIFE; None si no es una MAC.
pub fn normalizar_mac(s: &str) -> Option<String> {
    let h: String = s.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_lowercase();
    (h.len() == 12 && h != "000000000000").then(|| h.as_bytes().chunks(2).map(|c| std::str::from_utf8(c).unwrap_or("00")).collect::<Vec<_>>().join(":"))
}

fn clientes(listas: &[&[Inst]]) -> Vec<Cliente> {
    let g = |m: &Inst, k: &str| m.get(k).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mut out: Vec<Cliente> = Vec::new();
    for m in listas.iter().flat_map(|l| l.iter()) {
        let (Some(ip), Some(mac)) = (g(m, "IPAddress").filter(|s| s.parse::<std::net::Ipv4Addr>().is_ok()), g(m, "MACAddress").and_then(|s| normalizar_mac(&s))) else { continue };
        if out.iter().any(|c| c.ip == ip) {
            continue;
        }
        out.push(Cliente { ip, mac, nombre: g(m, "AliasName").or_else(|| g(m, "HostName")) });
    }
    out
}

pub async fn leer(s: &Sesion) -> Result<Panel, String> {
    let dev = s.datos("statusMgr", "devmgr_statusmgr_lua.lua").await?;
    let ad = s.datos("wlanBasic", "wlan_basicadconf_lua.lua").await?;
    let onoff = s.datos("wlanBasic", "wlan_basiconoff_lua.lua").await.unwrap_or_default();
    let st = s.datos("localNetStatus", "wlan_status_lua.lua").await.unwrap_or_default();
    let cli = s.datos("localNetStatus", "accessdev_ssiddev_lua.lua").await.unwrap_or_default();
    let lan = s.datos("localNetStatus", "accessdev_landevs_lua.lua").await.unwrap_or_default();
    let radar = s.datos("wifiRadar", "wlan_radar_lua.lua").await.unwrap_or_default();
    let steer = s.datos("wlanbandsteer", "wlan_band_steering_lua.lua").await.unwrap_or_default();
    let g = |m: &Inst, k: &str| m.get(k).cloned().unwrap_or_default();
    let encendidas: HashMap<String, bool> = onoff.iter().filter(|m| m.contains_key("RadioStatus")).map(|m| (g(m, "_InstID"), g(m, "RadioStatus") == "1")).collect();
    let radios: Vec<Radio> = ad
        .iter()
        .filter(|m| g(m, "_InstID").starts_with("DEV.WIFI.RD"))
        .map(|m| Radio {
            inst: g(m, "_InstID"),
            banda: g(m, "Band"),
            encendida: *encendidas.get(&g(m, "_InstID")).unwrap_or(&true),
            auto: g(m, "AutoChannelEnabled") == "1",
            canal: g(m, "Channel").parse().unwrap_or(0),
            ancho: g(m, "BandWidth"),
            potencia: g(m, "TxPower"),
            campos: m.clone(),
        })
        .collect();
    let listas = ad.iter().filter(|m| m.contains_key("ChannelList") && !g(m, "_InstID").starts_with("DEV.")).map(|m| (g(m, "Band"), g(m, "BandWidth"), g(m, "ChannelList"))).collect();
    // wlan_status: SSID1-4 son de 2,4 GHz y SSID5-8 de 5 GHz.
    let redes = st
        .iter()
        .filter(|m| g(m, "Enable") == "1" && !g(m, "ESSID").is_empty())
        .map(|m| {
            let n: u32 = g(m, "_InstID").trim_start_matches("DEV.WIFI.AP").parse().unwrap_or(1);
            (g(m, "ESSID"), if n > 4 { "5GHz".into() } else { "2.4GHz".into() })
        })
        .collect();
    let vecinas = radar.iter().map(|m| Vecina { ssid: g(m, "Essid"), canal: g(m, "Channel").parse().unwrap_or(0), senal: g(m, "Signal").parse().unwrap_or(-100) }).collect();
    let mut p = Panel {
        ts: crate::gmail::utc(chrono::Utc::now()),
        modelo: dev.first().map(|m| g(m, "ModelName")).unwrap_or_default(),
        firmware: dev.first().map(|m| g(m, "SoftwareVer")).unwrap_or_default(),
        radios,
        redes,
        clientes_wifi: cli.len(),
        vecinas,
        band_steering: steer.first().map(|m| g(m, "BandSteering") == "1").unwrap_or(false),
        listas,
        propuestas: vec![],
        clientes: clientes(&[&cli, &lan]),
    };
    p.propuestas = proponer(&p);
    Ok(p)
}

// ── Arreglos ──────────────────────────────────────────────────────────────

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "que")]
pub enum Cambio {
    Encender { inst: String, banda: String, si: bool },
    Radio { inst: String, auto: bool, canal: u32, ancho: String, potencia: String },
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Propuesta {
    pub id: String,
    pub sev: String,
    pub texto: String,
    pub cambio: Cambio,
    pub deshacer: Cambio,
}

fn nombre_banda(b: &str) -> &'static str {
    if b.starts_with('5') { "5 GHz" } else { "2,4 GHz" }
}

fn como_radio(r: &Radio) -> Cambio {
    Cambio::Radio { inst: r.inst.clone(), auto: r.auto, canal: r.canal, ancho: r.ancho.clone(), potencia: r.potencia.clone() }
}

/// Qué cambiaría LIFE en el router. Solo lo que mejora sin riesgo: lo demás queda como guía.
pub fn proponer(p: &Panel) -> Vec<Propuesta> {
    let mut out = vec![];
    for r in &p.radios {
        let b = nombre_banda(&r.banda);
        if !r.encendida {
            out.push(Propuesta {
                id: format!("encender-{}", r.inst),
                sev: "alta".into(),
                texto: format!("El Wi-Fi de {b} del router está apagado."),
                cambio: Cambio::Encender { inst: r.inst.clone(), banda: r.banda.clone(), si: true },
                deshacer: Cambio::Encender { inst: r.inst.clone(), banda: r.banda.clone(), si: false },
            });
            continue;
        }
        if r.potencia != "100%" {
            let mut c = como_radio(r);
            if let Cambio::Radio { potencia, .. } = &mut c {
                *potencia = "100%".into();
            }
            out.push(Propuesta { id: format!("potencia-{}", r.inst), sev: "media".into(), texto: format!("El Wi-Fi de {b} emite al {}: al 100 % llega más lejos.", r.potencia), cambio: c, deshacer: como_radio(r) });
        }
        // 5 GHz rinde mejor a 80 MHz; 2,4 GHz, a 20 MHz (40 MHz pisa los canales vecinos).
        let ideal = if r.banda.starts_with('5') { "80MHz" } else { "20MHz" };
        if r.ancho != ideal {
            let mut c = como_radio(r);
            if let Cambio::Radio { ancho, .. } = &mut c {
                *ancho = ideal.into();
            }
            out.push(Propuesta {
                id: format!("ancho-{}", r.inst),
                sev: "media".into(),
                texto: format!("El ancho de canal de {b} es {}; lo recomendable es {}.", r.ancho.replace("MHz", " MHz"), ideal.replace("MHz", " MHz")),
                cambio: c,
                deshacer: como_radio(r),
            });
        }
        // Canal fijo y compartido con una red ajena: mejor que el router elija.
        let ajenas = p.vecinas.iter().filter(|v| v.canal == r.canal && !p.redes.iter().any(|(n, _)| v.ssid.starts_with(n.as_str()))).count();
        if !r.auto && ajenas > 0 {
            let mut c = como_radio(r);
            if let Cambio::Radio { auto, .. } = &mut c {
                *auto = true;
            }
            out.push(Propuesta {
                id: format!("canal-{}", r.inst),
                sev: "media".into(),
                texto: format!("El canal {} de {b} está fijo y lo comparte con {ajenas} red{} ajena{}: mejor en automático.", r.canal, if ajenas == 1 { "" } else { "es" }, if ajenas == 1 { "" } else { "s" }),
                cambio: c,
                deshacer: como_radio(r),
            });
        }
    }
    out
}

fn campos_radio(r: &Radio, auto: bool, canal: u32, ancho: &str, potencia: &str, listas: &[(String, String, String)]) -> Vec<(&'static str, String)> {
    let g = |k: &str| r.campos.get(k).cloned().unwrap_or_default();
    let lista = listas.iter().find(|(b, a, _)| *b == r.banda && a == ancho).map(|(_, _, l)| l.clone()).unwrap_or_else(|| g("ChannelList"));
    vec![
        ("_InstID", r.inst.clone()),
        ("BasicDataRates", g("BasicDataRates")),
        ("OpDataRates", g("OpDataRates")),
        ("11nMode", g("11nMode")),
        ("GreenField", g("GreenField")),
        ("AutoChannelEnabled", if auto { "1" } else { "0" }.into()),
        ("Band", r.banda.clone()),
        ("Channel", if auto { "NULL".into() } else { canal.to_string() }),
        ("Standard", g("Standard")),
        ("ChannelList", lista),
        ("BandWidth", ancho.into()),
        ("CardMode", g("CardMode")),
        ("PowerEnhance", g("PowerEnhance")),
        ("TxPower", potencia.into()),
    ]
}

pub async fn cambiar(s: &Sesion, p: &Panel, c: &Cambio) -> Result<(), String> {
    match c {
        Cambio::Radio { inst, auto, canal, ancho, potencia } => {
            let r = p.radios.iter().find(|r| &r.inst == inst).ok_or("Esa banda ya no está en el router.")?;
            let campos = campos_radio(r, *auto, *canal, ancho, potencia, &p.listas);
            s.aplicar("wlanBasic", "wlan_basicadconf_lua.lua", &campos).await
        }
        Cambio::Encender { inst, si, .. } => {
            let mut campos: Vec<(String, String)> = vec![("RadioStatus".into(), String::new())];
            for (i, r) in p.radios.iter().enumerate() {
                let on = if &r.inst == inst { *si } else { r.encendida };
                campos.push((format!("_InstID_{i}"), r.inst.clone()));
                campos.push((format!("Band_{i}"), r.banda.clone()));
                campos.push((format!("RadioStatus_{i}"), if on { "1" } else { "0" }.into()));
            }
            for k in ["_InstID", "Band", "Btn_cancel_WlanBasicAdConf", "Btn_apply_WlanBasicAdConf"] {
                campos.push((k.into(), String::new()));
            }
            let refs: Vec<(&str, String)> = campos.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
            s.aplicar("wlanBasic", "wlan_basiconoff_lua.lua", &refs).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<ajax_response_xml_root><IF_ERRORSTR>SUCC</IF_ERRORSTR><OBJ_WLANSETTING_ID><Instance><ParaName>_InstID</ParaName><ParaValue>DEV.WIFI.RD2</ParaValue><ParaName>Band</ParaName><ParaValue>5GHz</ParaValue><ParaName>AutoChannelEnabled</ParaName><ParaValue>0</ParaValue><ParaName>Channel</ParaName><ParaValue>36</ParaValue><ParaName>BandWidth</ParaName><ParaValue>40MHz</ParaValue><ParaName>TxPower</ParaName><ParaValue>100%</ParaValue></Instance></OBJ_WLANSETTING_ID><OBJ_CHANNEL_ID><Instance><ParaName>_InstID</ParaName><ParaValue>530</ParaValue><ParaName>Band</ParaName><ParaValue>5GHz</ParaValue><ParaName>ChannelList</ParaName><ParaValue>36,40</ParaValue><ParaName>BandWidth</ParaName><ParaValue>80MHz</ParaValue></Instance></OBJ_CHANNEL_ID></ajax_response_xml_root>";

    #[test]
    fn clientes_con_mac_real() {
        assert_eq!(normalizar_mac("6C-14-6E-F7-83-7A").as_deref(), Some("6c:14:6e:f7:83:7a"));
        assert_eq!(normalizar_mac("00:00:00:00:00:00"), None);
        assert_eq!(normalizar_mac("·"), None);
        let m = |ip: &str, mac: &str, host: &str, alias: &str| -> Inst {
            [("IPAddress", ip), ("MACAddress", mac), ("HostName", host), ("AliasName", alias)].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        let wifi = vec![m("192.168.1.151", "B4:0A:D8:11:22:33", "PS5-123", ""), m("", "AA:BB:CC:DD:EE:FF", "x", "")];
        let lan = vec![m("192.168.1.151", "B4:0A:D8:11:22:33", "otra", ""), m("192.168.1.20", "00:11:22:33:44:55", "nas", "Mi NAS")];
        let c = clientes(&[&wifi, &lan]);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], Cliente { ip: "192.168.1.151".into(), mac: "b4:0a:d8:11:22:33".into(), nombre: Some("PS5-123".into()) });
        assert_eq!(c[1].nombre.as_deref(), Some("Mi NAS"));
    }

    #[test]
    fn lee_instancias_y_errores() {
        let i = instancias(XML);
        assert_eq!(i.len(), 2);
        assert_eq!(i[0]["Channel"], "36");
        assert_eq!(i[1]["ChannelList"], "36,40");
        assert_eq!(error_xml(XML), None);
        assert_eq!(desescapar_xml("H3600&#32;V9 &amp; &#x41;&lt; &raro;"), "H3600 V9 & A< &raro;");
        assert_eq!(error_xml("<IF_ERRORSTR>SessionTimeout</IF_ERRORSTR>").as_deref(), Some("SessionTimeout"));
    }

    #[test]
    fn token_y_codificacion() {
        assert_eq!(token_de_pagina("var _sessionTmpToken = \"\\x33\\x30\\x36\"; x").as_deref(), Some("306"));
        assert_eq!(uri("6,9,100%"), "6%2C9%2C100%25");
        assert_eq!(hex_sha256("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(firma("IF_ACTION=Apply").unwrap().len() > 300);
    }

    #[test]
    fn propone_ancho_y_canal_con_vuelta_atras() {
        let i = instancias(XML);
        let r = Radio { inst: "DEV.WIFI.RD2".into(), banda: "5GHz".into(), encendida: true, auto: false, canal: 36, ancho: "40MHz".into(), potencia: "100%".into(), campos: i[0].clone() };
        let p = Panel {
            ts: String::new(),
            modelo: String::new(),
            firmware: String::new(),
            radios: vec![r.clone()],
            redes: vec![("CASA".into(), "5GHz".into())],
            clientes_wifi: 0,
            vecinas: vec![Vecina { ssid: "CASA_EXT".into(), canal: 36, senal: -70 }, Vecina { ssid: "VECINO".into(), canal: 36, senal: -80 }],
            band_steering: false,
            listas: vec![("5GHz".into(), "80MHz".into(), "36,40".into())],
            propuestas: vec![],
            clientes: vec![],
        };
        let ps = proponer(&p);
        let ids: Vec<&str> = ps.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["ancho-DEV.WIFI.RD2", "canal-DEV.WIFI.RD2"]);
        assert!(ps[1].texto.contains("1 red ajena"), "el repetidor propio no cuenta: {}", ps[1].texto);
        assert_eq!(ps[0].deshacer, como_radio(&r));
        let c = campos_radio(&r, true, 36, "80MHz", "100%", &p.listas);
        assert!(c.contains(&("Channel", "NULL".into())) && c.contains(&("ChannelList", "36,40".into())));
    }
}
