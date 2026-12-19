#![windows_subsystem = "windows"]

use std::sync::{Arc, Mutex};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::windows::process::CommandExt;
use warp::Filter;
use shared::*;
use tokio::time::{sleep, Duration};
use sha2::{Sha256, Digest};

/// SlaveHelper.exe — Slave.exe ichiga joylashtirilgan (compile-time).
/// Build tartibi: 1) cargo build --release -p slave-helper  2) cargo build --release -p slave
const HELPER_EXE: &[u8] = include_bytes!("../../target/release/SlaveHelper.exe");

/// Hozirgi master manzili (xona javobini yuborish uchun)
static CURRENT_MASTER: std::sync::OnceLock<Mutex<String>> = std::sync::OnceLock::new();

// =============================================
// HELPER BILAN ALOQA (localhost:HELPER_PORT)
// =============================================
/// GUI operatsiyani Helper'ga yuborish (screenshot, mute, block_input va h.k.)
/// Slave SYSTEM sifatida ishlaydi, GUI operatsiyalar faqat Helper orqali
async fn helper_get(path: &str) -> Result<Vec<u8>, String> {
    reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/{}", HELPER_PORT, path))
        .header("X-Local", helper_token())
        .send().await.map_err(|e| format!("Helper: {}", e))?
        .error_for_status().map_err(|e| format!("Helper: {}", e))?
        .bytes().await.map(|b| b.to_vec())
        .map_err(|e| format!("Helper: {}", e))
}

async fn helper_post(path: &str, body: Vec<u8>) -> Result<Vec<u8>, String> {
    reqwest::Client::new()
        .post(format!("http://127.0.0.1:{}/{}", HELPER_PORT, path))
        .header("X-Local", helper_token())
        .body(body)
        .send().await.map_err(|e| format!("Helper: {}", e))?
        .error_for_status().map_err(|e| format!("Helper: {}", e))?
        .bytes().await.map(|b| b.to_vec())
        .map_err(|e| format!("Helper: {}", e))
}

async fn helper_post_with_header(path: &str, header: &str, hval: &str, body: Vec<u8>) -> Result<Vec<u8>, String> {
    reqwest::Client::new()
        .post(format!("http://127.0.0.1:{}/{}", HELPER_PORT, path))
        .header("X-Local", helper_token())
        .header(header, hval)
        .body(body)
        .send().await.map_err(|e| format!("Helper: {}", e))?
        .error_for_status().map_err(|e| format!("Helper: {}", e))?
        .bytes().await.map(|b| b.to_vec())
        .map_err(|e| format!("Helper: {}", e))
}

/// GUI komandalarni Helper'ga yuborish, tizim komandalarni o'zi bajarish
const GUI_ACTIONS: &[&str] = &[
    "block_input_on", "block_input_off", "mute", "unmute", "volume", "message", "identify",
];

/// Imtihon nazorati. Slave SYSTEM sessiyasida ishlaydi va u yerda oyna yo'q,
/// shuning uchun oldingi oyna Helper'dan olinadi va kichraytirish ham Helper orqali.
async fn exam_monitor_via_helper(enabled: Arc<Mutex<bool>>) {
    let system_safe = [
        "explorer.exe", "dwm.exe", "svchost.exe", "csrss.exe",
        "winlogon.exe", "lsass.exe", "services.exe", "wininit.exe",
        "ctfmon.exe", "sihost.exe", "taskhostw.exe", "fontdrvhost.exe",
        "searchui.exe", "searchhost.exe", "searchapp.exe",
        "applicationframehost.exe", "runtimebroker.exe",
        "textinputhost.exe", "conhost.exe", "dllhost.exe",
        "rundll32.exe", "smss.exe", "taskmgr.exe", "userinit.exe",
        "slavehelper.exe",
    ];
    let allowed = [
        "chrome.exe", "msedge.exe", "brave.exe",
        "slave.exe", "master.exe",
        "winword.exe", "excel.exe", "powerpnt.exe",
    ];
    let mut last = std::time::Instant::now();
    loop {
        sleep(Duration::from_millis(500)).await;
        if !*enabled.lock().unwrap() { continue; }

        let p = match helper_get("foreground").await.ok()
            .and_then(|b| serde_json::from_slice::<Option<String>>(&b).ok())
            .flatten()
        {
            Some(p) => p,
            None => continue,
        };
        let fname = p.rsplit('\\').next().unwrap_or(&p).to_lowercase();
        let lp = p.to_lowercase();
        if system_safe.iter().any(|s| fname == *s) && genuine_exe(&lp, &fname) { continue; }
        if allowed.iter().any(|s| fname == *s) && genuine_exe(&lp, &fname) { continue; }

        if last.elapsed() > Duration::from_secs(2) {
            write_log(&format!("EXAM VIOLATION: {} | {}", fname, p));
            push_event("imtihon", &format!("imtihonda boshqa oyna: {}", short_name(&fname)));
            let _ = helper_post("minimize", Vec::new()).await;
            last = std::time::Instant::now();
        }
    }
}

/// Helper'ni Slave.exe ichidagi nusxaga moslab turadi: Slave yangilangach yoki Helper
/// o'chirib yuborilgan bo'lsa, u qayta yoziladi va vazifa qayta yaratiladi.
fn ensure_helper_current() {
    let target = install_dir().join("SlaveHelper.exe");
    if fs::read(&target).map(|b| b.as_slice() == HELPER_EXE).unwrap_or(false) { return; }
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/IM", "SlaveHelper.exe"])
        .creation_flags(CREATE_NO_WINDOW).output();
    std::thread::sleep(std::time::Duration::from_millis(500));
    match fs::write(&target, HELPER_EXE) {
        Ok(_) => {
            write_log("Helper yangilandi yoki tiklandi");
            install_helper_task("ClassroomHelper", &target);
        }
        Err(e) => write_log(&format!("XATO: Helper yangilanmadi: {}", e)),
    }
}

/// Qo'riqchi: Helper (foydalanuvchi sessiyasidagi yordamchi) yo'q bo'lsa — vazifa orqali qayta ishga tushiradi.
/// (Vazifaning 1 daqiqalik takrori faqat hisobga kirgandan boshlanadi; shuning uchun Slave o'zi kuzatadi.)
async fn helper_watchdog() {
    let mut fails = 0u32;
    loop {
        sleep(Duration::from_secs(30)).await;
        let running = tokio::task::spawn_blocking(|| process_running("SlaveHelper.exe")).await.unwrap_or(true);
        if running { fails = 0; continue; }
        let ok = tokio::task::spawn_blocking(|| {
            std::process::Command::new("schtasks").args(["/run", "/tn", "ClassroomHelper"])
                .creation_flags(CREATE_NO_WINDOW).output()
                .map(|o| o.status.success()).unwrap_or(false)
        }).await.unwrap_or(false);
        fails += 1;
        // Hisobga hech kim kirmagan bo'lsa ham urinaveramiz, lekin logni to'ldirmaymiz
        if fails == 1 || fails % 40 == 0 {
            write_log(&format!("Helper yo'q edi — vazifa qayta ishga tushirildi (natija: {})", ok));
        }
    }
}

fn current_master() -> &'static Mutex<String> {
    CURRENT_MASTER.get_or_init(|| Mutex::new(String::new()))
}

/// O'qituvchi ekrandagi oynada xonani tanladi — master'ga yuboramiz
async fn report_room(room: u8, secret: &str) {
    let master = current_master().lock().unwrap().clone();
    let ip = local_ip_address::local_ip().map(|i| i.to_string()).unwrap_or_default();
    let body = serde_json::json!({
        "ip": ip, "mac": get_mac_address(), "hostname": pc_name(), "room": room,
    });
    let ok = reqwest::Client::new()
        .post(format!("http://{}:{}/register", master, MASTER_PORT))
        .header("X-Secret", secret)
        .json(&body)
        .timeout(Duration::from_secs(5))
        .send().await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    write_log(&format!("XONA: {}-xona tanlandi, master'ga {}", room, if ok { "yuborildi" } else { "YETIB BORMADI" }));
}

fn get_secret() -> String {
    DEFAULT_HTTP_SECRET.to_string()
}

async fn get_master_ip() -> String {
    // 10 soniya kutamiz — master har 10s da e'lon qiladi
    if let Some(ip) = discover_master_ip(15).await {
        write_log(&format!("Discovery: MASTER_IP={}", ip));
        return ip;
    }
    write_log("Discovery ishlamadi, DEFAULT_MASTER_IP ishlatiladi");
    DEFAULT_MASTER_IP.to_string()
}

/// Master shuncha vaqt javob bermasa (yoki imzolangan javob bermasa) — o'quvchilar bloklarda qolib ketmasin
const MASTER_LOST_RELEASE: Duration = Duration::from_secs(15 * 60);

/// Master yo'qolganda: imtihon, nazorat, "faqat ruxsat saytlar" va klaviatura blokini bekor qiladi.
/// Master qaytib kelsa — holat o'zi qayta qo'llanadi (SYNC).
async fn release_locks(wl: &Arc<Mutex<HashSet<String>>>, en: &Arc<Mutex<bool>>, exam: &Arc<Mutex<bool>>) {
    let mut did: Vec<&str> = Vec::new();
    if *exam.lock().unwrap() {
        let cx = SlaveCommand { action: "exam_off".into(), program: None, value: None };
        let (w2, e2, x2) = (wl.clone(), en.clone(), exam.clone());
        let _ = tokio::task::spawn_blocking(move || apply_command(&cx, &w2, &e2, &x2)).await;
        did.push("imtihon");
    }
    {
        let mut e = en.lock().unwrap();
        if *e { *e = false; save_monitor_flag(false); did.push("nazorat"); }
    }
    set_soft_block(None);
    if strict_sites_applied().is_some() {
        let _ = tokio::task::spawn_blocking(remove_strict_sites).await;
        did.push("faqat ruxsat saytlar");
    }
    if input_block_active() {
        let body = serde_json::to_vec(&SlaveCommand { action: "block_input_off".into(), program: None, value: None })
            .unwrap_or_default();
        let _ = helper_post("command", body).await;
        let _ = tokio::task::spawn_blocking(|| { let _ = unblock_input(); save_block_flag(false); }).await;
        did.push("klaviatura bloki");
    }
    if !did.is_empty() {
        write_log(&format!("MASTER YO'Q (15 daqiqa): bekor qilindi — {}", did.join(", ")));
    }
}

async fn register_loop(
    my_ip: String, mac: String, hostname: String, mut master_ip: String, secret: String,
    wl: Arc<Mutex<HashSet<String>>>, en: Arc<Mutex<bool>>, exam: Arc<Mutex<bool>>,
) {
    let cl = reqwest::Client::builder()
        .timeout(Duration::from_secs(3)).build().unwrap();
    let mut attempt = 0u32;
    let mut last_success = std::time::Instant::now();
    let mut last_trusted = std::time::Instant::now();
    let mut released = false;
    let mut fails = 0u32;

    loop {
        attempt += 1;
        *current_master().lock().unwrap() = master_ip.clone();
        let current_ip = local_ip_address::local_ip()
            .map(|i| i.to_string())
            .unwrap_or_else(|_| my_ip.clone());

        let ch = shared::sign::rand_hex(16);
        let r = cl.post(format!("http://{}:{}/register", master_ip, MASTER_PORT))
            .header("X-Secret", &secret)
            .json(&serde_json::json!({
                "ch": ch,
                "ip": current_ip,
                "port": SLAVE_PORT,
                "mac": mac,
                "hostname": hostname,
                "blocked": input_block_active(),
                "ver": my_hash(),
            }))
            .send().await;

        match r {
            Ok(resp) if resp.status().is_success() => {
                // Har safar (30s) master holati bilan tenglashtiramiz:
                // o'chiq paytda o'tkazib yuborilgan buyruqlar shu yo'l bilan yetib keladi.
                // Javob imzolangan bo'lishi shart: soxta "master" nazoratni o'chira olmasin
                let sig = resp.headers().get("X-Sig").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                let raw = resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
                let trusted = shared::sign::verify_reply(&ch, &raw, &sig);
                if !trusted && attempt % 20 == 1 {
                    write_log(&format!("IMZO: {} javobi imzosiz yoki noto'g'ri — holat qabul qilinmadi", master_ip));
                }
                if let Some(v) = serde_json::from_slice::<serde_json::Value>(&raw).ok().filter(|_| trusted) {
                    last_trusted = std::time::Instant::now();
                    released = false;
                    let want_exam = v["exam"].as_bool().unwrap_or(false);
                    let want_mon = v["monitor"].as_bool().unwrap_or(false);

                    let mon_changed = {
                        let mut e = en.lock().unwrap();
                        let changed = *e != want_mon;
                        *e = want_mon;
                        changed
                    };
                    if mon_changed {
                        save_monitor_flag(want_mon);
                        write_log(&format!("SYNC: monitor={}", want_mon));
                    }

                    let cur_exam = *exam.lock().unwrap();
                    if cur_exam != want_exam {
                        let cx = SlaveCommand {
                            action: if want_exam { "exam_on".into() } else { "exam_off".into() },
                            program: None, value: None,
                        };
                        let (w2, e2, x2) = (wl.clone(), en.clone(), exam.clone());
                        let _ = tokio::task::spawn_blocking(move || apply_command(&cx, &w2, &e2, &x2)).await;
                        write_log(&format!("SYNC: exam={}", want_exam));
                    }

                    // Nazorat rejimi (eski master "mode" yubormaydi — tegmaymiz)
                    if let Some(mode) = v["mode"].as_str() {
                        let want = if mode == "soft" {
                            Some(v["blacklist"].as_array()
                                .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_lowercase())).collect())
                                .unwrap_or_default())
                        } else { None };
                        set_soft_block(want);
                    }

                    // Faqat ruxsat etilgan saytlar (eski master "strict" yubormaydi — tegmaymiz)
                    if let Some(want_strict) = v["strict"].as_bool() {
                        let sites: Vec<String> = v["sites"].as_array()
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_lowercase())).collect())
                            .unwrap_or_default();
                        let cur = strict_sites_applied();
                        let need = match (&cur, want_strict) {
                            (Some(c), true) => *c != sites,
                            (None, true) => true,
                            (Some(_), false) => true,
                            (None, false) => false,
                        };
                        if need {
                            let _ = tokio::task::spawn_blocking(move || {
                                if want_strict { apply_strict_sites(&sites) } else { remove_strict_sites() }
                            }).await;
                            write_log(&format!("SYNC: faqat ruxsat saytlar={}", want_strict));
                        }
                    }

                    // Eski master "whitelist" yubormaydi — unda tegmaymiz
                    if let Some(arr) = v["whitelist"].as_array() {
                        let mut wanted: HashSet<String> = system_processes().iter()
                            .map(|s| s.to_string()).collect();
                        for x in arr {
                            if let Some(s) = x.as_str() { wanted.insert(s.to_lowercase()); }
                        }
                        let mut w = wl.lock().unwrap();
                        if *w != wanted {
                            *w = wanted;
                            save_whitelist(&w);
                            write_log(&format!("SYNC: ruxsatlar yangilandi ({} ta dastur)", arr.len()));
                        }
                    }
                }
                // EXE blok yoqilgan bo'lsa — keyin tizimga kirgan o'quvchilarga ham
                // qo'llansin (birinchi ulanishda va ~10 daqiqada bir)
                if attempt % 20 == 1 && exe_block_enabled() {
                    let _ = tokio::task::spawn_blocking(|| { let _ = block_exe_installers(); }).await;
                }
                fails = 0;
                if last_success.elapsed() > Duration::from_secs(60) {
                    write_log(&format!("Re-registered mac={} ip={} (attempt {})", mac, current_ip, attempt));
                }
                last_success = std::time::Instant::now();
            }
            _ => {
                fails += 1;
                if attempt % 6 == 0 {
                    write_log(&format!("Master unreachable, retry #{}", attempt));
                }
                // Javob bo'lmasa — master IP o'zgargan yoki master keyin yoqilgan:
                // e'lonni qayta tinglaymiz (master har 10s da e'lon qiladi)
                if fails >= 2 {
                    // Har safar 20s tinglaymiz — master 10s oralatib e'lon qiladi
                    if let Some(ip) = discover_master_ip(20).await {
                        if ip != master_ip {
                            write_log(&format!("Discovery: yangi MASTER_IP={} (eski {})", ip, master_ip));
                            master_ip = ip;
                        }
                        fails = 0;
                        continue; // darhol ro'yxatdan o'tamiz
                    }
                    // Discovery ishlamadi — DEFAULT_MASTER_IP bilan urinib ko'ramiz
                    if fails >= 4 && master_ip != DEFAULT_MASTER_IP {
                        write_log(&format!("Fallback: DEFAULT_MASTER_IP={} ishlatiladi", DEFAULT_MASTER_IP));
                        master_ip = DEFAULT_MASTER_IP.to_string();
                        fails = 0;
                        continue;
                    }
                }
            }
        }

        if !released && last_trusted.elapsed() > MASTER_LOST_RELEASE {
            released = true;
            release_locks(&wl, &en, &exam).await;
        }

        sleep(Duration::from_secs(30)).await;
    }
}

/// Master imzosi bilan kelgan so'rov (tanasi bilan). Imzosiz yoki eski so'rov — rad etiladi.
fn signed() -> impl Filter<Extract = (warp::hyper::body::Bytes,), Error = warp::Rejection> + Clone {
    let body = warp::get().map(warp::hyper::body::Bytes::new)
        .or(warp::body::content_length_limit(50 * 1024 * 1024).and(warp::body::bytes()))
        .unify();
    warp::method()
        .and(warp::path::full())
        .and(warp::query::raw().or(warp::any().map(String::new)).unify())
        .and(warp::header::headers_cloned())
        .and(body)
        .and_then(|m: warp::http::Method, p: warp::path::FullPath, q: String,
                   h: warp::http::HeaderMap, b: warp::hyper::body::Bytes| async move {
            let path_q = if q.is_empty() { p.as_str().to_string() } else { format!("{}?{}", p.as_str(), q) };
            let g = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let hs = [g("X-Name"), g("X-Hash"), g("X-TS"), g("X-Nonce"), g("X-Sig")];
            let (bb, pq) = (b.clone(), path_q.clone());
            let res = tokio::task::spawn_blocking(move || shared::sign::verify_request(
                m.as_str(), &pq, &bb, &hs[0], &hs[1], &hs[2], &hs[3], &hs[4]))
                .await.unwrap_or(Err("ichki xato"));
            match res {
                Ok(()) => Ok(b),
                Err(e) => {
                    write_log(&format!("IMZO: rad etildi {} — {}", path_q, e));
                    Err(warp::reject::custom(Unauthorized))
                }
            }
        })
}

/// Shu Slave.exe ning SHA-256 xeshi (master yangi versiya kerakmi — shundan biladi)
fn my_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| {
        std::env::current_exe().ok().and_then(|p| fs::read(p).ok()).map(|b| {
            let mut h = Sha256::new();
            h.update(&b);
            hex::encode(h.finalize())
        }).unwrap_or_default()
    })
}

async fn self_update(data: Vec<u8>, expected_hash: Option<String>) -> Result<(), String> {
    if data.len() < 100_000 {
        return Err("Fayl juda kichik".into());
    }

    if let Some(expected) = expected_hash {
        if !expected.is_empty() {
            let mut hasher = Sha256::new();
            hasher.update(&data);
            let actual = hex::encode(hasher.finalize());
            if actual != expected.to_lowercase() {
                write_log(&format!("❌ Hash mismatch: expected={}, actual={}", expected, actual));
                return Err("Hash mos kelmadi".into());
            }
            write_log("✅ Hash OK");
        }
    }

    let temp = std::env::temp_dir().join("Slave_new.exe");
    fs::write(&temp, &data).map_err(|e| format!("Write: {}", e))?;
    let current = std::env::current_exe().map_err(|e| format!("{}", e))?;
    let bat = std::env::temp_dir().join("cc_upd.bat");
    let content = format!(
        "@echo off\r\ntimeout /t 3 >nul\r\ntaskkill /F /IM Slave.exe >nul 2>&1\r\n\
        timeout /t 2 >nul\r\ncopy /Y \"{}\" \"{}\"\r\nstart \"\" \"{}\"\r\ndel \"%~f0\"\r\n",
        temp.display(), current.display(), current.display()
    );
    fs::write(&bat, content).map_err(|e| format!("{}", e))?;
    let _ = std::process::Command::new("cmd.exe").args(["/c", &bat.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW).spawn();
    write_log("UPDATING...");
    sleep(Duration::from_millis(500)).await;
    std::process::exit(0);
}

#[tokio::main]
async fn main() {
    let exe = std::env::current_exe().unwrap_or_default();
    let target = install_dir().join("Slave.exe");

    if exe == target {
        if resolve_instances("Slave.exe") {
            return; // allaqachon ishlayapti (qo'riqchi har daqiqada tekshiradi)
        }
        ensure_helper_current();
        unfreeze_on_start();
        restore_input_block();
        // Oddiy (admin bo'lmagan) hisobda: hosts, registry, firewall, blok ishlamaydi
        if !is_admin() {
            write_log("OGOHLANTIRISH: Slave admin huquqisiz ishlayapti — bu Windows hisobi Administratorlar guruhida emas. Nazorat, imtihon va blok to'liq ishlamaydi.");
        }
        // Firewall: kiruvchi ulanishlarga ruxsat (faqat mahalliy tarmoq)
        let _ = tokio::task::spawn_blocking(|| ensure_firewall("Slave")).await;

        if full_reset_enabled() {
            tokio::spawn(async move {
                let _ = tokio::task::spawn_blocking(perform_full_reset).await;
            });
        }

        let secret = get_secret();
        if secret == "CHANGE_ME_SECRET" {
            write_log("XATO: HTTP_SECRET o'zgartirilmagan. Slave to'xtatildi.");
            return;
        }
        let master_ip = get_master_ip().await;
        let mac = get_mac_address();
        let hostname = pc_name();
        write_log(&format!("=== SLAVE STARTED (master={}, mac={}, host={}) ===", master_ip, mac, hostname));

        let wl = Arc::new(Mutex::new(load_whitelist()));
        tokio::task::spawn_blocking(|| { let _ = refresh_program_list(); });
        tokio::spawn(usage_loop());
        tokio::spawn(helper_watchdog());
        // Oxirgi nazorat holati (master hali ulanmagan bo'lsa ham ishlaydi)
        let en = Arc::new(Mutex::new(load_monitor_flag()));
        if *en.lock().unwrap() { write_log("Nazorat: oxirgi holat tiklandi (YOQIQ)"); }
        // Kompyuter imtihon paytida o'chirilgan bo'lsa, bloklar hali turibdi —
        // master bilan tenglashganda kerak bo'lsa olib tashlanadi
        let exam = Arc::new(Mutex::new(exam_artifacts_present()));

        if let Ok(ip) = local_ip_address::local_ip() {
            let my_ip = ip.to_string();
            let m = master_ip.clone();
            let sec = secret.clone();
            let mac_c = mac.clone();
            let host_c = hostname.clone();
            let (wl_r, en_r, ex_r) = (wl.clone(), en.clone(), exam.clone());
            tokio::spawn(async move { register_loop(my_ip, mac_c, host_c, m, sec, wl_r, en_r, ex_r).await });

            // Hodisalarni master'ga (har 3 soniyada; master javob bermasa — keyinroq)
            let sec_ev = secret.clone();
            tokio::spawn(async move {
                let cl = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
                loop {
                    sleep(Duration::from_secs(3)).await;
                    let ev = take_events();
                    if ev.is_empty() { continue; }
                    let master = current_master().lock().unwrap().clone();
                    if master.is_empty() { return_events(ev); continue; }
                    let ip = local_ip_address::local_ip().map(|i| i.to_string()).unwrap_or_default();
                    let ok = cl.post(format!("http://{}:{}/event", master, MASTER_PORT))
                        .header("X-Secret", &sec_ev)
                        .json(&serde_json::json!({ "ip": ip, "events": ev }))
                        .send().await
                        .map(|r| r.status().is_success()).unwrap_or(false);
                    if !ok { return_events(ev); }
                }
            });
        }

        let w1=wl.clone(); let e1=en.clone();
        tokio::spawn(async move { monitor_processes(w1, e1).await });
        let ex1=exam.clone();
        tokio::spawn(async move { exam_monitor_via_helper(ex1).await });

        let w2=wl.clone(); let e2=en.clone(); let ex2=exam.clone();
        let sec_cmd = secret.clone();
        let cmd = warp::post()
            .and(warp::path("command"))
            .and(signed())
            .and(warp::any().map(move || (w2.clone(), e2.clone(), ex2.clone(), sec_cmd.clone())))
            .and_then(|raw: warp::hyper::body::Bytes, (w,e,x,sec): (Arc<Mutex<HashSet<String>>>, Arc<Mutex<bool>>, Arc<Mutex<bool>>, String)| async move {
                let c: SlaveCommand = match serde_json::from_slice(&raw) {
                    Ok(c) => c,
                    Err(_) => return Err(warp::reject::custom(Unauthorized)),
                };
                // "Bu kompyuter qaysi xonada?" — Helper'ga yuboramiz
                if c.action == "identify" {
                    let label = c.program.clone().unwrap_or_default();
                    let sec2 = sec.clone();
                    tokio::spawn(async move {
                        let body = serde_json::json!({ "label": label }).to_string().into_bytes();
                        if let Ok(resp) = helper_post("identify", body).await {
                            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&resp) {
                                let room = v["room"].as_u64().unwrap_or(0) as u8;
                                if room > 0 { report_room(room, &sec2).await; }
                            }
                        }
                    });
                    return Ok(warp::reply::with_status(warp::reply::json(&"ok"), warp::http::StatusCode::OK));
                }

                // GUI komandalar → Helper'ga yuborish. Natija HAQIQIY bo'lsin: Helper javob
                // bermasa master "yetib bormadi" deb ko'rsatadi (master 5 soniya kutadi).
                if GUI_ACTIONS.contains(&c.action.as_str()) {
                    let body = serde_json::to_vec(&c).unwrap_or_default();
                    let res = tokio::time::timeout(Duration::from_secs(4), helper_post("command", body)).await;
                    return Ok(match res {
                        Ok(Ok(_)) => warp::reply::with_status(warp::reply::json(&"ok"), warp::http::StatusCode::OK),
                        other => {
                            let why = match other { Ok(Err(e)) => e, _ => "vaqt tugadi".to_string() };
                            write_log(&format!("GUI komanda Helper'ga yetmadi ({}): {}", c.action, why));
                            warp::reply::with_status(warp::reply::json(&"helper yo'q"),
                                warp::http::StatusCode::SERVICE_UNAVAILABLE)
                        }
                    });
                }

                // Tizim komandalari → o'zi bajaradi (SYSTEM sifatida)
                let (w2, e2, x2, c2) = (w.clone(), e.clone(), x.clone(), c.clone());
                let _ = tokio::task::spawn_blocking(move || apply_command(&c2, &w2, &e2, &x2));
                Ok::<_, warp::Rejection>(warp::reply::with_status(warp::reply::json(&"ok"), warp::http::StatusCode::OK))
            });

        let update = warp::post()
            .and(warp::path("update"))
            .and(warp::header::optional::<String>("X-Hash"))
            .and(signed())
            .and_then(|hash: Option<String>, b: warp::hyper::body::Bytes| async move {
                let data = b.to_vec();
                tokio::spawn(async move { let _ = self_update(data, hash).await; });
                Ok::<_, warp::Rejection>(warp::reply::with_status("updating",
                    warp::http::StatusCode::OK))
            });

        let ping = warp::get()
            .and(warp::path("ping"))
            .and(signed())
            .and_then(|_b: warp::hyper::body::Bytes| async move {
                Ok::<_, warp::Rejection>(warp::reply::with_status("pong", warp::http::StatusCode::OK))
            });

        let progs = warp::get()
            .and(warp::path("programs"))
            .and(signed())
            .and_then(|_b: warp::hyper::body::Bytes| async move {
                let list = tokio::task::spawn_blocking(refresh_program_list).await.unwrap_or_default();
                Ok::<_, warp::Rejection>(warp::reply::json(&list))
            });

        // Fayl saqlash — Helper'ga yuboradi (foydalanuvchining ish stolini bilish uchun)
        let file_route = warp::post()
            .and(warp::path("file"))
            .and(warp::header::optional::<String>("X-Name"))
            .and(signed())
            .and_then(|name: Option<String>, b: warp::hyper::body::Bytes| async move {
                let hex_name = name.unwrap_or_default();
                let data = b.to_vec();
                let res = helper_post_with_header("file", "X-Name", &hex_name, data).await;
                Ok::<_, warp::Rejection>(match res {
                    Ok(_) => warp::reply::with_status("ok", warp::http::StatusCode::OK),
                    Err(_) => warp::reply::with_status("error", warp::http::StatusCode::INTERNAL_SERVER_ERROR),
                })
            });

write_log(&format!("HTTP server on {}", SLAVE_PORT));
        // Ekran rasmi — Helper'dan oladi (SYSTEM sessiyasida ekran yo'q)
        let screen = warp::get()
            .and(warp::path("screen"))
            .and(warp::query::<HashMap<String, String>>())
            .and(signed())
            .and_then(|q: HashMap<String, String>, _b: warp::hyper::body::Bytes| async move {
                let w = q.get("w").and_then(|v| v.parse::<u32>().ok()).unwrap_or(800);
                let ql = q.get("q").and_then(|v| v.parse::<u8>().ok()).unwrap_or(60);
                let path = format!("screen?w={}&q={}", w, ql);
                let jpg = helper_get(&path).await.ok();
                let resp = match jpg {
                    Some(j) if !j.is_empty() => warp::http::Response::builder()
                        .header("Content-Type", "image/jpeg")
                        .header("Cache-Control", "no-store")
                        .body(j),
                    _ => warp::http::Response::builder().status(503).body(Vec::new()),
                };
                Ok::<_, warp::Rejection>(resp.unwrap_or_default())
            });

        warp::serve(cmd.or(update).or(ping).or(progs).or(file_route).or(screen)).run(([0,0,0,0], SLAVE_PORT)).await;
        return;
    }

    if !is_admin() {
        write_log("UAC elevation requested (user may reject)");
        let s = format!("Start-Process -FilePath '{}' -Verb RunAs", exe.to_string_lossy());
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile","-Command",&s])
            .creation_flags(CREATE_NO_WINDOW).spawn();
        std::process::exit(0);
    }

    // Qo'lda qayta o'rnatish: master kalitini qaytadan oladi (master qayta o'rnatilgan bo'lsa)
    shared::sign::forget_pinned();
    let installed = install_copy(&exe, &target, "Slave.exe");

    let _ = std::process::Command::new("powershell").args(["-NoProfile","-Command",
        &format!("Add-MpPreference -ExclusionPath '{}'", target.display())])
        .creation_flags(CREATE_NO_WINDOW).output();

    // Slave — SYSTEM sifatida (kompyuter yonganda, hisob almashsa ham ishlaydi)
    install_task_system("ClassroomSlave", &target);

    // Helper — Slave.exe ichidan chiqariladi va o'rnatiladi
    let helper_target = install_dir().join("SlaveHelper.exe");
    // Eski nusxani to'xtatish
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/IM", "SlaveHelper.exe"])
        .creation_flags(CREATE_NO_WINDOW).output();
    std::thread::sleep(std::time::Duration::from_millis(500));
    match fs::write(&helper_target, HELPER_EXE) {
        Ok(_) => {
            write_log(&format!("Helper chiqarildi: {} ({} bayt)", helper_target.display(), HELPER_EXE.len()));
            let _ = std::process::Command::new("powershell").args(["-NoProfile","-Command",
                &format!("Add-MpPreference -ExclusionPath '{}'", helper_target.display())])
                .creation_flags(CREATE_NO_WINDOW).output();
            install_helper_task("ClassroomHelper", &helper_target);
            write_log("Helper o'rnatildi");
        }
        Err(e) => write_log(&format!("XATO: Helper yozilmadi: {}", e)),
    }
    if installed { cleanup_installers(&exe, "Slave.exe"); }

    std::process::exit(0);
}

#[derive(Debug)]
struct Unauthorized;
impl warp::reject::Reject for Unauthorized {}
