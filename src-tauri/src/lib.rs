mod banco;
mod claude;
mod db;
mod github;
mod gmail;
mod instagram;
mod movimiento;
mod red;
mod router;
mod secrets;
mod tokens;
mod youtube;

use db::Db;
use serde::Serialize;
use serde_json::Value;
use std::sync::Mutex;
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};

/// Gmail cada 10 minutos; GitHub cada 6 vueltas (una hora).
const TICK: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const GITHUB_EVERY: u32 = 6;

#[derive(Serialize)]
struct SourceStatus<T> {
    connected: bool,
    snapshot: Option<T>,
}

/// Clave de cifrado de `life.db`: se crea la primera vez y se guarda en el
/// Administrador de credenciales de Windows. Nunca toca el disco ni la interfaz.
fn db_key() -> Result<String, String> {
    const NAME: &str = "db_key";
    if let Some(k) = secrets::get(NAME)? {
        return Ok(k);
    }
    let k = db::new_key();
    secrets::set(NAME, &k)?;
    Ok(k)
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Atajo global: si LIFE está delante, a la bandeja; si no, al frente.
fn alternar_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let delante = w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false) && w.is_focused().unwrap_or(false);
        if delante {
            let _ = w.hide();
        } else {
            show_main(app);
        }
    }
}

/// Descarga, guarda y avisa a la interfaz. No retiene la base de datos mientras espera a la red.
async fn sync_github(app: &AppHandle) -> Result<github::Snapshot, String> {
    let token = secrets::get(github::TOKEN)?.ok_or("GitHub no está conectado.")?;
    let result = github::fetch(&token).await;
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    match result {
        Ok(snap) => {
            let json = serde_json::to_string(&snap).map_err(|e| e.to_string())?;
            db::save_snapshot(&conn, "github", &json, &snap.synced_at).map_err(|e| e.to_string())?;
            for d in &snap.days {
                let _ = conn.execute(
                    "INSERT INTO metricas_diarias (fuente, clave, fecha, valor) VALUES ('github', 'contribuciones', ?1, ?2)
                     ON CONFLICT(fuente, clave, fecha) DO UPDATE SET valor = excluded.valor",
                    rusqlite::params![d.date, d.count],
                );
            }
            db::log_sync(&conn, "github", true, None);
            drop(conn);
            let _ = app.emit("github-updated", &snap);
            Ok(snap)
        }
        Err(e) => {
            db::log_sync(&conn, "github", false, Some(&e));
            Err(e)
        }
    }
}

#[tauri::command]
fn github_status(app: AppHandle) -> Result<SourceStatus<github::Snapshot>, String> {
    let connected = secrets::get(github::TOKEN)?.is_some();
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let snapshot = db::snapshot(&conn, "github")
        .map_err(|e| e.to_string())?
        .and_then(|j| serde_json::from_str(&j).ok());
    Ok(SourceStatus { connected, snapshot })
}

/// Comprueba el token contra GitHub antes de guardarlo.
#[tauri::command]
async fn github_connect(app: AppHandle, token: String) -> Result<github::Snapshot, String> {
    let token = token.trim().to_string();
    if token.is_empty() {
        return Err("Pega el token de GitHub.".into());
    }
    github::fetch(&token).await?;
    secrets::set(github::TOKEN, &token)?;
    sync_github(&app).await
}

#[tauri::command]
async fn github_sync(app: AppHandle) -> Result<github::Snapshot, String> {
    sync_github(&app).await
}

#[tauri::command]
fn github_disconnect(app: AppHandle) -> Result<(), String> {
    secrets::delete(github::TOKEN)?;
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::delete_snapshot(&conn, "github").map_err(|e| e.to_string())
}

// ── Instagram ─────────────────────────────────────────────────────────────

/// Seguidores por día que LIFE ha ido guardando (Meta solo da el número de hoy).
fn ig_historia(conn: &rusqlite::Connection) -> Vec<instagram::Dia> {
    let Ok(mut st) = conn.prepare(
        "SELECT fecha, valor FROM metricas_diarias WHERE fuente = 'instagram' AND clave = 'seguidores' ORDER BY fecha",
    ) else {
        return Vec::new();
    };
    st.query_map([], |r| Ok(instagram::Dia { fecha: r.get(0)?, valor: r.get::<_, f64>(1)? as i64 }))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

/// Renueva el token cada 7 días (dura 60) y descarga perfil, publicaciones y estadísticas.
async fn sync_instagram(app: &AppHandle) -> Result<instagram::Snapshot, String> {
    let mut token = secrets::get(instagram::TOKEN)?.ok_or("Instagram no está conectado.")?;
    let renovar = {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::ajuste(&conn, "ig_renovado")
            .map_err(|e| e.to_string())?
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
            .is_none_or(|t| chrono::Utc::now() - t.with_timezone(&chrono::Utc) > chrono::Duration::days(7))
    };
    // Solo los tokens del inicio de sesión de Instagram se renuevan así; los de Unified login
    // caducan según la configuración de la app (y se regeneran en el panel de Meta).
    if renovar && instagram::es_token_ig(&token) {
        match instagram::renovar(&token).await {
            Ok(nuevo) => {
                secrets::set(instagram::TOKEN, &nuevo)?;
                token = nuevo;
                let state = app.state::<Db>();
                let conn = state.0.lock().map_err(|e| e.to_string())?;
                db::set_ajuste(&conn, "ig_renovado", &gmail::utc(chrono::Utc::now())).map_err(|e| e.to_string())?;
            }
            // Un token recién creado (menos de 24 h) aún no se puede renovar: se intenta otro día.
            Err(e) => log::info!("instagram: sin renovar el token ({e})"),
        }
    }
    let result = instagram::fetch(&token).await;
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    match result {
        Ok(mut snap) => {
            let hoy = chrono::Local::now().format("%Y-%m-%d").to_string();
            let _ = conn.execute(
                "INSERT INTO metricas_diarias (fuente, clave, fecha, valor) VALUES ('instagram', 'seguidores', ?1, ?2)
                 ON CONFLICT(fuente, clave, fecha) DO UPDATE SET valor = excluded.valor",
                rusqlite::params![hoy, snap.followers],
            );
            snap.historia = ig_historia(&conn);
            if let Err(e) = db::guardar_publicaciones(&conn, &snap.leidas) {
                log::warn!("instagram: no se guardaron las publicaciones ({e})");
            }
            let desde = (chrono::Local::now() - chrono::Duration::days(372)).format("%Y-%m-%d").to_string();
            snap.actividad = db::actividad_ig(&conn, &desde)
                .unwrap_or_default()
                .into_iter()
                .map(|(fecha, posts, historias)| instagram::DiaPub { fecha, posts, historias })
                .collect();
            let json = serde_json::to_string(&snap).map_err(|e| e.to_string())?;
            db::save_snapshot(&conn, "instagram", &json, &snap.synced_at).map_err(|e| e.to_string())?;
            db::log_sync(&conn, "instagram", true, None);
            drop(conn);
            let _ = app.emit("instagram-updated", &snap);
            Ok(snap)
        }
        Err(e) => {
            db::log_sync(&conn, "instagram", false, Some(&e));
            Err(e)
        }
    }
}

#[tauri::command]
fn instagram_status(app: AppHandle) -> Result<SourceStatus<instagram::Snapshot>, String> {
    let connected = secrets::get(instagram::TOKEN)?.is_some();
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let snapshot = db::snapshot(&conn, "instagram")
        .map_err(|e| e.to_string())?
        .and_then(|j| serde_json::from_str::<instagram::Snapshot>(&j).ok())
        .map(|mut s| {
            s.historia = ig_historia(&conn);
            s
        });
    Ok(SourceStatus { connected, snapshot })
}

/// Comprueba el token contra Instagram antes de guardarlo.
#[tauri::command]
async fn instagram_connect(app: AppHandle, token: String) -> Result<instagram::Snapshot, String> {
    let token: String = token.split_whitespace().collect();
    if token.len() < 20 {
        return Err("Pega el token de Instagram.".into());
    }
    instagram::fetch(&token).await?;
    secrets::set(instagram::TOKEN, &token)?;
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        // Recién generado: se renovará dentro de una semana.
        db::set_ajuste(&conn, "ig_renovado", &gmail::utc(chrono::Utc::now())).map_err(|e| e.to_string())?;
    }
    sync_instagram(&app).await
}

#[tauri::command]
async fn instagram_sync(app: AppHandle) -> Result<instagram::Snapshot, String> {
    sync_instagram(&app).await
}

/// Abre una publicación en el navegador. Solo enlaces de instagram.com.
#[tauri::command]
fn instagram_abrir(app: AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let u: tauri::Url = url.parse().map_err(|_| "Enlace no válido.".to_string())?;
    if u.scheme() != "https" || !matches!(u.host_str(), Some("www.instagram.com" | "instagram.com")) {
        return Err("Solo se abren enlaces de instagram.com.".into());
    }
    app.opener().open_url(u.as_str(), None::<&str>).map_err(|e| e.to_string())
}

/// Borra el token. El historial de seguidores se queda en life.db.
#[tauri::command]
fn instagram_disconnect(app: AppHandle) -> Result<(), String> {
    secrets::delete(instagram::TOKEN)?;
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let _ = conn.execute("DELETE FROM ajustes WHERE clave = 'ig_renovado'", []);
    db::delete_snapshot(&conn, "instagram").map_err(|e| e.to_string())
}

// ── Sonidos ───────────────────────────────────────────────────────────────

/// Efectos de sonido. Van dentro del instalador (recursos `sonidos/`, uso personal) pero no al
/// repositorio público (`src-tauri/sonidos/` está en .gitignore). Si faltan, se buscan en el
/// ajuste `sonidos_dir` o en `core-inspiration/FX`.
const SONIDOS: [(&str, &str); 11] = [
    ("hecho", "0x66-shoot-eco.wav"),
    ("eleccion", "0x7F-waepon-deselect.wav"),
    ("claude", "0x17-codec-selection.wav"),
    ("pestana", "0x09-wapon-select.wav"),
    ("error", "0x23-no-pass-error.wav"),
    ("radar", "0x0E-radar-load.wav"),
    ("combo", "0x15-nano-machine-open.wav"),
    ("cerrar", "0x21-codec-close.wav"),
    ("encargo", "0x10-codec-call.wav"),
    ("graficas", "0x3A-granade-chaff.wav"),
    ("inicio", "0x7B-AAhhhh.wav"),
];
const SONIDOS_DIR: &str = r"C:\proyects\life\core-inspiration\FX";

#[tauri::command]
fn sonido(app: AppHandle, nombre: String) -> Result<tauri::ipc::Response, String> {
    let archivo = SONIDOS.iter().find(|(k, _)| *k == nombre).map(|(_, f)| *f).ok_or("Sonido desconocido.")?;
    let ajuste = {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::ajuste(&conn, "sonidos_dir").map_err(|e| e.to_string())?
    };
    let mut sitios: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(r) = app.path().resource_dir() {
        sitios.push(r.join("sonidos"));
    }
    sitios.extend(ajuste.map(std::path::PathBuf::from));
    sitios.push(std::path::PathBuf::from(SONIDOS_DIR));
    let bytes = sitios
        .iter()
        .find_map(|d| std::fs::read(d.join(archivo)).ok())
        .ok_or_else(|| format!("No encuentro el sonido {archivo}."))?;
    Ok(tauri::ipc::Response::new(bytes))
}

// ── Radar de vida ─────────────────────────────────────────────────────────

const EJES: [&str; 6] = ["trabajo", "dinero", "creacion", "cuerpo", "gente", "descanso"];

/// Semana ISO de hoy, «2026-W47».
fn semana_iso(d: chrono::NaiveDate) -> String {
    use chrono::Datelike;
    let w = d.iso_week();
    format!("{}-W{:02}", w.year(), w.week())
}

#[tauri::command]
fn radar_status(app: AppHandle) -> Result<Vec<db::Semana>, String> {
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::radar(&conn).map_err(|e| e.to_string())
}

/// Claude puntúa la semana con los datos que manda la interfaz y se guarda.
#[tauri::command]
async fn radar_auto(app: AppHandle, contexto: String) -> Result<Vec<db::Semana>, String> {
    let dir = claude_dir(&app)?;
    let modelo = claude_modelo(&app);
    let hoy = chrono::Local::now();
    let semana = semana_iso(hoy.date_naive());
    let texto = format!("Hoy es {} (semana {semana}). Datos de LIFE (JSON):\n{contexto}", hoy.format("%A %d/%m/%Y"));
    let (res, usos) = tauri::async_runtime::spawn_blocking(move || {
        claude::preguntar_uso(&dir, &modelo, claude::SISTEMA_RADAR, &texto, std::time::Duration::from_secs(180))
    })
    .await
    .map_err(|e| e.to_string())??;
    anotar_tokens(&app, &usos);
    let v = claude::json_de(&res).ok_or("Claude no devolvió las notas del radar en el formato esperado.")?;
    let mut valores = std::collections::HashMap::new();
    for e in EJES {
        let n = v[e].as_f64().ok_or_else(|| format!("Falta la nota de {e}."))?;
        valores.insert(e.to_string(), n.round().clamp(0.0, 10.0) as u8);
    }
    // La nota guarda el resumen y los motivos de cada eje (JSON) para enseñarlos en Hoy.
    let nota = serde_json::json!({ "resumen": v["resumen"], "razones": v["razones"], "auto": true }).to_string();
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::guardar_semana(&conn, &db::Semana { semana, valores, nota, guardado: gmail::utc(chrono::Utc::now()) }).map_err(|e| e.to_string())?;
    db::radar(&conn).map_err(|e| e.to_string())
}

// ── Claude: parte del día, parte semanal y preguntas ──────────────────────

#[derive(Serialize)]
struct ClaudeView {
    #[serde(flatten)]
    estado: claude::Estado,
    /// Usar Claude para el parte (si no, el parte local de siempre).
    activo: bool,
    modelo: String,
    diario: Option<db::Parte>,
    semanal: Option<db::Parte>,
}

/// Suma los tokens de una llamada de LIFE a Claude al panel de tokens.
fn anotar_tokens(app: &AppHandle, usos: &[tokens::Uso]) {
    let state = app.state::<Db>();
    if let Ok(conn) = state.0.lock() {
        let _ = tokens::registrar_life(&conn, usos);
    }
}

#[derive(Serialize)]
struct TokensView {
    filas: Vec<tokens::Fila>,
    leido: Option<String>,
}

/// Lee lo nuevo de los registros de Claude Code (si hace más de 10 min) y devuelve 35 días.
#[tauri::command]
async fn tokens_status(app: AppHandle, forzar: bool) -> Result<TokensView, String> {
    let (toca, leido) = {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        let leido = db::ajuste(&conn, "tokens_leido").map_err(|e| e.to_string())?;
        let toca = forzar
            || leido
                .as_deref()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .is_none_or(|t| chrono::Utc::now() - t.with_timezone(&chrono::Utc) > chrono::Duration::minutes(10));
        (toca, leido)
    };
    let mut leido = leido;
    if let (true, Some(base)) = (toca, tokens::carpeta()) {
        let a = app.clone();
        tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
            // La base solo se bloquea un instante al principio y al final; leer los archivos va sin ella.
            let state = a.state::<Db>();
            let offs = { let conn = state.0.lock().map_err(|e| e.to_string())?; tokens::offsets(&conn).map_err(|e| e.to_string())? };
            let lecturas = tokens::leer(&base, &offs);
            let mut conn = state.0.lock().map_err(|e| e.to_string())?;
            tokens::guardar(&mut conn, &lecturas).map_err(|e| e.to_string())?;
            db::set_ajuste(&conn, "tokens_leido", &gmail::utc(chrono::Utc::now())).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())??;
        leido = Some(gmail::utc(chrono::Utc::now()));
    }
    let desde = (chrono::Local::now() - chrono::Duration::days(35)).format("%Y-%m-%d").to_string();
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    Ok(TokensView { filas: tokens::filas(&conn, &desde).map_err(|e| e.to_string())?, leido })
}

// ── Red (F6) ──────────────────────────────────────────────────────────────

static BARRIENDO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Medida cada minuto; barrido de dispositivos cada 15.
const RED_BARRIDO_CADA: u32 = 15;

#[derive(Serialize)]
struct RedView {
    local: Option<red::Local>,
    wifi: red::WifiEstado,
    dispositivos: Vec<db::Dispositivo>,
    medidas: Vec<red::Medida>,
    router: Option<red::Router>,
    velocidad: Option<red::Velocidad>,
    arreglos: Vec<db::Arreglo>,
    barrido: Option<String>,
    barriendo: bool,
    /// Última lectura del panel del router (solo si hay usuario y contraseña guardados).
    panel: Option<router::Panel>,
    panel_conectado: bool,
}

fn red_view(app: &AppHandle, local: Option<red::Local>, wifi: red::WifiEstado) -> Result<RedView, String> {
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let e = |e: rusqlite::Error| e.to_string();
    let json = |k: &str| db::ajuste(&conn, k).ok().flatten();
    let desde = gmail::utc(chrono::Utc::now() - chrono::Duration::hours(24));
    Ok(RedView {
        local,
        wifi,
        dispositivos: db::dispositivos(&conn).map_err(e)?,
        medidas: db::medidas(&conn, &desde).map_err(e)?,
        router: json("red_router").and_then(|s| serde_json::from_str(&s).ok()),
        velocidad: json("red_velocidad").and_then(|s| serde_json::from_str(&s).ok()),
        arreglos: db::arreglos(&conn).map_err(e)?,
        barrido: json("red_barrido"),
        barriendo: BARRIENDO.load(std::sync::atomic::Ordering::Relaxed),
        panel: json("red_panel").and_then(|s| serde_json::from_str(&s).ok()),
        panel_conectado: secrets::get("router_pass").ok().flatten().is_some(),
    })
}

async fn red_leer_local(escanear: bool) -> (Option<red::Local>, red::WifiEstado) {
    tauri::async_runtime::spawn_blocking(move || {
        let l = red::local();
        let w = red::wifi(l.as_ref(), escanear);
        (l, w)
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
async fn red_status(app: AppHandle, escanear: bool) -> Result<RedView, String> {
    let (l, w) = red_leer_local(escanear).await;
    red_view(&app, l, w)
}

/// Tabla de fabricantes del IEEE: se descarga una vez al mes (unos 4 MB) y se guarda compacta.
async fn red_oui(app: &AppHandle) -> std::collections::HashMap<String, String> {
    let Ok(dir) = app.path().app_data_dir() else { return Default::default() };
    let ruta = dir.join("oui.txt");
    let vieja = std::fs::metadata(&ruta)
        .and_then(|m| m.modified())
        .map(|t| t.elapsed().unwrap_or_default() > std::time::Duration::from_secs(30 * 86_400))
        .unwrap_or(true);
    if vieja {
        let r = async {
            let c = reqwest::Client::builder().timeout(std::time::Duration::from_secs(90)).user_agent("LIFE").build().map_err(|e| e.to_string())?;
            let csv = c.get(red::OUI_URL).send().await.map_err(|e| e.to_string())?.error_for_status().map_err(|e| e.to_string())?.text().await.map_err(|e| e.to_string())?;
            let t = red::compactar_oui(&csv);
            if t.len() < 100_000 {
                return Err("tabla OUI demasiado corta".to_string());
            }
            std::fs::write(&ruta, t).map_err(|e| e.to_string())
        }
        .await;
        if let Err(e) = r {
            log::warn!("red: no se pudo bajar la tabla de fabricantes: {e}");
        }
    }
    std::fs::read_to_string(&ruta).map(|t| red::cargar_oui(&t)).unwrap_or_default()
}

/// Barrido de dispositivos. Avisa de los nuevos salvo en el primer barrido (que trae a todos).
async fn red_barrido(app: &AppHandle) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    if BARRIENDO.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let r = async {
        let local = tauri::async_runtime::spawn_blocking(red::local).await.map_err(|e| e.to_string())?.ok_or("Sin red.")?;
        let oui = red_oui(app).await;
        let clientes: Vec<router::Cliente> = {
            let state = app.state::<Db>();
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            db::ajuste(&conn, "red_panel").ok().flatten().and_then(|s| serde_json::from_str::<router::Panel>(&s).ok()).map(|p| p.clientes).unwrap_or_default()
        };
        let (vistos, router) = red::barrer(&local, &oui, &clientes).await;
        let ahora = gmail::utc(chrono::Utc::now());
        let (nuevas, primero) = {
            let state = app.state::<Db>();
            let mut conn = state.0.lock().map_err(|e| e.to_string())?;
            let primero = db::ajuste(&conn, "red_barrido").map_err(|e| e.to_string())?.is_none();
            let nuevas = db::guardar_vistos(&mut conn, &vistos, &ahora).map_err(|e| e.to_string())?;
            if let Some(r) = &router {
                let _ = db::set_ajuste(&conn, "red_router", &serde_json::to_string(r).unwrap_or_default());
            }
            db::set_ajuste(&conn, "red_barrido", &ahora).map_err(|e| e.to_string())?;
            (nuevas, primero)
        };
        log::info!("red: barrido con {} dispositivos ({} nuevos)", vistos.len(), nuevas.len());
        if !primero {
            use tauri_plugin_notification::NotificationExt;
            if nuevas.len() > 3 {
                let _ = app.notification().builder().title("Dispositivos nuevos en la red").body(format!("{} aparatos nuevos · míralos en F6", nuevas.len())).show();
            }
            for m in nuevas.iter().filter(|_| nuevas.len() <= 3) {
                if let Some(v) = vistos.iter().find(|v| &v.mac == m) {
                    let quien = v.nombre.clone().or_else(|| v.fabricante.clone()).unwrap_or_else(|| if v.privado { "MAC privada".into() } else { "sin nombre".into() });
                    let _ = app.notification().builder().title("Dispositivo nuevo en la red").body(format!("{quien} · {}", v.ip)).show();
                }
            }
        }
        Ok::<(), String>(())
    }
    .await;
    BARRIENDO.store(false, Ordering::SeqCst);
    let _ = app.emit("red-updated", ());
    r
}

#[tauri::command]
async fn red_barrer(app: AppHandle) -> Result<RedView, String> {
    red_barrido(&app).await?;
    let (l, w) = red_leer_local(false).await;
    red_view(&app, l, w)
}

/// Medida del minuto: latencia, pérdida, DNS y la señal del Wi-Fi.
async fn red_medir(app: &AppHandle) {
    let m = tauri::async_runtime::spawn_blocking(|| {
        let l = red::local()?;
        let mut m = red::medir(&l);
        if let Some(w) = red::wifi(Some(&l), false).wifi.filter(|w| w.principal) {
            m.senal = Some(w.senal);
            m.rx = Some(w.rx_mbps);
        }
        Some(m)
    })
    .await
    .ok()
    .flatten();
    if let Some(m) = m {
        let state = app.state::<Db>();
        if let Ok(conn) = state.0.lock() {
            let _ = db::guardar_medida(&conn, &m);
        }
    }
}

#[tauri::command]
async fn red_velocidad(app: AppHandle) -> Result<red::Velocidad, String> {
    let puerta = tauri::async_runtime::spawn_blocking(red::local).await.ok().flatten().and_then(|l| l.puerta.parse().ok());
    let v = red::velocidad(puerta).await?;
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::set_ajuste(&conn, "red_velocidad", &serde_json::to_string(&v).unwrap_or_default()).map_err(|e| e.to_string())?;
    Ok(v)
}

/// Mediana de tres pings a internet (para comparar antes y después de un arreglo).
fn red_latencia() -> Option<f64> {
    let mut v: Vec<f64> = (0..3).filter_map(|_| red::ping(red::INTERNET, 1500)).collect();
    v.sort_by(|a, b| a.total_cmp(b));
    v.get(v.len() / 2).copied()
}

// ── Panel del router (router.rs) ─────────────────────────────────────────

fn router_credenciales() -> Result<(String, String), String> {
    let u = secrets::get("router_user")?.ok_or("Falta conectar el panel del router (F7).")?;
    let p = secrets::get("router_pass")?.ok_or("Falta conectar el panel del router (F7).")?;
    Ok((u, p))
}

fn router_puerta() -> Result<String, String> {
    Ok(red::local().ok_or("Sin red.")?.puerta)
}

/// Entra, lee y sale siempre (el panel admite pocas sesiones a la vez).
async fn router_leer(usuario: &str, clave: &str) -> Result<router::Panel, String> {
    let s = router::entrar(&router_puerta()?, usuario, clave).await?;
    let p = router::leer(&s).await;
    s.salir().await;
    p
}

fn router_guardar_panel(app: &AppHandle, p: Option<&router::Panel>) -> Result<(), String> {
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    match p {
        Some(p) => db::set_ajuste(&conn, "red_panel", &serde_json::to_string(p).map_err(|e| e.to_string())?),
        None => db::set_ajuste(&conn, "red_panel", ""),
    }
    .map_err(|e| e.to_string())
}

/// Comprueba el usuario y la contraseña del panel entrando una vez, y los guarda en las credenciales.
#[tauri::command]
async fn router_conectar(app: AppHandle, usuario: String, clave: String) -> Result<router::Panel, String> {
    let (u, c) = (usuario.trim().to_string(), clave);
    if u.is_empty() || c.is_empty() {
        return Err("Escribe el usuario y la contraseña del panel.".into());
    }
    let p = router_leer(&u, &c).await?;
    secrets::set("router_user", &u)?;
    secrets::set("router_pass", &c)?;
    router_guardar_panel(&app, Some(&p))?;
    log::info!("router: conectado {} {}", p.modelo, p.firmware);
    Ok(p)
}

#[tauri::command]
fn router_olvidar(app: AppHandle) -> Result<(), String> {
    secrets::delete("router_user")?;
    secrets::delete("router_pass")?;
    router_guardar_panel(&app, None)
}

/// «Revisar router»: lee el panel ahora.
#[tauri::command]
async fn router_revisar(app: AppHandle) -> Result<router::Panel, String> {
    let (u, c) = router_credenciales()?;
    let p = router_leer(&u, &c).await?;
    router_guardar_panel(&app, Some(&p))?;
    // Con la lista de clientes nueva, un barrido pone ya la MAC real a lo que va por un repetidor.
    let a = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = red_barrido(&a).await;
    });
    Ok(p)
}

/// ¿Hay router e internet? Dos comprobaciones seguidas buenas, tras dar tiempo a que el Wi-Fi vuelva.
fn router_red_vuelve(puerta: std::net::Ipv4Addr, segundos: u64) -> bool {
    let t0 = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_secs(8));
    let mut buenas = 0;
    while t0.elapsed() < std::time::Duration::from_secs(segundos) {
        if red::ping(puerta, 1000).is_some() && red::ping(red::INTERNET, 1500).is_some() {
            buenas += 1;
            if buenas >= 2 {
                return true;
            }
        } else {
            buenas = 0;
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
    }
    false
}

/// Aplica una propuesta en el router. Guarda lo que había y, si en 90 s no vuelven el router e
/// internet, lo deshace (si el router sigue al alcance).
#[tauri::command]
async fn router_arreglar(app: AppHandle, id: String) -> Result<db::Arreglo, String> {
    let (u, c) = router_credenciales()?;
    let host = router_puerta()?;
    let puerta: std::net::Ipv4Addr = host.parse().map_err(|_| "Puerta de enlace rara.")?;
    let s = router::entrar(&host, &u, &c).await?;
    let p = match router::leer(&s).await {
        Ok(p) => p,
        Err(e) => {
            s.salir().await;
            return Err(e);
        }
    };
    let Some(prop) = p.propuestas.iter().find(|x| x.id == id).cloned() else {
        s.salir().await;
        router_guardar_panel(&app, Some(&p))?;
        return Err("Ese arreglo ya no hace falta: el router ha cambiado desde la última revisión.".into());
    };
    let antes = tauri::async_runtime::spawn_blocking(red_latencia).await.ok().flatten();
    let r = router::cambiar(&s, &p, &prop.cambio).await;
    s.salir().await;
    let (ok, detalle) = match r {
        Err(e) => (false, Some(e)),
        Ok(()) => {
            let vuelve = tauri::async_runtime::spawn_blocking(move || router_red_vuelve(puerta, 90)).await.unwrap_or(false);
            if vuelve {
                (true, None)
            } else if red::ping(puerta, 1500).is_some() {
                // Hay router pero no internet: se deshace.
                let des = async {
                    let s = router::entrar(&host, &u, &c).await?;
                    let p2 = router::leer(&s).await;
                    let r = match p2 {
                        Ok(p2) => router::cambiar(&s, &p2, &prop.deshacer).await,
                        Err(e) => Err(e),
                    };
                    s.salir().await;
                    r
                }
                .await;
                (false, Some(match des {
                    Ok(()) => "Internet no volvió tras el cambio: se dejó como estaba.".to_string(),
                    Err(e) => format!("Internet no volvió y no se pudo deshacer: {e}. Reinicia el router si sigue sin ir."),
                }))
            } else {
                (false, Some("El PC no ve el router tras el cambio, así que no se puede deshacer desde aquí: conecta el PC por cable o reinicia el router (vuelve a lo guardado).".into()))
            }
        }
    };
    let despues = tauri::async_runtime::spawn_blocking(red_latencia).await.ok().flatten();
    if let Ok(p) = router_leer(&u, &c).await {
        let _ = router_guardar_panel(&app, Some(&p));
    }
    let arr = db::Arreglo { ts: gmail::utc(chrono::Utc::now()), accion: format!("router:{id}"), antes, despues, ok, detalle };
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::guardar_arreglo(&conn, &arr).map_err(|e| e.to_string())?;
    }
    log::info!("router: arreglo {} ok={}", arr.accion, arr.ok);
    Ok(arr)
}

/// Un arreglo en este PC. Los de administrador piden permiso a Windows; en el router no se toca nada.
#[tauri::command]
async fn red_arreglar(app: AppHandle, accion: String) -> Result<db::Arreglo, String> {
    let admin = red::necesita_admin(&accion).ok_or("Arreglo desconocido.")?;
    let a = accion.clone();
    let (ok, detalle, antes, despues) = tauri::async_runtime::spawn_blocking(move || {
        let l = red::local().ok_or("Sin red.")?;
        let w = red::wifi(Some(&l), false).wifi;
        let s = red::script(&a, &l, w.as_ref()).ok_or("Este arreglo necesita el Wi-Fi conectado.")?;
        let antes = red_latencia();
        let r = red::ejecutar(&s, admin);
        // Tras reiniciar o reconectar, se espera a que vuelva la red (hasta 25 s).
        let puerta: Option<std::net::Ipv4Addr> = l.puerta.parse().ok();
        let t0 = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_secs(2));
        while t0.elapsed() < std::time::Duration::from_secs(25) && puerta.and_then(|g| red::ping(g, 800)).is_none() {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        let despues = red_latencia();
        Ok::<_, String>((r.is_ok(), r.err(), antes, despues))
    })
    .await
    .map_err(|e| e.to_string())??;
    let arr = db::Arreglo { ts: gmail::utc(chrono::Utc::now()), accion, antes, despues, ok, detalle };
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::guardar_arreglo(&conn, &arr).map_err(|e| e.to_string())?;
    log::info!("red: arreglo {} ok={}", arr.accion, arr.ok);
    Ok(arr)
}

/// Nombre y tipo puestos a mano, u olvidar un dispositivo.
#[tauri::command]
fn red_dispositivo(app: AppHandle, mac: String, nombre: Option<String>, tipo: Option<String>, olvidar: bool) -> Result<(), String> {
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    if olvidar {
        db::red_olvidar(&conn, &mac).map_err(|e| e.to_string())?;
    } else {
        db::red_manual(&conn, &mac, nombre.as_deref(), tipo.as_deref()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Da por revisados los dispositivos nuevos al pulsar «Hecho» en la lista.
#[tauri::command]
fn red_conocidos(app: AppHandle, macs: Vec<String>) -> Result<(), String> {
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::red_conocer(&conn, &macs).map_err(|e| e.to_string())
}

/// Abre el panel del router (solo la puerta de enlace) o el permiso de ubicación de Windows.
#[tauri::command]
fn red_abrir(app: AppHandle, que: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let url = match que.as_str() {
        "router" => format!("http://{}/", red::local().ok_or("Sin red.")?.puerta),
        "ubicacion" => "ms-settings:privacy-location".into(),
        _ => return Err("No se puede abrir.".into()),
    };
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

/// Carpeta vacía desde la que se llama a Claude Code (sin CLAUDE.md ni ajustes de proyecto).
fn claude_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("claude"))
}

fn claude_view(app: &AppHandle, estado: claude::Estado) -> Result<ClaudeView, String> {
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let e = |e: rusqlite::Error| e.to_string();
    Ok(ClaudeView {
        estado,
        activo: db::ajuste(&conn, "claude_activo").map_err(e)?.as_deref() != Some("0"),
        modelo: db::ajuste(&conn, "claude_modelo").map_err(e)?.unwrap_or_else(|| "sonnet".into()),
        diario: db::ultimo_parte(&conn, "diario").map_err(e)?,
        semanal: db::ultimo_parte(&conn, "semanal").map_err(e)?,
    })
}

#[tauri::command]
async fn claude_status(app: AppHandle) -> Result<ClaudeView, String> {
    let dir = claude_dir(&app)?;
    std::fs::create_dir_all(&dir).ok();
    let estado = tauri::async_runtime::spawn_blocking(move || claude::estado(&dir)).await.map_err(|e| e.to_string())?;
    claude_view(&app, estado)
}

#[tauri::command]
async fn claude_ajustes(app: AppHandle, activo: bool, modelo: String) -> Result<ClaudeView, String> {
    if !matches!(modelo.as_str(), "sonnet" | "haiku" | "opus") {
        return Err("Modelo no válido.".into());
    }
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::set_ajuste(&conn, "claude_activo", if activo { "1" } else { "0" }).map_err(|e| e.to_string())?;
        db::set_ajuste(&conn, "claude_modelo", &modelo).map_err(|e| e.to_string())?;
    }
    claude_status(app).await
}

fn claude_modelo(app: &AppHandle) -> String {
    let state = app.state::<Db>();
    let conn = state.0.lock();
    conn.ok().and_then(|c| db::ajuste(&c, "claude_modelo").ok().flatten()).unwrap_or_else(|| "sonnet".into())
}

/// Escribe el parte (diario o semanal) con los datos que manda la interfaz y lo guarda.
#[tauri::command]
async fn parte_generar(app: AppHandle, tipo: String, contexto: String) -> Result<db::Parte, String> {
    let sistema = match tipo.as_str() {
        "diario" => claude::SISTEMA_PARTE,
        "semanal" => claude::SISTEMA_SEMANA,
        _ => return Err("Tipo de parte no válido.".into()),
    };
    let dir = claude_dir(&app)?;
    let modelo = claude_modelo(&app);
    let hoy = chrono::Local::now();
    let texto = format!("Hoy es {}. Datos de LIFE (JSON):\n{contexto}", hoy.format("%A %d/%m/%Y, %H:%M"));
    let (res, usos) = tauri::async_runtime::spawn_blocking(move || {
        claude::preguntar_uso(&dir, &modelo, sistema, &texto, std::time::Duration::from_secs(180))
    })
    .await
    .map_err(|e| e.to_string())??;
    anotar_tokens(&app, &usos);
    let parte = db::Parte {
        fecha: hoy.format("%Y-%m-%d").to_string(),
        tipo,
        texto: res,
        generado: gmail::utc(chrono::Utc::now()),
    };
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::guardar_parte(&conn, &parte).map_err(|e| e.to_string())?;
    Ok(parte)
}

/// Claude (Haiku) propone categoría para comercios que las reglas no reconocen. Solo recibe
/// nombres de comercio, conceptos e importes. Se guarda en `categorias_ia`; lo manual manda.
#[tauri::command]
async fn categorizar_ia(app: AppHandle, comercios: String, categorias: Vec<String>) -> Result<std::collections::HashMap<String, String>, String> {
    let dir = claude_dir(&app)?;
    let texto = format!("Categorías permitidas: {}\nComercios (JSON): {comercios}", serde_json::to_string(&categorias).map_err(|e| e.to_string())?);
    let (res, usos) = tauri::async_runtime::spawn_blocking(move || {
        claude::preguntar_uso(&dir, "haiku", claude::SISTEMA_CATEGORIAS, &texto, std::time::Duration::from_secs(180))
    })
    .await
    .map_err(|e| e.to_string())??;
    anotar_tokens(&app, &usos);
    let v = claude::json_de(&res).ok_or("Claude no devolvió las categorías en el formato esperado.")?;
    let pedidos: std::collections::HashSet<String> = serde_json::from_str::<Vec<Value>>(&comercios)
        .unwrap_or_default()
        .iter()
        .filter_map(|c| c["comercio"].as_str().map(str::to_string))
        .collect();
    let mut out = std::collections::HashMap::new();
    if let Some(obj) = v.as_object() {
        for (k, c) in obj {
            if let Some(c) = c.as_str().filter(|c| categorias.iter().any(|x| x == c)) {
                if pedidos.contains(k) {
                    out.insert(k.clone(), c.to_string());
                }
            }
        }
    }
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::guardar_categorias_ia(&conn, &out, &gmail::utc(chrono::Utc::now())).map_err(|e| e.to_string())?;
    db::categorias_ia(&conn).map_err(|e| e.to_string())
}

/// Pregunta libre al panel, respondida con los datos que manda la interfaz.
#[tauri::command]
async fn preguntar(app: AppHandle, pregunta: String, contexto: String) -> Result<String, String> {
    let pregunta = pregunta.trim().to_string();
    if pregunta.is_empty() {
        return Err("Escribe una pregunta.".into());
    }
    let dir = claude_dir(&app)?;
    let modelo = claude_modelo(&app);
    let texto = format!(
        "Hoy es {}.\nPregunta: {pregunta}\n\nDatos de LIFE (JSON):\n{contexto}",
        chrono::Local::now().format("%A %d/%m/%Y")
    );
    let (res, usos) = tauri::async_runtime::spawn_blocking(move || {
        claude::preguntar_uso(&dir, &modelo, claude::SISTEMA_PREGUNTA, &texto, std::time::Duration::from_secs(180))
    })
    .await
    .map_err(|e| e.to_string())??;
    anotar_tokens(&app, &usos);
    Ok(res)
}

// ── YouTube ───────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct YtView {
    /// Hay ID y secreto del cliente OAuth guardados.
    configurado: bool,
    connected: bool,
    snapshot: Option<youtube::Snapshot>,
}

fn yt_view(app: &AppHandle) -> Result<YtView, String> {
    let configurado = secrets::get(youtube::CLIENT_ID)?.is_some() && secrets::get(youtube::CLIENT_SECRET)?.is_some();
    let connected = secrets::get(youtube::REFRESH)?.is_some();
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let snapshot = db::snapshot(&conn, "youtube").map_err(|e| e.to_string())?.and_then(|j| serde_json::from_str(&j).ok());
    Ok(YtView { configurado, connected, snapshot })
}

fn yt_cliente() -> Result<(String, String), String> {
    Ok((
        secrets::get(youtube::CLIENT_ID)?.ok_or("Falta el ID de cliente de Google.")?,
        secrets::get(youtube::CLIENT_SECRET)?.ok_or("Falta el secreto de cliente de Google.")?,
    ))
}

async fn sync_youtube(app: &AppHandle) -> Result<YtView, String> {
    let (id, secret) = yt_cliente()?;
    let refresh = secrets::get(youtube::REFRESH)?.ok_or("YouTube no está conectado.")?;
    let result = youtube::fetch(&id, &secret, &refresh).await;
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        match &result {
            Ok(snap) => {
                let json = serde_json::to_string(snap).map_err(|e| e.to_string())?;
                db::save_snapshot(&conn, "youtube", &json, &snap.synced_at).map_err(|e| e.to_string())?;
                if let Some(s) = snap.subscribers {
                    let hoy = chrono::Local::now().format("%Y-%m-%d").to_string();
                    let _ = conn.execute(
                        "INSERT INTO metricas_diarias (fuente, clave, fecha, valor) VALUES ('youtube', 'suscriptores', ?1, ?2)
                         ON CONFLICT(fuente, clave, fecha) DO UPDATE SET valor = excluded.valor",
                        rusqlite::params![hoy, s],
                    );
                }
                db::log_sync(&conn, "youtube", true, None);
            }
            Err(e) => db::log_sync(&conn, "youtube", false, Some(e)),
        }
    }
    result?;
    let view = yt_view(app)?;
    let _ = app.emit("youtube-updated", &view);
    Ok(view)
}

#[tauri::command]
fn youtube_status(app: AppHandle) -> Result<YtView, String> {
    yt_view(&app)
}

/// Guarda el ID y el secreto del cliente OAuth (tipo «App de escritorio») de Google Cloud.
#[tauri::command]
fn youtube_configurar(app: AppHandle, client_id: String, secret: String) -> Result<YtView, String> {
    let id = client_id.trim();
    let secret = secret.trim();
    if !id.ends_with(".apps.googleusercontent.com") {
        return Err("El ID de cliente termina en «.apps.googleusercontent.com».".into());
    }
    if secret.len() < 10 {
        return Err("Pega también el secreto del cliente.".into());
    }
    secrets::set(youtube::CLIENT_ID, id)?;
    secrets::set(youtube::CLIENT_SECRET, secret)?;
    yt_view(&app)
}

/// Abre el permiso de Google en el navegador y espera la vuelta en un puerto local.
#[tauri::command]
async fn youtube_conectar(app: AppHandle) -> Result<YtView, String> {
    use tauri_plugin_opener::OpenerExt;
    let (id, secret) = yt_cliente()?;
    let auth = youtube::preparar(&id)?;
    app.opener().open_url(auth.url.clone(), None::<&str>).map_err(|e| e.to_string())?;
    let (code, redirect, verifier) = tauri::async_runtime::spawn_blocking(move || youtube::esperar(auth))
        .await
        .map_err(|e| e.to_string())??;
    show_main(&app);
    let refresh = youtube::canjear(&id, &secret, &code, &redirect, &verifier).await?;
    secrets::set(youtube::REFRESH, &refresh)?;
    sync_youtube(&app).await
}

#[tauri::command]
async fn youtube_sync(app: AppHandle) -> Result<YtView, String> {
    sync_youtube(&app).await
}

/// Quita el permiso en LIFE. Con `todo`, también el ID y el secreto del cliente.
#[tauri::command]
fn youtube_disconnect(app: AppHandle, todo: bool) -> Result<YtView, String> {
    secrets::delete(youtube::REFRESH)?;
    if todo {
        secrets::delete(youtube::CLIENT_ID)?;
        secrets::delete(youtube::CLIENT_SECRET)?;
    }
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::delete_snapshot(&conn, "youtube").map_err(|e| e.to_string())?;
    }
    yt_view(&app)
}

/// Abre un vídeo propio en el navegador.
#[tauri::command]
fn youtube_abrir(app: AppHandle, id: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("Vídeo no válido.".into());
    }
    app.opener().open_url(format!("https://www.youtube.com/watch?v={id}"), None::<&str>).map_err(|e| e.to_string())
}

// ── Gmail · encargos ──────────────────────────────────────────────────────

#[derive(Serialize, Clone)]
struct GmailView {
    connected: bool,
    user: Option<String>,
    synced_at: Option<String>,
    encargos: Vec<gmail::Encargo>,
}

fn gmail_view(app: &AppHandle) -> Result<GmailView, String> {
    let user = secrets::get(gmail::USER)?;
    let connected = user.is_some() && secrets::get(gmail::PASS)?.is_some();
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let synced_at = db::snapshot(&conn, "gmail").map_err(|e| e.to_string())?;
    let encargos = db::encargos(&conn).map_err(|e| e.to_string())?;
    Ok(GmailView { connected, user, synced_at, encargos })
}

/// Encargos sin responder → aviso en el texto del icono de la bandeja.
fn update_tray(app: &AppHandle, view: &GmailView) {
    let sin = view.encargos.iter().filter(|e| e.respondido.is_none() && e.estado == "nuevo").count();
    let tip = match sin {
        0 => "LIFE".to_string(),
        1 => "LIFE · 1 encargo sin responder".to_string(),
        n => format!("LIFE · {n} encargos sin responder"),
    };
    if let Some(tray) = app.tray_by_id("life") {
        let _ = tray.set_tooltip(Some(tip));
    }
}

/// Lee Gmail (en un hilo aparte: IMAP es bloqueante), guarda y avisa a la interfaz.
async fn sync_gmail(app: &AppHandle) -> Result<GmailView, String> {
    let user = secrets::get(gmail::USER)?.ok_or("Gmail no está conectado.")?;
    let pass = secrets::get(gmail::PASS)?.ok_or("Gmail no está conectado.")?;

    let desde = gmail::utc(chrono::Utc::now() - chrono::Duration::days(180));
    let (validity, known, pendientes) = {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        let validity: Option<u32> = db::ajuste(&conn, "gmail_uidvalidity")
            .map_err(|e| e.to_string())?
            .and_then(|v| v.parse().ok());
        let known = db::known_uids(&conn).map_err(|e| e.to_string())?;
        let pendientes = db::pendientes(&conn, &desde).map_err(|e| e.to_string())?;
        (validity, known, pendientes)
    };
    let first_run = validity.is_none();

    let result = tauri::async_runtime::spawn_blocking(move || {
        gmail::fetch(&user, &pass, validity, &known, &pendientes)
    })
    .await
    .map_err(|e| e.to_string())?;

    let mut nuevos = Vec::new();
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        match result {
            Ok(f) => {
                for e in &f.nuevos {
                    if db::insert_encargo(&conn, e).map_err(|e| e.to_string())? {
                        nuevos.push(e.clone());
                    }
                }
                for (id, cuando) in &f.respuestas {
                    db::set_respondido(&conn, id, cuando).map_err(|e| e.to_string())?;
                }
                db::set_ajuste(&conn, "gmail_uidvalidity", &f.uidvalidity.to_string())
                    .map_err(|e| e.to_string())?;
                let now = gmail::utc(chrono::Utc::now());
                db::save_snapshot(&conn, "gmail", &now, &now).map_err(|e| e.to_string())?;
                db::log_sync(&conn, "gmail", true, Some(&format!("{} nuevos", nuevos.len())));
            }
            Err(e) => {
                db::log_sync(&conn, "gmail", false, Some(&e));
                return Err(e);
            }
        }
    }

    // Aviso de Windows por cada encargo nuevo (no en la primera lectura, que trae el histórico).
    if !first_run {
        use tauri_plugin_notification::NotificationExt;
        for e in &nuevos {
            let _ = app
                .notification()
                .builder()
                .title("Encargo nuevo")
                .body(format!("{} · {} · {}", e.tipo, e.que, e.nombre))
                .show();
        }
        // La interfaz suena (llamada de códec) si hay encargos nuevos.
        if !nuevos.is_empty() {
            let _ = app.emit("encargo-nuevo", nuevos.len());
        }
    }

    let view = gmail_view(app)?;
    avisar_48h(app, &view)?;
    update_tray(app, &view);
    let _ = app.emit("gmail-updated", &view);
    Ok(view)
}

/// Aviso de Windows cuando un encargo pasa de 48 h sin respuesta. Una sola vez por encargo y
/// solo para los de la última semana, para no avisar del histórico.
fn avisar_48h(app: &AppHandle, view: &GmailView) -> Result<(), String> {
    use tauri_plugin_notification::NotificationExt;
    let now = chrono::Utc::now();
    let limite = gmail::utc(now - chrono::Duration::hours(48));
    let semana = gmail::utc(now - chrono::Duration::days(7));
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    for e in view.encargos.iter().filter(|e| {
        e.estado == "nuevo" && e.respondido.is_none() && e.recibido < limite && e.recibido >= semana
    }) {
        let key = format!("aviso48:{}", e.id);
        if db::ajuste(&conn, &key).map_err(|e| e.to_string())?.is_some() {
            continue;
        }
        let _ = app
            .notification()
            .builder()
            .title("Encargo sin responder · 48 h")
            .body(format!("{} · {} · {}", e.tipo, e.que, e.nombre))
            .show();
        db::set_ajuste(&conn, &key, &gmail::utc(now)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn gmail_status(app: AppHandle) -> Result<GmailView, String> {
    let view = gmail_view(&app)?;
    update_tray(&app, &view);
    Ok(view)
}

/// Comprueba el correo y la contraseña de aplicación contra Gmail antes de guardarlos.
#[tauri::command]
async fn gmail_connect(app: AppHandle, user: String, password: String) -> Result<GmailView, String> {
    let user = user.trim().to_lowercase();
    // Google enseña la contraseña de aplicación en grupos de 4 con espacios.
    let pass: String = password.chars().filter(|c| !c.is_whitespace()).collect();
    if !user.contains('@') {
        return Err("Escribe tu dirección de Gmail.".into());
    }
    if pass.len() != 16 {
        return Err("La contraseña de aplicación tiene 16 letras.".into());
    }
    let (u, p) = (user.clone(), pass.clone());
    tauri::async_runtime::spawn_blocking(move || gmail::check(&u, &p))
        .await
        .map_err(|e| e.to_string())??;
    secrets::set(gmail::USER, &user)?;
    secrets::set(gmail::PASS, &pass)?;
    sync_gmail(&app).await
}

#[tauri::command]
async fn gmail_sync(app: AppHandle) -> Result<GmailView, String> {
    sync_gmail(&app).await
}

/// Borra las credenciales. Los encargos ya leídos se quedan en life.db.
#[tauri::command]
fn gmail_disconnect(app: AppHandle) -> Result<GmailView, String> {
    secrets::delete(gmail::USER)?;
    secrets::delete(gmail::PASS)?;
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::delete_snapshot(&conn, "gmail").map_err(|e| e.to_string())?;
    }
    gmail_view(&app)
}

/// Cambia el estado en LIFE. No escribe nada en Gmail.
#[tauri::command]
fn encargo_estado(app: AppHandle, id: String, estado: String) -> Result<GmailView, String> {
    if !gmail::ESTADOS.contains(&estado.as_str()) {
        return Err(format!("Estado desconocido: {estado}"));
    }
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        let now = gmail::utc(chrono::Utc::now());
        if db::set_estado(&conn, &id, &estado, &now).map_err(|e| e.to_string())? == 0 {
            return Err("Ese encargo no existe.".into());
        }
    }
    let view = gmail_view(&app)?;
    update_tray(&app, &view);
    Ok(view)
}

/// Borra el encargo de LIFE para siempre (en Gmail no se toca nada).
#[tauri::command]
fn encargo_borrar(app: AppHandle, id: String) -> Result<GmailView, String> {
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        if db::borrar_encargo(&conn, &id).map_err(|e| e.to_string())? == 0 {
            return Err("Ese encargo no existe.".into());
        }
    }
    let view = gmail_view(&app)?;
    update_tray(&app, &view);
    Ok(view)
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Abre el correo del encargo en Gmail, en el navegador.
#[tauri::command]
fn encargo_abrir(app: AppHandle, id: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let user = secrets::get(gmail::USER)?.unwrap_or_default();
    let url = format!(
        "https://mail.google.com/mail/?authuser={}#search/rfc822msgid%3A{}",
        pct(&user),
        pct(&id)
    );
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

// ── Dinero · Revolut ──────────────────────────────────────────────────────

#[derive(Serialize)]
struct DineroView {
    movimientos: Vec<movimiento::Mov>,
    /// Categorías que elegiste a mano, por comercio.
    categorias: std::collections::HashMap<String, String>,
    /// Categorías que propuso Claude para comercios desconocidos.
    categorias_ia: std::collections::HashMap<String, String>,
    banco: BancoView,
    patrimonio: Patrimonio,
}

/// Lo que Open Banking no da: el oro y los ajustes a mano de la hucha.
#[derive(Serialize, Default)]
struct Patrimonio {
    oro_onzas: Option<f64>,
    oro_coste: Option<f64>,
    /// Valor según el último resumen del ejercicio y su fecha.
    oro_valor_resumen: Option<f64>,
    oro_fecha: Option<String>,
    /// Precio de la onza en euros y cuándo se consultó.
    oro_precio: Option<f64>,
    oro_precio_fecha: Option<String>,
    /// Saldo de la hucha que pusiste a mano y cuándo.
    hucha_saldo: Option<f64>,
    hucha_fecha: Option<String>,
    /// TIN anual de la hucha en % (para estimar los intereses).
    hucha_tin: Option<f64>,
}

fn patrimonio(conn: &rusqlite::Connection) -> Patrimonio {
    let s = |k: &str| db::ajuste(conn, k).ok().flatten();
    let n = |k: &str| s(k).and_then(|v| v.parse::<f64>().ok());
    Patrimonio {
        oro_onzas: n("oro_onzas"),
        oro_coste: n("oro_coste"),
        oro_valor_resumen: n("oro_valor"),
        oro_fecha: s("oro_fecha"),
        oro_precio: n("oro_precio"),
        oro_precio_fecha: s("oro_precio_fecha"),
        hucha_saldo: n("hucha_saldo"),
        hucha_fecha: s("hucha_fecha"),
        hucha_tin: n("hucha_tin"),
    }
}

/// Precio de la onza de oro en euros (api.gold-api.com, sin clave; no se envía nada tuyo).
async fn precio_oro() -> Result<f64, String> {
    let v: serde_json::Value = reqwest::Client::builder()
        .user_agent("LIFE")
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?
        .get("https://api.gold-api.com/price/XAU/EUR")
        .send()
        .await
        .map_err(|e| format!("Sin conexión con el precio del oro: {}", e.without_url()))?
        .json()
        .await
        .map_err(|e| format!("Precio del oro ilegible: {e}"))?;
    match (v["currency"].as_str(), v["price"].as_f64()) {
        (Some("EUR"), Some(p)) if p > 0.0 => Ok(p),
        _ => Err("El servicio del precio del oro respondió algo inesperado.".into()),
    }
}

async fn actualizar_oro(app: &AppHandle) -> Result<(), String> {
    let p = precio_oro().await?;
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::set_ajuste(&conn, "oro_precio", &p.to_string()).map_err(|e| e.to_string())?;
    db::set_ajuste(&conn, "oro_precio_fecha", &gmail::utc(chrono::Utc::now())).map_err(|e| e.to_string())?;
    Ok(())
}

/// Ajuste a mano: onzas de oro (las que muestra Revolut) y saldo de la hucha hoy.
#[tauri::command]
async fn patrimonio_ajustar(app: AppHandle, oro_onzas: Option<f64>, hucha: Option<f64>, tin: Option<f64>) -> Result<DineroView, String> {
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        let e = |e: rusqlite::Error| e.to_string();
        if let Some(o) = oro_onzas.filter(|o| *o >= 0.0) {
            db::set_ajuste(&conn, "oro_onzas", &o.to_string()).map_err(e)?;
        }
        if let Some(t) = tin.filter(|t| (0.0..=20.0).contains(t)) {
            db::set_ajuste(&conn, "hucha_tin", &t.to_string()).map_err(e)?;
        }
        if let Some(h) = hucha.filter(|h| *h >= 0.0) {
            db::set_ajuste(&conn, "hucha_saldo", &h.to_string()).map_err(e)?;
            db::set_ajuste(&conn, "hucha_fecha", &chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()).map_err(e)?;
        }
    }
    let _ = actualizar_oro(&app).await;
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    dinero_view(&conn)
}

#[derive(Serialize)]
struct BancoView {
    /// Hay ID de aplicación y clave de Enable Banking guardados.
    configurado: bool,
    /// Hay sesión con Revolut.
    conectado: bool,
    app_id: Option<String>,
    /// Hasta cuándo vale el permiso del banco (RFC 3339).
    valido_hasta: Option<String>,
    sincronizado: Option<String>,
    cuentas: usize,
    error: Option<String>,
}

fn dinero_view(conn: &rusqlite::Connection) -> Result<DineroView, String> {
    let e = |e: rusqlite::Error| e.to_string();
    Ok(DineroView {
        movimientos: db::movs(conn).map_err(e)?,
        categorias: db::categorias(conn).map_err(e)?,
        categorias_ia: db::categorias_ia(conn).map_err(e)?,
        banco: banco_view(conn)?,
        patrimonio: patrimonio(conn),
    })
}

fn banco_view(conn: &rusqlite::Connection) -> Result<BancoView, String> {
    let e = |e: rusqlite::Error| e.to_string();
    let app_id = secrets::get(banco::APP_ID)?;
    let cuentas: Vec<banco::Cuenta> = db::ajuste(conn, "banco_cuentas")
        .map_err(e)?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    Ok(BancoView {
        configurado: app_id.is_some() && secrets::get(banco::KEY)?.is_some(),
        conectado: secrets::get(banco::SESSION)?.is_some(),
        app_id,
        valido_hasta: db::ajuste(conn, "banco_valido_hasta").map_err(e)?,
        sincronizado: db::ajuste(conn, "banco_sincronizado").map_err(e)?,
        cuentas: cuentas.len(),
        error: db::ajuste(conn, "banco_error").map_err(e)?,
    })
}

fn banco_cliente() -> Result<banco::Cliente, String> {
    let app_id = secrets::get(banco::APP_ID)?.ok_or("Falta el ID de la aplicación de Enable Banking.")?;
    let pem = banco::leer_clave()?.ok_or("Falta la clave privada de Enable Banking.")?;
    banco::Cliente::new(&app_id, &pem)
}

/// Guarda el ID de la aplicación y la clave (eliges el .pem) y los comprueba contra Enable Banking.
#[tauri::command]
async fn banco_configurar(app: AppHandle, app_id: String) -> Result<Option<DineroView>, String> {
    use tauri_plugin_dialog::DialogExt;
    let app_id = app_id.trim().to_string();
    if app_id.len() < 8 {
        return Err("Pega el ID de la aplicación de Enable Banking.".into());
    }
    let a = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let mut d = a.dialog().file().set_title("Clave privada de Enable Banking (.pem)").add_filter("Clave PEM", &["pem", "key"]);
        if let Some(w) = a.get_webview_window("main") {
            d = d.set_parent(&w);
        }
        d.blocking_pick_file()
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(file) = picked else { return Ok(None) };
    let path = file.into_path().map_err(|e| e.to_string())?;
    let pem = std::fs::read_to_string(&path).map_err(|e| format!("No se pudo leer la clave: {e}"))?;
    banco::Cliente::new(&app_id, &pem)?.comprobar().await?;
    banco::guardar_clave(&pem)?;
    secrets::set(banco::APP_ID, &app_id)?;
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    Ok(Some(dinero_view(&conn)?))
}

/// Abre la autorización de Revolut en una ventana de LIFE y, al volver, abre la sesión y sincroniza.
#[tauri::command]
async fn banco_conectar(app: AppHandle) -> Result<DineroView, String> {
    let cliente = banco_cliente()?;
    let state_tok = db::new_key();
    let url = cliente.empezar(&state_tok).await?;
    let url: tauri::Url = url.parse().map_err(|e| format!("Dirección de autorización no válida: {e}"))?;

    if let Some(w) = app.get_webview_window("banco") {
        let _ = w.destroy();
    }
    let (tx, rx) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let tx = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
    let nav = tx.clone();
    let esperado = state_tok.clone();
    tauri::WebviewWindowBuilder::new(&app, "banco", tauri::WebviewUrl::External(url))
        .title("LIFE · Autorizar Revolut (solo lectura)")
        .inner_size(520.0, 780.0)
        .center()
        // Revolut abre una ventana aparte para que confirmes: se deja abrir (con su relación
        // con esta, para que avise al terminar). Lo que no sea web (enlace a la app) va al sistema.
        .on_new_window({
            let app = app.clone();
            move |u, _| {
                log::info!("banco: ventana nueva {}", u.as_str().split('?').next().unwrap_or(""));
                if matches!(u.scheme(), "http" | "https") {
                    tauri::webview::NewWindowResponse::Allow
                } else {
                    use tauri_plugin_opener::OpenerExt;
                    let _ = app.opener().open_url(u.as_str(), None::<&str>);
                    tauri::webview::NewWindowResponse::Deny
                }
            }
        })
        .on_navigation(move |u| {
            if !u.as_str().starts_with(banco::REDIRECT) {
                return true;
            }
            let q: std::collections::HashMap<String, String> = u.query_pairs().into_owned().collect();
            let r = match (q.get("code"), q.get("state")) {
                (Some(c), Some(s)) if *s == esperado => Ok(c.clone()),
                (Some(_), _) => Err("La respuesta del banco no coincide con esta autorización.".to_string()),
                _ => Err(q.get("error_description").or(q.get("error")).cloned().unwrap_or_else(|| "Autorización cancelada.".into())),
            };
            if let Some(s) = nav.lock().ok().and_then(|mut g| g.take()) {
                let _ = s.send(r);
            }
            false
        })
        .build()
        .map_err(|e| e.to_string())?;
    drop(tx);

    let res = tokio::time::timeout(std::time::Duration::from_secs(15 * 60), rx).await;
    if let Some(w) = app.get_webview_window("banco") {
        let _ = w.destroy();
    }
    let code = match res {
        Err(_) => return Err("La autorización tardó demasiado. Vuelve a intentarlo.".into()),
        Ok(Err(_)) => return Err("Cerraste la ventana sin autorizar.".into()),
        Ok(Ok(r)) => r?,
    };
    let sesion = cliente.sesion(&code).await?;
    secrets::set(banco::SESSION, &sesion.session_id)?;
    {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        let e = |e: rusqlite::Error| e.to_string();
        db::set_ajuste(&conn, "banco_cuentas", &serde_json::to_string(&sesion.accounts).map_err(|e| e.to_string())?).map_err(e)?;
        if let Some(v) = sesion.valid_until() {
            db::set_ajuste(&conn, "banco_valido_hasta", &v).map_err(e)?;
        }
        let _ = conn.execute("DELETE FROM ajustes WHERE clave IN ('banco_error', 'banco_desde', 'aviso_banco')", []);
    }
    sync_banco(&app).await
}

/// Descarga movimientos y saldos de todas las cuentas autorizadas.
async fn sync_banco(app: &AppHandle) -> Result<DineroView, String> {
    let cliente = banco_cliente()?;
    let (cuentas, desde, huchas): (Vec<banco::Cuenta>, String, Vec<String>) = {
        let state = app.state::<Db>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        // Revolut no da la hucha por Open Banking: su nombre sale de los intereses del resumen
        // del ejercicio importado, para que los traspasos a ella sigan siendo internos.
        let huchas = db::nombres_hucha(&conn).map_err(|e| e.to_string())?;
        let cuentas = db::ajuste(&conn, "banco_cuentas")
            .map_err(|e| e.to_string())?
            .and_then(|j| serde_json::from_str(&j).ok())
            .unwrap_or_default();
        // La primera vez, todo lo que dé el banco; después, desde 10 días antes de la última.
        let desde = db::ajuste(&conn, "banco_desde")
            .map_err(|e| e.to_string())?
            .unwrap_or_else(|| (chrono::Local::now() - chrono::Duration::days(730)).format("%Y-%m-%d").to_string());
        (cuentas, desde, huchas)
    };
    if cuentas.is_empty() {
        return Err("El banco no autorizó ninguna cuenta.".into());
    }
    // Solo las huchas: el nombre de la cuenta en Revolut es el tuyo, y lo que te mandas desde
    // otro banco sí cuenta como dinero que entra.
    let propias = huchas;
    let resultado: Result<Vec<movimiento::Mov>, String> = async {
        let mut movs = Vec::new();
        for c in &cuentas {
            let raw = cliente.movimientos(&c.uid, &desde).await?;
            let mut ms: Vec<movimiento::Mov> = raw.iter().filter_map(|t| banco::a_mov(t, c, &propias)).collect();
            ms.sort_by(|a, b| a.fecha.cmp(&b.fecha));
            // Si el banco no da el saldo tras cada movimiento, el saldo actual va en el último.
            if ms.iter().all(|m| m.saldo.is_none()) {
                if let (Some(s), Some(last)) = (cliente.saldo(&c.uid).await?, ms.last_mut()) {
                    last.saldo = Some(s);
                }
            }
            movs.extend(ms);
        }
        Ok(movs)
    }
    .await;

    let state = app.state::<Db>();
    let mut conn = state.0.lock().map_err(|e| e.to_string())?;
    let now = gmail::utc(chrono::Utc::now());
    let movs = match resultado {
        Ok(m) => m,
        Err(err) => {
            let _ = db::set_ajuste(&conn, "banco_error", &err);
            db::log_sync(&conn, "banco", false, Some(&err));
            return Err(err);
        }
    };
    db::upsert_movs(&mut conn, &movs, &now).map_err(|e| e.to_string())?;
    // Lo del banco manda sobre lo importado por CSV en el mismo periodo y producto.
    db::retirar_csv_solapado(&conn).map_err(|e| e.to_string())?;
    // Nóminas antiguas (el banco no da su IBAN de origen): se deducen por quien las envía.
    db::deducir_nominas(&conn).map_err(|e| e.to_string())?;
    let hasta = (chrono::Local::now() - chrono::Duration::days(10)).format("%Y-%m-%d").to_string();
    let e = |e: rusqlite::Error| e.to_string();
    db::set_ajuste(&conn, "banco_desde", &hasta).map_err(e)?;
    db::set_ajuste(&conn, "banco_sincronizado", &now).map_err(e)?;
    let _ = conn.execute("DELETE FROM ajustes WHERE clave = 'banco_error'", []);
    db::log_sync(&conn, "banco", true, Some(&format!("{} movimientos", movs.len())));
    let view = dinero_view(&conn)?;
    drop(conn);
    let _ = app.emit("dinero-updated", &view);
    Ok(view)
}

#[tauri::command]
async fn banco_sync(app: AppHandle) -> Result<DineroView, String> {
    sync_banco(&app).await
}

/// Quita el permiso del banco en LIFE. Con `todo`, también el ID y la clave de Enable Banking.
/// Los movimientos ya descargados se quedan.
#[tauri::command]
fn banco_desconectar(app: AppHandle, todo: bool) -> Result<DineroView, String> {
    secrets::delete(banco::SESSION)?;
    if todo {
        banco::borrar_clave()?;
        secrets::delete(banco::APP_ID)?;
    }
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let _ = conn.execute(
        "DELETE FROM ajustes WHERE clave IN ('banco_cuentas', 'banco_valido_hasta', 'banco_desde', 'banco_error', 'aviso_banco')",
        [],
    );
    dinero_view(&conn)
}

/// Aviso de Windows una vez cuando al permiso del banco le quedan 7 días o menos.
fn avisar_banco(app: &AppHandle) -> Result<(), String> {
    use tauri_plugin_notification::NotificationExt;
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let Some(hasta) = db::ajuste(&conn, "banco_valido_hasta").map_err(|e| e.to_string())? else { return Ok(()) };
    let Ok(h) = chrono::DateTime::parse_from_rfc3339(&hasta) else { return Ok(()) };
    let dias = (h.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_days();
    if dias > 7 || db::ajuste(&conn, "aviso_banco").map_err(|e| e.to_string())?.as_deref() == Some(&hasta) {
        return Ok(());
    }
    let _ = app
        .notification()
        .builder()
        .title("Revolut · renovar acceso")
        .body(if dias < 0 { "El permiso del banco ha caducado. Renuévalo en LIFE → F7.".to_string() } else { format!("Al permiso del banco le quedan {dias} días. Renuévalo en LIFE → F7.") })
        .show();
    db::set_ajuste(&conn, "aviso_banco", &hasta).map_err(|e| e.to_string())
}

#[tauri::command]
fn dinero_status(app: AppHandle) -> Result<DineroView, String> {
    let t = std::time::Instant::now();
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    let espera = t.elapsed();
    let v = dinero_view(&conn);
    match &v {
        Ok(d) => log::info!("dinero_status: {} movimientos, banco conectado={} cuentas={} (espera {espera:?}, total {:?})", d.movimientos.len(), d.banco.conectado, d.banco.cuentas, t.elapsed()),
        Err(e) => log::warn!("dinero_status falló: {e}"),
    }
    v
}

#[tauri::command]
fn dinero_categoria(app: AppHandle, comercio: String, categoria: String) -> Result<DineroView, String> {
    let state = app.state::<Db>();
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::set_categoria(&conn, &comercio, categoria.trim()).map_err(|e| e.to_string())?;
    dinero_view(&conn)
}

async fn sync_all(app: &AppHandle, github_too: bool) {
    // Precio del oro cada hora, solo si tienes oro.
    let tiene_oro = {
        let state = app.state::<Db>();
        let conn = state.0.lock();
        conn.ok().and_then(|c| db::ajuste(&c, "oro_onzas").ok().flatten()).and_then(|v| v.parse::<f64>().ok()).is_some_and(|o| o > 0.0)
    };
    if tiene_oro && github_too {
        if let Err(e) = actualizar_oro(app).await {
            log::warn!("oro: {e}");
        }
    }
    // Banco: cada 6 h como mucho (PSD2 permite unas 4 consultas al día sin ti delante).
    if matches!(secrets::get(banco::SESSION), Ok(Some(_))) {
        let toca = {
            let state = app.state::<Db>();
            let conn = state.0.lock();
            conn.ok().is_some_and(|c| {
                // Sin «leído hasta» (tras una migración que pide releer todo), se lee ya.
                let sin_desde = db::ajuste(&c, "banco_desde").ok().flatten().is_none();
                sin_desde
                    || db::ajuste(&c, "banco_sincronizado")
                        .ok()
                        .flatten()
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                        .is_none_or(|t| chrono::Utc::now() - t.with_timezone(&chrono::Utc) > chrono::Duration::hours(6))
            })
        };
        if toca {
            if let Err(e) = sync_banco(app).await {
                log::warn!("banco: {e}");
            }
        }
        let _ = avisar_banco(app);
    }
    if matches!(secrets::get(gmail::PASS), Ok(Some(_))) {
        if let Err(e) = sync_gmail(app).await {
            log::warn!("gmail: {e}");
        }
    }
    if github_too && matches!(secrets::get(youtube::REFRESH), Ok(Some(_))) {
        if let Err(e) = sync_youtube(app).await {
            log::warn!("youtube: {e}");
        }
    }
    if github_too && matches!(secrets::get(instagram::TOKEN), Ok(Some(_))) {
        if let Err(e) = sync_instagram(app).await {
            log::warn!("instagram: {e}");
        }
    }
    if github_too && matches!(secrets::get(github::TOKEN), Ok(Some(_))) {
        if let Err(e) = sync_github(app).await {
            log::warn!("github: {e}");
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Una sola LIFE: abrirla otra vez trae al frente la que ya está en la bandeja.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--bandeja"]),
        ))
        .setup(|app| {
            // Registro también en la versión instalada: %LOCALAPPDATA%com.glutamato.lifelogsLIFE.log
            // (sin datos personales: solo recuentos, tiempos y errores). Se queda con un archivo de 1 MB.
            app.handle().plugin(
                tauri_plugin_log::Builder::default()
                    .level(log::LevelFilter::Info)
                    .max_file_size(1_000_000)
                    .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepOne)
                    .build(),
            )?;
            log::info!("LIFE {} arrancando", app.package_info().version);

            let dir = app.path().app_data_dir()?;
            let key = db_key().map_err(|e| format!("No se pudo leer la clave de life.db: {e}"))?;
            let conn = db::open(&dir, &key).map_err(|e| { log::error!("No se pudo abrir life.db: {e}"); format!("No se pudo abrir life.db: {e}") })?;
            log::info!("life.db abierta: {} movimientos", conn.query_row("SELECT count(*) FROM transacciones", [], |r| r.get::<_, i64>(0)).unwrap_or(-1));
            app.manage(Db(Mutex::new(conn)));

            // Bandeja del sistema
            let open = MenuItemBuilder::with_id("open", "Abrir LIFE").accelerator("Ctrl+Alt+L").build(app)?;
            let sync = MenuItemBuilder::with_id("sync", "Sincronizar ahora").build(app)?;
            let quit = MenuItemBuilder::with_id("quit", "Salir").build(app)?;
            let menu = MenuBuilder::new(app).items(&[&open, &sync]).separator().item(&quit).build()?;
            TrayIconBuilder::with_id("life")
                .icon(tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?)
                .tooltip("LIFE")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => show_main(app),
                    "sync" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            sync_all(&app, true).await;
                        });
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;

            // Atajo global Ctrl+Alt+L. Si otra app ya lo usa, LIFE arranca igual (solo sin atajo).
            {
                use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
                let atajo = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyL);
                app.handle().plugin(
                    tauri_plugin_global_shortcut::Builder::new()
                        .with_handler(move |app, sc, ev| {
                            if sc == &atajo && ev.state() == ShortcutState::Pressed {
                                alternar_main(app);
                            }
                        })
                        .build(),
                )?;
                if let Err(e) = app.global_shortcut().register(atajo) {
                    log::warn!("atajo Ctrl+Alt+L no disponible: {e}");
                }
            }

            // Al arrancar con Windows se queda en la bandeja; si no, se muestra.
            if !std::env::args().any(|a| a == "--bandeja") {
                show_main(app.handle());
            }

            // Sincronización periódica mientras LIFE esté abierta (ventana o bandeja).
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut tick: u32 = 0;
                loop {
                    sync_all(&handle, tick % GITHUB_EVERY == 0).await;
                    tick = tick.wrapping_add(1);
                    tokio::time::sleep(TICK).await;
                }
            });
            // Red: una medida por minuto y un barrido de dispositivos cada 15 (el primero, al minuto de arrancar).
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                let mut n: u32 = 0;
                loop {
                    red_medir(&handle).await;
                    if n % RED_BARRIDO_CADA == 2 {
                        if let Err(e) = red_barrido(&handle).await {
                            log::warn!("red: {e}");
                        }
                    }
                    n = n.wrapping_add(1);
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                }
            });
            Ok(())
        })
        // Cerrar la ventana la esconde en la bandeja; para salir, menú de la bandeja → Salir.
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            github_status,
            github_connect,
            github_sync,
            github_disconnect,
            gmail_status,
            gmail_connect,
            gmail_sync,
            gmail_disconnect,
            encargo_estado,
            encargo_borrar,
            encargo_abrir,
            dinero_status,
            dinero_categoria,
            banco_configurar,
            banco_conectar,
            banco_sync,
            banco_desconectar,
            patrimonio_ajustar,
            instagram_status,
            instagram_connect,
            instagram_sync,
            instagram_disconnect,
            instagram_abrir,
            youtube_status,
            youtube_configurar,
            youtube_conectar,
            youtube_sync,
            youtube_disconnect,
            youtube_abrir,
            sonido,
            radar_status,
            radar_auto,
            claude_status,
            claude_ajustes,
            parte_generar,
            preguntar,
            categorizar_ia,
            tokens_status,
            red_status,
            red_barrer,
            red_velocidad,
            red_arreglar,
            red_dispositivo,
            router_conectar,
            router_olvidar,
            router_revisar,
            router_arreglar,
            red_conocidos,
            red_abrir
        ])
        .run(tauri::generate_context!())
        .expect("error al arrancar LIFE");
}

#[cfg(test)]
mod tests {
    #[test]
    fn semana_iso_cruza_el_año() {
        let d = |y, m, dd| chrono::NaiveDate::from_ymd_opt(y, m, dd).unwrap();
        assert_eq!(super::semana_iso(d(2026, 11, 21)), "2026-W47");
        assert_eq!(super::semana_iso(d(2027, 1, 1)), "2026-W53");
    }
}

#[cfg(test)]
mod diagnostico_banco {
    /// Lectura real (una consulta al banco): `cargo test origen_ingresos -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn origen_ingresos() {
        let key = super::secrets::get("db_key").unwrap().unwrap();
        let dir = std::path::PathBuf::from(std::env::var("APPDATA").unwrap()).join("com.glutamato.life");
        let conn = super::db::open(&dir, &key).unwrap();
        let cuentas: Vec<super::banco::Cuenta> = serde_json::from_str(&super::db::ajuste(&conn, "banco_cuentas").unwrap().unwrap()).unwrap();
        drop(conn);
        let cliente = super::banco_cliente().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let desde = (chrono::Local::now() - chrono::Duration::days(60)).format("%Y-%m-%d").to_string();
        for c in &cuentas {
            let raw = rt.block_on(cliente.movimientos(&c.uid, &desde)).unwrap();
            for t in raw.iter().filter(|t| t["credit_debit_indicator"] == "CRDT") {
                let iban = t["debtor_account"]["iban"].as_str().unwrap_or("");
                let entidad = if iban.len() >= 8 { &iban[4..8] } else { "" };
                println!(
                    "{} {:>9} deudor={:?} entidad={} agente={:?} concepto={:?}",
                    t["booking_date"].as_str().unwrap_or(""),
                    t["transaction_amount"]["amount"].as_str().unwrap_or(""),
                    t["debtor"]["name"].as_str(),
                    entidad,
                    t["debtor_agent"].get("bic_fi").and_then(|v| v.as_str()),
                    t["remittance_information"]
                );
            }
        }
    }
}
