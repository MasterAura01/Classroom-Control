// =============================================
// MASTER BOSHQARUV OYNASI (internetsiz, mahalliy)
// =============================================
// Oyna — Edge'ning "--app" rejimidagi sahifa: http://127.0.0.1:8080/panel
// Himoya:
//   1) API faqat shu kompyuterning o'zidan (127.0.0.1) qabul qilinadi;
//   2) har so'rovda maxfiy token bo'lishi shart. Token master ishga tushganda
//      yaratiladi va faqat administratorlar o'qiy oladigan faylga yoziladi —
//      oynani ochish uchun Windows admin ruxsati (UAC) so'raladi.

use super::*;
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;

const PANEL_HTML: &str = include_str!("panel.html");
const START_MENU_LNK: &str =
    "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Classroom Control.lnk";

static PANEL_TOKEN: OnceLock<String> = OnceLock::new();

fn token_path() -> std::path::PathBuf { install_dir().join("panel.token") }

fn panel_token() -> &'static str {
    PANEL_TOKEN.get().map(|s| s.as_str()).unwrap_or("")
}

/// Master ishga tushganda: yangi tasodifiy token, faqat adminlar o'qiy oladigan faylga
pub fn init_panel_token() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut parts = String::new();
    for i in 0..2u128 {
        // RandomState har jarayonda OT dan tasodifiy kalit oladi
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(nanos ^ (i << 64));
        h.write_u32(std::process::id());
        parts.push_str(&format!("{:016x}", h.finish()));
    }
    let _ = PANEL_TOKEN.set(parts.clone());

    let path = token_path();
    let _ = fs::create_dir_all(install_dir());
    let _ = fs::remove_file(&path);
    if fs::write(&path, &parts).is_ok() {
        // Faqat Administratorlar (S-1-5-32-544) va SYSTEM (S-1-5-18)
        let ps = path.to_string_lossy().to_string();
        let _ = std::process::Command::new("icacls")
            .args([ps.as_str(), "/inheritance:r",
                   "/grant:r", "*S-1-5-32-544:F", "/grant:r", "*S-1-5-18:F"])
            .creation_flags(CREATE_NO_WINDOW).output();
    }
}

// ---------------------------------------------
// Oynani ochish
// ---------------------------------------------

/// Admin sifatida ishga tushirilgan yordamchi: tokenni `out` faylga yozadi.
/// Master ishlamayotgan bo'lsa — vazifani ishga tushiradi va token paydo bo'lishini kutadi.
pub fn export_token(out: &str) {
    if !master_listening() {
        let _ = fs::remove_file(token_path());
        let _ = std::process::Command::new("schtasks").args(["/run", "/tn", "ClassroomMaster"])
            .creation_flags(CREATE_NO_WINDOW).output();
        // Token fayli yozilib, server ham javob bera boshlaguncha (20 soniyagacha) kutamiz
        for _ in 0..40 {
            if token_path().exists() && master_listening() { break; }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    if let Ok(t) = fs::read_to_string(token_path()) {
        let _ = fs::write(out, t.trim());
    }
}

/// Master ishlab turibdimi — 127.0.0.1:8080 javob beradimi
fn master_listening() -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], MASTER_PORT).into();
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(800)).is_ok()
}

/// Start menyudan (yoki qayta ishga tushirilganda) chaqiriladi.
pub fn open_panel() {
    let token: Option<String> = if is_admin() {
        export_token_inline()
    } else {
        // Admin ruxsati (UAC) bilan yordamchini ishga tushiramiz — u tokenni bizga beradi
        let out = std::env::temp_dir().join(format!("cc_panel_{}.tmp", std::process::id()));
        let _ = fs::remove_file(&out);
        let exe = install_dir().join("Master.exe");
        let ps = format!(
            "Start-Process -FilePath '{}' -ArgumentList '--panel-token','\"{}\"' -Verb RunAs -Wait -WindowStyle Hidden",
            exe.display(), out.display());
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW).output();
        let t = fs::read_to_string(&out).ok().map(|s| s.trim().to_string());
        let _ = fs::remove_file(&out);
        t
    };

    match token {
        Some(t) if !t.is_empty() => launch_window(&t),
        _ => message_box("Boshqaruv oynasi ochilmadi.\n\n\
            Admin ruxsati berilmadi yoki master ishga tushmadi.\n\
            Qaytadan urinib ko'ring."),
    }
}

fn export_token_inline() -> Option<String> {
    let out = std::env::temp_dir().join(format!("cc_panel_{}.tmp", std::process::id()));
    export_token(&out.to_string_lossy());
    let t = fs::read_to_string(&out).ok().map(|s| s.trim().to_string());
    let _ = fs::remove_file(&out);
    t
}

fn launch_window(token: &str) {
    let url = format!("http://127.0.0.1:{}/panel#t={}", MASTER_PORT, token);
    let edge_paths = [
        "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
        "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    ];
    // Alohida Edge profili: o'quvchilar nazorati (monitor) bu oynani yopmaydi,
    // oddiy Edge tarixi/oynalari bilan aralashmaydi
    let profile = std::env::var("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join(PANEL_PROFILE_DIR);
    for ep in edge_paths {
        if std::path::Path::new(ep).exists() {
            let _ = std::process::Command::new(ep)
                .args([
                    format!("--app={}", url),
                    format!("--user-data-dir={}", profile.display()),
                    "--window-size=1150,820".to_string(),
                    "--no-first-run".to_string(),
                    "--no-default-browser-check".to_string(),
                ])
                .spawn();
            return;
        }
    }
    // Edge yo'q — odatiy brauzer
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "", &url])
        .creation_flags(CREATE_NO_WINDOW).spawn();
}

/// Start menyuda "Classroom Control" yorlig'i (master o'rnatilganda)
pub fn create_start_menu_shortcut(target: &std::path::Path) {
    let script = format!(
        "$ws=New-Object -ComObject WScript.Shell; $s=$ws.CreateShortcut('{}'); \
         $s.TargetPath='{}'; $s.Arguments='--panel'; $s.WorkingDirectory='{}'; \
         $s.Description='Classroom Control — boshqaruv oynasi'; $s.Save()",
        START_MENU_LNK, target.display(), install_dir().display());
    let ok = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW).output()
        .map(|o| o.status.success()).unwrap_or(false);
    write_log(&format!("Start menyu yorlig'i: {}", if ok { "yaratildi" } else { "XATO" }));
}

// ---------------------------------------------
// HTTP: sahifa va API
// ---------------------------------------------

fn is_local(addr: Option<SocketAddr>) -> bool {
    addr.map(|a| a.ip().is_loopback()).unwrap_or(false)
}

/// Himoya: 127.0.0.1 + to'g'ri token + administrator kodi bilan ochilgan sessiya
fn auth() -> impl Filter<Extract = (), Error = warp::Rejection> + Clone {
    auth_local()
        .and(warp::header::optional::<String>("X-Session"))
        .and_then(|s: Option<String>| async move {
            if botcfg::session_ok(s.as_deref()) { Ok(()) } else { Err(warp::reject::custom(Unauthorized)) }
        })
        .untuple_one()
}

/// Faqat 127.0.0.1 dan va to'g'ri token bilan (kirish oynasi uchun — kodsiz)
fn auth_local() -> impl Filter<Extract = (), Error = warp::Rejection> + Clone {
    warp::addr::remote()
        .and(warp::header::optional::<String>("X-Panel-Token"))
        .and_then(|addr: Option<SocketAddr>, tok: Option<String>| async move {
            let t = panel_token();
            if is_local(addr) && !t.is_empty() && tok.as_deref() == Some(t) {
                Ok(())
            } else {
                Err(warp::reject::custom(Unauthorized))
            }
        })
        .untuple_one()
}

pub fn routes(st: Arc<AppState>)
    -> impl Filter<Extract = (impl warp::Reply,), Error = warp::Rejection> + Clone
{
    let st_f = warp::any().map(move || st.clone());

    let page = warp::get()
        .and(warp::path("panel"))
        .and(warp::path::end())
        .and(warp::addr::remote())
        .and_then(|addr: Option<SocketAddr>| async move {
            if is_local(addr) { Ok(warp::reply::html(PANEL_HTML)) }
            else { Err(warp::reject::custom(Unauthorized)) }
        });

    let state = warp::get()
        .and(warp::path!("api" / "state"))
        .and(auth())
        .and(st_f.clone())
        .and_then(|st: Arc<AppState>| async move {
            Ok::<_, warp::Rejection>(warp::reply::json(&api_state(&st).await))
        });

    let cmd = warp::post()
        .and(warp::path!("api" / "cmd"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .and(st_f.clone())
        .and_then(|body: serde_json::Value, st: Arc<AppState>| async move {
            Ok::<_, warp::Rejection>(warp::reply::json(&api_cmd(&st, body).await))
        });

    let name = warp::post()
        .and(warp::path!("api" / "name"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .and(st_f.clone())
        .and_then(|body: serde_json::Value, st: Arc<AppState>| async move {
            let ip = body["ip"].as_str().unwrap_or("").to_string();
            let raw = body["name"].as_str().unwrap_or("").trim().to_string();
            let new_name = if raw.is_empty() || raw == "-" { None } else {
                Some(raw.chars().filter(|c| !c.is_control()).take(20).collect::<String>())
            };
            save_pc_name(&ip, &st.config.self_ip, new_name);
            Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({"ok": true, "text": "Nom saqlandi"})))
        });

    let file = warp::post()
        .and(warp::path!("api" / "file"))
        .and(auth())
        .and(warp::query::<HashMap<String, String>>())
        .and(warp::header::optional::<String>("X-Name"))
        .and(warp::body::content_length_limit(50 * 1024 * 1024))
        .and(warp::body::bytes())
        .and(st_f.clone())
        .and_then(|q: HashMap<String, String>, name_hex: Option<String>,
                   body: warp::hyper::body::Bytes, st: Arc<AppState>| async move {
            let target = q.get("target").cloned().unwrap_or_else(|| "all".into());
            let name = name_hex.and_then(|h| hex_to_name(&h)).unwrap_or_else(|| "fayl".into());
            Ok::<_, warp::Rejection>(warp::reply::json(&api_file(&st, &target, name, body).await))
        });

    // Xona: {"select": 0|1|2} — tanlash; {"ip": "...", "room": 1|2} — kompyuterni belgilash
    let room = warp::post()
        .and(warp::path!("api" / "room"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .and_then(|body: serde_json::Value| async move {
            if let Some(n) = body["select"].as_u64() {
                rooms::set_selected(n as u8);
            }
            if let (Some(ip), Some(n)) = (body["ip"].as_str(), body["room"].as_u64()) {
                rooms::set_room(ip, n as u8);
            }
            Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({"ok": true})))
        });

    let identify = warp::post()
        .and(warp::path!("api" / "identify"))
        .and(auth())
        .and(st_f.clone())
        .and_then(|st: Arc<AppState>| async move {
            let (ok, total) = identify_pcs(&st.slaves, &st.config).await;
            Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({
                "ok": ok == total,
                "text": format!("{} / {} kompyuter ekranida \"qaysi xonada?\" oynasi chiqdi. Har birida HA = 1-xona, YO'Q = 2-xona.", ok, total)
            })))
        });

    // Master dasturini butunlay o'chirish (panelda ikki marta tasdiqlanadi).
    // Javob avval qaytadi, o'chirish 2 soniyadan keyin boshlanadi.
    let uninstall = warp::post()
        .and(warp::path!("api" / "uninstall_master"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .and(st_f.clone())
        .and_then(|body: serde_json::Value, st: Arc<AppState>| async move {
            if body["confirm"].as_str() != Some("OCHIR") {
                return Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({
                    "ok": false, "text": "Tasdiqlanmadi"})));
            }
            write_log("PANEL: Master dasturi o'chirilmoqda (uninstall)");
            let (wl, en, ex) = (st.wl.clone(), st.en.clone(), st.exam.clone());
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(2));
                let cmd = SlaveCommand { action: "uninstall".into(), program: None, value: None };
                apply_command(&cmd, &wl, &en, &ex);
            });
            Ok(warp::reply::json(&serde_json::json!({
                "ok": true, "text": "Master dasturi o'chirilmoqda. Oyna yopiladi."})))
        });

    // Slave.exe ning yangi versiyasi — barcha o'quvchi kompyuterlariga
    let update = warp::post()
        .and(warp::path!("api" / "update_slave"))
        .and(auth())
        .and(warp::body::content_length_limit(50 * 1024 * 1024))
        .and(warp::body::bytes())
        .and(st_f.clone())
        .and_then(|body: warp::hyper::body::Bytes, st: Arc<AppState>| async move {
            if body.len() < 1024 || &body[..2] != b"MZ" {
                return Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({
                    "ok": false, "text": "Bu .exe dastur fayli emas"})));
            }
            let (ok, total, hash) = push_slave_update(body.to_vec(), &st.slaves, &st.config).await;
            Ok(warp::reply::json(&serde_json::json!({
                "ok": ok == total,
                "text": if ok == total {
                    format!("Slave yangilandi: {} / {} kompyuter (hash {}…)", ok, total, &hash[..12])
                } else {
                    format!("Slave yangilandi: {} / {} kompyuter (hash {}…).\n⏳ Qolgan {} tasi — yonib, masterga ulanganda o'zi yangilanadi.",
                        ok, total, &hash[..12], total - ok)
                }
            })))
        });

    // Ruxsat etilgan saytlar ro'yxati: {"text": "emaktab.uz\n..."}
    let sites = warp::post()
        .and(warp::path!("api" / "sites"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .and_then(|body: serde_json::Value| async move {
            let list = rooms::parse_sites(body["text"].as_str().unwrap_or(""));
            if list.is_empty() {
                return Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({
                    "ok": false, "text": "Birorta sayt topilmadi"})));
            }
            rooms::set_sites(list.clone());
            Ok(warp::reply::json(&serde_json::json!({
                "ok": true, "text": format!("Saqlandi: {} ta sayt", list.len())})))
        });

    // Ekran rasmi: /api/screen?ip=..&w=..&q=..
    let screen = warp::get()
        .and(warp::path!("api" / "screen"))
        .and(auth())
        .and(warp::query::<HashMap<String, String>>())
        .and(st_f.clone())
        .and_then(|q: HashMap<String, String>, st: Arc<AppState>| async move {
            let ip = q.get("ip").cloned().unwrap_or_default();
            let w = q.get("w").and_then(|v| v.parse::<u32>().ok()).unwrap_or(480).clamp(160, 1920);
            let ql = q.get("q").and_then(|v| v.parse::<u8>().ok()).unwrap_or(55).clamp(20, 90);
            let resp = match get_screen(&ip, &st.config, w, ql).await {
                Some(j) => warp::http::Response::builder()
                    .header("Content-Type", "image/jpeg")
                    .header("Cache-Control", "no-store")
                    .body(warp::hyper::Body::from(j)),
                None => warp::http::Response::builder().status(503).body(warp::hyper::Body::empty()),
            };
            Ok::<_, warp::Rejection>(resp.unwrap_or_default())
        });

    // Taqiq ro'yxati: {"cats": ["games", ...], "custom": "game.exe\nroblox"}
    let blocklist = warp::post()
        .and(warp::path!("api" / "blocklist"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .and_then(|body: serde_json::Value| async move {
            if let Some(a) = body["cats"].as_array() {
                rooms::set_cats(a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect());
            }
            let n = match body["custom"].as_str() {
                Some(t) => rooms::set_custom_block_text(t).len(),
                None => rooms::custom_block().len(),
            };
            rooms::apply_mode_on_master();
            Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({
                "ok": true,
                "text": format!("Saqlandi: {} ta taqiqlangan nom. Kompyuterlarda 30 soniyada kuchga kiradi.", rooms::blacklist().len().max(n))
            })))
        });

    // Ssenariy: {"name": "lesson" | "exam" | "end"}
    let scenario = warp::post()
        .and(warp::path!("api" / "scenario"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .and(st_f.clone())
        .and_then(|body: serde_json::Value, st: Arc<AppState>| async move {
            let name = body["name"].as_str().unwrap_or("").to_string();
            if !matches!(name.as_str(), "lesson" | "exam" | "end") {
                return Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({"ok": false, "text": "Noma'lum ssenariy"})));
            }
            let text = run_scenario(&st, &name).await;
            Ok(warp::reply::json(&serde_json::json!({"ok": true, "text": text})))
        });

    // Hodisalar (ko'proq): /api/events?n=100
    let evlist = warp::get()
        .and(warp::path!("api" / "events"))
        .and(auth())
        .and(warp::query::<HashMap<String, String>>())
        .and(st_f.clone())
        .and_then(|q: HashMap<String, String>, st: Arc<AppState>| async move {
            let n = q.get("n").and_then(|v| v.parse::<usize>().ok()).unwrap_or(100).min(300);
            let map = st.slaves.lock().unwrap().clone();
            let list: Vec<serde_json::Value> = events::recent(n).iter().map(|e| serde_json::json!({
                "time": events::time_str(e.t), "kind": e.kind, "icon": events::icon(&e.kind),
                "who": if e.kind == "dars" { String::new() } else { pc_label(&map, &st.config.self_ip, &e.ip) },
                "text": e.text,
            })).collect();
            Ok::<_, warp::Rejection>(warp::reply::json(&list))
        });

    let scan = warp::post()
        .and(warp::path!("api" / "scan"))
        .and(auth())
        .and(st_f.clone())
        .and_then(|st: Arc<AppState>| async move {
            Ok::<_, warp::Rejection>(warp::reply::json(&api_scan(&st).await))
        });

    page.or(admin_routes()).or(state).or(cmd).or(name).or(file).or(scan).or(room).or(identify).or(uninstall).or(update).or(sites).or(screen).or(blocklist).or(scenario).or(evlist)
}

// ---------------------------------------------
// API ishlovchilari
// ---------------------------------------------

async fn api_state(st: &AppState) -> serde_json::Value {
    let c = &st.config;
    let map = st.slaves.lock().unwrap().clone();
    let mut ips: Vec<String> = map.keys().cloned().collect();
    ips.sort_by_key(|ip| ip_key(ip));
    // master birinchi
    ips.sort_by_key(|ip| if *ip == c.self_ip { 0 } else { 1 });
    let pcs: Vec<serde_json::Value> = ips.iter().map(|ip| serde_json::json!({
        "ip": ip,
        "name": pc_label(&map, &c.self_ip, ip),
        "host": windows_name(ip),
        "online": events::online(ip, &c.self_ip),
        "master": *ip == c.self_ip,
        "room": rooms::room_of(ip),
        "blocked": events::is_blocked(ip),
        "warn": events::warn(ip),
    })).collect();

    let evs: Vec<serde_json::Value> = events::recent(12).iter().map(|e| serde_json::json!({
        "time": events::time_str(e.t), "kind": e.kind, "icon": events::icon(&e.kind),
        "who": if e.kind == "dars" { String::new() } else { pc_label(&map, &c.self_ip, &e.ip) },
        "text": e.text,
    })).collect();
    let mut room_counts = [0usize; 3];
    for ip in &ips {
        if *ip == c.self_ip { continue; }
        room_counts[0] += 1;
        room_counts[rooms::eff_room(ip) as usize] += 1;
    }

    let progs = load_program_list();
    let w = st.wl.lock().unwrap().clone();
    let programs: Vec<serde_json::Value> = progs.iter().map(|p| serde_json::json!({
        "exe": p, "name": nice_name(p), "allowed": w.contains(p),
    })).collect();

    serde_json::json!({
        // tanlangan xona(lar)ning holati
        "room_sel": rooms::selected(),
        "room_counts": room_counts,
        "today": events::today_closed(),
        "events": evs,
        "master_name": pc_name(),
        "master_ip": c.self_ip,
        "monitor": rooms::sel_monitor(),
        "exam": rooms::sel_exam(),
        "strict": rooms::sel_strict(),
        "soft": rooms::sel_soft(),
        "cats": BLOCK_CATEGORIES.iter().map(|(id, title, items)| serde_json::json!({
            "id": id, "title": title, "on": rooms::cats().iter().any(|c| c == id), "n": items.len(),
        })).collect::<Vec<_>>(),
        "custom": rooms::custom_block(),
        "sites": rooms::sites(),
        "vol": *st.vol.lock().unwrap(),
        "sleep": *st.sleep.lock().unwrap(),
        "exe_block": exe_block_enabled(),
        "reset_next": full_reset_enabled(),
        "pcs": pcs,
        "programs": programs,
    })
}

/// Botdagi tugmalar bilan bir xil: target = "all" yoki IP
async fn api_cmd(st: &AppState, body: serde_json::Value) -> serde_json::Value {
    let c = &st.config;
    let target = body["target"].as_str().unwrap_or("all").to_string();
    let action = body["action"].as_str().unwrap_or("").to_string();
    if action.is_empty() {
        return serde_json::json!({"ok": false, "text": "Buyruq yo'q"});
    }
    let cmd = match action.as_str() {
        "strict_on" => rooms::strict_cmd(true),
        "strict_off" => rooms::strict_cmd(false),
        "mode_soft" => rooms::mode_cmd(true),
        "mode_strict" => rooms::mode_cmd(false),
        _ => SlaveCommand {
            action: action.clone(),
            program: body["program"].as_str().map(|s| s.to_string()),
            value: body["value"].as_u64(),
        },
    };
    write_log(&format!("PANEL: {} -> {}", action, target));

    // Master dasturi bu yerdan o'chirilmaydi (buning uchun alohida, ikki marta tasdiqli tugma bor)
    if action == "uninstall" && target == c.self_ip {
        return serde_json::json!({"ok": false, "text": "Master bu yerdan o'chirilmaydi"});
    }

    if target == "all" {
        // Dastur ruxsatlari va "barcha Slave'larni o'chirish" — umumiy (xonadan qat'i nazar);
        // qolgan buyruqlar — tanlangan xonaga
        let global = matches!(action.as_str(), "allow" | "deny" | "allowall" | "denyall" | "uninstall");
        let (ok_n, total) = broadcast_to(&cmd, &st.slaves, &c.http_secret, Some(&c.self_ip), !global).await;
        // O'qituvchi shu kompyuterda o'tiribdi: blok/o'chirish/tozalash bu yerga qo'llanmaydi
        // (kerak bo'lsa — ro'yxatdan shu kompyuterni alohida tanlang).
        // Master tanlangan xonada bo'lmasa — unga umuman qo'llanmaydi.
        let skip_self = matches!(action.as_str(),
            "block_input_on" | "shutdown" | "restart" | "full_reset_now" | "uninstall" | "message")
            || (!global && !rooms::master_selected());
        if !skip_self {
            apply_on_master(&cmd, &st.wl, &st.en, &st.exam, &st.vol, &st.sleep, c.self_apply_destructive);
        }
        let mut text = format!("{}: {} / {} ta o'quvchi kompyuteriga yetib bordi",
            if global { "Hammasi" } else { rooms::label(rooms::selected()) }, ok_n, total);
        if ok_n < total {
            text.push_str(&format!(" — {} tasi javob bermadi", total - ok_n));
        }
        if skip_self && rooms::master_selected() && action != "uninstall" {
            text.push_str(" (bu kompyuterga qo'llanmadi)");
        }
        serde_json::json!({"ok": ok_n == total, "text": text})
    } else {
        let ok = if target == c.self_ip {
            apply_on_master(&cmd, &st.wl, &st.en, &st.exam, &st.vol, &st.sleep, true);
            true
        } else {
            reqwest::Client::new()
                .post(format!("http://{}:{}/command", target, MASTER_PORT))
                .header("X-Secret", &c.http_secret)
                .json(&cmd)
                .timeout(std::time::Duration::from_secs(5))
                .ssend().await
                .map(|r| r.status().is_success())
                .unwrap_or(false)
        };
        if ok && action == "block_input_on" { events::set_blocked(&target, true); }
        if ok && action == "block_input_off" { events::set_blocked(&target, false); }
        serde_json::json!({"ok": ok, "text": if ok { "Bajarildi" } else { "Kompyuter javob bermadi" }})
    }
}

async fn api_file(st: &AppState, target: &str, name: String,
                  bytes: warp::hyper::body::Bytes) -> serde_json::Value {
    let c = &st.config;
    let ips: Vec<String> = if target == "all" {
        // Tanlangan xonadagi kompyuterlar
        st.slaves.lock().unwrap().keys().filter(|ip| rooms::in_selection(ip)).cloned().collect()
    } else {
        vec![target.to_string()]
    };
    write_log(&format!("PANEL: fayl {} ({} bayt) -> {} ta", name, bytes.len(), ips.len()));

    let name_hex = name_to_hex(&name);
    let cl = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120)).build().unwrap();
    let mut set = tokio::task::JoinSet::new();
    for ip in ips {
        let b = bytes.clone();
        if ip == c.self_ip {
            let n = name.clone();
            set.spawn(async move {
                let ok = tokio::task::spawn_blocking(move || save_to_desktop(&n, &b).is_ok())
                    .await.unwrap_or(false);
                (ip, ok)
            });
            continue;
        }
        let (cl, sec, nh) = (cl.clone(), c.http_secret.clone(), name_hex.clone());
        set.spawn(async move {
            let ok = cl.post(format!("http://{}:{}/file", ip, MASTER_PORT))
                .header("X-Secret", &sec)
                .header("X-Name", &nh)
                .body(b)
                .ssend().await
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            (ip, ok)
        });
    }
    let (mut ok_n, mut failed) = (0usize, Vec::<String>::new());
    while let Some(res) = set.join_next().await {
        match res {
            Ok((_, true)) => ok_n += 1,
            Ok((ip, false)) => failed.push(ip),
            Err(_) => {}
        }
    }
    let map = st.slaves.lock().unwrap().clone();
    let failed_names: Vec<String> = failed.iter().map(|ip| pc_label(&map, &c.self_ip, ip)).collect();
    let mut text = format!("«{}» — ish stoliga tushdi: {} ta", name, ok_n);
    if !failed_names.is_empty() {
        text.push_str(&format!(". Yetib bormadi: {}", failed_names.join(", ")));
    }
    serde_json::json!({"ok": failed_names.is_empty(), "text": text})
}

async fn api_scan(st: &AppState) -> serde_json::Value {
    let c = &st.config;
    let mut all: std::collections::BTreeSet<String> =
        tokio::task::spawn_blocking(refresh_program_list).await
            .unwrap_or_default().into_iter().collect();
    let ips: Vec<String> = st.slaves.lock().unwrap().keys().cloned().collect();
    let cl = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(40)).build().unwrap();
    let mut set = tokio::task::JoinSet::new();
    for ip in ips {
        if ip == c.self_ip { continue; }
        let (cl, sec) = (cl.clone(), c.http_secret.clone());
        set.spawn(async move {
            match cl.get(format!("http://{}:{}/programs", ip, MASTER_PORT))
                .header("X-Secret", &sec).ssend().await {
                Ok(r) if r.status().is_success() => r.json::<Vec<String>>().await.ok(),
                _ => None,
            }
        });
    }
    let (mut ok, mut fail) = (0usize, 0usize);
    while let Some(res) = set.join_next().await {
        match res {
            Ok(Some(list)) => { ok += 1; all.extend(list); }
            _ => fail += 1,
        }
    }
    let list: Vec<String> = all.into_iter().collect();
    save_auto_programs(&list);
    let n = load_program_list().len();
    serde_json::json!({"ok": true,
        "text": format!("Dasturlar: {} ta. Javob berdi: {}, javob bermadi: {}", n, ok + 1, fail)})
}

// ---------------------------------------------
// Kirish (administrator kodi) va Telegram bot sozlamalari
// ---------------------------------------------
fn jr(ok: bool, text: impl Into<String>) -> warp::reply::Json {
    warp::reply::json(&serde_json::json!({"ok": ok, "text": text.into()}))
}
fn res(r: Result<String, String>) -> warp::reply::Json {
    match r { Ok(t) => jr(true, t), Err(e) => jr(false, e) }
}
fn sess_reply(r: Result<String, String>) -> warp::reply::Json {
    match r {
        Ok(sess) => warp::reply::json(&serde_json::json!({"ok": true, "session": sess})),
        Err(e) => jr(false, e),
    }
}
fn s_of(b: &serde_json::Value, k: &str) -> String { b[k].as_str().unwrap_or("").to_string() }

fn admin_routes() -> warp::filters::BoxedFilter<(warp::reply::Json,)> {
    let auth_state = warp::get()
        .and(warp::path!("api" / "auth"))
        .and(auth_local())
        .and(warp::header::optional::<String>("X-Session"))
        .map(|s: Option<String>| warp::reply::json(&serde_json::json!({
            "has_code": botcfg::has_code(),
            "ok": botcfg::session_ok(s.as_deref()),
            "locked": botcfg::locked_secs(),
        })));
    let login = warp::post()
        .and(warp::path!("api" / "login"))
        .and(auth_local())
        .and(warp::body::json::<serde_json::Value>())
        .map(|b: serde_json::Value| sess_reply(botcfg::login(&s_of(&b, "code"))));
    let setup = warp::post()
        .and(warp::path!("api" / "setup_code"))
        .and(auth_local())
        .and(warp::body::json::<serde_json::Value>())
        .map(|b: serde_json::Value| sess_reply(botcfg::setup(&s_of(&b, "code"))));
    let logout = warp::post()
        .and(warp::path!("api" / "logout"))
        .and(auth())
        .and(warp::header::optional::<String>("X-Session"))
        .map(|s: Option<String>| {
            if let Some(s) = s { botcfg::logout(&s); }
            jr(true, "Panel qulflandi")
        });
    let change = warp::post()
        .and(warp::path!("api" / "change_code"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .map(|b: serde_json::Value| res(botcfg::change(&s_of(&b, "old"), &s_of(&b, "new"))));
    let bot_get = warp::get()
        .and(warp::path!("api" / "bot"))
        .and(auth())
        .map(|| {
            let (status, name) = botcfg::status();
            warp::reply::json(&serde_json::json!({
                "token": botcfg::masked(), "status": status, "bot": name, "admins": botcfg::admins(),
            }))
        });
    let bot_token = warp::post()
        .and(warp::path!("api" / "bot" / "token"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .map(|b: serde_json::Value| res(botcfg::set_token(&s_of(&b, "token"))));
    let bot_admin = warp::post()
        .and(warp::path!("api" / "bot" / "admin"))
        .and(auth())
        .and(warp::body::json::<serde_json::Value>())
        .map(|b: serde_json::Value| {
            let id = b["id"].as_u64()
                .or_else(|| b["id"].as_str().and_then(|s| s.trim().parse().ok()))
                .unwrap_or(0);
            match b["action"].as_str() {
                Some("remove") => res(botcfg::remove_admin(id)),
                _ => res(botcfg::add_admin(id, &s_of(&b, "name"))),
            }
        });
    auth_state.or(login).unify()
        .or(setup).unify()
        .or(logout).unify()
        .or(change).unify()
        .or(bot_get).unify()
        .or(bot_token).unify()
        .or(bot_admin).unify()
        .boxed()
}
