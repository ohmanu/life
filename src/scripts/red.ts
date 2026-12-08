/* Pestaña Red (F6): esquema de dispositivos, router, conexión, redes cercanas, diagnóstico, latencia y
 * dispositivos. Los datos llegan de Rust (`red_status`); fuera de Tauri se pinta con datos de ejemplo.
 * Los arreglos se hacen en este PC (los de administrador piden permiso a Windows) y, con el panel del router
 * conectado (F7), también en el router: solo al pulsar, un cambio cada vez y con vuelta atrás si internet no vuelve. */
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Local = { alias: string; indice: number; ip: string; prefijo: number; puerta: string };
type Wifi = {
  ssid: string; perfil: string; bssid: string; senal: number; rssi: number | null; canal: number; banda: string;
  rx_mbps: number; tx_mbps: number; radio: string; descripcion: string; principal: boolean;
};
type Cercana = { ssid: string; bssid: string; canal: number; banda: string; senal: number; rssi: number; tuya: boolean };
type WifiEstado = { wifi: Wifi | null; cercanas: Cercana[]; sin_permiso: boolean; adaptador: boolean };
type Dispositivo = {
  mac: string; ip: string; nombre: string | null; fabricante: string | null; servicios: string; modelo: string | null;
  tipo_upnp: string | null; privado: boolean; nombre_manual: string | null; tipo_manual: string | null; conocido?: boolean; primero: string; ultimo: string;
  /** MAC del repetidor por el que se conecta (null: directo al router). */
  via?: string | null;
};
type Medida = { ts: string; router_ms: number | null; inet_ms: number | null; perdida: number; dns_ms: number | null; senal: number | null; rx: number | null };
type Router = {
  nombre: string | null; fabricante: string | null; modelo: string | null; estado: string | null; encendido_s: number | null;
  ip_publica: string | null; recibidos: number | null; enviados: number | null; bajada_max: number | null; subida_max: number | null; leido: string;
};
type Velocidad = { bajada_mbps: number; subida_mbps: number; reposo_ms: number | null; carga_ms: number | null; ts: string };
type RadioPanel = { inst: string; banda: string; encendida: boolean; auto: boolean; canal: number; ancho: string; potencia: string };
type Propuesta = { id: string; sev: "alta" | "media" | "info"; texto: string };
type Panel = {
  ts: string; modelo: string; firmware: string; radios: RadioPanel[]; redes: [string, string][]; clientes_wifi: number;
  vecinas: { ssid: string; canal: number; senal: number }[]; band_steering: boolean; propuestas: Propuesta[];
};
type Arreglo = { ts: string; accion: string; antes: number | null; despues: number | null; ok: boolean; detalle: string | null };
export type RedView = {
  local: Local | null; wifi: WifiEstado; dispositivos: Dispositivo[]; medidas: Medida[]; router: Router | null;
  velocidad: Velocidad | null; arreglos: Arreglo[]; barrido: string | null; barriendo: boolean;
  panel?: Panel | null; panel_conectado?: boolean;
};

const TAURI = "__TAURI_INTERNALS__" in window;
const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const css = getComputedStyle(document.documentElement);
const K = { grid: css.getPropertyValue("--grid").trim(), ph: css.getPropertyValue("--ph").trim(), hi: css.getPropertyValue("--hi").trim(), alert: css.getPropertyValue("--alert").trim(), text: css.getPropertyValue("--text").trim() };
const esc = (s: string) => s.replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);
const fmt = (n: number, d = 0) => n.toLocaleString("es-ES", { minimumFractionDigits: d, maximumFractionDigits: d });
const pad = (n: number) => String(n).padStart(2, "0");
const hhmm = (iso: string) => { const d = new Date(iso); return `${pad(d.getHours())}:${pad(d.getMinutes())}`; };
const hace = (iso: string) => {
  const m = (Date.now() - new Date(iso).getTime()) / 60000;
  return m < 20 ? "ahora" : m < 90 ? `hace ${Math.round(m)} min` : m < 36 * 60 ? `hace ${Math.round(m / 60)} h` : `hace ${Math.round(m / 1440)} d`;
};
const mediana = (v: number[]) => { if (!v.length) return null; const s = [...v].sort((a, b) => a - b); return s[Math.floor(s.length / 2)]; };
const media = (v: number[]) => v.length ? v.reduce((a, b) => a + b, 0) / v.length : null;

/* ---------- tipos de dispositivo ---------- */

export const TIPOS: [string, string][] = [
  ["pc", "PC"], ["portatil", "Portátil"], ["movil", "Móvil"], ["tablet", "Tablet"], ["reloj", "Reloj"],
  ["tv", "Televisor"], ["consola", "Consola"], ["altavoz", "Altavoz"], ["impresora", "Impresora"], ["camara", "Cámara"],
  ["horno", "Horno"], ["nevera", "Nevera"], ["lavadora", "Lavadora"], ["cafetera", "Cafetera"], ["aspirador", "Aspirador"],
  ["bombilla", "Bombilla"], ["enchufe", "Enchufe"], ["router", "Router / repetidor"], ["desconocido", "Desconocido"],
];
const NOMBRE_TIPO = Object.fromEntries(TIPOS);
/** MAC de los repetidores: los dispositivos de los que cuelga algún otro (`via`). */
let repetidores = new Set<string>();

const GRUPOS: [string, string[]][] = [
  ["EQUIPOS", ["pc", "portatil", "movil", "tablet", "reloj"]],
  ["OCIO Y OFICINA", ["tv", "consola", "altavoz", "impresora", "camara"]],
  ["COCINA Y CASA", ["horno", "nevera", "lavadora", "cafetera", "aspirador", "bombilla", "enchufe", "router"]],
  ["SIN IDENTIFICAR", ["desconocido"]],
];

/** Palabras en el nombre, el modelo o el fabricante. El orden importa: lo más concreto, antes. */
const PALABRAS: [string, RegExp][] = [
  ["reloj", /\bwatch\b|reloj/],
  ["tablet", /ipad|\btab\b|tablet|galaxy tab|kindle|fire hd|mediapad|matepad/],
  ["portatil", /macbook|laptop|port[aá]til|thinkpad|notebook|surface|zenbook|vivobook|ideapad|chromebook/],
  ["movil", /iphone|android|galaxy|pixel|redmi|\bpoco\b|oneplus|oppo|realme|honor|motorola|moto g|m[oó]vil|phone|xperia/],
  ["tv", /\btv\b|televis|bravia|crystal uhd|qled|oled|webos|tizen|chromecast|fire ?tv|roku|apple ?tv|shield|dialreceiver|mediarenderer/],
  ["consola", /playstation|\bps[45]\b|xbox|nintendo|switch|steam ?deck/],
  ["altavoz", /nest (mini|audio|hub)|home mini|google home|\becho\b|alexa|sonos|homepod|speaker|altavoz|\bbose\b|\bjbl\b|zoneplayer/],
  ["impresora", /printer|impresora|laserjet|deskjet|officejet|\benvy\b|epson|brother|canon|kyocera|lexmark|\bmfc\b|\bdcp\b/],
  ["camara", /c[aá]mara|\bcam\b|camera|tapo c|ezviz|hikvision|\bring\b|arlo|blink|reolink|imou|dahua/],
  ["aspirador", /roborock|roomba|irobot|ecovacs|deebot|dreame|conga|vacuum|aspirador|roidmi/],
  ["cafetera", /cafetera|coffee|nespresso|de'?longhi|krups/],
  ["lavadora", /lavadora|washer|washing|secadora|dryer|lavavajillas|dishwasher/],
  ["nevera", /nevera|frigor|fridge|refrigerator/],
  ["horno", /horno|\boven\b|microondas|vitro|placa|bsh hausger/],
  ["bombilla", /bombilla|\bbulb\b|\blight\b|\blamp|\bhue\b|lifx|yeelight|\bwiz\b|nanoleaf|tradfri/],
  ["enchufe", /enchufe|\bplug\b|socket|shelly|sonoff|tuya|smart ?life|meross|espressif|beken|tapo p/],
  ["router", /router|repetidor|\bmesh\b|\bdeco\b|extender|access point|ubiquiti|unifi|fritz|livebox|sagemcom|askey/],
  ["pc", /desktop|\bpc\b|imac|mac ?mini|mac ?studio|workstation|ordenador|windows|raspberry|intel corporate|micro-star|asustek|gigabyte|dell|lenovo|liteon|azurewave|realtek/],
];

export function tipoAuto(d: Dispositivo, puerta: string | undefined): { tipo: string; supuesto: boolean } {
  if (d.ip === puerta || repetidores.has(d.mac)) return { tipo: "router", supuesto: false };
  const s = d.servicios;
  const texto = [d.nombre, d.modelo, d.tipo_upnp, d.fabricante].filter(Boolean).join(" ").toLowerCase();
  const palabra = PALABRAS.find(([, re]) => re.test(texto))?.[0];
  if (/_ipp|_printer|_pdl-datastream/.test(s) || /printer/i.test(d.tipo_upnp ?? "")) return { tipo: "impresora", supuesto: false };
  if (/_companion-link|_device-info/.test(s) && palabra && ["portatil", "pc", "movil", "tablet", "reloj"].includes(palabra)) return { tipo: palabra, supuesto: false };
  if (/_companion-link/.test(s)) return { tipo: "portatil", supuesto: true };
  if (/mediarenderer|dialreceiver/i.test(d.tipo_upnp ?? "") || /_androidtvremote2|_amzn-wplay/.test(s)) return { tipo: palabra === "altavoz" ? "altavoz" : "tv", supuesto: false };
  if (/_googlecast/.test(s)) return { tipo: palabra === "altavoz" ? "altavoz" : "tv", supuesto: palabra !== "tv" && palabra !== "altavoz" };
  if (/_airplay/.test(s) && !/_smb/.test(s)) return { tipo: palabra ?? "tv", supuesto: !palabra };
  if (/_sonos|_raop|_spotify-connect/.test(s) && !/_smb/.test(s)) return { tipo: palabra ?? "altavoz", supuesto: !palabra };
  if (/_smb|_workstation|_rdlink/.test(s)) return { tipo: palabra === "portatil" ? "portatil" : "pc", supuesto: palabra !== "pc" && palabra !== "portatil" };
  if (palabra) return { tipo: palabra, supuesto: !d.nombre };
  if (/_hap|_homekit|_matter/.test(s)) return { tipo: "enchufe", supuesto: true };
  // Una MAC privada sin más señas suele ser un móvil.
  if (d.privado) return { tipo: "movil", supuesto: true };
  return { tipo: "desconocido", supuesto: false };
}

const tipoDe = (d: Dispositivo, puerta?: string) => d.tipo_manual ?? tipoAuto(d, puerta).tipo;
/** El nombre que LIFE capta solo (sin el que pones a mano); vacío si no sabe ninguno. */
const nombreAuto = (d: Dispositivo, puerta?: string) =>
  d.nombre ?? (d.ip === puerta ? "Router" : repetidores.has(d.mac) ? "Repetidor" : d.fabricante ?? "");
const nombreDe = (d: Dispositivo, puerta?: string) =>
  d.nombre_manual ?? (nombreAuto(d, puerta) || (d.privado ? "MAC privada" : "Sin nombre"));
const esNuevo = (d: Dispositivo) => !d.conocido && !d.nombre_manual && !d.tipo_manual && Date.now() - new Date(d.primero).getTime() < 86400000;

/* ---------- estado ---------- */

let estado: RedView | null = null;
let editando = false;
let cargando = false;
let velMidiendo = false;

/** Puesto por app.ts: suena y pinta el aviso de error como el resto de la app. */
let visible = () => !$("v-red").hidden;

export async function cargarRed(escanear = false) {
  if (!TAURI) { pintar(demo()); return; }
  if (cargando) return;
  cargando = true;
  try { pintar(await invoke<RedView>("red_status", { escanear })); }
  catch (e) { msg(String(e), true); }
  finally { cargando = false; }
}

function msg(t: string, err = false) {
  const m = $("red-msg");
  m.textContent = t;
  m.className = "msg" + (t ? (err ? " err" : " ok") : "");
}

function pintar(v: RedView) {
  estado = v;
  repetidores = new Set(v.dispositivos.map(d => d.via).filter((m): m is string => !!m && v.dispositivos.some(x => x.mac === m)));
  pintarEsquema(v);
  pintarRouter(v);
  pintarConexion(v);
  pintarCercanas(v);
  pintarDiagnostico(v);
  pintarLatencia(v);
  pintarDispositivos(v);
}

/* ---------- esquema ---------- */

type Nodo = { tipo: string; nombre: string; ip: string; mac: string | null; clase: string; via: string | null };

let anchoEsq = 0;
function pintarEsquema(v: RedView, forzar = true) {
  const caja = $("red-esq");
  const svg = $("red-esq-svg") as unknown as SVGSVGElement;
  const W = caja.clientWidth;
  if (!W) return;
  if (!forzar && W === anchoEsq) return;
  anchoEsq = W;
  const puerta = v.local?.puerta;
  const barrido = v.barrido ? new Date(v.barrido).getTime() : 0;
  const w = v.wifi.wifi?.principal ? v.wifi.wifi : null;
  const enlaceTuyo = !v.local ? "" : w ? (w.banda === "2,4 GHz" ? "ln w24" : "ln wifi") : "ln";

  const nodos: Nodo[] = [];
  if (v.local) nodos.push({ tipo: "pc", nombre: "Este PC", ip: v.local.ip, mac: null, clase: "tu", via: null });
  for (const d of v.dispositivos) {
    if (d.ip === puerta) continue;
    const viejo = barrido && new Date(d.ultimo).getTime() < barrido - 120000;
    nodos.push({ tipo: tipoDe(d, puerta), nombre: nombreDe(d, puerta), ip: d.ip, mac: d.mac, clase: esNuevo(d) ? "nuevo" : viejo ? "viejo" : "", via: d.via ?? null });
  }
  // Los repetidores salen colgando del router con lo suyo debajo; lo demás, por categoría.
  const deRepetidor = (x: Nodo) => !!x.mac && repetidores.has(x.mac) || !!x.via && repetidores.has(x.via);
  const grupos: [string, Nodo[], Nodo?][] = [
    ...GRUPOS.map(([n, ts]) => [n, nodos.filter(x => !deRepetidor(x) && ts.includes(x.tipo))] as [string, Nodo[]]),
    ...nodos.filter(x => x.mac && repetidores.has(x.mac)).map(r => [r.nombre, nodos.filter(x => x.via === r.mac), r] as [string, Nodo[], Nodo]),
  ].filter(g => g[1].length);
  $("red-esq-h").textContent = `Esquema de red · ${nodos.length} dispositivo${nodos.length === 1 ? "" : "s"}`;

  const CW = W < 520 ? 74 : 92, CH = 102, estrecho = W < 680;
  const corto = (s: string) => s.length > (CW < 80 ? 9 : 12) ? s.slice(0, CW < 80 ? 8 : 11) + "…" : s;
  const ipCorta = (ip: string) => CW < 80 ? "." + ip.split(".").pop() : ip;
  const nodo = (x: number, y: number, t: string, n: string, ip: string, cls: string, mac: string | null) =>
    `<g class="nodo ${cls}" transform="translate(${x},${y})"${mac ? ` data-mac="${esc(mac)}" tabindex="0" role="button" aria-label="${esc(n)}: editar"` : ""}>
      <title>${esc(n)} · ${esc(NOMBRE_TIPO[t] ?? t)}${mac ? " · " + esc(mac) : ""}</title>
      <rect class="caja" x="-19" y="-19" width="38" height="38"/>
      <path class="esquina" d="M-19 -11V-19H-11M19 11V19H11"/>
      <use href="#i-${t}" class="ico" x="-12" y="-12" width="24" height="24"/>
      <text class="lb" y="38" text-anchor="middle">${esc(corto(n))}</text>${ip ? `<text class="ip" y="51" text-anchor="middle">${esc(ipCorta(ip))}</text>` : ""}</g>`;

  const rx = W / 2, ry = 118;
  let s = `<path class="ln" d="M${rx} 44V${ry - 19}" stroke-width="2"/>`;
  // Un repetidor ocupa 84 px más arriba de sus aparatos: su nodo y la línea que baja de él.
  const REP = 84;
  type Caja = { n: string; l: Nodo[]; x0: number; bw: number; y0: number; cols: number; rep?: Nodo };
  const cajas: Caja[] = [];
  if (!estrecho) {
    const total = nodos.length || 1, libre = W - 24;
    let x0 = 12;
    for (const [n, l, rep] of grupos) {
      const bw = Math.max(CW * (rep ? 2 : 1.5), libre * (l.length + (rep ? 1 : 0)) / total);
      cajas.push({ n, l, x0, bw, y0: 244 + (rep ? REP - 4 : 0), cols: Math.max(1, Math.floor(bw / CW)), rep });
      x0 += bw;
    }
    // Si los mínimos se pasan del ancho, se reparte otra vez a partes iguales.
    if (x0 > W) {
      const bw = libre / cajas.length;
      cajas.forEach((c, i) => { c.x0 = 12 + i * bw; c.bw = bw; c.cols = Math.max(1, Math.floor(bw / CW)); });
    }
  } else {
    let y0 = 244;
    for (const [n, l, rep] of grupos) {
      const cols = Math.max(1, Math.floor((W - 40) / CW));
      if (rep) y0 += REP - 20;
      cajas.push({ n, l, x0: 32, bw: W - 40, y0, cols, rep });
      y0 += Math.ceil(l.length / cols) * CH + 60;
    }
  }
  let H = 200;
  for (const { n, l, x0, bw, y0, cols, rep } of cajas) {
    const usadas = Math.min(cols, l.length), izq = estrecho ? x0 : x0 + (bw - usadas * CW) / 2;
    const hx = estrecho ? (rep ? x0 + 20 : x0) : izq + usadas * CW / 2, hy = y0 - 34, lomo = izq + 4;
    const pos = (k: number) => [izq + CW / 2 + (k % cols) * CW, y0 + 22 + Math.floor(k / cols) * CH];
    const filas = Math.ceil(l.length / cols);
    if (rep) {
      // Router → repetidor → sus aparatos.
      const ryy = y0 - REP;
      s += estrecho ? `<path class="ln" d="M${rx} ${ry + 19}V${ry + 64}H14V${ryy}H${hx - 19}" stroke-width="1.5"/>`
                    : `<path class="ln" d="M${rx} ${ry + 19}V${ry + 64}H${hx}V${ryy - 19}" stroke-width="1.5"/>`;
      s += `<text class="hub" x="${hx + 26}" y="${ryy - 8}">${l.length} por aquí</text>`;
      s += `<path class="ln" d="M${hx} ${hy + 6}V${hy + 12}H${lomo}V${pos((filas - 1) * cols)[1] - 36}" stroke-width="1.2"/>`;
      s += nodo(hx, ryy, rep.tipo, rep.nombre, rep.ip, rep.clase, rep.mac);
    } else {
      s += estrecho ? `<path class="ln" d="M${rx} ${ry + 19}V${ry + 64}H14V${hy - 4}H${hx - 4}" stroke-width="1.5"/>`
                    : `<path class="ln" d="M${rx} ${ry + 19}V${ry + 64}H${hx}V${hy - 12}" stroke-width="1.5"/>`;
      s += `<text class="hub" x="${hx}" y="${hy}" text-anchor="${estrecho ? "start" : "middle"}">${esc(n)} · ${l.length}</text>`;
      s += `<path class="ln" d="M${hx} ${hy + 6}V${hy + 12}H${lomo}V${pos((filas - 1) * cols)[1] - 36}" stroke-width="1.2"/>`;
    }
    l.forEach((d, k) => {
      const [cx, cy] = pos(k);
      const cls = d.clase === "tu" ? enlaceTuyo : "ln";
      s += `<path class="${cls}${d.clase === "viejo" ? " viejo" : ""}" d="M${lomo} ${cy - 36}H${cx}V${cy - 19}" stroke-width="${d.clase === "tu" ? 1.6 : 1.1}" stroke-opacity="${d.clase === "tu" ? 1 : .6}"/>`;
    });
    l.forEach((d, k) => {
      const [cx, cy] = pos(k);
      s += nodo(cx, cy, d.tipo, d.nombre, d.ip, d.clase, d.mac);
      H = Math.max(H, cy + 62);
    });
  }
  const r = v.router;
  const nombreRouter = r?.modelo ?? r?.nombre ?? "Router";
  s = `<g transform="translate(${rx},24)"><rect class="caja" x="-19" y="-19" width="38" height="38"/><path class="esquina" d="M-19 -11V-19H-11M19 11V19H11"/><use href="#i-internet" class="ico" x="-12" y="-12" width="24" height="24"/><text class="lb" x="28" y="4">Internet</text></g>`
    + nodo(rx, ry, "router", nombreRouter, puerta ?? "", "", null) + s;
  if (!nodos.length) s += `<text class="ip" x="${rx}" y="200" text-anchor="middle">${TAURI ? (v.barriendo ? "BUSCANDO DISPOSITIVOS…" : "SIN BARRIDO TODAVÍA") : ""}</text>`;
  caja.style.height = H + "px";
  svg.innerHTML = s;

  const linea = (cls: string, t: string) => `<span><svg viewBox="0 0 34 8"><path class="${cls}" d="M0 4h34" stroke-width="1.5"/></svg>${t}</span>`;
  $("red-leyenda").innerHTML = [
    w ? linea(enlaceTuyo === "ln w24" ? "ln w24" : "ln wifi", `tu PC · Wi-Fi ${w.banda}`) : v.local ? linea("ln", "tu PC · cable") : "",
    `<span class="muted">lo que va por un repetidor cuelga de él; del resto, cómo llega solo lo sabe el router · atenuado: no se vio en el último barrido</span>`,
    `<span class="alerta">rojo: nuevo o sin nombrar</span>`,
  ].join("");
  $("red-leyenda").querySelectorAll("path").forEach(p => p.setAttribute("stroke", K.ph));
}

/* ---------- router ---------- */

function ultimas(v: RedView, min: number) {
  const desde = Date.now() - min * 60000;
  return v.medidas.filter(m => new Date(m.ts).getTime() >= desde);
}

const banda = (b: string) => b.startsWith("5") ? "5 GHz" : "2,4 GHz";

/** Estado del panel del router en F7 · Conexiones. */
function pintarConexionRouter(v: RedView) {
  const on = !!v.panel_conectado;
  $("rt-state").textContent = on ? `Conectado${v.panel ? ` · ${v.panel.modelo}` : ""}` : "Sin conectar";
  $("rt-state").className = "state" + (on ? " on" : "");
  $("rt-form").hidden = on;
  $("rt-off").hidden = !on;
}

function pintarRouter(v: RedView) {
  const m15 = ultimas(v, 15), m60 = ultimas(v, 60);
  const rt = mediana(m15.flatMap(m => m.router_ms ?? [])), it = mediana(m15.flatMap(m => m.inet_ms ?? []));
  const dns = mediana(m15.flatMap(m => m.dns_ms ?? []));
  const perd = media(m60.map(m => m.perdida));
  const r = v.router;
  const tres = v.medidas.slice(-3);
  let est = "—", alerta = false;
  if (v.local && tres.length) {
    if (tres.every(m => m.router_ms === null)) { est = "NO CONTESTA"; alerta = true; }
    else if (tres.every(m => m.inet_ms === null) || (r?.estado && r.estado !== "Connected")) { est = "SIN INTERNET"; alerta = true; }
    else est = "EN LÍNEA";
  } else if (!v.local) { est = "SIN RED"; alerta = true; }
  const ev = $("red-router-v");
  ev.textContent = est;
  ev.classList.toggle("alerta", alerta);
  const enc = r?.encendido_s ? `${Math.floor(r.encendido_s / 86400)} d ${Math.floor(r.encendido_s % 86400 / 3600)} h encendido` : "";
  const pn = v.panel;
  $("red-router-d").textContent = pn ? `${pn.modelo} · firmware ${pn.firmware}` : [r?.fabricante, r?.modelo ?? r?.nombre, enc].filter(Boolean).join(" · ") || (v.local ? `por ${v.local.alias}` : "");
  const fila = (k: string, val: string, cls = "") => `<div class="row"><span class="muted">${k}</span><span${cls ? ` class="${cls}"` : ""}>${val}</span></div>`;
  $("red-router").innerHTML = [
    fila("Puerta de enlace", esc(v.local?.puerta ?? "—")),
    fila("Latencia al router", rt === null ? "—" : `${fmt(rt, rt < 10 ? 1 : 0)} ms`),
    fila("Latencia a internet", it === null ? "—" : `${fmt(it)} ms`),
    fila("Pérdida · 1 h", perd === null ? "—" : `${fmt(perd, 1)} %`),
    fila("DNS", dns === null ? "—" : `${fmt(dns)} ms`),
    r?.ip_publica ? fila("IP pública", esc(r.ip_publica)) : "",
    r?.bajada_max ? fila("Línea", `${fmt(r.bajada_max / 1e6)} ↓ · ${fmt((r.subida_max ?? 0) / 1e6)} ↑ Mb/s`) : "",
    ...(pn?.radios ?? []).map(x => fila(`Wi-Fi ${banda(x.banda)}`, x.encendida ? `canal ${x.canal}${x.auto ? " auto" : ""} · ${x.ancho.replace("MHz", " MHz")} · ${x.potencia.replace("%", " %")}` : "apagado", x.encendida ? "" : "alerta")),
    pn ? fila("Aparatos por Wi-Fi", String(pn.clientes_wifi)) : "",
  ].join("");
  $("red-router-foot").textContent = pn ? `PANEL · LEÍDO ${hhmm(pn.ts)}` : r ? `UPnP · LEÍDO ${hhmm(r.leido)}` : v.panel_conectado ? "PANEL CONECTADO · SIN REVISAR" : TAURI ? "CONECTA SU PANEL EN F7" : "MODO DEMO";
  $("red-revisar").hidden = !v.panel_conectado;
  pintarConexionRouter(v);
}

/* ---------- conexión ---------- */

function pintarConexion(v: RedView) {
  const w = v.wifi.wifi;
  const ev = $("red-wifi-v"), meter = $("red-meter");
  const fila = (k: string, val: string, cls = "") => `<div class="row"><span class="muted">${k}</span><span${cls ? ` class="${cls}"` : ""}>${val}</span></div>`;
  if (w && w.principal) {
    const debil = w.senal < 40;
    ev.textContent = `${w.senal} %`;
    ev.classList.toggle("alerta", debil);
    meter.hidden = false;
    meter.classList.toggle("debil", debil);
    (meter.firstElementChild as HTMLElement).style.width = `${w.senal}%`;
    $("red-wifi-d").textContent = [debil ? "señal débil" : w.senal < 60 ? "señal justa" : "buena señal", w.banda, w.canal ? `canal ${w.canal}` : "", w.radio, w.ssid].filter(Boolean).join(" · ");
    $("red-wifi").innerHTML = [
      fila("Enlace", `${fmt(w.rx_mbps)} ↓ · ${fmt(w.tx_mbps)} ↑ Mb/s`),
      w.rssi !== null ? fila("Potencia", `${w.rssi} dBm`) : "",
      fila("Adaptador", esc(w.descripcion || v.local?.alias || "—")),
    ].join("");
  } else {
    ev.textContent = v.local ? "CABLE" : "—";
    ev.classList.remove("alerta");
    meter.hidden = true;
    $("red-wifi-d").textContent = v.local ? `por ${v.local.alias} · ${v.local.ip}` : "sin conexión";
    $("red-wifi").innerHTML = w ? fila("Wi-Fi", `${w.senal} % · ${esc(w.ssid)} (no es la principal)`) : "";
  }
  const vel = v.velocidad;
  if (vel) {
    const carga = vel.carga_ms !== null && vel.reposo_ms !== null ? vel.carga_ms - vel.reposo_ms : null;
    $("red-wifi").innerHTML += fila("Velocidad", `${fmt(vel.bajada_mbps)} ↓ · ${fmt(vel.subida_mbps)} ↑ Mb/s`)
      + (carga !== null ? fila("Con la línea cargada", `${carga >= 0 ? "+" : ""}${fmt(carga)} ms`, carga > 50 ? "alerta-t" : "") : "");
    $("red-vel-foot").textContent = `PRUEBA ${hhmm(vel.ts)} · ${new Date(vel.ts).toLocaleDateString("es-ES")}`;
  }
  $("red-wifi").querySelectorAll(".alerta-t").forEach(n => (n as HTMLElement).style.color = K.alert);
}

/* ---------- redes cercanas ---------- */

function pintarCercanas(v: RedView) {
  const svg = $("red-canales") as unknown as SVGSVGElement;
  const W = 300, H = 130, b = H - 16;
  const { cercanas, sin_permiso, wifi } = v.wifi;
  $("red-ubic").hidden = !sin_permiso;
  if (sin_permiso) {
    svg.innerHTML = `<text x="${W / 2}" y="60" text-anchor="middle" fill="${K.grid}" font-size="10" font-family="IBM Plex Mono, monospace">SIN PERMISO DE UBICACIÓN DE WINDOWS</text>`;
    $("red-cerca-foot").textContent = "WINDOWS LO PIDE PARA VER REDES";
    return;
  }
  if (!cercanas.length) {
    svg.innerHTML = `<text x="${W / 2}" y="60" text-anchor="middle" fill="${K.grid}" font-size="10" font-family="IBM Plex Mono, monospace">${v.wifi.adaptador ? "SIN REDES A LA VISTA" : "ESTE PC NO TIENE WI-FI"}</text>`;
    $("red-cerca-foot").textContent = "";
    return;
  }
  const pos = (c: number) => c <= 14 ? 8 + (c - 1) / 13 * (W * .44 - 16) : W * .52 + Math.min(1, (c - 36) / 129) * (W * .46 - 8);
  let s = `<line x1="0" y1="${b}" x2="${W}" y2="${b}" stroke="${K.grid}"/>`
    + `<text x="4" y="${H - 3}" fill="${K.grid}" font-size="9" font-family="IBM Plex Mono, monospace">2,4 GHz</text>`
    + `<text x="${W * .52}" y="${H - 3}" fill="${K.grid}" font-size="9" font-family="IBM Plex Mono, monospace">5 GHz</text>`;
  const orden = [...cercanas].sort((a, b) => Number(a.tuya) - Number(b.tuya));
  for (const c of orden) {
    if (!c.canal || c.banda === "6 GHz") continue;
    // Ancho: lo que ocupa el canal (20 MHz en 2,4 GHz pisa a los vecinos); alto: la potencia.
    const x = pos(c.canal), w2 = c.canal <= 14 ? W * .085 : W * .035;
    const alto = Math.min(b - 8, Math.max(6, (c.rssi + 100) / 65 * (b - 8)));
    s += `<path d="M${x - w2} ${b} Q${x} ${b - alto * 2} ${x + w2} ${b}" fill="${K.ph}" fill-opacity="${c.tuya ? .35 : .06}" stroke="${c.tuya ? K.hi : K.ph}" stroke-opacity="${c.tuya ? 1 : .45}"><title>${esc(c.ssid || "(oculta)")} · canal ${c.canal} · ${c.rssi} dBm</title></path>`;
  }
  svg.innerHTML = s;
  const mismo = wifi ? cercanas.filter(c => !c.tuya && c.rssi > -80 && (wifi.canal <= 14 ? Math.abs(c.canal - wifi.canal) < 5 && c.canal <= 14 : c.canal === wifi.canal)).length : 0;
  const nombres = new Set(cercanas.map(c => c.ssid)).size;
  $("red-cerca-foot").textContent = `${nombres} REDES · ${cercanas.length} PUNTOS${wifi?.canal ? ` · EN TU CANAL ${wifi.canal}: ${mismo}` : ""}`;
}

/* ---------- diagnóstico ---------- */

const ACCIONES: Record<string, [string, boolean]> = {
  dns_cache: ["Vaciar caché DNS", false], renovar: ["Renovar IP", false], reconectar: ["Reconectar Wi-Fi", false],
  adaptador: ["Reiniciar adaptador", true], dns_rapido: ["DNS rápido (1.1.1.1)", true], dns_auto: ["DNS automático", true],
  ahorro: ["Quitar ahorro de energía", true], winsock: ["Restablecer red (Winsock)", true],
};

type Guia = "senal" | "canal" | "qos" | "reiniciar" | "bloquear";
type Item = { sev: "alta" | "media" | "info" | "ok"; texto: string; acciones: string[]; guia?: Guia; editar?: boolean; extra?: boolean; router?: string };

let canalLibre = "";
export function diagnosticar(v: RedView): Item[] {
  const out: Item[] = [];
  const w = v.wifi.wifi?.principal ? v.wifi.wifi : null;
  const tres = v.medidas.slice(-3);
  const m30 = ultimas(v, 30), m60 = ultimas(v, 60);
  const rt = mediana(m30.flatMap(m => m.router_ms ?? [])), it = mediana(m30.flatMap(m => m.inet_ms ?? []));
  const dns = mediana(m30.flatMap(m => m.dns_ms ?? []));
  const perd = media(m60.map(m => m.perdida)) ?? 0;
  const wifiAcc = w ? ["reconectar"] : [];
  if (!v.local) out.push({ sev: "alta", texto: "Este PC no tiene red: ni Wi-Fi ni cable con salida.", acciones: [...wifiAcc, "adaptador"] });
  else if (v.local.ip.startsWith("169.254.")) out.push({ sev: "alta", texto: "Sin dirección del router (169.254…): el DHCP no contestó.", acciones: ["renovar", "adaptador"] });
  if (v.local && tres.length === 3 && tres.every(m => m.router_ms === null)) out.push({ sev: "alta", texto: "El router no contesta a este PC.", acciones: [...wifiAcc, "renovar", "adaptador"], guia: "reiniciar" });
  else if (tres.length === 3 && tres.every(m => m.inet_ms === null)) out.push({ sev: "alta", texto: "Hay router, pero no hay salida a internet: suele ser la línea o el router.", acciones: [], guia: "reiniciar" });
  if (v.router?.estado && v.router.estado !== "Connected") out.push({ sev: "alta", texto: `El router dice que la conexión a internet está «${v.router.estado}».`, acciones: [], guia: "reiniciar" });
  if (w && w.senal < 40) out.push({ sev: "alta", texto: `Señal débil (${w.senal} %): el router está lejos o tras paredes. Es lo que más resta.`, acciones: [], guia: "senal" });
  if (perd > 1) out.push({ sev: "media", texto: `Pérdida del ${fmt(perd, 1)} % hasta el router en la última hora: es ${w ? "el Wi-Fi" : "la conexión local"}, no la fibra.`, acciones: [...wifiAcc, "adaptador"] });
  if (w && rt !== null && rt > 20) out.push({ sev: "media", texto: `El Wi-Fi tarda ${fmt(rt)} ms hasta el router (lo normal es menos de 5).`, acciones: wifiAcc, guia: w.senal < 60 ? "senal" : "canal" });
  if (rt !== null && it !== null && it - rt > 60) out.push({ sev: "media", texto: `La salida a internet tarda ${fmt(it)} ms: la culpa está en el router o en el operador.`, acciones: [], guia: "reiniciar" });
  if (dns !== null && dns > 100) out.push({ sev: "media", texto: `El DNS tarda ${fmt(dns)} ms en resolver un nombre.`, acciones: ["dns_cache", "dns_rapido"] });
  if (w && w.canal) {
    const vecinos = v.wifi.cercanas.filter(c => !c.tuya && c.rssi > -80);
    const carga = (ch: number) => vecinos.filter(c => ch <= 14 ? c.canal <= 14 && Math.abs(c.canal - ch) < 5 : c.canal === ch).length;
    const n = carga(w.canal);
    if (n >= 3) {
      const opciones = w.canal <= 14 ? [1, 6, 11] : [36, 40, 44, 48, 100, 104, 108, 112, 149, 153, 157, 161];
      const mejor = opciones.reduce((a, b) => carga(b) < carga(a) ? b : a);
      canalLibre = mejor !== w.canal ? String(mejor) : "";
      out.push({ sev: "media", texto: `Tu canal ${w.canal} lo comparten ${n} redes cercanas${canalLibre ? `; el ${canalLibre} está más libre` : ""}.`, acciones: [], guia: canalLibre ? "canal" : undefined });
    }
  }
  const vel = v.velocidad;
  if (vel && vel.carga_ms !== null && vel.reposo_ms !== null && vel.carga_ms - vel.reposo_ms > 50) out.push({ sev: "media", texto: `La latencia sube ${fmt(vel.carga_ms - vel.reposo_ms)} ms con la línea cargada: hay cola en el router (bufferbloat).`, acciones: [], guia: "qos" });
  if (w && w.senal >= 60 && w.rx_mbps > 0 && w.rx_mbps < 30) out.push({ sev: "media", texto: `Enlace lento (${fmt(w.rx_mbps)} Mb/s) con buena señal: puede ser el ahorro de energía del adaptador.`, acciones: ["ahorro"] });
  const nuevos = v.dispositivos.filter(d => esNuevo(d) && d.ip !== v.local?.puerta);
  if (nuevos.length) out.push({ sev: "info", texto: `${nuevos.length === 1 ? "Un dispositivo nuevo" : `${nuevos.length} dispositivos nuevos`} en las últimas 24 h: ${nuevos.slice(0, 3).map(d => nombreDe(d)).join(", ")}${nuevos.length > 3 ? "…" : ""}.`, acciones: [], editar: true, guia: "bloquear" });
  for (const p of v.panel?.propuestas ?? []) out.push({ sev: p.sev, texto: `Router: ${p.texto}`, acciones: [], router: p.id });
  if (v.panel_conectado && !v.panel) out.push({ sev: "info", texto: "El panel del router está conectado pero sin revisar.", acciones: [] });
  if (!out.some(i => i.sev === "alta" || i.sev === "media") && v.local) {
    out.unshift({ sev: "ok", texto: `Todo en orden${rt !== null ? `: router ${fmt(rt, rt < 10 ? 1 : 0)} ms` : ""}${it !== null ? `, internet ${fmt(it)} ms` : ""}${perd ? `, ${fmt(perd, 1)} % de pérdida` : ", sin pérdida"}.`, acciones: [] });
  }
  const ultimoDns = v.arreglos.find(a => a.accion === "dns_rapido" || a.accion === "dns_auto");
  const extra = ["dns_cache", "renovar", ...wifiAcc, "adaptador", ultimoDns?.accion === "dns_rapido" && ultimoDns.ok ? "dns_auto" : "dns_rapido", "winsock"];
  out.push({ sev: "info", texto: "Arreglos a mano en este PC:", acciones: extra, extra: true });
  return out;
}

const GUIAS: Record<Guia, [string, string[]]> = {
  senal: ["Mejorar la señal", [
    "Acerca el PC al router o el router al sitio donde más lo usas: alto, despejado y lejos del microondas y de paredes gruesas.",
    "Si la casa es grande o hay varias plantas, un repetidor o un sistema mesh lleva la señal donde no llega.",
    "En 2,4 GHz la señal llega más lejos (aunque más despacio): si el router da las dos bandas con nombres distintos, prueba la de 2,4 donde la de 5 no llegue.",
  ]],
  canal: ["Cambiar el canal del Wi-Fi", [
    "Abre el panel del router (botón de abajo) con su usuario y contraseña (suelen ir en la pegatina).",
    "Ve a Wi-Fi o Red inalámbrica → Canal (en la banda en la que estás).",
    "Elige el canal {canal} y guarda. El Wi-Fi se corta unos segundos.",
    "LIFE lo verá en la siguiente medida (cada minuto).",
  ]],
  qos: ["Quitar la cola del router (bufferbloat)", [
    "Abre el panel del router y busca QoS, SQM o Control de ancho de banda.",
    "Actívalo y pon como límite un 90 % de la velocidad que te dio la prueba.",
    "Muchos routers de operador no lo tienen: un router propio con SQM lo resuelve.",
  ]],
  reiniciar: ["Reiniciar el router", [
    "Desde el panel (Sistema → Reiniciar) o desenchufándolo 30 segundos.",
    "Espera dos o tres minutos a que vuelvan todas las luces.",
    "Si sigue sin internet, el problema está en la línea: llama a tu operador.",
  ]],
  bloquear: ["Si no reconoces un dispositivo", [
    "Míralo en la tabla de abajo: el fabricante y el nombre suelen bastar; ponle nombre y tipo cuando sepas qué es.",
    "Si no es tuyo, en el panel del router (Dispositivos conectados o Control de acceso) puedes bloquear su MAC.",
    "Lo más seguro: cambia la contraseña del Wi-Fi y vuelve a conectar tus aparatos.",
  ]],
};

function pintarDiagnostico(v: RedView) {
  const items = diagnosticar(v);
  const SEV = { alta: "ALTA", media: "MEDIA", info: "INFO", ok: "OK" };
  $("red-diag").innerHTML = items.map((it, i) => `<li${it.extra ? ` class="extra"` : ""}><span class="sev ${it.sev}">${SEV[it.sev]}</span><span class="${it.sev === "ok" ? "ok" : ""}">${esc(it.texto)}</span><span class="acc">${[
    ...it.acciones.map(a => `<button class="btn" type="button" data-arr="${a}" title="${ACCIONES[a][1] ? "Pide permiso de administrador a Windows" : "Sin permisos"}">${esc(ACCIONES[a][0])}${ACCIONES[a][1] ? " · admin" : ""}</button>`),
    it.router ? `<button class="btn" type="button" data-router="${esc(it.router)}" title="Lo cambia en el router; si internet no vuelve en 90 s, lo deja como estaba">Arreglar en el router</button>` : "",
    it.editar ? `<button class="btn" type="button" data-nombrar="1">Nombrar</button>` : "",
    it.guia ? `<button class="btn" type="button" data-guia="${it.guia}" data-i="${i}">Cómo</button>` : "",
  ].join("")}</span></li>`).join("");
  const ult = v.arreglos[0];
  const nombreArr = (a: string) => a.startsWith("router:") ? "en el router" : ACCIONES[a]?.[0] ?? a;
  $("red-arr-foot").textContent = ult ? `ÚLTIMO ARREGLO ${hhmm(ult.ts)} · ${nombreArr(ult.accion).toUpperCase()} · ${ult.ok ? "HECHO" : "FALLÓ"}` : "";
}

function mostrarGuia(g: Guia) {
  const [t, pasos] = GUIAS[g];
  const el = $("red-guia");
  el.hidden = false;
  el.innerHTML = `<h4>${esc(t)}</h4><ol>${pasos.map(p => `<li>${esc(p.replace("{canal}", canalLibre || "más libre"))}</li>`).join("")}</ol>
    <div class="acc"><button class="btn" type="button" id="red-guia-panel">Abrir el panel del router</button><button class="btn" type="button" id="red-guia-cerrar">Cerrar</button></div>`;
}

let confirmando: { accion: string; hasta: number } | null = null;
async function arreglar(btn: HTMLButtonElement, accion: string) {
  const [nombre, admin] = ACCIONES[accion];
  // Primer clic: pide confirmación en el propio botón (4 s).
  if (!confirmando || confirmando.accion !== accion || Date.now() > confirmando.hasta) {
    confirmando = { accion, hasta: Date.now() + 4000 };
    const antes = btn.textContent;
    btn.textContent = admin ? "¿Seguro? Windows pedirá permiso" : "¿Seguro?";
    setTimeout(() => { if (btn.isConnected && confirmando?.accion === accion) { btn.textContent = antes; confirmando = null; } }, 4000);
    return;
  }
  confirmando = null;
  if (!TAURI) { msg("En el modo demo no se arregla nada."); return; }
  document.querySelectorAll<HTMLButtonElement>("#red-diag button[data-arr]").forEach(b => b.disabled = true);
  msg(`${nombre}…${admin ? " Acepta el aviso de Windows." : ""}`);
  try {
    const a = await invoke<Arreglo>("red_arreglar", { accion });
    const comp = a.antes !== null && a.despues !== null ? ` Internet: antes ${fmt(a.antes)} ms, ahora ${fmt(a.despues)} ms.` : "";
    msg(a.ok ? `Hecho: ${nombre.toLowerCase()}.${comp}${accion === "winsock" ? " Reinicia el PC para que surta efecto." : ""}` : `${nombre}: ${a.detalle ?? "falló"}`, !a.ok);
  } catch (e) { msg(String(e), true); }
  await cargarRed();
}

let confirmandoRouter: { id: string; hasta: number } | null = null;
async function arreglarRouter(btn: HTMLButtonElement, id: string) {
  if (!confirmandoRouter || confirmandoRouter.id !== id || Date.now() > confirmandoRouter.hasta) {
    confirmandoRouter = { id, hasta: Date.now() + 4000 };
    const antes = btn.textContent;
    btn.textContent = "¿Seguro? El Wi-Fi se corta unos segundos";
    setTimeout(() => { if (btn.isConnected && confirmandoRouter?.id === id) { btn.textContent = antes; confirmandoRouter = null; } }, 4000);
    return;
  }
  confirmandoRouter = null;
  if (!TAURI) { msg("En el modo demo no se arregla nada."); return; }
  document.querySelectorAll<HTMLButtonElement>("#red-diag button").forEach(b => b.disabled = true);
  msg("Cambiando el router… El Wi-Fi puede cortarse; LIFE espera hasta 90 s a que vuelva internet.");
  try {
    const a = await invoke<Arreglo>("router_arreglar", { id });
    const comp = a.antes !== null && a.despues !== null ? ` Internet: antes ${fmt(a.antes)} ms, ahora ${fmt(a.despues)} ms.` : "";
    msg(a.ok ? `Hecho en el router.${comp}` : a.detalle ?? "No se pudo.", !a.ok);
  } catch (e) { msg(String(e), true); }
  await cargarRed();
}

async function revisarRouter() {
  if (!TAURI) { msg("En el modo demo no se revisa el router."); return; }
  const b = $<HTMLButtonElement>("red-revisar");
  b.disabled = true;
  b.textContent = "Revisando…";
  try {
    const p = await invoke<Panel>("router_revisar");
    msg(p.propuestas.length ? `Router revisado: ${p.propuestas.length} cosa${p.propuestas.length === 1 ? "" : "s"} que se pueden arreglar, en Diagnóstico.` : "Router revisado: su Wi-Fi ya está bien configurado.");
  } catch (e) { msg(String(e), true); }
  finally { b.disabled = false; b.textContent = "Revisar router"; }
  await cargarRed();
}

/* ---------- latencia ---------- */

function pintarLatencia(v: RedView) {
  const svg = $("red-lat") as unknown as SVGSVGElement;
  const W = 400, H = 150, iz = 28, ab = 18;
  const fin = Date.now(), ini = fin - 86400000;
  const ms = v.medidas;
  const vals = ms.flatMap(m => [m.router_ms, m.inet_ms]).filter((x): x is number => x !== null).sort((a, b) => a - b);
  const p95 = vals.length ? vals[Math.floor(vals.length * .95)] : 0;
  const max = Math.max(40, Math.ceil(p95 / 20) * 20);
  const x = (t: number) => iz + (t - ini) / (fin - ini) * (W - iz - 4);
  const y = (val: number) => H - ab - Math.min(val, max) / max * (H - ab - 8);
  const f = "IBM Plex Mono, monospace";
  let s = "";
  for (const g of [0, max / 2, max]) s += `<line x1="${iz}" x2="${W - 4}" y1="${y(g)}" y2="${y(g)}" stroke="${K.grid}" stroke-dasharray="2 3" stroke-opacity=".6"/><text x="${iz - 4}" y="${y(g) + 3}" text-anchor="end" fill="${K.grid}" font-size="9" font-family="${f}">${g}</text>`;
  for (let h = 0; h <= 24; h += 6) {
    const t = ini + h * 3600000, d = new Date(t);
    s += `<text x="${x(t)}" y="${H - 4}" text-anchor="${h === 0 ? "start" : h === 24 ? "end" : "middle"}" fill="${K.grid}" font-size="9" font-family="${f}">${pad(d.getHours())}:${pad(d.getMinutes())}</text>`;
  }
  const traza = (k: "router_ms" | "inet_ms") => {
    let d = "", antes = 0;
    for (const m of ms) {
      const t = new Date(m.ts).getTime(), val = m[k];
      if (val === null || t - antes > 5 * 60000) { if (val !== null) d += `M${x(t).toFixed(1)} ${y(val).toFixed(1)}`; antes = val === null ? 0 : t; continue; }
      d += `L${x(t).toFixed(1)} ${y(val).toFixed(1)}`;
      antes = t;
    }
    return d;
  };
  s += `<path d="${traza("inet_ms")}" fill="none" stroke="${K.ph}" stroke-opacity=".5" stroke-dasharray="3 3"/>`;
  s += `<path d="${traza("router_ms")}" fill="none" stroke="${K.ph}" stroke-width="1.5" style="filter:var(--glow-f)"/>`;
  for (const m of ms) if (m.router_ms === null) s += `<line x1="${x(new Date(m.ts).getTime())}" x2="${x(new Date(m.ts).getTime())}" y1="${H - ab}" y2="${H - ab - 6}" stroke="${K.alert}"/>`;
  if (!ms.length) s += `<text x="${W / 2}" y="${H / 2}" text-anchor="middle" fill="${K.grid}" font-size="10" font-family="${f}">${TAURI ? "LA PRIMERA MEDIDA LLEGA AL MINUTO DE ABRIR LIFE" : ""}</text>`;
  svg.innerHTML = s;
  $("red-lat-foot").textContent = ms.length ? `${ms.length} MEDIDAS · MS · ROJO: SIN RESPUESTA DEL ROUTER` : "CADA MINUTO";
}

/* ---------- dispositivos ---------- */

function pintarDispositivos(v: RedView) {
  const puerta = v.local?.puerta;
  const barrido = v.barrido ? new Date(v.barrido).getTime() : 0;
  const lista = [...v.dispositivos].sort((a, b) => {
    const ia = a.ip.split(".").map(Number), ib = b.ip.split(".").map(Number);
    return ia[3] - ib[3] || ia[2] - ib[2];
  });
  $("red-dev-h").textContent = `Dispositivos · ${lista.length} en casa`;
  const opciones = (sel: string) => TIPOS.map(([k, n]) => `<option value="${k}"${k === sel ? " selected" : ""}>${esc(n)}</option>`).join("");
  $("red-devs").innerHTML = (editando
      ? `<div class="dev ed cab"><span></span><span>NOMBRE</span><span>TIPO</span><span>IP</span><span></span></div>`
      : `<div class="dev cab"><span></span><span>NOMBRE</span><span class="fb">FABRICANTE</span><span>IP</span><span class="vs">VISTO</span><span class="st">ESTADO</span></div>`)
    + lista.map(d => {
      const t = tipoDe(d, puerta), auto = tipoAuto(d, puerta);
      const viejo = barrido && new Date(d.ultimo).getTime() < barrido - 120000;
      const est = d.ip === puerta ? `<span class="tag">ROUTER</span>` : esNuevo(d) ? `<span class="tag nuevo">NUEVO</span>` : repetidores.has(d.mac) ? `<span class="tag">REPETIDOR</span>` : "";
      const rep = d.via ? v.dispositivos.find(x => x.mac === d.via) : undefined;
      const sub = d.modelo && d.modelo !== nombreDe(d, puerta) ? `<small>${esc(d.modelo)}</small>` : d.via ? `<small>Por ${rep ? esc(nombreDe(rep, puerta)) : "el repetidor"}</small>` : d.privado ? `<small>MAC privada</small>` : "";
      if (editando) return `<div class="dev ed" data-mac="${esc(d.mac)}"><svg class="ico"><use href="#i-${t}"/></svg>
        <input type="text" value="${esc(d.nombre_manual ?? nombreAuto(d, puerta))}" placeholder="${d.privado ? "MAC privada" : "Sin nombre"}" aria-label="Nombre" maxlength="40">
        <select aria-label="Tipo"><option value="">Auto: ${esc(NOMBRE_TIPO[auto.tipo])}${auto.supuesto ? "?" : ""}</option>${opciones(d.tipo_manual ?? "")}</select>
        <span class="ipc" title="${esc(d.mac)}">${esc(d.ip)}</span><span class="st"><button class="btn olvidar" type="button" data-olvidar="${esc(d.mac)}" title="Lo quita de la lista; si vuelve a conectarse, saldrá como nuevo">Olvidar</button></span></div>`;
      return `<div class="dev${viejo ? " viejo" : ""}" data-mac="${esc(d.mac)}" title="${esc(d.mac)}${d.servicios ? " · " + esc(d.servicios) : ""}"><svg class="ico"><use href="#i-${t}"/></svg>
        <span class="nm">${esc(nombreDe(d, puerta))}${sub}</span><span class="fb">${esc(d.fabricante ?? "—")}</span>
        <span class="ipc">${esc(d.ip)}</span><span class="vs">${esc(hace(d.ultimo))}</span><span class="st">${est}</span></div>`;
    }).join("");
  $("red-editar").textContent = editando ? "Hecho" : "Editar nombres y tipos";
  const btn = $<HTMLButtonElement>("red-barrer");
  btn.disabled = v.barriendo;
  btn.textContent = v.barriendo ? "Barriendo…" : "Barrer ahora";
  $("red-dev-foot").textContent = v.barrido ? `BARRIDO ${hhmm(v.barrido)} · CADA 15 MIN · AVISA DE LOS NUEVOS` : TAURI ? "EL PRIMER BARRIDO LLEGA A LOS 3 MIN DE ABRIR LIFE" : "MODO DEMO";
}

async function guardarDispositivo(fila: HTMLElement) {
  if (!estado || !TAURI) return;
  const mac = fila.dataset.mac!;
  const tipo = (fila.querySelector("select") as HTMLSelectElement).value;
  const d0 = estado.dispositivos.find(x => x.mac === mac);
  // Dejar el nombre captado (o vaciar el campo) no guarda nada a mano: sigue el automático.
  let nombre = (fila.querySelector("input") as HTMLInputElement).value.trim();
  if (d0 && nombre === nombreAuto(d0, estado.local?.puerta)) nombre = "";
  try {
    await invoke("red_dispositivo", { mac, nombre: nombre || null, tipo: tipo || null, olvidar: false });
    const d = estado.dispositivos.find(x => x.mac === mac);
    if (d) { d.nombre_manual = nombre || null; d.tipo_manual = tipo || null; d.conocido = true; }
    (fila.querySelector(".ico use") as SVGUseElement).setAttribute("href", `#i-${d ? tipoDe(d, estado.local?.puerta) : "desconocido"}`);
    pintarEsquema(estado);
  } catch (e) { msg(String(e), true); }
}

/** Al pulsar «Hecho» los nuevos quedan revisados, aunque se quede el nombre captado. */
async function conocerNuevos() {
  if (!estado) return;
  const nuevos = estado.dispositivos.filter(esNuevo);
  if (!nuevos.length) return;
  try {
    if (TAURI) await invoke("red_conocidos", { macs: nuevos.map(d => d.mac) });
    nuevos.forEach(d => { d.conocido = true; });
  } catch (e) { msg(String(e), true); }
}

/* ---------- eventos ---------- */

export function iniciarRed(alHecho?: () => void) {
  $("red-diag").addEventListener("click", e => {
    const b = (e.target as HTMLElement).closest("button");
    if (!b) return;
    if (b.dataset.arr) arreglar(b as HTMLButtonElement, b.dataset.arr);
    else if (b.dataset.router) arreglarRouter(b as HTMLButtonElement, b.dataset.router);
    else if (b.dataset.guia) mostrarGuia(b.dataset.guia as Guia);
    else if (b.dataset.nombrar && estado) { editando = true; pintarDispositivos(estado); $("red-devs").scrollIntoView({ behavior: "smooth", block: "start" }); }
  });
  $("red-guia").addEventListener("click", e => {
    const id = (e.target as HTMLElement).id;
    if (id === "red-guia-cerrar") $("red-guia").hidden = true;
    if (id === "red-guia-panel") abrir("router");
  });
  $("red-panel").addEventListener("click", () => abrir("router"));
  $("red-revisar").addEventListener("click", revisarRouter);
  const rtMsg = (t: string, err = false) => { const m = $("rt-msg"); m.textContent = t; m.className = "msg" + (t ? (err ? " err" : " ok") : ""); };
  $("rt-form").addEventListener("submit", async e => {
    e.preventDefault();
    if (!TAURI) { rtMsg("En el modo demo no se conecta nada."); return; }
    const u = $<HTMLInputElement>("rt-user"), c = $<HTMLInputElement>("rt-pass"), btn = $<HTMLButtonElement>("rt-connect");
    btn.disabled = true;
    rtMsg("Entrando en el panel…");
    try {
      const p = await invoke<Panel>("router_conectar", { usuario: u.value, clave: c.value });
      c.value = "";
      rtMsg(`Conectado: ${p.modelo}, firmware ${p.firmware}.`);
      await cargarRed();
    } catch (err) { rtMsg(String(err), true); }
    finally { btn.disabled = false; }
  });
  $("rt-off").addEventListener("click", async () => {
    if (!TAURI) return;
    try { await invoke("router_olvidar"); rtMsg("Usuario y contraseña del panel borrados."); await cargarRed(); }
    catch (err) { rtMsg(String(err), true); }
  });
  $("red-ubic").addEventListener("click", () => abrir("ubicacion"));
  $("red-vel").addEventListener("click", async () => {
    if (velMidiendo) return;
    if (!TAURI) { msg("En el modo demo no se mide la velocidad."); return; }
    velMidiendo = true;
    const b = $<HTMLButtonElement>("red-vel");
    b.disabled = true;
    b.textContent = "Midiendo…";
    $("red-vel-foot").textContent = "UNOS 35 MB · 10–30 S";
    try { await invoke<Velocidad>("red_velocidad"); await cargarRed(); }
    catch (e) { msg(String(e), true); }
    finally { velMidiendo = false; b.disabled = false; b.textContent = "Probar velocidad"; }
  });
  $("red-barrer").addEventListener("click", async () => {
    if (!TAURI) { msg("En el modo demo no se barre la red."); return; }
    const b = $<HTMLButtonElement>("red-barrer");
    b.disabled = true;
    b.textContent = "Barriendo…";
    try { pintar(await invoke<RedView>("red_barrer")); }
    catch (e) { msg(String(e), true); b.disabled = false; b.textContent = "Barrer ahora"; }
  });
  $("red-editar").addEventListener("click", async () => {
    if (editando) { alHecho?.(); await conocerNuevos(); }
    editando = !editando;
    if (estado) pintar(estado);
  });
  $("red-devs").addEventListener("change", e => {
    const fila = (e.target as HTMLElement).closest<HTMLElement>(".dev[data-mac]");
    if (fila && editando) guardarDispositivo(fila);
  });
  $("red-devs").addEventListener("click", async e => {
    const mac = (e.target as HTMLElement).closest<HTMLElement>("[data-olvidar]")?.dataset.olvidar;
    if (!mac || !TAURI || !estado) return;
    try {
      await invoke("red_dispositivo", { mac, nombre: null, tipo: null, olvidar: true });
      estado.dispositivos = estado.dispositivos.filter(d => d.mac !== mac);
      pintarDispositivos(estado);
      pintarEsquema(estado);
    } catch (err) { msg(String(err), true); }
  });
  const editarNodo = (mac: string) => {
    if (!estado) return;
    editando = true;
    pintarDispositivos(estado);
    const fila = document.querySelector<HTMLElement>(`#red-devs .dev[data-mac="${CSS.escape(mac)}"]`);
    fila?.scrollIntoView({ behavior: "smooth", block: "center" });
    fila?.querySelector("input")?.focus();
  };
  $("red-esq").addEventListener("click", e => {
    const mac = (e.target as Element).closest<SVGGElement>("g[data-mac]")?.dataset.mac;
    if (mac) editarNodo(mac);
  });
  $("red-esq").addEventListener("keydown", e => {
    const mac = (e.target as Element).closest<SVGGElement>("g[data-mac]")?.dataset.mac;
    if (mac && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); editarNodo(mac); }
  });
  new ResizeObserver(() => { if (estado && visible()) pintarEsquema(estado, false); }).observe($("red-esq"));
  if (TAURI) {
    listen("red-updated", () => { if (visible()) cargarRed(); });
    setInterval(() => { if (visible() && !document.hidden) cargarRed(); }, 60000);
  }
}

async function abrir(que: "router" | "ubicacion") {
  if (!TAURI) { msg("En el modo demo no se abre nada."); return; }
  try { await invoke("red_abrir", { que }); } catch (e) { msg(String(e), true); }
}

/* ---------- datos de ejemplo ---------- */

function demo(): RedView {
  const ahora = Date.now();
  const iso = (msAtras: number) => new Date(ahora - msAtras).toISOString();
  const d = (ip: number, nombre: string | null, fab: string | null, servicios = "", extra: Partial<Dispositivo> = {}): Dispositivo => ({
    mac: `02:00:00:00:00:${pad(ip)}`, ip: `192.168.1.${ip}`, nombre, fabricante: fab, servicios, modelo: null, tipo_upnp: null,
    privado: false, nombre_manual: null, tipo_manual: null, primero: iso(30 * 86400000), ultimo: iso(60000), ...extra,
  });
  const medidas: Medida[] = [];
  for (let i = 24 * 60; i >= 0; i -= 2) {
    const t = ahora - i * 60000, h = new Date(t).getHours();
    const tarde = h >= 19 && h <= 23 ? 1 : 0;
    const r = 2 + tarde * 6 + ((i * 37) % 11) * .4 + (i % 97 === 0 ? 40 : 0);
    medidas.push({ ts: new Date(t).toISOString(), router_ms: i % 389 === 0 ? null : r, inet_ms: r + 12 + ((i * 53) % 9), perdida: i % 61 === 0 ? 25 : 0, dns_ms: 14 + (i % 7), senal: 31, rx: 144 });
  }
  return {
    local: { alias: "Wi-Fi", indice: 12, ip: "192.168.1.139", prefijo: 24, puerta: "192.168.1.1" },
    wifi: {
      wifi: { ssid: "CASA-5G", perfil: "CASA-5G", bssid: "50:42:89:00:00:01", senal: 31, rssi: -78, canal: 36, banda: "5 GHz", rx_mbps: 144, tx_mbps: 103, radio: "802.11ax", descripcion: "Intel Wi-Fi 6 AX201", principal: true },
      cercanas: [
        { ssid: "CASA", bssid: "a", canal: 6, banda: "2,4 GHz", senal: 70, rssi: -55, tuya: false }, { ssid: "VECINO-1", bssid: "b", canal: 6, banda: "2,4 GHz", senal: 50, rssi: -66, tuya: false },
        { ssid: "VECINO-2", bssid: "c", canal: 1, banda: "2,4 GHz", senal: 40, rssi: -72, tuya: false }, { ssid: "VECINO-3", bssid: "d", canal: 11, banda: "2,4 GHz", senal: 35, rssi: -76, tuya: false },
        { ssid: "CASA-5G", bssid: "50:42:89:00:00:01", canal: 36, banda: "5 GHz", senal: 31, rssi: -78, tuya: true }, { ssid: "VECINO-5G", bssid: "e", canal: 44, banda: "5 GHz", senal: 45, rssi: -70, tuya: false },
        { ssid: "VECINO-6", bssid: "f", canal: 7, banda: "2,4 GHz", senal: 30, rssi: -79, tuya: false },
      ],
      sin_permiso: false, adaptador: true,
    },
    dispositivos: [
      d(1, null, "ZTE"),
      d(135, "43\" Crystal UHD", "Samsung", "_airplay._tcp _spotify-connect._tcp", { modelo: "UCU8000", tipo_upnp: "urn:dial-multiscreen-org:device:dialreceiver:1" }),
      d(145, "Brother DCP-L3560CDW series", "Brother", "_ipp._tcp _printer._tcp"),
      d(143, "Portátil de casa", null, "_smb._tcp _airplay._tcp _companion-link._tcp", { privado: true }),
      d(140, null, null, "", { privado: true }),
      d(131, "Cocina", "Google", "_googlecast._tcp", { modelo: "Google Nest Mini" }),
      d(150, null, "Roborock"), d(151, null, "BSH Hausgeräte"), d(152, null, "Espressif"),
      d(149, null, null, "", { mac: "42:e1:5d:54:1b:cb" }),
      d(122, "PS5", "Sony Interactive Entertainment", "", { via: "42:e1:5d:54:1b:cb" }),
      d(162, null, null, "", { mac: "42:e1:5d:54:1b:cb@192.168.1.162", via: "42:e1:5d:54:1b:cb" }),
      d(132, "Galaxy S24", "Samsung", "", { privado: true, via: "42:e1:5d:54:1b:cb" }),
      d(188, null, null, "", { privado: true, primero: iso(3 * 3600000) }),
      d(160, null, "Tuya Smart", "", { ultimo: iso(5 * 3600000) }),
    ],
    medidas,
    router: null,
    velocidad: { bajada_mbps: 118, subida_mbps: 92, reposo_ms: 4, carga_ms: 88, ts: iso(2 * 3600000) },
    arreglos: [],
    barrido: iso(4 * 60000),
    barriendo: false,
    panel_conectado: true,
    panel: {
      ts: iso(10 * 60000), modelo: "H3600 V9", firmware: "V9.0.0P12", clientes_wifi: 7, band_steering: false,
      radios: [
        { inst: "DEV.WIFI.RD1", banda: "2.4GHz", encendida: true, auto: true, canal: 1, ancho: "40MHz", potencia: "100%" },
        { inst: "DEV.WIFI.RD2", banda: "5GHz", encendida: true, auto: true, canal: 36, ancho: "80MHz", potencia: "100%" },
      ],
      redes: [["CASA", "2.4GHz"], ["CASA-5G", "5GHz"]],
      vecinas: [{ ssid: "VECINO", canal: 100, senal: -81 }],
      propuestas: [{ id: "ancho-DEV.WIFI.RD1", sev: "media", texto: "El ancho de canal de 2,4 GHz es 40 MHz; lo recomendable es 20 MHz." }],
    },
  };
}
