#![windows_subsystem = "windows"]

use std::sync::{Arc, Mutex, OnceLock};
use std::collections::{HashSet, HashMap};
use std::fs;
use std::os::windows::process::CommandExt;

use teloxide::prelude::*;
use teloxide::types::*;
use teloxide::net::Download;
use warp::Filter;
use sha2::{Sha256, Digest};
use tokio::io::AsyncWriteExt;
use shared::*;

mod panel;
mod rooms;
mod events;
mod pending;
mod botcfg;
mod ssend;
use ssend::SignedSend;

/// Har bir slave'ning HTTP porti (register'dan keladi). Default: SLAVE_PORT.
static SLAVE_PORTS: OnceLock<Mutex<HashMap<String, u16>>> = OnceLock::new();
fn slave_ports() -> &'static Mutex<HashMap<String, u16>> {
    SLAVE_PORTS.get_or_init(|| Mutex::new(HashMap::new()))
}
fn get_slave_port(ip: &str) -> u16 {
    slave_ports().lock().unwrap().get(ip).copied().unwrap_or(SLAVE_PORT)
}

// =============================================
// CONFIG
// =============================================
#[derive(Clone)]
struct Config {
    chat_id: i64,
    http_secret: String,
    subnet: String,
    self_ip: String,
}

fn load_config() -> Config {
    // Master o'z IP manzilini o'zi aniqlaydi (router boshqa IP bersa ham ishlasin).
    // Aniqlab bo'lmasa — secrets.rs dagi DEFAULT_MASTER_IP.
    let my_ip = local_ip_address::local_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| DEFAULT_MASTER_IP.to_string());
    if my_ip != DEFAULT_MASTER_IP {
        write_log(&format!("Master IP: {} (secrets.rs dagi {} emas)", my_ip, DEFAULT_MASTER_IP));
    }
    Config {
        chat_id: DEFAULT_CHAT_ID,
        http_secret: DEFAULT_HTTP_SECRET.into(),
        // Tarmoq qismi ham o'z IP'dan: "192.168.1.25" -> "192.168.1."
        subnet: my_ip.rsplit_once('.')
            .map(|(net, _)| format!("{}.", net))
            .unwrap_or_else(|| DEFAULT_SUBNET.to_string()),
        self_ip: my_ip,
    }
}

type SlaveList = Arc<Mutex<HashMap<String, bool>>>;

#[derive(Clone)]
struct AppState {
    wl: Arc<Mutex<HashSet<String>>>,
    en: Arc<Mutex<bool>>,
    exam: Arc<Mutex<bool>>,
    slaves: SlaveList,
    vol: Arc<Mutex<u8>>,
    sleep: Arc<Mutex<bool>>,
    config: Config,
}

// =============================================
// YORDAMCHI
// =============================================
fn truncate(s: &str, max: usize) -> String {
    if max == 0 { return String::new(); }
    if s.chars().count() <= max { s.to_string() }
    else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}

// =============================================
// PROGRAMS KEYBOARD
// =============================================
fn nice_name(exe: &str) -> String {
    match exe {
        "chrome.exe" => "Chrome".into(),
        "msedge.exe" => "Edge".into(),
        "firefox.exe" => "Firefox".into(),
        "winword.exe" => "Word".into(),
        "excel.exe" => "Excel".into(),
        "powerpnt.exe" => "PowerPoint".into(),
        "notepad.exe" => "Bloknot".into(),
        "calc.exe" | "calculatorapp.exe" => "Kalkulyator".into(),
        "mspaint.exe" => "Paint".into(),
        other => truncate(other.trim_end_matches(".exe"), 14),
    }
}

/// Bosh menyu matni: tanlangan xona holati bir qarashda
fn main_menu_text(map: &HashMap<String, bool>, vol: u8) -> String {
    let mip = rooms::master();
    let ips: Vec<&String> = map.keys().filter(|ip| rooms::in_selection(ip)).collect();
    let on = ips.iter().filter(|ip| events::online(ip, &mip)).count();
    let mon = rooms::sel_monitor();
    let mut t = format!(
        "🏫 <b>Classroom Control</b>\n\n\
        🏫 <b>{}</b> · 🟢 {}/{} onlayn\n\
        👁 Nazorat: {}\n\
        🎓 Imtihon: {} · 🔊 {}%",
        rooms::label(rooms::selected()), on, ips.len(),
        if !mon { "⚪ o'chiq".to_string() }
        else if rooms::sel_soft() { "🟢 <b>Yumshoq</b>".to_string() } else { "🔴 <b>Qattiq</b>".to_string() },
        if rooms::sel_exam() { "🎓 <b>yoqiq</b>" } else { "⚪ o'chiq" }, vol);
    let n = events::today_closed();
    if n > 0 { t.push_str(&format!("\n<i>⚠️ Bugun: {} ta dastur yopildi</i>", n)); }
    t
}

/// Holat belgisi: 🟢 onlayn, ⚪ o'chiq, 🔒 bloklangan, ⚠️ yaqinda qoidabuzarlik
fn pc_icon(ip: &str, master_ip: &str) -> &'static str {
    if ip == master_ip { return "🖥"; }
    if !events::online(ip, master_ip) { "⚪" }
    else if events::is_blocked(ip) { "🔒" }
    else if events::warn(ip) { "⚠️" }
    else { "🟢" }
}

fn programs_keyboard(
    _all: &[String],
    _allowed: &HashSet<String>,
    _monitor_on: bool,
    exam_on: bool,
) -> InlineKeyboardMarkup {
    let lesson = rooms::sel_monitor() && !exam_on;
    InlineKeyboardMarkup::new(vec![
        rooms::room_row("m"),
        vec![
            InlineKeyboardButton::callback(if lesson { "▶️ Dars ✅" } else { "▶️ Darsni boshlash" }, "scn:lesson"),
            InlineKeyboardButton::callback(if exam_on { "🎓 Imtihon ✅" } else { "🎓 Imtihon" }, "scn:exam"),
        ],
        vec![InlineKeyboardButton::callback("⏹ Darsni tugatish", "scn:end")],
        vec![
            InlineKeyboardButton::callback("🖥 Kompyuterlar ›", "menu:computers"),
            InlineKeyboardButton::callback("🛡 Himoya ›", "menu:protect"),
        ],
        vec![
            InlineKeyboardButton::callback("📋 Dasturlar ›", "menu:apps"),
            InlineKeyboardButton::callback("⚙️ Sozlamalar ›", "menu:settings"),
        ],
        vec![InlineKeyboardButton::callback("🔔 Hodisalar", "events")],
    ])
}

fn send_file_keyboard(slaves: &HashMap<String, bool>, master_ip: &str) -> InlineKeyboardMarkup {
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    let students = slaves.keys().filter(|ip| ip.as_str() != master_ip).count() + 1;
    rows.push(vec![InlineKeyboardButton::callback(
        format!("🖥 Hammasiga ({} ta)", students), "sendf:all",
    )]);
    let mut sorted_ips: Vec<&String> = slaves.keys().collect();
    sorted_ips.sort_by_key(|ip| ip_key(ip));
    let mut row: Vec<InlineKeyboardButton> = Vec::new();
    for ip in sorted_ips.iter() {
        let label = pc_label(slaves, master_ip, ip);
        row.push(InlineKeyboardButton::callback(label, format!("sendf:{}", ip)));
        if row.len() == 3 { rows.push(row); row = Vec::new(); }
    }
    if !row.is_empty() { rows.push(row); }
    rows.push(vec![InlineKeyboardButton::callback("❌ Bekor qilish", "sendf:cancel")]);
    InlineKeyboardMarkup::new(rows)
}
// Dasturlar menyusidagi nom bo'yicha qidiruv (bitta o'qituvchi — bitta umumiy holat)
static APP_FILTER: OnceLock<Mutex<String>> = OnceLock::new();
/// Qidiruv matnini kutayotgan xabar (chat, xabar, qachon boshlandi)
static APP_SEARCH: OnceLock<Mutex<Option<(ChatId, MessageId, std::time::Instant)>>> = OnceLock::new();
const APP_SEARCH_WAIT_SECS: u64 = 180;

/// Uzun nomli dastur tugmasi uchun barqaror identifikator (ro'yxat o'zgarsa ham adashmaydi)
fn prog_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.to_lowercase().bytes() { h ^= b as u64; h = h.wrapping_mul(0x100000001b3); }
    h
}

fn app_filter() -> &'static Mutex<String> { APP_FILTER.get_or_init(|| Mutex::new(String::new())) }
fn app_search() -> &'static Mutex<Option<(ChatId, MessageId, std::time::Instant)>> { APP_SEARCH.get_or_init(|| Mutex::new(None)) }

fn apps_keyboard(all: &[String], allowed: &HashSet<String>) -> InlineKeyboardMarkup {
    let filter = app_filter().lock().unwrap().to_lowercase();
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    let mut row: Vec<InlineKeyboardButton> = Vec::new();
    // Qidiruv: asl ro'yxatdagi tartib raqami saqlanadi (tugma ma'lumotidagi #raqam uchun)
    let shown = all.iter().enumerate()
        .filter(|(_, p)| filter.is_empty()
            || p.to_lowercase().contains(&filter)
            || nice_name(p).to_lowercase().contains(&filter))
        .collect::<Vec<_>>();
    let hidden = shown.len().saturating_sub(90);
    for (_, p) in shown.into_iter().take(90) {
        let on = allowed.contains(p);
        let (mark, act) = if on { ("✅", "deny") } else { ("🚫", "allow") };
        // Telegram tugma ma'lumoti 64 baytdan oshmasligi kerak (aks holda butun menyu chiqmaydi):
        // uzun nomli dastur — ro'yxatdagi tartib raqami bilan
        let mut cb = format!("t:{}:{}", act, p);
        if cb.len() > 64 { cb = format!("t:{}:#{:016x}", act, prog_hash(p)); }
        row.push(InlineKeyboardButton::callback(format!("{} {}", mark, nice_name(p)), cb));
        if row.len() == 2 { rows.push(row); row = Vec::new(); }
    }
    if !row.is_empty() { rows.push(row); }
    if hidden > 0 {
        rows.push(vec![InlineKeyboardButton::callback(
            format!("… yana {} ta bor — 🔎 qidiruvdan foydalaning", hidden), "ignore")]);
    }
    if filter.is_empty() {
        rows.push(vec![
            InlineKeyboardButton::callback("✅ Hammaga ruxsat", "bulk:allow"),
            InlineKeyboardButton::callback("🚫 Hammasini blok", "bulk:deny"),
        ]);
        rows.push(vec![
            InlineKeyboardButton::callback("🔎 Nom bo'yicha qidirish", "apps:find"),
            InlineKeyboardButton::callback("🔄 Yangilash", "apps:scan"),
        ]);
    } else {
        rows.push(vec![
            InlineKeyboardButton::callback(format!("🔎 «{}» — yangi qidiruv", truncate(&filter, 12)), "apps:find"),
            InlineKeyboardButton::callback("✖ Tozalash", "apps:clear"),
        ]);
    }
    rows.push(vec![InlineKeyboardButton::callback("⬅️ Orqaga", "menu:programs")]);
    InlineKeyboardMarkup::new(rows)
}

// =============================================
// VOLUME SUBMENU
// =============================================
fn volume_keyboard(current_vol: u8) -> InlineKeyboardMarkup {
    let mark = |v: u8| if current_vol == v { "▶️" } else { "" };
    InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback(
            format!("🔊 Hozirgi: {}%", current_vol), "ignore",
        )],
        vec![
            InlineKeyboardButton::callback("🔇 Mute", "vol:mute"),
            InlineKeyboardButton::callback("🔊 Unmute", "vol:unmute"),
        ],
        vec![
            InlineKeyboardButton::callback(format!("{}🔈 25%", mark(25)), "vol:25"),
            InlineKeyboardButton::callback(format!("{}🔉 50%", mark(50)), "vol:50"),
            InlineKeyboardButton::callback(format!("{}🔊 75%", mark(75)), "vol:75"),
        ],
        vec![InlineKeyboardButton::callback(format!("{}💯 100%", mark(100)), "vol:100")],
        vec![InlineKeyboardButton::callback("⬅️ Orqaga", "menu:programs")],
    ])
}

// =============================================
// EXAM SUBMENU
// =============================================
fn exam_keyboard(exam_on: bool) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback(
            if exam_on { "🎓 Yoqilgan" } else { "⚪ O'chirilgan" },
            "ignore",
        )],
        vec![
            InlineKeyboardButton::callback("🎓 Yoqish", "exam:on"),
            InlineKeyboardButton::callback("🔓 O'chirish", "exam:off"),
        ],
        vec![InlineKeyboardButton::callback("⬅️ Orqaga", "menu:programs")],
    ])
}

// =============================================
// COMPUTERS KEYBOARD
// =============================================
fn computers_keyboard(
    slaves: &HashMap<String, bool>,
    master_ip: &str,
    _exam_on: bool,
    _monitor_on: bool,
    _sleep_on: bool,
) -> InlineKeyboardMarkup {
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    rows.push(rooms::room_row("c"));

    // Faqat tanlangan xonadagilar; xonasi belgilanmagan — "❓"
    let mut sorted_ips: Vec<&String> = slaves.keys().filter(|ip| rooms::in_selection(ip)).collect();
    sorted_ips.sort_by_key(|ip| ip_key(ip));
    let mut row: Vec<InlineKeyboardButton> = Vec::new();
    for ip in sorted_ips.iter() {
        let mark = if rooms::room_of(ip) == 0 { "❓" } else { pc_icon(ip, master_ip) };
        row.push(InlineKeyboardButton::callback(
            format!("{} {}", mark, pc_label(slaves, master_ip, ip)), format!("pc:{}", ip)));
        if row.len() == 3 { rows.push(row); row = Vec::new(); }
    }
    if !row.is_empty() { rows.push(row); }

    rows.push(vec![InlineKeyboardButton::callback(
        format!("── Hammaga: {} ──", rooms::label(rooms::selected())), "ignore")]);
    rows.push(vec![
        InlineKeyboardButton::callback("🔒 Blok", "all:block_input_on"),
        InlineKeyboardButton::callback("🔓 Ochish", "all:block_input_off"),
        InlineKeyboardButton::callback("💬 Xabar", "msg:all"),
    ]);
    rows.push(vec![InlineKeyboardButton::callback("🔢 Hamma raqami", "idn:all")]);
    rows.push(vec![
        InlineKeyboardButton::callback("📸 Ekranlar", "shots:all"),
        InlineKeyboardButton::callback("📤 Fayl", "menu:sendhelp"),
        InlineKeyboardButton::callback("📍 Xona so'rash", "identify"),
    ]);
    rows.push(vec![InlineKeyboardButton::callback("🏠 Menyu", "menu:programs")]);
    InlineKeyboardMarkup::new(rows)
}

// =============================================
// KOMPYUTER NOMLARI (botdan beriladi, names.json da saqlanadi)
// =============================================
static PC_NAMES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
/// ip -> (mac, Windows kompyuter nomi) — slave ro'yxatdan o'tganda to'ldiriladi
static PC_INFO: OnceLock<Mutex<HashMap<String, (String, String)>>> = OnceLock::new();

fn names_path() -> std::path::PathBuf { install_dir().join("names.json") }

fn pc_names() -> &'static Mutex<HashMap<String, String>> {
    PC_NAMES.get_or_init(|| Mutex::new(
        fs::read_to_string(names_path()).ok()
            .and_then(|c| serde_json::from_str(&c).ok())
            .unwrap_or_default()))
}

fn pc_info() -> &'static Mutex<HashMap<String, (String, String)>> {
    PC_INFO.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Nom kaliti: MAC (IP o'zgarsa ham nom saqlanib qoladi), bo'lmasa IP; master uchun "master"
fn name_key(ip: &str, master_ip: &str) -> String {
    if ip == master_ip { return "master".into(); }
    let mac = pc_info().lock().unwrap().get(ip).map(|(m, _)| m.clone()).unwrap_or_default();
    if mac.is_empty() || mac == "00:00:00:00:00:00" { ip.to_string() } else { mac }
}

fn custom_name(ip: &str, master_ip: &str) -> Option<String> {
    let k = name_key(ip, master_ip);
    pc_names().lock().unwrap().get(&k).cloned()
}

fn save_pc_name(ip: &str, master_ip: &str, name: Option<String>) {
    let k = name_key(ip, master_ip);
    let mut n = pc_names().lock().unwrap();
    match name {
        Some(v) => { n.insert(k, v); }
        None => { n.remove(&k); }
    }
    if let Ok(j) = serde_json::to_string_pretty(&*n) {
        let _ = fs::create_dir_all(install_dir());
        let _ = fs::write(names_path(), j);
    }
}

fn windows_name(ip: &str) -> String {
    pc_info().lock().unwrap().get(ip).map(|(_, h)| h.clone()).unwrap_or_default()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Kompyuter nomi: o'qituvchi bergan nom; bo'lmasa master — "🖥 Master";
/// qolganlari — Windows nomi (o'zgarmaydi), u ham bo'lmasa "PC-<IP oxiri>".
/// (Avval "PC-01, PC-02..." tartib raqami edi — kompyuter qo'shilsa/o'chsa raqamlar siljirdi.)
fn pc_label(_slaves: &HashMap<String, bool>, master_ip: &str, ip: &str) -> String {
    if let Some(n) = custom_name(ip, master_ip) {
        return if ip == master_ip { format!("🖥 {}", n) } else { n };
    }
    if ip == master_ip { return "🖥 Master".to_string(); }
    let host = windows_name(ip);
    if !host.is_empty() { return truncate(&host, 15); }
    format!("PC-{}", ip.rsplit('.').next().unwrap_or(ip))
}

/// Ekranda katta ko'rsatiladigan yozuv: 1-qator — nom (emojisiz), 2-qator — IP
fn identify_cmd(label: &str, ip: &str) -> SlaveCommand {
    let clean: String = label.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.')).collect();
    let clean = clean.trim();
    let big = if clean.is_empty() { ip.rsplit('.').next().unwrap_or(ip).to_string() } else { clean.to_string() };
    SlaveCommand { action: "identify".into(), program: Some(format!("{}\n{}", big, ip)), value: Some(15) }
}

/// IP bo'yicha to'g'ri tartib: .2, .11, .100 (matn bo'yicha .100 < .11 bo'lib qolardi)
fn ip_key(ip: &str) -> u32 {
    ip.parse::<std::net::Ipv4Addr>().map(u32::from).unwrap_or(u32::MAX)
}

// =============================================
// HAMMAGA: ichki bo'limlar
// =============================================
/// sleep_on = kompyuterlarga uxlashga ruxsat berilgan
fn power_keyboard(sleep_on: bool) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback("⛔ O'chirish", "all:shutdown"),
            InlineKeyboardButton::callback("🔄 Qayta yoqish", "all:restart"),
        ],
        vec![InlineKeyboardButton::callback("🛑 O'chirishni bekor qilish", "all:cancel")],
        vec![InlineKeyboardButton::callback(
            if sleep_on { "☀️ Uxlamasin ❌" } else { "☀️ Uxlamasin ✅" },
            if sleep_on { "all:sleep_off" } else { "all:sleep_on" },
        )],
        vec![InlineKeyboardButton::callback("⬅️ Kompyuterlar", "menu:computers")],
    ])
}

fn protect_keyboard(exam_on: bool, exe_block_on: bool) -> InlineKeyboardMarkup {
    let strict = rooms::sel_strict();
    let mon = rooms::sel_monitor();
    InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback(
            if mon { "👁 Dastur nazorati ✅" } else { "👁 Dastur nazorati ❌" }, "mode:toggle")],
        vec![InlineKeyboardButton::callback(
            if rooms::sel_soft() { "⚙️ Rejim: 🟢 Yumshoq ›" } else { "⚙️ Rejim: 🔴 Qattiq ›" }, "menu:mode")],
        vec![InlineKeyboardButton::callback(
            if exam_on { "🎓 Imtihon (AI saytlar blok) ✅" } else { "🎓 Imtihon (AI saytlar blok) ❌" },
            if exam_on { "all:exam_off" } else { "all:exam_on" },
        )],
        vec![InlineKeyboardButton::callback(
            if strict { "🌐 Faqat ruxsat etilgan saytlar ✅" } else { "🌐 Faqat ruxsat etilgan saytlar ❌" },
            if strict { "all:strict_off" } else { "all:strict_on" },
        )],
        vec![InlineKeyboardButton::callback("📝 Ruxsat etilgan saytlar ro'yxati", "sites:edit")],
        vec![InlineKeyboardButton::callback(
            if exe_block_on { "🚫 O'rnatuvchi/o'yin blok ✅" } else { "🚫 O'rnatuvchi/o'yin blok ❌" },
            if exe_block_on { "all:exe_block_off" } else { "all:exe_block_on" },
        )],
        vec![InlineKeyboardButton::callback("⬅️ Orqaga", "menu:programs")],
    ])
}

/// next_boot_on = keyingi yoqilishda bir marta tozalash rejalashtirilgan
fn clean_keyboard(next_boot_on: bool) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback("🧹 Hozir tozalash", "all:full_reset_now")],
        vec![InlineKeyboardButton::callback(
            if next_boot_on { "♻️ Keyingi yoqilishda tozalash ✅" } else { "♻️ Keyingi yoqilishda tozalash ❌" },
            if next_boot_on { "all:full_reset_off" } else { "all:full_reset_on" },
        )],
        vec![InlineKeyboardButton::callback("⬅️ Kompyuterlar", "menu:computers")],
    ])
}

// =============================================
// PC ACTIONS (bitta kompyuter)
// =============================================
fn pc_actions_keyboard(ip: &str) -> InlineKeyboardMarkup {
    let c = |a: &str| format!("cmd:{}:{}", ip, a);
    InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback("🔒 Bloklash", c("block_input_on")),
            InlineKeyboardButton::callback("🔓 Ochish", c("block_input_off")),
        ],
        // Imtihon bitta kompyuterga emas — butun xonaga (🛡 Himoya menyusida)
        vec![
            InlineKeyboardButton::callback("⛔ O'chir", c("shutdown")),
            InlineKeyboardButton::callback("🔄 Restart", c("restart")),
            InlineKeyboardButton::callback("🛑 Bekor", c("cancel")),
        ],
        vec![InlineKeyboardButton::callback("🧹 Tozalash", c("full_reset_now"))],
        vec![
            InlineKeyboardButton::callback("🚫 EXE blok", c("exe_block_on")),
            InlineKeyboardButton::callback("✅ EXE ochish", c("exe_block_off")),
        ],
        vec![
            InlineKeyboardButton::callback("📸 Ekran", format!("shot:{}", ip)),
            InlineKeyboardButton::callback("💬 Xabar", format!("msg:{}", ip)),
        ],
        vec![InlineKeyboardButton::callback("🔢 Raqamini ko'rsatish", format!("idn:{}", ip))],
        vec![InlineKeyboardButton::callback("✏️ Nom berish", format!("ren:{}", ip))],
        vec![
            InlineKeyboardButton::callback("🏫 1-xonaga", format!("setroom:{}:1", ip)),
            InlineKeyboardButton::callback("🏫 2-xonaga", format!("setroom:{}:2", ip)),
        ],
        vec![
            InlineKeyboardButton::callback("⬅️ Kompyuterlar", "menu:computers"),
            InlineKeyboardButton::callback("🏠 Menyu", "menu:programs"),
        ],
    ])
}


fn menu_programs_kb() -> InlineKeyboardMarkup {
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    rows.push(vec![InlineKeyboardButton::callback("⬅️ Menyu", "menu:programs")]);
    InlineKeyboardMarkup::new(rows)
}

// =============================================
// SLAVE UPLOAD KEYBOARD
// =============================================
fn upload_result_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback("🖥 Kompyuterlar", "menu:computers"),
            InlineKeyboardButton::callback("⬅️ Menyu", "menu:programs"),
        ],
    ])
}

// =============================================
// NO SLAVES KEYBOARD
// =============================================
fn no_slaves_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback("🔄 Yangilash", "menu:computers")],
        vec![InlineKeyboardButton::callback("⬅️ Menyu", "menu:programs")],
    ])
}

// =============================================
// CMD RESULT KEYBOARD
// =============================================
fn cmd_result_keyboard(ip: &str) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback("⬅️ PC ga qayt", format!("pc:{}", ip)),
            InlineKeyboardButton::callback("🖥 Kompyuterlar", "menu:computers"),
        ],
    ])
}

// =============================================
// ALL RESULT KEYBOARD
// =============================================
fn all_result_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback("⬅️ Kompyuterlar", "menu:computers"),
            InlineKeyboardButton::callback("🏠 Menyu", "menu:programs"),
        ],
    ])
}

/// "Hammaga" buyrug'idan keyin: o'chirish/restart bo'lsa — bekor qilish tugmasi ham
fn all_done_keyboard(action: &str) -> InlineKeyboardMarkup {
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    if matches!(action, "shutdown" | "restart") {
        rows.push(vec![InlineKeyboardButton::callback("🛑 Bekor qilish (30s)", "all:cancel")]);
    }
    rows.push(vec![
        InlineKeyboardButton::callback("⬅️ Kompyuterlar", "menu:computers"),
        InlineKeyboardButton::callback("🏠 Menyu", "menu:programs"),
    ]);
    InlineKeyboardMarkup::new(rows)
}

// =============================================
// UNINSTALL KEYBOARDS
// =============================================
fn uninstall_main_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback(
            "🗑️ Master o'chirish",
            "uninst:master",
        )],
        vec![
            InlineKeyboardButton::callback(
                "🗑️ Barcha Slave'lar",
                "uninst:all_slaves",
            ),
        ],
        vec![
            InlineKeyboardButton::callback(
                "🗑️ Bitta Slave...",
                "uninst:one_slave",
            ),
        ],
        vec![InlineKeyboardButton::callback("⬅️ Bekor qilish", "menu:programs")],
    ])
}

fn uninstall_confirm_keyboard(action: &str) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![
        vec![InlineKeyboardButton::callback(
            "⚠️ HA, O'CHIRISH",
            format!("uninst_yes:{}", action),
        )],
        vec![InlineKeyboardButton::callback("❌ BEKOR QILISH", "menu:programs")],
    ])
}

fn uninstall_slave_list_keyboard(slaves: &HashMap<String, bool>, master_ip: &str) -> InlineKeyboardMarkup {
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    let mut row: Vec<InlineKeyboardButton> = Vec::new();
    let mut ips: Vec<&String> = slaves.keys().filter(|ip| ip.as_str() != master_ip).collect();
    ips.sort_by_key(|ip| ip_key(ip));
    for ip in ips {
        row.push(InlineKeyboardButton::callback(
            format!("🗑️ {}", pc_label(slaves, master_ip, ip)),
            format!("uninst_slave:{}", ip),
        ));
        if row.len() == 2 { rows.push(row); row = Vec::new(); }
    }
    if !row.is_empty() { rows.push(row); }
    rows.push(vec![InlineKeyboardButton::callback("⬅️ Bekor", "menu:programs")]);
    InlineKeyboardMarkup::new(rows)
}

// =============================================
// DISCOVER
// =============================================
async fn discover_slaves(my_ip: &str, subnet: &str) -> Vec<String> {
    let mut found = Vec::new();
    let local_ip: Option<String> = local_ip_address::local_ip().ok().map(|i| i.to_string());

    if let Ok(output) = std::process::Command::new("arp").arg("-a")
        .creation_flags(CREATE_NO_WINDOW).output() {
        let s = String::from_utf8_lossy(&output.stdout);
        for line in s.lines() {
            if let Some(ip) = line.split_whitespace().next() {
                let is_self = ip == my_ip || local_ip.as_deref() == Some(ip);
                if !is_self && ip.starts_with(subnet) && ip.matches('.').count() == 3 {
                    found.push(ip.to_string());
                }
            }
        }
    }

    let mut alive = Vec::new();
    for ip in found {
        if let Ok(r) = http().get(format!("http://{}:{}/ping", ip, get_slave_port(&ip)))
            .timeout(std::time::Duration::from_millis(500)).ssend().await {
            if r.status().is_success() { alive.push(ip); }
        }
    }
    alive
}

// =============================================
// HTTP SERVER
// =============================================
async fn start_http(st: Arc<AppState>) {
    let (wl, en, exam, slaves) = (st.wl.clone(), st.en.clone(), st.exam.clone(), st.slaves.clone());
    let secret = st.config.http_secret.clone();
    let mac_map: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let s1 = slaves.clone();
    let sec_reg = secret.clone();
    let mm1 = mac_map.clone();
    let en_r1 = en.clone();
    let ex_r1 = exam.clone();
    let wl_r1 = wl.clone();
    let register = warp::post()
        .and(warp::path("register"))
        .and(warp::header::optional::<String>("X-Secret"))
        .and(warp::body::content_length_limit(64 * 1024))
        .and(warp::body::json())
        .and(warp::any().map(move || (s1.clone(), sec_reg.clone(), mm1.clone(), en_r1.clone(), ex_r1.clone(), wl_r1.clone())))
        .and_then(|hdr: Option<String>, b: serde_json::Value, (s, sec, macs, _en_r, _ex_r, wl_r): (SlaveList, String, Arc<Mutex<HashMap<String, String>>>, Arc<Mutex<bool>>, Arc<Mutex<bool>>, Arc<Mutex<HashSet<String>>>)| async move {
            if hdr.as_deref() != Some(&sec) {
                return Err(warp::reject::custom(Unauthorized));
            }
            // IP — haqiqiy mahalliy tarmoq manzili bo'lishi shart. Aks holda soxta yozuv
            // Master'ni begona manzilga (internet, nomlar) imzolangan buyruq yuborishga majburlardi.
            let ip_ok = b["ip"].as_str()
                .and_then(|x| x.parse::<std::net::Ipv4Addr>().ok())
                .map(|a| a.is_private() || a.is_loopback() || a.is_link_local())
                .unwrap_or(false);
            if b["ip"].is_string() && !ip_ok {
                write_log(&format!("Register rad etildi: begona IP {:?}", b["ip"]));
                return Err(warp::reject::custom(Unauthorized));
            }
            if let Some(ip) = b["ip"].as_str() {
                let mac = b["mac"].as_str().unwrap_or("").to_string();
                let host = b["hostname"].as_str().unwrap_or("").to_string();
                // Slave o'z portini yuboradi — master shu portda ulanadi
                if let Some(port) = b["port"].as_u64() {
                    slave_ports().lock().unwrap().insert(ip.to_string(), port as u16);
                }
                pc_info().lock().unwrap().insert(ip.to_string(), (mac.clone(), host));
                events::seen(ip, b["blocked"].as_bool());
                pending::check(ip, b["ver"].as_str(), &sec);
                if !mac.is_empty() {
                    let old_ip = {
                        let mut m = macs.lock().unwrap();
                        let prev = m.get(&mac).cloned();
                        m.insert(mac.clone(), ip.to_string());
                        prev
                    };
                    if let Some(old) = old_ip {
                        if old != ip {
                            s.lock().unwrap().remove(&old);
                            write_log(&format!("MAC moved: {} -> {} (mac={})", old, ip, mac));
                        }
                    }
                }
                {
                    let mut l = s.lock().unwrap();
                    if !l.contains_key(ip) && l.len() >= 1000 {
                        write_log("Register rad etildi: kompyuterlar soni 1000 dan oshdi");
                    } else if !l.contains_key(ip) {
                        l.insert(ip.to_string(), true);
                        write_log(&format!("Registered: {} (mac={})", ip, mac));
                    }
                }
                // Kompyuterning o'zida "qaysi xonada?" oynasida tanlangan xona
                if let Some(n) = b["room"].as_u64() {
                    if (1..=2).contains(&n) { rooms::set_room(ip, n as u8); }
                }
            }
            // Ruxsat berilgan dasturlar (tizim jarayonlarisiz) — slave o'zinikini shunga tenglashtiradi
            let allowed: Vec<String> = {
                let sys = system_processes();
                let w = wl_r.lock().unwrap();
                let mut v: Vec<String> = w.iter()
                    .filter(|n| !sys.contains(&n.as_str()))
                    .cloned().collect();
                v.sort();
                v
            };
            // Slave o'z XONASINING holatini oladi
            let (room_exam, room_mon) = rooms::room_flags(b["ip"].as_str().unwrap_or(""));
            let room_strict = rooms::room_strict(b["ip"].as_str().unwrap_or(""));
            let st_json = serde_json::json!({
                "ok": true,
                "exam": room_exam,
                "monitor": room_mon,
                "strict": room_strict,
                "mode": if rooms::room_soft(b["ip"].as_str().unwrap_or("")) { "soft" } else { "strict" },
                "blacklist": rooms::blacklist(),
                "sites": rooms::sites(),
                "whitelist": allowed,
                // Imzo: slave shu ochiq kalitni eslab qoladi va javobni tekshiradi
                "pk": shared::sign::master_pub_hex(),
                "t": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64).unwrap_or(0),
            });
            let body = serde_json::to_vec(&st_json).unwrap_or_default();
            let sig = shared::sign::sign_reply(b["ch"].as_str().unwrap_or(""), &body);
            Ok::<_, warp::Rejection>(warp::http::Response::builder()
                .header("Content-Type", "application/json")
                .header("X-Sig", sig)
                .body(body)
                .unwrap_or_default())
        });

    // Master tarmoqdan buyruq QABUL QILMAYDI: u faqat bot va boshqaruv oynasi orqali
    // boshqariladi. Slave'lardan faqat ro'yxatdan o'tish va hodisalar keladi.

    // Hodisalar: slave'lar "nima yopildi" deb yuboradi
    let sec_ev = secret.clone();
    let event = warp::post()
        .and(warp::path("event"))
        .and(warp::header::optional::<String>("X-Secret"))
        .and(warp::body::content_length_limit(256 * 1024))
        .and(warp::body::json::<serde_json::Value>())
        .and(warp::any().map(move || sec_ev.clone()))
        .and_then(|hdr: Option<String>, b: serde_json::Value, sec: String| async move {
            if hdr.as_deref() != Some(&sec) {
                return Err(warp::reject::custom(Unauthorized));
            }
            if let (Some(ip), Some(list)) = (b["ip"].as_str(), b["events"].as_array()) {
                events::add_from(ip, list);
            }
            Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({"ok": true})))
        });

    let sec_ping = secret.clone();
    let ping = warp::get()
        .and(warp::path("ping"))
        .and(warp::header::optional::<String>("X-Secret"))
        .and(warp::any().map(move || sec_ping.clone()))
        .and_then(|hdr: Option<String>, sec: String| async move {
            if hdr.as_deref() != Some(&sec) {
                return Err(warp::reject::custom(Unauthorized));
            }
            Ok::<_, warp::Rejection>(warp::reply::with_status("pong", warp::http::StatusCode::OK))
        });

    warp::serve(register.or(event).or(ping).or(panel::routes(st)))
        .run(([0,0,0,0], MASTER_PORT)).await;
}

#[derive(Debug)]
struct Unauthorized;
impl warp::reject::Reject for Unauthorized {}

// =============================================
// BROADCAST
// =============================================
/// Qaytaradi: (yetib bordi, jami) — master o'zi hisobga olinmaydi
/// Umumiy HTTP mijoz (ulanishlar qayta ishlatiladi)
fn http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(reqwest::Client::new)
}

/// Bitta o'quvchi kompyuteriga imzolangan buyruq. true — yetib bordi.
/// Klaviatura bloki holati (panel/botdagi 🔒 belgisi) ham shu yerda yangilanadi.
async fn send_cmd(ip: &str, cmd: &SlaveCommand) -> bool {
    let r = http().post(format!("http://{}:{}/command", ip, get_slave_port(ip)))
        .json(cmd)
        .timeout(std::time::Duration::from_secs(5))
        .ssend().await;
    let ok = match r {
        Ok(resp) if resp.status().is_success() => true,
        Ok(resp) => { write_log(&format!("⚠️ {}: {} — HTTP {}", ip, cmd.action, resp.status())); false }
        Err(e) => { write_log(&format!("❌ {}: {} — {}", ip, cmd.action, e)); false }
    };
    if ok {
        write_log(&format!("✅ → {}: {}", ip, cmd.action));
        events::note_block(ip, &cmd.action);
    }
    ok
}

/// Bitta kompyuter (master'ning o'zi ham bo'lishi mumkin)
async fn cmd_one(st: &AppState, ip: &str, cmd: &SlaveCommand) -> bool {
    if ip == st.config.self_ip {
        apply_on_master(cmd, st);
        events::note_block(ip, &cmd.action);
        true
    } else {
        send_cmd(ip, cmd).await
    }
}

/// Faylni kompyuterlarning ish stoliga (master — shu yerda saqlanadi).
/// Qaytaradi: (yetib bordi, yetib bormaganlar — tartiblangan)
async fn push_file(ips: Vec<String>, name: &str, bytes: warp::hyper::body::Bytes) -> (usize, Vec<String>) {
    let mip = rooms::master();
    let name_hex = name_to_hex(name);
    let mut set = tokio::task::JoinSet::new();
    for ip in ips {
        let (b, n, nh) = (bytes.clone(), name.to_string(), name_hex.clone());
        if ip == mip {
            set.spawn(async move {
                let ok = tokio::task::spawn_blocking(move || save_to_desktop(&n, &b).is_ok())
                    .await.unwrap_or(false);
                (ip, ok)
            });
            continue;
        }
        set.spawn(async move {
            let ok = http().post(format!("http://{}:{}/file", ip, get_slave_port(&ip)))
                .header("X-Name", &nh)
                .timeout(std::time::Duration::from_secs(120))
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
    failed.sort_by_key(|ip| ip_key(ip));
    (ok_n, failed)
}

/// Dasturlar ro'yxatini yangilash: master'dagi + har bir o'quvchi kompyuteridagi.
/// Qaytaradi: (javob berdi — master bilan, javob bermadi)
async fn scan_programs(slaves: &SlaveList) -> (usize, usize) {
    let mip = rooms::master();
    // Dastur -> ball: har bir kompyuterning ro'yxatida tepada turgani ko'p ball oladi (ko'p ishlatilgani)
    let mut score: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let add = |score: &mut std::collections::HashMap<String, usize>, list: Vec<String>| {
        let n = list.len();
        for (i, p) in list.into_iter().enumerate() { *score.entry(p).or_insert(0) += n - i; }
    };
    let own = tokio::task::spawn_blocking(refresh_program_list).await.unwrap_or_default();
    add(&mut score, own);
    let ips: Vec<String> = slaves.lock().unwrap().keys().filter(|ip| **ip != mip).cloned().collect();
    let mut set = tokio::task::JoinSet::new();
    for ip in ips {
        set.spawn(async move {
            match http().get(format!("http://{}:{}/programs", ip, get_slave_port(&ip)))
                .timeout(std::time::Duration::from_secs(40)).ssend().await {
                Ok(r) if r.status().is_success() => r.json::<Vec<String>>().await.ok(),
                _ => None,
            }
        });
    }
    let (mut ok, mut fail) = (1usize, 0usize);
    while let Some(res) = set.join_next().await {
        match res {
            Ok(Some(list)) => { ok += 1; add(&mut score, list); }
            _ => fail += 1,
        }
    }
    let mut all: Vec<(String, usize)> = score.into_iter().collect();
    all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    save_auto_programs(&all.into_iter().map(|(p, _)| p).collect::<Vec<_>>());
    (ok, fail)
}

/// Tanlangan xonaga (Hammasi — hammaga). Nazorat/imtihon holati ham o'sha xona(lar)ga yoziladi.
/// Master'ning o'ziga yuborilmaydi (unda `apply_on_master*` bilan bajariladi).
/// Tanlangan xonadagi (onlayn) har bir kompyuterda O'ZINING nomi/raqami katta chiqadi
async fn identify_all(s: &SlaveList, self_ip: &str) -> (usize, usize) {
    let mip = rooms::master();
    let jobs: Vec<(String, SlaveCommand)> = {
        let map = s.lock().unwrap();
        map.keys()
            .filter(|ip| **ip != mip && rooms::in_selection(ip) && events::online(ip, &mip))
            .map(|ip| (ip.clone(), identify_cmd(&pc_label(&map, self_ip, ip), ip)))
            .collect()
    };
    let total = jobs.len();
    let mut set = tokio::task::JoinSet::new();
    for (ip, c) in jobs { set.spawn(async move { send_cmd(&ip, &c).await }); }
    let mut ok_n = 0usize;
    while let Some(r) = set.join_next().await { if let Ok(true) = r { ok_n += 1; } }
    (ok_n, total)
}

async fn broadcast(c: &SlaveCommand, s: &SlaveList) -> (usize, usize) {
    broadcast_to(c, s, true).await
}

/// by_room = false — xonadan qat'i nazar hamma (dastur ruxsatlari umumiy)
async fn broadcast_to(c: &SlaveCommand, s: &SlaveList, by_room: bool) -> (usize, usize) {
    let mip = rooms::master();
    let mut ips: Vec<String> = s.lock().unwrap().keys().filter(|ip| **ip != mip).cloned().collect();
    if by_room {
        ips.retain(|ip| rooms::in_selection(ip));
        rooms::note_action(&c.action);
    }
    // O'chiq kompyuterlarni kutib o'tirmaymiz — yoqilganda 30 soniyada holatni o'zi oladi
    ips.retain(|ip| events::online(ip, &mip));
    let total = ips.len();
    let mut set = tokio::task::JoinSet::new();
    for ip in ips {
        let c = c.clone();
        set.spawn(async move { send_cmd(&ip, &c).await });
    }
    let mut ok_n = 0usize;
    while let Some(r) = set.join_next().await {
        if let Ok(true) = r { ok_n += 1; }
    }
    (ok_n, total)
}

// =============================================
// SLAVE.EXE YANGILANISHI (panel uchun; bot ham xuddi shunday qiladi)
// =============================================
/// Barcha o'quvchi kompyuterlariga bir vaqtda. Qaytaradi: (yangilandi, jami, sha256)
async fn push_slave_update(bytes: Vec<u8>, slaves: &SlaveList, config: &Config) -> (usize, usize, String) {
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let hash = hex::encode(hasher.finalize());
    let ips: Vec<String> = slaves.lock().unwrap().keys()
        .filter(|ip| **ip != config.self_ip).cloned().collect();
    let total = ips.len();
    let cl = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120)).build().unwrap();
    let body = warp::hyper::body::Bytes::from(bytes);
    // O'chiq kompyuterlar yonganda o'zi oladi
    pending::set(&body, &hash, &ips);
    let mut set = tokio::task::JoinSet::new();
    for ip in ips {
        let (cl, sec, h, b) = (cl.clone(), config.http_secret.clone(), hash.clone(), body.clone());
        set.spawn(async move {
            let ok = cl.post(format!("http://{}:{}/update", ip, get_slave_port(&ip)))
                .header("X-Secret", &sec).header("X-Hash", &h)
                .body(b).ssend().await
                .map(|r| r.status().is_success()).unwrap_or(false);
            (ip, ok)
        });
    }
    let mut ok = 0;
    let mut failed: Vec<String> = Vec::new();
    while let Some(r) = set.join_next().await {
        match r {
            Ok((_, true)) => ok += 1,
            Ok((ip, false)) => failed.push(ip),
            Err(_) => {}
        }
    }
    // Yetib bormaganlar (o'chiq kompyuterlar) — yonishi bilan darhol oladi (5 daqiqa kutmaydi)
    pending::retry_now(&failed);
    write_log(&format!("SLAVE YANGILANISHI: {} / {} (hash {})", ok, total, &hash[..16]));
    (ok, total, hash)
}

// =============================================
// EKRAN RASMI (bot va panel uchun)
// =============================================
/// Kompyuter ekrani (JPEG). Master'ning o'zi — shu yerda olinadi, qolganlari — slave'dan.
async fn get_screen(ip: &str, config: &Config, w: u32, q: u8) -> Option<Vec<u8>> {
    // Master o'z ekranini faqat foydalanuvchi sessiyasida o'zi oladi; SYSTEM (0-sessiya) da
    // ekran yo'q — u holda shu kompyuterdagi Slave'dan olinadi (boshqa kompyuterlar kabi).
    if ip == config.self_ip && !shared::in_session_zero() {
        return tokio::task::spawn_blocking(move || capture_screen_jpeg(w, q)).await.ok().flatten();
    }
    let r = http()
        .get(format!("http://{}:{}/screen?w={}&q={}", ip, get_slave_port(ip), w, q))
        .timeout(std::time::Duration::from_secs(8))
        .ssend().await.ok()?;
    if !r.status().is_success() { return None; }
    r.bytes().await.ok().map(|b| b.to_vec())
}

// =============================================
// SSENARIYLAR: Darsni boshlash / Imtihon / Tugatish
// =============================================
async fn run_scenario(st: &AppState, name: &str) -> String {
    let c = |a: &str| SlaveCommand { action: a.into(), program: None, value: None };
    let (title, acts): (&str, Vec<SlaveCommand>) = match name {
        "lesson" => ("▶️ Dars boshlandi", vec![
            rooms::mode_cmd(true), c("on"), c("exam_off"), rooms::strict_cmd(false), c("mute"),
        ]),
        "exam" => ("🎓 Imtihon boshlandi", vec![
            rooms::mode_cmd(false), c("on"), c("exam_on"), rooms::strict_cmd(true), c("exe_block_on"),
        ]),
        _ => ("⏹ Dars tugadi", vec![
            c("off"), c("exam_off"), rooms::strict_cmd(false), c("block_input_off"),
            c("exe_block_off"), c("unmute"), rooms::mode_cmd(true),
        ]),
    };
    let cfg = &st.config;
    let mut res = (0, 0);
    for cmd in acts {
        res = broadcast(&cmd, &st.slaves).await;
        apply_on_master_sel(&cmd, &st);
    }
    if name == "end" {
        let map = st.slaves.lock().unwrap().clone();
        for ip in map.keys().filter(|ip| rooms::in_selection(ip)) { events::set_blocked(ip, false); }
    }
    let room = rooms::label(rooms::selected());
    events::add(&cfg.self_ip, "dars", &format!("{} — {}", title, room));
    write_log(&format!("SSENARIY: {} — {}", name, room));
    let mut t = format!("{} — 🏫 {}\n🖥 {} / {} ta kompyuterga yetib bordi", title, room, res.0, res.1);
    if res.0 < res.1 { t.push_str("\n⚠️ Javob bermaganlari 30 soniyada o'zi moslashadi"); }
    t
}

// =============================================
// XONANI KOMPYUTERNING O'ZIDA SO'RASH
// =============================================
/// Tanlangan xonadagi har bir o'quvchi kompyuteri ekranida "qaysi xonada?" oynasi.
/// Qaytaradi: (oyna chiqdi, jami)
async fn identify_pcs(slaves: &SlaveList, config: &Config) -> (usize, usize) {
    let map = slaves.lock().unwrap().clone();
    let ips: Vec<String> = map.keys()
        .filter(|ip| **ip != config.self_ip && rooms::in_selection(ip))
        .cloned().collect();
    let total = ips.len();
    let mut set = tokio::task::JoinSet::new();
    for ip in ips {
        let host = windows_name(&ip);
        let label = format!("{}   ·   {}{}", pc_label(&map, &config.self_ip, &ip), ip,
            if host.is_empty() { String::new() } else { format!("   ·   {}", host) });
        let cmd = SlaveCommand { action: "identify".into(), program: Some(label), value: None };
        set.spawn(async move { send_cmd(&ip, &cmd).await });
    }
    let mut ok = 0;
    while let Some(r) = set.join_next().await {
        if let Ok(true) = r { ok += 1; }
    }
    write_log(&format!("XONA SO'ROVI: {} / {} kompyuterga yuborildi", ok, total));
    (ok, total)
}

// =============================================
// SELF-APPLY: master ham slave kabi buyruq bajaradi
// =============================================
fn apply_on_master(cmd: &SlaveCommand, st: &AppState) {
    let (wl, en, exam, vol_state, sleep_state) = (&st.wl, &st.en, &st.exam, &st.vol, &st.sleep);
    let action = cmd.action.as_str();

    if action == "full_reset_now" {
        let ex = exam.clone();
        std::thread::spawn(move || {
            perform_full_reset();
            *ex.lock().unwrap() = false;
        });
        write_log("SELF-APPLY: full_reset_now (fon oqimda)");
        return;
    }

    // Master holat belgilarini yangilash
    match action {
        "volume" => if let Some(v) = cmd.value { *vol_state.lock().unwrap() = v as u8; },
        "mute" => { *vol_state.lock().unwrap() = 0; },
        "unmute" => { *vol_state.lock().unwrap() = 100; },
        "sleep_on" => { *sleep_state.lock().unwrap() = true; },
        "sleep_off" => { *sleep_state.lock().unwrap() = false; },
        _ => {}
    }

    // Master SYSTEM (0-sessiya) da ishlasa: oyna, ovoz va klaviatura bloki ekran oldida emas.
    // Bunday buyruqlar shu kompyuterdagi Slave'ga (Helper orqali) yuboriladi; Slave yo'q bo'lsa — bajarilmaydi.
    let gui = matches!(action, "block_input_on" | "block_input_off" | "mute" | "unmute" | "volume" | "message" | "identify");
    if gui && in_session_zero() {
        let ip = st.config.self_ip.clone();
        let c = cmd.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(h) => { h.spawn(async move { let _ = send_cmd(&ip, &c).await; }); }
            Err(_) => write_log("SELF-APPLY: runtime yo'q, GUI buyruq o'tkazib yuborildi"),
        }
        write_log(&format!("SELF-APPLY: {} -> shu kompyuterdagi Slave'ga", action));
        return;
    }

    apply_command(cmd, wl, en, exam);
    write_log(&format!("SELF-APPLY: {}", action));
}

/// "Hammaga" buyrug'i master'ga ham — faqat master tanlangan xonada bo'lsa
fn apply_on_master_sel(cmd: &SlaveCommand, st: &AppState) {
    if rooms::master_selected() {
        apply_on_master(cmd, st);
    }
}
// =============================================
// HANDLERS
// =============================================
async fn handle_message(
    bot: Bot, msg: Message,
    st: Arc<AppState>,
) -> ResponseResult<()> {
    let wl = &st.wl; let en = &st.en; let exam = &st.exam;
    let slaves = &st.slaves; let vol_state = &st.vol;
    let sleep_state = &st.sleep; let config = &st.config;
    let cid = msg.chat.id;
    // Chat filter: 0 = private only
    if config.chat_id != 0 {
        if cid.0 != config.chat_id { return Ok(()); }
    } else {
        // Private only — group ID lar manfiy
        if cid.0 < 0 { return Ok(()); }
    }
    match &msg.from { 
        Some(u) if botcfg::is_admin(u.id.0) => {},
        _ => return Ok(()) 
    }
    if let Some(f) = &msg.from { if f.is_bot { return Ok(()); } }

    // DASTURLAR QIDIRUVI: "🔎 Nom bo'yicha qidirish" bosilgandan keyin yozilgan matn — qidiruv so'rovi
    if let Some(text) = msg.text() {
        let waiting = {
            let mut g = app_search().lock().unwrap();
            match *g {
                Some((c, m, t0)) if c == cid && t0.elapsed().as_secs() < APP_SEARCH_WAIT_SECS => Some(m),
                Some(_) => { *g = None; None }
                None => None,
            }
        };
        if let (Some(menu_msg), false) = (waiting, text.starts_with('/')) {
            let q = text.trim().to_string();
            *app_filter().lock().unwrap() = q.clone();
            // vaqtni yangilaymiz — keyingi harflar ham qidiruvga tushsin
            *app_search().lock().unwrap() = Some((cid, menu_msg, std::time::Instant::now()));
            let _ = bot.delete_message(cid, msg.id).await;
            let progs = load_program_list();
            let n = progs.iter().filter(|p| {
                let ql = q.to_lowercase();
                p.to_lowercase().contains(&ql) || nice_name(p).to_lowercase().contains(&ql)
            }).count();
            let kb = {
                let w = wl.lock().unwrap();
                apps_keyboard(&progs, &w)
            };
            let head = if n == 0 {
                format!("🔎 «{}» — hech narsa topilmadi.\nBoshqa nom yozing yoki ✖ Tozalash.", q)
            } else {
                format!("🔎 «{}» — {} ta topildi\n✅ — ruxsat, 🚫 — blok. Yana yozsangiz, qidiruv yangilanadi.", q, n)
            };
            let _ = bot.edit_message_text(cid, menu_msg, head).reply_markup(kb).await;
            return Ok(());
        }
    }

    // SLAVE.EXE UPLOAD
    if let Some(doc) = msg.document() {
        let fname = doc.file_name.as_deref().unwrap_or("").to_lowercase();
        // Telegram/Windows nusxa nomini o'zgartiradi: "Slave (1).exe", "Slave_2.exe" — ham yangilanish
        let is_slave_update = fname.starts_with("slave") && fname.ends_with(".exe");
        if !fname.is_empty() && !is_slave_update {
            let shown = doc.file_name.clone().unwrap_or_default();
            let map = slaves.lock().unwrap().clone();
            if map.is_empty() {
                let _ = bot.send_message(cid, "⚠️ Hech qanday kompyuter ulanmagan")
                    .reply_markup(no_slaves_keyboard()).await;
                return Ok(());
            }
            let size_mb = doc.file.size as f64 / 1_048_576.0;
            let _ = bot.send_message(cid, format!(
                "📤 {} ({:.1} MB)\n\nQaysi kompyuterlarning ish stoliga yuboray?", shown, size_mb))
                .reply_parameters(ReplyParameters::new(msg.id))
                .reply_markup(send_file_keyboard(&map, &config.self_ip)).await;
            return Ok(());
        }
        if is_slave_update {
            let _ = bot.send_message(cid, "📥 Yangi versiya qabul qilinmoqda...").await;
            let expected_hash = msg.caption().map(|c| c.trim().to_lowercase());

            if let Ok(file) = bot.get_file(doc.file.id.clone()).await {
                let temp = std::env::temp_dir().join("slave_update.exe");
                if let Ok(mut dst) = tokio::fs::File::create(&temp).await {
                    if bot.download_file(&file.path, &mut dst).await.is_ok() {
                        let _ = dst.flush().await;
                        drop(dst);
                        if let Ok(bytes) = tokio::fs::read(&temp).await {
                            let mut hasher = Sha256::new();
                            hasher.update(&bytes);
                            let actual_hash = hex::encode(hasher.finalize());

                            let hash_to_use = match expected_hash {
                                Some(h) if !h.is_empty() => {
                                    if h != actual_hash {
                                        let _ = bot.send_message(cid,
                                            format!("❌ Hash mos kelmadi!\nKutilgan: {}\nHaqiqiy: {}", h, actual_hash)).await;
                                        let _ = tokio::fs::remove_file(&temp).await;
                                        return Ok(());
                                    }
                                    actual_hash
                                }
                                _ => actual_hash,
                            };

                            let n = slaves.lock().unwrap().keys()
                                .filter(|ip| **ip != config.self_ip).count();
                            let _ = bot.send_message(cid,
                                format!("📤 {} ta kompyuterga yuborilmoqda...\n🔐 Hash: {}", n, &hash_to_use[..16])).await;
                            let (ok, total, _) = push_slave_update(bytes, slaves, config).await;
                            let mut t = format!("✅ {} / {} ta kompyuter yangilandi", ok, total);
                            if ok < total {
                                t.push_str(&format!("\n⏳ Qolgan {} tasi — yonib, masterga ulanganda o'zi yangilanadi.", total - ok));
                            }
                            let _ = bot.send_message(cid, t)
                                .reply_markup(upload_result_keyboard()).await;
                        }
                        let _ = tokio::fs::remove_file(&temp).await;
                    }
                }
            }
            return Ok(());
        }
    }

    // XABAR: "💬 Xabar matnini yozing" ga javob
    if let (Some(reply), Some(t)) = (msg.reply_to_message(), msg.text()) {
        if let Some(rt) = reply.text().filter(|rt| rt.starts_with("💬 Xabar matnini yozing")) {
            let target = rt.lines().find_map(|l| l.strip_prefix("KIMGA: ")).unwrap_or("all").trim().to_string();
            let text: String = t.trim().chars().take(500).collect();
            let cmd = SlaveCommand { action: "message".into(), program: Some(text), value: None };
            let res = if target == "all" {
                // master'ning o'zida (o'qituvchi kompyuteri) chiqmaydi
                let (ok, total) = broadcast(&cmd, &slaves).await;
                format!("💬 Xabar yuborildi — 🏫 {}: {} / {} ta kompyuter", rooms::label(rooms::selected()), ok, total)
            } else {
                let ok = send_cmd(&target, &cmd).await;
                let name = { let map = slaves.lock().unwrap(); pc_label(&map, &config.self_ip, &target) };
                if ok { format!("💬 Xabar yuborildi: {}", name) } else { format!("⚠️ {} javob bermadi", name) }
            };
            let _ = bot.send_message(cid, res).await;
            return Ok(());
        }
    }

    // TAQIQLANGAN DASTURLAR: ro'yxatga javob
    if let (Some(reply), Some(t)) = (msg.reply_to_message(), msg.text()) {
        if reply.text().map(|rt| rt.starts_with("🚫 Taqiqlangan dasturlar")).unwrap_or(false) {
            let list = rooms::set_custom_block_text(if t.trim() == "-" { "" } else { t });
            rooms::apply_mode_on_master();
            let _ = bot.send_message(cid, if list.is_empty() {
                "✅ Qo'shimcha taqiq ro'yxati tozalandi".to_string()
            } else {
                format!("✅ Saqlandi ({} ta):\n{}\n\nKompyuterlarda 30 soniyada kuchga kiradi.", list.len(), list.join("\n"))
            }).await;
            return Ok(());
        }
    }

    // RUXSAT ETILGAN SAYTLAR: ro'yxatga javob
    if let (Some(reply), Some(t)) = (msg.reply_to_message(), msg.text()) {
        if reply.text().map(|rt| rt.starts_with("🌐 Ruxsat etilgan saytlar")).unwrap_or(false) {
            let list = rooms::parse_sites(t);
            if list.is_empty() {
                let _ = bot.send_message(cid, "⚠️ Birorta sayt topilmadi — qaytadan yozing").await;
                return Ok(());
            }
            rooms::set_sites(list.clone());
            let _ = bot.send_message(cid, format!(
                "✅ Saqlandi ({} ta):\n{}\n\n\"Faqat ruxsat etilgan saytlar\" yoqilgan xonalarda 30 soniyada yangilanadi.",
                list.len(), list.join("\n"))).await;
            return Ok(());
        }
    }

    // NOM BERISH: "✏️ Yangi nom yozing" xabariga javob
    if let (Some(reply), Some(t)) = (msg.reply_to_message(), msg.text()) {
        if let Some(rt) = reply.text() {
            if rt.starts_with("✏️ Yangi nom yozing") {
                if let Some(ip) = rt.lines().find_map(|l| l.strip_prefix("IP: ")).map(|s| s.trim().to_string()) {
                    let t = t.trim();
                    let new_name: Option<String> = if t.is_empty() || t == "-" { None } else {
                        Some(t.chars().filter(|c| !c.is_control()).take(20).collect())
                    };
                    let removed = new_name.is_none();
                    save_pc_name(&ip, &config.self_ip, new_name);
                    let map = slaves.lock().unwrap().clone();
                    let label = pc_label(&map, &config.self_ip, &ip);
                    let txt = if removed { format!("✅ Nom olib tashlandi: {} ({})", label, ip) }
                              else { format!("✅ Saqlandi: {} ({})", label, ip) };
                    let kb = computers_keyboard(&map, &config.self_ip, false, false, false);
                    let _ = bot.send_message(cid, txt).reply_markup(kb).await;
                    return Ok(());
                }
            }
        }
    }

    let text = match msg.text() { Some(t) => t.trim(), None => return Ok(()) };
    match text {
        "/start" | "/help" | "/programs" | "/status" => {
            let kb = {
                let w = wl.lock().unwrap();
                programs_keyboard(
                    &load_program_list(),
                    &w,
                    rooms::sel_monitor(),
                    rooms::sel_exam(),
                )
            };
            let txt = main_menu_text(&slaves.lock().unwrap(), *vol_state.lock().unwrap());
            let _ = bot.send_message(cid, txt)
                .parse_mode(ParseMode::Html).reply_markup(kb).await;
        }
        "/kod" => {
            let t = if botcfg::reset_code() {
                "🔐 Panelning administrator kodi o'chirildi.\nPanelni ochganingizda yangi kod o'rnatasiz."
            } else {
                "⚠️ Kodni o'chirib bo'lmadi (master admin huquqida ishlayaptimi?)"
            };
            let _ = bot.send_message(cid, t).await;
        }
        "/computers" => {
            let map = slaves.lock().unwrap().clone();
            if map.is_empty() {
                let _ = bot.send_message(cid, "⚠️ Hali birorta o'quvchi kompyuteri ulanmagan")
                    .reply_markup(no_slaves_keyboard()).await;
                return Ok(());
            }
            let kb = computers_keyboard(&map, &config.self_ip, *exam.lock().unwrap(), *en.lock().unwrap(), *sleep_state.lock().unwrap());
            let _ = bot.send_message(cid, format!("🖥 <b>Kompyuterlar</b> — 🏫 {}: {} ta\nBittasini tanlang yoki hammaga buyruq bering\n❓ — xonasi belgilanmagan (bosib, xonasini tanlang)",
                    rooms::label(rooms::selected()), map.keys().filter(|ip| rooms::in_selection(ip)).count()))
                .parse_mode(ParseMode::Html).reply_markup(kb).await;
        }
        "/uninstall" | "/ochirish" => {
            let _ = bot.send_message(cid,
                "🗑️ <b>Uninstall</b>\n\n\
                Nimani o'chirish kerak?")
                .parse_mode(ParseMode::Html)
                .reply_markup(uninstall_main_keyboard()).await;
        }
        t if t.starts_with("/exam") => {
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.len() < 2 {
                let _ = bot.send_message(cid, "Foydalanish: /exam on|off (tanlangan xonaga)").await;
                return Ok(());
            }
            let on = parts[1] == "on";
            let cmd = SlaveCommand {
                action: if on { "exam_on".into() } else { "exam_off".into() },
                program: None, value: None };
            let target = parts.get(2).copied().unwrap_or("all");
            if target != "all" {
                // Imtihon xona bo'yicha: bitta kompyuterga yoqilsa, 30 soniyada xona holatiga qaytardi
                let _ = bot.send_message(cid,
                    "🎓 Imtihon butun xonaga yoqiladi.\nXonani tanlang (🏫 1-xona / 2-xona / Hammasi) va /exam on yozing.").await;
                return Ok(());
            }
            broadcast(&cmd, &slaves).await;
            apply_on_master_sel(&cmd, &st);
            let _ = bot.send_message(cid, format!("🎓 Imtihon: {} — 🏫 {}", parts[1], rooms::label(rooms::selected()))).await;
        }
        t if t.starts_with("/volume") => {
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.len() < 2 { return Ok(()); }
            let cmd = if parts[1] == "mute" {
                *vol_state.lock().unwrap() = 0;
                SlaveCommand { action: "mute".into(), program: None, value: None }
            } else if parts[1] == "unmute" {
                *vol_state.lock().unwrap() = 100;
                SlaveCommand { action: "unmute".into(), program: None, value: None }
            } else if let Ok(v) = parts[1].parse::<u64>() {
                let v = v.min(100);
                *vol_state.lock().unwrap() = v as u8;
                SlaveCommand { action: "volume".into(), program: None, value: Some(v) }
            } else { return Ok(()); };
            broadcast(&cmd, &slaves).await;
            apply_on_master_sel(&cmd, &st);
            let _ = bot.send_message(cid, format!("🔊 Ovoz: {}", parts[1])).await;
        }
        t if t.starts_with("/sleep") => {
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.len() < 2 { return Ok(()); }
            let sleep_off = parts[1] == "off";
            *sleep_state.lock().unwrap() = !sleep_off;
            let cmd = SlaveCommand {
                action: if sleep_off {"sleep_off".into()} else {"sleep_on".into()},
                program: None, value: None };
            broadcast(&cmd, &slaves).await;
            apply_on_master_sel(&cmd, &st);
            let _ = bot.send_message(cid, format!("💤 Uyqu: {}", parts[1])).await;
        }
        t if t.starts_with("/block_input") => {
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.len() < 2 {
                let _ = bot.send_message(cid, "Foydalanish: /block_input on|off [ip|all]").await;
                return Ok(());
            }
            let on = parts[1] == "on";
            let cmd = SlaveCommand {
                action: if on { "block_input_on".into() } else { "block_input_off".into() },
                program: None, value: None };
            let target = parts.get(2).copied().unwrap_or("all");
            if target == "all" {
                broadcast(&cmd, &slaves).await;
                apply_on_master_sel(&cmd, &st);
            } else {
                send_cmd(target, &cmd).await;
            }
            let _ = bot.send_message(cid, format!("🔒 Input blok: {} -> {}", parts[1], target)).await;
        }
        _ => {}
    }
    Ok(())
}

async fn handle_callback(
    bot: Bot, cb: CallbackQuery,
    st: Arc<AppState>,
) -> ResponseResult<()> {
    let wl = &st.wl; let en = &st.en; let exam = &st.exam;
    let slaves = &st.slaves; let vol_state = &st.vol;
    let sleep_state = &st.sleep; let config = &st.config;
    if !botcfg::is_admin(cb.from.id.0) { return Ok(()); }
    let _ = bot.answer_callback_query(cb.id.clone()).await;

    let data = match cb.data.as_deref() { Some(d) => d, None => return Ok(()) };
    let m = match &cb.message {
        Some(MaybeInaccessibleMessage::Regular(m)) => m.clone(),
        _ => return Ok(()),
    };
    let chat_id = m.chat.id;
    let msg_id = m.id;

    // TASDIQLASH: xavfli tugmalar (o'chirish, restart, tozalash)
    let confirmed = data.starts_with("ok:");
    let data_owned = data.strip_prefix("ok:").unwrap_or(data).to_string();
    let data: &str = data_owned.as_str();
    // Dasturlar menyusidan chiqilsa, qidiruv matnini kutish to'xtaydi (oddiy yozuvlar qidiruvga tushmasin)
    if !(data.starts_with("t:") || data.starts_with("apps:") || data.starts_with("bulk:")) {
        *app_search().lock().unwrap() = None;
    }
    {
        let q: Vec<&str> = data.split(':').collect();
        let act = if q.len() >= 2 && q[0] == "all" { Some(q[1]) }
                  else if q.len() >= 3 && q[0] == "cmd" { Some(q[2]) }
                  else { None };
        if let Some(a) = act {
            if !confirmed && matches!(a, "shutdown" | "restart" | "full_reset_now") {
                let what = match a {
                    "shutdown" => "\u{26D4} O'CHIRISH",
                    "restart" => "\u{1F504} QAYTA YOQISH",
                    _ => "\u{1F9F9} TOZALASH (fayllar o'chadi!)",
                };
                let target = if q[0] == "all" { "HAMMA kompyuter".to_string() } else {
                    let nm = { let map = slaves.lock().unwrap(); pc_label(&map, &config.self_ip, q[1]) };
                    format!("{} ({})", html_escape(&nm), q[1])
                };
                let back = if q[0] == "all" { "menu:computers".to_string() } else { format!("pc:{}", q[1]) };
                let kb = InlineKeyboardMarkup::new(vec![vec![
                    InlineKeyboardButton::callback("\u{2705} Ha", format!("ok:{}", data)),
                    InlineKeyboardButton::callback("\u{274C} Yo'q", back),
                ]]);
                let _ = bot.edit_message_text(chat_id, msg_id,
                    format!("\u{26A0}\u{FE0F} <b>{}</b>\n<code>{}</code>\n\nTasdiqlaysizmi?", what, target))
                    .parse_mode(ParseMode::Html).reply_markup(kb).await;
                return Ok(());
            }
        }
    }

    // SSENARIY
    if let Some(name) = data.strip_prefix("scn:") {
        let _ = bot.edit_message_text(chat_id, msg_id, "⏳ Bajarilmoqda...").await;
        let res = run_scenario(&st, name).await;
        let kb = {
            let w = wl.lock().unwrap();
            programs_keyboard(&load_program_list(), &w, rooms::sel_monitor(), rooms::sel_exam())
        };
        let txt = format!("{}\n\n{}", res, main_menu_text(&slaves.lock().unwrap(), *vol_state.lock().unwrap()));
        let _ = bot.edit_message_text(chat_id, msg_id, txt)
            .parse_mode(ParseMode::Html).reply_markup(kb).await;
        return Ok(());
    }

    // HODISALAR
    if data == "events" {
        let map = slaves.lock().unwrap().clone();
        let list = events::recent(15);
        let mut t = format!("🔔 <b>So'nggi hodisalar</b> — 🏫 {}\n", rooms::label(rooms::selected()));
        if list.is_empty() { t.push_str("\n<i>Hozircha hech narsa yo'q</i>"); }
        for e in &list {
            let who = if e.kind == "dars" { String::new() }
                else { format!("<b>{}</b> — ", html_escape(&pc_label(&map, &config.self_ip, &e.ip))) };
            t.push_str(&format!("\n{} {} {}{}", events::time_str(e.t), events::icon(&e.kind), who, html_escape(&e.text)));
        }
        let kb = InlineKeyboardMarkup::new(vec![vec![
            InlineKeyboardButton::callback("🔄 Yangilash", "events"),
            InlineKeyboardButton::callback("🏠 Menyu", "menu:programs"),
        ]]);
        let _ = bot.edit_message_text(chat_id, msg_id, t)
            .parse_mode(ParseMode::Html).reply_markup(kb).await;
        return Ok(());
    }

    // EKRANLAR: tanlangan xonadagi onlayn kompyuterlar ekrani (albom, 10 tadan)
    if data == "shots:all" {
        let map = slaves.lock().unwrap().clone();
        let mut ips: Vec<String> = map.keys()
            .filter(|ip| **ip != config.self_ip && rooms::in_selection(ip) && events::online(ip, &config.self_ip))
            .cloned().collect();
        ips.sort_by_key(|ip| ip_key(ip));
        if ips.is_empty() {
            let _ = bot.send_message(chat_id, "⚠️ Tanlangan xonada onlayn kompyuter yo'q").await;
            return Ok(());
        }
        let _ = bot.send_message(chat_id, format!("📸 {} ta kompyuter ekrani olinmoqda...", ips.len())).await;
        let mut set = tokio::task::JoinSet::new();
        for ip in ips.clone() {
            let cfg = config.clone();
            set.spawn(async move { let j = get_screen(&ip, &cfg, 1000, 60).await; (ip, j) });
        }
        let mut shots: Vec<(String, Vec<u8>)> = Vec::new();
        while let Some(r) = set.join_next().await {
            if let Ok((ip, Some(j))) = r { shots.push((ip, j)); }
        }
        shots.sort_by_key(|(ip, _)| ip_key(ip));
        for chunk in shots.chunks(10) {
            let media: Vec<InputMedia> = chunk.iter().map(|(ip, j)| {
                InputMedia::Photo(InputMediaPhoto::new(InputFile::memory(j.clone()).file_name("ekran.jpg"))
                    .caption(pc_label(&map, &config.self_ip, ip)))
            }).collect();
            if chunk.len() == 1 {
                // Telegram media guruhi kamida 2 ta rasm talab qiladi
                let (ip, j) = &chunk[0];
                let _ = bot.send_photo(chat_id, InputFile::memory(j.clone()).file_name("ekran.jpg"))
                    .caption(pc_label(&map, &config.self_ip, ip)).await;
            } else {
                let _ = bot.send_media_group(chat_id, media).await;
            }
        }
        let missed = ips.len() - shots.len();
        let _ = bot.send_message(chat_id, if missed > 0 {
            format!("📸 {} ta ekran. {} tasi olinmadi (qulf ekrani yoki Slave eski)", shots.len(), missed)
        } else { format!("📸 {} ta ekran", shots.len()) })
            .reply_markup(all_result_keyboard()).await;
        return Ok(());
    }

    // SOZLAMALAR
    if data == "menu:settings" {
        let kb = InlineKeyboardMarkup::new(vec![
            vec![
                InlineKeyboardButton::callback("⚙️ Nazorat rejimi ›", "menu:mode"),
                InlineKeyboardButton::callback("🔊 Ovoz ›", "menu:vol"),
            ],
            vec![
                InlineKeyboardButton::callback("⚡ Quvvat ›", "menu:power"),
                InlineKeyboardButton::callback("🧹 Tozalash ›", "menu:clean"),
            ],
            vec![InlineKeyboardButton::callback("🗑 Dasturni o'chirish ›", "uninst:menu")],
            vec![InlineKeyboardButton::callback("⬅️ Orqaga", "menu:programs")],
        ]);
        let _ = bot.edit_message_text(chat_id, msg_id, "⚙️ <b>Sozlamalar</b>")
            .parse_mode(ParseMode::Html).reply_markup(kb).await;
        return Ok(());
    }

    // XONA TANLASH: room:<0|1|2>:<m|c>
    if let Some(rest) = data.strip_prefix("room:") {
        let mut it = rest.split(':');
        let n = it.next().and_then(|x| x.parse::<u8>().ok()).unwrap_or(0);
        let place = it.next().unwrap_or("m");
        rooms::set_selected(n);
        if place == "c" {
            let map = slaves.lock().unwrap().clone();
            let kb = computers_keyboard(&map, &config.self_ip, false, false, false);
            let _ = bot.edit_message_text(chat_id, msg_id,
                format!("🖥 <b>Kompyuterlar</b> — 🏫 {}: {} ta\nBittasini tanlang yoki hammaga buyruq bering\n❓ — xonasi belgilanmagan (bosib, xonasini tanlang)",
                    rooms::label(rooms::selected()), map.keys().filter(|ip| rooms::in_selection(ip)).count()))
                .parse_mode(ParseMode::Html).reply_markup(kb).await;
        } else {
            let kb = {
                let w = wl.lock().unwrap();
                programs_keyboard(&load_program_list(), &w, rooms::sel_monitor(), rooms::sel_exam())
            };
            let txt = main_menu_text(&slaves.lock().unwrap(), *vol_state.lock().unwrap());
            let _ = bot.edit_message_text(chat_id, msg_id, txt)
                .parse_mode(ParseMode::Html).reply_markup(kb).await;
        }
        return Ok(());
    }

    // XONANI KOMPYUTERLARNING O'ZIDA SO'RASH
    if data == "identify" {
        let (ok, total) = identify_pcs(&slaves, &config).await;
        let _ = bot.edit_message_text(chat_id, msg_id, format!(
            "📍 <b>{} / {}</b> ta kompyuter ekranida \"Bu kompyuter qaysi xonada?\" oynasi chiqdi.\n\n\
            Xonada yurib, har bir kompyuterda bosing:\n\
            • <b>HA (Да)</b> — 1-xona\n\
            • <b>YO'Q (Нет)</b> — 2-xona\n\n\
            Natija darhol 🖥 Kompyuterlar ro'yxatida ko'rinadi.\n\
            <i>Oyna chiqmagan bo'lsa — o'sha kompyuterdagi Slave.exe eski, yangilang.</i>", ok, total))
            .parse_mode(ParseMode::Html)
            .reply_markup(all_result_keyboard()).await;
        return Ok(());
    }

    // KOMPYUTER XONASINI BELGILASH: setroom:<ip>:<1|2>
    if let Some(rest) = data.strip_prefix("setroom:") {
        if let Some((ip, n)) = rest.rsplit_once(':') {
            let n = n.parse::<u8>().unwrap_or(0);
            rooms::set_room(ip, n);
            let name = {
                let map = slaves.lock().unwrap();
                pc_label(&map, &config.self_ip, ip)
            };
            let _ = bot.edit_message_text(chat_id, msg_id,
                format!("✅ <b>{}</b> — 🏫 {}\n<i>Nazorat va imtihon holati 30 soniyada shu xonaga moslashadi</i>",
                    html_escape(&name), rooms::label(n)))
                .parse_mode(ParseMode::Html)
                .reply_markup(cmd_result_keyboard(ip)).await;
        }
        return Ok(());
    }


    match data {
        "ignore" => return Ok(()),

        // ==================== UNINSTALL ====================
        "uninst:menu" => {
            let _ = bot.edit_message_text(chat_id, msg_id,
                "🗑️ <b>Uninstall</b>\n\nNimani o'chirish kerak?")
                .parse_mode(ParseMode::Html)
                .reply_markup(uninstall_main_keyboard()).await;
            return Ok(());
        }
        "uninst:master" => {
            let _ = bot.edit_message_text(chat_id, msg_id,
                "⚠️ <b>DIQQAT!</b>\n\n\
                <b>MASTER</b> kompyuter dasturi BUTUNLAY o'chiriladi:\n\
                • Task Scheduler vazifasi\n\
                • C:\\ProgramData\\ClassroomControl\\ papkasi\n\
                • Registry yozuvlari\n\
                • Defender exclusion\n\
                • Bot ham to'xtaydi!\n\n\
                <b>5 soniyada o'chadi.</b>")
                .parse_mode(ParseMode::Html)
                .reply_markup(uninstall_confirm_keyboard("master")).await;
            return Ok(());
        }

        "uninst:all_slaves" => {
            let map = slaves.lock().unwrap().clone();
            if map.is_empty() {
                let _ = bot.edit_message_text(chat_id, msg_id, "⚠️ O'quvchi kompyuterlari yo'q")
                    .reply_markup(no_slaves_keyboard()).await;
                return Ok(());
            }
            let _ = bot.edit_message_text(chat_id, msg_id,
                format!("⚠️ <b>DIQQAT!</b>\n\n\
                <b>BARCHA {} SLAVE</b> kompyuterlar dasturi o'chiriladi:\n\
                • Task Scheduler\n\
                • Barcha fayllar\n\
                • Registry\n\
                • Defender exclusion\n\n\
                Tasdiqlaysizmi?", map.len()))
                .parse_mode(ParseMode::Html)
                .reply_markup(uninstall_confirm_keyboard("all_slaves")).await;
            return Ok(());
        }

        "uninst:one_slave" => {
            let map = slaves.lock().unwrap().clone();
            if map.is_empty() {
                let _ = bot.edit_message_text(chat_id, msg_id, "⚠️ O'quvchi kompyuterlari yo'q")
                    .reply_markup(no_slaves_keyboard()).await;
                return Ok(());
            }
            let kb = uninstall_slave_list_keyboard(&map, &config.self_ip);
            let _ = bot.edit_message_text(chat_id, msg_id,
                "🗑️ Qaysi Slaveni o'chirish?")
                .reply_markup(kb).await;
            return Ok(());
        }

    // uninst_slave:<ip> — bitta slave tanlash

        "mode:toggle" => {
            // Tanlangan xona(lar)da nazoratni almashtirish
            let new_state = !rooms::sel_monitor();
            let cmd = SlaveCommand {
                action: if new_state { "on".into() } else { "off".into() },
                program: None, value: None,
            };
            broadcast(&cmd, &slaves).await;
            apply_on_master_sel(&cmd, &st);
            let progs = load_program_list();
            let (kb, allowed_n) = {
                let w = wl.lock().unwrap();
                let n = progs.iter().filter(|p| w.contains(*p)).count();
                (programs_keyboard(&progs, &w, new_state, rooms::sel_exam()), n)
            };
            let _ = kb;
            let _ = bot.edit_message_reply_markup(chat_id, msg_id)
                .reply_markup(protect_keyboard(rooms::sel_exam(), exe_block_enabled())).await;
            if new_state && allowed_n == 0 && !rooms::sel_soft() {
                let _ = bot.send_message(chat_id,
                    "⚠️ Nazorat yoqildi, lekin birorta dasturga ruxsat berilmagan.\n\
                    Barcha kompyuterlarda (master ham) ochiq dasturlar yopiladi.\n\n\
                    📋 Dasturlar menyusida keraklilariga ✅ bering.").await;
            }
            return Ok(());
        }
        "menu:programs" => {
            let kb = {
                let w = wl.lock().unwrap();
                programs_keyboard(&load_program_list(), &w, rooms::sel_monitor(), rooms::sel_exam())
            };
            let txt = main_menu_text(&slaves.lock().unwrap(), *vol_state.lock().unwrap());
            let _ = bot.edit_message_text(chat_id, msg_id, txt).parse_mode(ParseMode::Html).reply_markup(kb).await;
            return Ok(());
        }
        "menu:power" => {
            let sl = *sleep_state.lock().unwrap();
            let _ = bot.edit_message_text(chat_id, msg_id,
                "⚡ <b>Quvvat</b> — hammaga\n\n⛔ O'chirish va 🔄 qayta yoqish 30 soniyadan keyin bajariladi.")
                .parse_mode(ParseMode::Html)
                .reply_markup(power_keyboard(sl)).await;
            return Ok(());
        }
        "menu:protect" => {
            let ex = rooms::sel_exam();
            let _ = bot.edit_message_text(chat_id, msg_id,
                "🛡 <b>Himoya</b> — hammaga\n\n🎓 Imtihon: ChatGPT, Claude, Gemini va boshqa AI saytlar yopiladi.\n🚫 Blok: o'rnatuvchilar, o'yinlar, torrent ishga tushmaydi.")
                .parse_mode(ParseMode::Html)
                .reply_markup(protect_keyboard(ex, exe_block_enabled())).await;
            return Ok(());
        }
        "menu:clean" => {
            let _ = bot.edit_message_text(chat_id, msg_id,
                "🧹 <b>Tozalash</b> — hammaga\n\n<i>Ish stoli, yuklamalar, hujjatlar va brauzer tarixi o'chadi.</i>")
                .parse_mode(ParseMode::Html)
                .reply_markup(clean_keyboard(full_reset_enabled())).await;
            return Ok(());
        }
        "menu:sendhelp" => {
            let _ = bot.edit_message_text(chat_id, msg_id,
                "📤 <b>Fayl yuborish</b>\n\n\
                1. Shu chatga faylni yuboring: 📎 → <b>Fayl</b> (Word, PDF, rasm, taqdimot...)\n\
                2. Bot so'raydi: qaysi kompyuterlarga?\n\
                3. <b>🖥 Hammasiga</b> yoki kerakli kompyuterni tanlang\n\n\
                📂 Fayl o'quvchilarning <b>ish stoliga</b> tushadi.\n\
                ⚠️ 20 MB gacha. Rasmni \"Foto\" emas, <b>Fayl</b> qilib yuboring.\n\
                🧹 Tozalash bosilsa, ish stolidagi fayllar ham o'chadi.")
                .parse_mode(ParseMode::Html)
                .reply_markup(all_result_keyboard()).await;
            return Ok(());
        }
        "menu:computers" => {
            let map = slaves.lock().unwrap().clone();
            if map.is_empty() {
                let _ = bot.edit_message_text(chat_id, msg_id, "⚠️ Hali birorta o'quvchi kompyuteri ulanmagan")
                    .reply_markup(no_slaves_keyboard()).await;
                return Ok(());
            }
            let kb = computers_keyboard(&map, &config.self_ip, *exam.lock().unwrap(), *en.lock().unwrap(), *sleep_state.lock().unwrap());
            let _ = bot.edit_message_text(chat_id, msg_id,
                format!("🖥 <b>Kompyuterlar</b> — 🏫 {}: {} ta\nBittasini tanlang yoki hammaga buyruq bering\n❓ — xonasi belgilanmagan (bosib, xonasini tanlang)",
                    rooms::label(rooms::selected()), map.keys().filter(|ip| rooms::in_selection(ip)).count()))
                .parse_mode(ParseMode::Html).reply_markup(kb).await;
            return Ok(());
        }
        "apps:find" => {
            *app_search().lock().unwrap() = Some((chat_id, msg_id, std::time::Instant::now()));
            let _ = bot.edit_message_text(chat_id, msg_id,
                "🔎 Dastur nomini yozing (masalan: chr, word, tel).\nHar bir yangi yozuv ro'yxatni qayta saralaydi.")
                .reply_markup(InlineKeyboardMarkup::new(vec![vec![
                    InlineKeyboardButton::callback("❌ Bekor qilish", "apps:clear")]])).await;
            return Ok(());
        }
        "apps:clear" => {
            app_filter().lock().unwrap().clear();
            *app_search().lock().unwrap() = None;
            let kb = {
                let w = wl.lock().unwrap();
                apps_keyboard(&load_program_list(), &w)
            };
            let _ = bot.edit_message_text(chat_id, msg_id,
                "📋 Dasturlar\n\n✅ — ruxsat berilgan, 🚫 — bloklangan.\nO'zgartirish uchun bosing.")
                .reply_markup(kb).await;
            return Ok(());
        }
        "apps:scan" => {
            app_filter().lock().unwrap().clear();
            *app_search().lock().unwrap() = None;
            let _ = bot.edit_message_text(chat_id, msg_id,
                "🔍 Kompyuterlardagi dasturlar qidirilmoqda... (30 soniyagacha)").await;
            let (ok, fail) = scan_programs(slaves).await;
            if ok <= 1 && fail > 0 {
                let _ = bot.send_message(chat_id,
                    "⚠️ Boshqa kompyuterlar javob bermadi — faqat master'dagi dasturlar olindi.\nSlave.exe yangilanganmi va kompyuterlar yoqilganmi — tekshiring.").await;
            }
let progs = load_program_list();
            let kb = {
                let w = wl.lock().unwrap();
                apps_keyboard(&progs, &w)
            };
            let _ = bot.edit_message_text(chat_id, msg_id, format!(
                "📋 Dasturlar — {} ta\n🖥 Javob berdi: {} ta, javob bermadi: {} ta\n\n✅ — ruxsat, 🚫 — blok. O'zgartirish uchun bosing.",
                progs.len(), ok, fail))
                .reply_markup(kb).await;
            return Ok(());
        }
        "menu:apps" => {
            app_filter().lock().unwrap().clear();
            *app_search().lock().unwrap() = None;
            let kb = {
                let w = wl.lock().unwrap();
                apps_keyboard(&load_program_list(), &w)
            };
            let _ = bot.edit_message_text(chat_id, msg_id,
                "📋 Dasturlar\n\n✅ — ruxsat berilgan, 🚫 — bloklangan.\nO'zgartirish uchun bosing.")
                .reply_markup(kb).await;
            return Ok(());
        }
        "menu:vol" => {
            let cur = *vol_state.lock().unwrap();
            let _ = bot.edit_message_text(chat_id, msg_id,
                format!("🔊 Ovoz boshqaruvi — hozir: {}%", cur))
                .reply_markup(volume_keyboard(cur)).await;
            return Ok(());
        }
        "menu:exam" => {
            let ex_val = rooms::sel_exam();
            let _ = bot.edit_message_text(chat_id, msg_id, "🎓 Imtihon rejimi")
                .reply_markup(exam_keyboard(ex_val)).await;
            return Ok(());
        }
        _ => {}
    }

    if data.starts_with("uninst_slave:") {
        let ip = &data["uninst_slave:".len()..];
        let _ = bot.edit_message_text(chat_id, msg_id,
            format!("⚠️ <b>DIQQAT!</b>\n\n\
            <b>{}</b> kompyuterda dastur o'chiriladi.\n\n\
            Tasdiqlaysizmi?", ip))
            .parse_mode(ParseMode::Html)
            .reply_markup(uninstall_confirm_keyboard(&format!("slave_{}", ip))).await;
        return Ok(());
    }

    // uninst_yes:master / uninst_yes:all_slaves / uninst_yes:slave_<ip>
    if data.starts_with("uninst_yes:") {
        let target = &data["uninst_yes:".len()..];

        if target == "master" {
            let _ = bot.edit_message_text(chat_id, msg_id,
                "🗑️ Master o'chirilmoqda... 5 soniya.")
                .reply_markup(InlineKeyboardMarkup::default()).await;
            let cmd = SlaveCommand { action: "uninstall".into(), program: None, value: None };
            apply_command(&cmd, &wl, &en, &exam);
            return Ok(());
        }

        if target == "all_slaves" {
            let cmd = SlaveCommand { action: "uninstall".into(), program: None, value: None };
            // "BARCHA" — xona tanlovidan qat'i nazar
            broadcast_to(&cmd, &slaves, false).await;
            let _ = bot.edit_message_text(chat_id, msg_id,
                "🗑️ Barcha Slavelar o'chirilmoqda...")
                .reply_markup(menu_programs_kb()).await;
            return Ok(());
        }

        if target.starts_with("slave_") {
            let ip = &target["slave_".len()..];
            if ip == config.self_ip { return Ok(()); } // master bu yerdan o'chirilmaydi
            let cmd = SlaveCommand { action: "uninstall".into(), program: None, value: None };
            send_cmd(ip, &cmd).await;
            let _ = bot.edit_message_text(chat_id, msg_id,
                format!("🗑️ {} o'chirilmoqda...", ip))
                .reply_markup(menu_programs_kb()).await;
            return Ok(());
        }

        return Ok(());
    }


    // KOMPYUTER RAQAMI: o'sha kompyuter ekranida katta yozuv
    if data == "idn:all" {
        let (ok, total) = identify_all(&slaves, &config.self_ip).await;
        let _ = bot.send_message(chat_id, format!(
            "🔢 Raqamlar ko'rsatildi — 🏫 {}: {} / {} ta kompyuter (15 soniya).",
            rooms::label(rooms::selected()), ok, total)).await;
        return Ok(());
    }
    if let Some(ip) = data.strip_prefix("idn:") {
        let name = {
            let map = slaves.lock().unwrap();
            pc_label(&map, &config.self_ip, ip)
        };
        let cmd = identify_cmd(&name, ip);
        let ok = send_cmd(ip, &cmd).await;
        let _ = bot.send_message(chat_id, if ok {
            format!("🔢 {} — ekranida raqam ko'rsatildi (15 soniya).", name)
        } else {
            format!("⚠️ {} javob bermadi.", name)
        }).reply_markup(cmd_result_keyboard(ip)).await;
        return Ok(());
    }

    // EKRAN RASMI
    if let Some(ip) = data.strip_prefix("shot:") {
        let name = {
            let map = slaves.lock().unwrap();
            pc_label(&map, &config.self_ip, ip)
        };
        match get_screen(ip, &config, 1600, 70).await {
            Some(jpg) => {
                let _ = bot.send_photo(chat_id, InputFile::memory(jpg).file_name("ekran.jpg"))
                    .caption(format!("📸 {} — {}", name, chrono::Local::now().format("%H:%M:%S")))
                    .reply_markup(cmd_result_keyboard(ip)).await;
            }
            None => {
                let _ = bot.send_message(chat_id, format!(
                    "⚠️ {} — ekran olinmadi.\nKompyuter o'chiq, qulf ekranida yoki Slave eski (yangilang).", name))
                    .reply_markup(cmd_result_keyboard(ip)).await;
            }
        }
        return Ok(());
    }

    // XABAR: matnni so'raymiz (javob handle_message da)
    if let Some(target) = data.strip_prefix("msg:") {
        let who = if target == "all" {
            format!("🏫 {} — hammaga", rooms::label(rooms::selected()))
        } else {
            let map = slaves.lock().unwrap();
            pc_label(&map, &config.self_ip, target)
        };
        let _ = bot.send_message(chat_id, format!(
            "💬 Xabar matnini yozing — {}\nKIMGA: {}\n\nShu xabarga javob qilib yozing. Matn o'quvchi ekranida oynada chiqadi.",
            who, target))
            .reply_markup(ReplyMarkup::ForceReply(ForceReply::new())).await;
        return Ok(());
    }

    // NAZORAT REJIMI menyusi
    if data == "menu:mode" || data.starts_with("cat:") {
        if let Some(id) = data.strip_prefix("cat:") {
            rooms::toggle_cat(id);
            rooms::apply_mode_on_master();
        }
        let soft = rooms::sel_soft();
        let cats = rooms::cats();
        let mut rows: Vec<Vec<InlineKeyboardButton>> = vec![
            rooms::room_row("m"),
            vec![
                InlineKeyboardButton::callback(if soft { "✅ 🟢 Yumshoq" } else { "🟢 Yumshoq" }, "all:mode_soft"),
                InlineKeyboardButton::callback(if !soft { "✅ 🔴 Qattiq" } else { "🔴 Qattiq" }, "all:mode_strict"),
            ],
            vec![InlineKeyboardButton::callback("── Yumshoq rejimda yopiladi ──", "ignore")],
        ];
        for (id, title, _) in BLOCK_CATEGORIES {
            let on = cats.iter().any(|c| c == id);
            rows.push(vec![InlineKeyboardButton::callback(
                format!("{} {}", if on { "✅" } else { "⬜" }, title), format!("cat:{}", id))]);
        }
        rows.push(vec![InlineKeyboardButton::callback(
            format!("✏️ O'zim qo'shgan dasturlar ({} ta)", rooms::custom_block().len()), "blk:edit")]);
        rows.push(vec![InlineKeyboardButton::callback("⬅️ Orqaga", "menu:programs")]);
        let _ = bot.edit_message_text(chat_id, msg_id, format!(
            "⚙️ <b>Nazorat rejimi</b> — 🏫 {}\n\n\
            🟢 <b>Yumshoq</b> (oddiy dars): faqat quyidagi toifalar va siz qo'shgan dasturlar yopiladi.\n\
            🔴 <b>Qattiq</b> (imtihon): faqat 📋 ruxsat berilgan dasturlar ishlaydi.\n\n\
            <i>Rejim 🟢 Nazorat yoqilganda ishlaydi. Toifa o'zgarsa — kompyuterlarda 30 soniyada.</i>",
            rooms::label(rooms::selected())))
            .parse_mode(ParseMode::Html)
            .reply_markup(InlineKeyboardMarkup::new(rows)).await;
        return Ok(());
    }

    if data == "blk:edit" {
        let cur = rooms::custom_block();
        let _ = bot.send_message(chat_id, format!(
            "🚫 Taqiqlangan dasturlar — ro'yxat yozing\n\nHozir:\n{}\n\n\
            Shu xabarga javob qilib, har qatorga bittasini yozing:\n\
            • aniq nom: game.exe\n\
            • yoki nom qismi: roblox (nomida shu so'z bor hammasi)\n\
            Ro'yxatni tozalash uchun: -",
            if cur.is_empty() { "(bo'sh)".to_string() } else { cur.join("\n") }))
            .reply_markup(ReplyMarkup::ForceReply(ForceReply::new())).await;
        return Ok(());
    }

    // RUXSAT ETILGAN SAYTLAR: ro'yxatni so'raymiz (javob handle_message da)
    if data == "sites:edit" {
        let cur = rooms::sites();
        let _ = bot.send_message(chat_id, format!(
            "🌐 Ruxsat etilgan saytlar — yangi ro'yxat yozing\n\n\
            Hozir:\n{}\n\n\
            Shu xabarga javob qilib, har bir saytni yangi qatorda yozing (masalan: emaktab.uz).\n\
            Sayt subdomenlari bilan ochiladi: emaktab.uz → login.emaktab.uz ham.",
            cur.join("\n")))
            .reply_markup(ReplyMarkup::ForceReply(ForceReply::new())).await;
        return Ok(());
    }

    // NOM BERISH: o'qituvchidan yangi nomni so'raymiz (javob handle_message da)
    if let Some(ip) = data.strip_prefix("ren:") {
        let cur = {
            let map = slaves.lock().unwrap();
            pc_label(&map, &config.self_ip, ip)
        };
        let _ = bot.send_message(chat_id, format!(
            "✏️ Yangi nom yozing — {}\nIP: {}\n\n\
            Shu xabarga javob qilib yozing (masalan: Parta 3, Oxirgi qator).\n\
            Nomni olib tashlash uchun: -", cur, ip))
            .reply_markup(ReplyMarkup::ForceReply(ForceReply::new())).await;
        return Ok(());
    }

    // FAYL YUBORISH (ish stoliga)
    if let Some(target) = data.strip_prefix("sendf:") {
        if target == "cancel" {
            let _ = bot.edit_message_text(chat_id, msg_id, "❌ Fayl yuborish bekor qilindi").await;
            return Ok(());
        }
        let doc = match m.reply_to_message().and_then(|r| r.document()) {
            Some(d) => d.clone(),
            None => {
                let _ = bot.edit_message_text(chat_id, msg_id,
                    "⚠️ Fayl topilmadi — faylni botga qaytadan yuboring").await;
                return Ok(());
            }
        };
        let name = doc.file_name.clone().unwrap_or_else(|| "fayl".into());
        let _ = bot.edit_message_text(chat_id, msg_id,
            format!("📥 {} tayyorlanmoqda...", name)).await;

        let mut buf: Vec<u8> = Vec::new();
        let downloaded = match bot.get_file(doc.file.id.clone()).await {
            Ok(f) => bot.download_file(&f.path, &mut buf).await.is_ok(),
            Err(_) => false,
        };
        if !downloaded {
            let _ = bot.edit_message_text(chat_id, msg_id,
                "❌ Faylni Telegramdan yuklab bo'lmadi (fayl 20 MB dan katta bo'lmasin)")
                .reply_markup(all_result_keyboard()).await;
            return Ok(());
        }
        let bytes = warp::hyper::body::Bytes::from(buf);

        let ips: Vec<String> = if target == "all" {
            // Tanlangan xonadagi kompyuterlar
            slaves.lock().unwrap().keys().filter(|ip| rooms::in_selection(ip)).cloned().collect()
        } else {
            vec![target.to_string()]
        };
        let _ = bot.edit_message_text(chat_id, msg_id,
            format!("📤 {} — {} ta kompyuterga yuborilmoqda...", name, ips.len())).await;

        let (ok_n, failed) = push_file(ips, &name, bytes).await;
        let mut text = format!("✅ {}\n🖥 Ish stoliga tushdi: {} ta", name, ok_n);
        if !failed.is_empty() {
            let map = slaves.lock().unwrap().clone();
            let names: Vec<String> = failed.iter().map(|ip| pc_label(&map, &config.self_ip, ip)).collect();
            text.push_str(&format!("\n❌ Yetib bormadi ({} ta): {}", failed.len(), names.join(", ")));
        }
        let _ = bot.edit_message_text(chat_id, msg_id, text)
            .reply_markup(all_result_keyboard()).await;
        return Ok(());
    }

let p: Vec<&str> = data.split(':').collect();

    // DASTUR RUXSAT/BLOKLASH
    if p.len() >= 3 && p[0] == "t" {
        let program: String = match p[2].strip_prefix('#') {
            Some(hx) => match u64::from_str_radix(hx, 16).ok()
                .and_then(|h| load_program_list().into_iter().find(|x| prog_hash(x) == h)) {
                Some(x) => x,
                None => return Ok(()), // ro'yxat yangilangan — bu tugma eskirgan
            },
            None => p[2..].join(":"),
        };
        let cmd = SlaveCommand {
            action: p[1].into(),
            program: Some(program),
            value: None,
        };
        broadcast_to(&cmd, &slaves, false).await;
        apply_on_master(&cmd, &st);
        let kb = {
            let w = wl.lock().unwrap();
            apps_keyboard(&load_program_list(), &w)
        };
        let _ = bot.edit_message_reply_markup(chat_id, msg_id).reply_markup(kb).await;
        return Ok(());
    }

    // BULK ALLOW/DENY
    if p.len() >= 2 && p[0] == "bulk" {
        let cmd = SlaveCommand {
            action: if p[1] == "allow" { "allowall".into() } else { "denyall".into() },
            program: None, value: None,
        };
        broadcast_to(&cmd, &slaves, false).await;
        apply_on_master(&cmd, &st);
        let kb = {
            let w = wl.lock().unwrap();
            apps_keyboard(&load_program_list(), &w)
        };
        let _ = bot.edit_message_reply_markup(chat_id, msg_id).reply_markup(kb).await;
        return Ok(());
    }

    // VOLUME — volume_keyboard qaytadi
    if p.len() >= 2 && p[0] == "vol" {
        let cmd = match p[1] {
            "mute" => {
                *vol_state.lock().unwrap() = 0;
                SlaveCommand { action: "mute".into(), program: None, value: None }
            }
            "unmute" => {
                *vol_state.lock().unwrap() = 100;
                SlaveCommand { action: "unmute".into(), program: None, value: None }
            }
            v => {
                if let Ok(vv) = v.parse::<u8>() { *vol_state.lock().unwrap() = vv; }
                SlaveCommand { action: "volume".into(), program: None, value: v.parse().ok() }
            }
        };
        broadcast(&cmd, &slaves).await;
        apply_on_master_sel(&cmd, &st);
        let cur = *vol_state.lock().unwrap();
            let _ = bot.edit_message_text(chat_id, msg_id,
                format!("🔊 Ovoz boshqaruvi — hozir: {}%", cur))
                .reply_markup(volume_keyboard(cur)).await;
        return Ok(());
    }

    // EXAM
    if p.len() >= 2 && p[0] == "exam" {
        let cmd = SlaveCommand {
            action: format!("exam_{}", p[1]),
            program: None, value: None,
        };
        broadcast(&cmd, &slaves).await;
        apply_on_master_sel(&cmd, &st);
        let ex_val = rooms::sel_exam();
        let _ = bot.edit_message_reply_markup(chat_id, msg_id)
            .reply_markup(exam_keyboard(ex_val)).await;
        return Ok(());
    }

    // PC MENU
    if p.len() >= 2 && p[0] == "pc" {
        let ip = p[1];
        let name = {
            let map = slaves.lock().unwrap();
            pc_label(&map, &config.self_ip, ip)
        };
        let host = windows_name(ip);
        let host_line = if host.is_empty() { String::new() }
            else { format!("\n💻 Windows nomi: {}", html_escape(&host)) };
        let room = match rooms::room_of(ip) { 0 => "❓ belgilanmagan", 1 => "1-xona", _ => "2-xona" };
        let _ = bot.edit_message_text(chat_id, msg_id,
            format!("🖥 <b>{}</b>\n<code>{}</code>{}\n🏫 Xona: {}", html_escape(&name), ip, host_line, room))
            .parse_mode(ParseMode::Html)
            .reply_markup(pc_actions_keyboard(ip)).await;
        return Ok(());
    }

    // CMD (bitta PC ga buyruq) — javob + tugmalar qaytadi
    if p.len() >= 3 && p[0] == "cmd" {
        let ip = p[1];
        let action = p[2];
        let cmd = SlaveCommand { action: action.into(), program: None, value: None };
        let ok = cmd_one(&st, ip, &cmd).await;

        let status_icon = if ok { "✅" } else { "❌" };
        // Natija xabari (callback allaqachon yuqorida javob berilgan)
        let _ = bot.edit_message_text(chat_id, msg_id,
            format!("{} <b>{}</b> — <code>{}</code>", status_icon, action, ip))
            .parse_mode(ParseMode::Html)
            .reply_markup(cmd_result_keyboard(ip)).await;
        return Ok(());
    }

    // ALL (barcha PC larga buyruq) — javob + tugmalar qaytadi
    if p.len() >= 2 && p[0] == "all" {
        let action = p[1];
        let cmd = match action {
            "strict_on" => rooms::strict_cmd(true),
            "strict_off" => rooms::strict_cmd(false),
            "mode_soft" => rooms::mode_cmd(true),
            "mode_strict" => rooms::mode_cmd(false),
            _ => SlaveCommand { action: action.into(), program: None, value: None },
        };
        let (ok_n, total) = broadcast(&cmd, &slaves).await;
        apply_on_master_sel(&cmd, &st);

        let action_name = match action {
            "shutdown" => "⛔ Hamma o'chirilmoqda (30 soniya)",
            "restart" => "🔄 Hamma qayta yoqilmoqda (30 soniya)",
            "exam_on" => "🎓 Imtihon YOQILDI",
            "exam_off" => "🎓 Imtihon O'CHIRILDI",
            "strict_on" => "🌐 Faqat ruxsat etilgan saytlar YOQILDI",
            "mode_soft" => "🟢 Rejim: YUMSHOQ — faqat taqiqlanganlar yopiladi",
            "mode_strict" => "🔴 Rejim: QATTIQ — faqat ruxsat berilganlar ishlaydi",
            "strict_off" => "🌐 Faqat ruxsat etilgan saytlar O'CHIRILDI",
            "mute" => "🔇 Ovoz o'chirildi",
            "unmute" => "🔊 Ovoz yoqildi",
            "block_input_on" => "🔒 Klaviatura/sichqoncha bloklandi",
            "block_input_off" => "🔓 Blokdan ochildi",
            "full_reset_on" => "♻️ Keyingi yoqilishda tozalanadi",
            "full_reset_off" => "♻️ Keyingi yoqilishdagi tozalash bekor qilindi",
            "full_reset_now" => "🧹 Tozalash boshlandi",
            "exe_block_on" => "🚫 O'rnatuvchi/o'yin blok YOQILDI",
            "exe_block_off" => "✅ O'rnatuvchi/o'yin blok O'CHIRILDI",
            "sleep_on" => "😴 Uxlashga ruxsat berildi",
            "sleep_off" => "☀️ Uxlamasin: YOQILDI",
            "cancel" => "🛑 O'chirish/restart bekor qilindi",
            other => other,
        };
        // +1 — master'ning o'zi (unda buyruq to'g'ridan-to'g'ri bajariladi)
        let me = rooms::master_selected() as usize;
        let mut text = format!("{} — 🏫 {}\n🖥 Yetib bordi: {} / {} ta kompyuter",
            action_name, rooms::label(rooms::selected()), ok_n + me, total + me);
        if ok_n < total {
            text.push_str(&format!("\n⚠️ {} tasi javob bermadi — yoqilgach 30 soniyada o'zi tenglashadi", total - ok_n));
        }
        let _ = bot.edit_message_text(chat_id, msg_id, text)
            .reply_markup(all_done_keyboard(action)).await;
        return Ok(());
    }

    Ok(())
}

// =============================================
// MAIN
// =============================================
#[tokio::main]
async fn main() {
    let exe = std::env::current_exe().unwrap_or_default();
    let target = install_dir().join("Master.exe");

    // Boshqaruv oynasi: Start menyudagi "Classroom Control" yorlig'i (--panel)
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|a| a.as_str()) {
        Some("--panel") => {
            let _ = tokio::task::spawn_blocking(panel::open_panel).await;
            return;
        }
        Some("--panel-token") => {
            // Admin ruxsati bilan ishga tushirilgan yordamchi
            if let Some(out) = args.get(2).cloned() {
                let _ = tokio::task::spawn_blocking(move || panel::export_token(&out)).await;
            }
            return;
        }
        _ => {}
    }

    if exe == target {
        if resolve_instances("Master.exe") {
            return; // allaqachon ishlayapti (qo'riqchi har daqiqada tekshiradi)
        }
        panel::init_panel_token();
        if !shared::sign::master_init() {
            write_log("XATO: imzo kaliti yo'q — o'quvchi kompyuterlari buyruqlarni qabul qilmaydi");
        }
        // SYSTEM (0-sessiya) da klaviatura bloki ma'nosiz — uni shu kompyuterdagi Slave/Helper boshqaradi
        if !shared::in_session_zero() {
            unfreeze_on_start();
            restore_input_block();
        }
        // Oddiy (admin bo'lmagan) hisobda: hosts, registry, firewall, blok ishlamaydi
        if !is_admin() {
            write_log("OGOHLANTIRISH: Master admin huquqisiz ishlayapti — bu Windows hisobi Administratorlar guruhida emas. Nazorat, imtihon va blok to'liq ishlamaydi.");
        }
        // Firewall: kiruvchi ulanishlarga ruxsat (faqat mahalliy tarmoq)
        let _ = tokio::task::spawn_blocking(|| ensure_firewall("Master")).await;
        let config = load_config();
        // Bot tokeni/adminlar bo'lmasa ham master ishlayveradi — panelning "Sozlamalar"idan kiritiladi
        if botcfg::token().is_empty() {
            write_log("OGOHLANTIRISH: bot tokeni kiritilmagan — panel > Sozlamalar > Telegram bot");
        }
        if botcfg::admin_ids().is_empty() {
            write_log("OGOHLANTIRISH: bot adminlari yo'q — panel > Sozlamalar > Telegram bot");
        }
        if config.http_secret == "CHANGE_ME_SECRET" {
            write_log("XATO: HTTP_SECRET o'zgartirilmagan. Master to'xtatildi.");
            return;
        }
        write_log(&format!("=== MASTER STARTED (admins={:?}, chat={}) ===", botcfg::admin_ids(), config.chat_id));

        if full_reset_enabled() {
            write_log("FULL RESET: master'da boshlanmoqda (startup, one-shot)");
            let _ = tokio::task::spawn_blocking(perform_full_reset).await;
            write_log("FULL RESET: master'da yakunlandi");
        }

        let initial_state = load_state();
        write_log(&format!("State: exam={}, vol={}%, sleep={}, monitor={}",
            initial_state.exam, initial_state.volume, initial_state.sleep, initial_state.monitor));

        rooms::init(&config.self_ip, initial_state.exam, initial_state.monitor);
        rooms::apply_mode_on_master();
        events::init();
        pending::init();
        {
            let mip = config.self_ip.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    events::drain_local(&mip);
                }
            });
        }

        let wl = Arc::new(Mutex::new(load_whitelist()));
        let en = Arc::new(Mutex::new(initial_state.monitor));
        let exam = Arc::new(Mutex::new(initial_state.exam));
        let slaves: SlaveList = Arc::new(Mutex::new(HashMap::new()));
        let vol_state = Arc::new(Mutex::new(initial_state.volume));
        let sleep_state = Arc::new(Mutex::new(initial_state.sleep));

        // Master o'zini ro'yxatga qo'shadi — botda slavelar kabi ko'rinadi
        {
            let mut s = slaves.lock().unwrap();
            s.insert(config.self_ip.clone(), true);
            write_log(&format!("Master self-registered: {}", config.self_ip));
        }

        // Background: state persistence every 3s (if changed)
        {
            let e_save = en.clone();
            let ex_save = exam.clone();
            let v_save = vol_state.clone();
            let sl_save = sleep_state.clone();
            tokio::spawn(async move {
                let mut last = PersistentState {
                    exam: *ex_save.lock().unwrap(),
                    volume: *v_save.lock().unwrap(),
                    sleep: *sl_save.lock().unwrap(),
                    monitor: *e_save.lock().unwrap(),
                };
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    let s = PersistentState {
                        exam: *ex_save.lock().unwrap(),
                        volume: *v_save.lock().unwrap(),
                        sleep: *sl_save.lock().unwrap(),
                        monitor: *e_save.lock().unwrap(),
                    };
                    if s != last {
                        save_state(&s);
                        last = s;
                    }
                }
            });
        }

        let w1=wl.clone(); let e1=en.clone();
        tokio::spawn(async move { monitor_processes(w1, e1).await });

        let ex1=exam.clone();
        tokio::spawn(async move { exam_monitor(ex1).await });

        // Umumiy holat — bot ham, boshqaruv oynasi ham shuni ishlatadi
        let state = Arc::new(AppState {
            wl: wl.clone(), en: en.clone(), exam: exam.clone(),
            slaves: slaves.clone(), vol: vol_state.clone(),
            sleep: sleep_state.clone(), config: config.clone(),
        });

        let st_http = state.clone();
        tokio::spawn(async move { start_http(st_http).await });

        // Discovery: har 10s da broadcast + multicast
        tokio::spawn(async move {
            loop {
                let _ = broadcast_master_ip();
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        });
        let _ = broadcast_master_ip();

        let s3 = slaves.clone();
        let my_ip = config.self_ip.clone();
        let subnet = config.subnet.clone();
        tokio::spawn(async move {
            loop {
                let found = discover_slaves(&my_ip, &subnet).await;
                {
                    let mut l = s3.lock().unwrap();
                    for ip in found {
                        if !l.contains_key(&ip) {
                            l.insert(ip.clone(), false);
                            write_log(&format!("Discovered: {}", ip));
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
        });

        run_bot(state).await;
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
    let installed = install_copy(&exe, &target, "Master.exe");

    let _ = std::process::Command::new("powershell").args(["-NoProfile","-Command",
        &format!("Add-MpPreference -ExclusionPath '{}'", target.display())])
        .creation_flags(CREATE_NO_WINDOW).output();
    // SYSTEM sifatida, kompyuter yonganda: hisobdan chiqilsa yoki hisob almashsa ham bot va panel to'xtamaydi.
    // (Eski "Users guruhi" vazifasi shu nom bilan almashtiriladi.)
    install_task_system("ClassroomMaster", &target);
    panel::create_start_menu_shortcut(&target);
    if installed { cleanup_installers(&exe, "Master.exe"); }
    std::process::exit(0);
}

// =============================================
// TELEGRAM BOT (token o'zgarsa — qayta ulanadi)
// =============================================
async fn run_bot(state: Arc<AppState>) {
    let started = chrono::Local::now();
    let mut rx = botcfg::subscribe();
    let mut first = true;
    loop {
        rx.borrow_and_update();
        let token = botcfg::token();
        if token.is_empty() {
            botcfg::set_status("⚪ Token kiritilmagan", "");
            let _ = rx.changed().await;
            continue;
        }
        let bot = Bot::new(token);

        // Internet bo'lmasa — ulanguncha kutamiz (boshqaruv oynasi va nazorat bu vaqtda ishlayveradi).
        let mut waited = false;
        let mut retry = false;
        let me = loop {
            match bot.get_me().await {
                Ok(me) => break Some(me),
                Err(teloxide::RequestError::Api(e)) => {
                    write_log(&format!("Bot: token qabul qilinmadi: {}", e));
                    botcfg::set_status("❌ Token noto'g'ri yoki bekor qilingan", "");
                    break None;
                }
                Err(e) => {
                    if !waited {
                        write_log(&format!("Bot: internet yo'q — ulanishini kutyapman ({})", e));
                        botcfg::set_status("⏳ Internet kutilmoqda", "");
                    }
                    waited = true;
                    tokio::select! {
                        _ = tokio::time::sleep(std::time::Duration::from_secs(15)) => {}
                        _ = rx.changed() => { retry = true; break None }
                    }
                }
            }
        };
        let Some(me) = me else {
            // token noto'g'ri — yangisini kutamiz; token o'zgargan bo'lsa — darhol qaytadan
            if !retry { let _ = rx.changed().await; }
            continue;
        };
        let uname = me.user.username.clone().unwrap_or_default();
        if waited { write_log("Bot: internet ulandi"); }

        // Master o'chiq paytida botga bosilgan eski tugma/xabarlar bajarilmasin
        // (Telegram ularni 24 soatgacha saqlaydi — masalan, kechagi "Hammasini o'chirish")
        if bot.delete_webhook().drop_pending_updates(true).await.is_ok() {
            write_log("Bot: eski (kutilayotgan) xabarlar tashlab yuborildi");
        }
        botcfg::set_status("✅ Ulangan", &uname);
        write_log(&format!("Bot: ulandi @{}", uname));

        // O'qituvchilarga: "Master yoqildi" (yoki yangi token bilan "Bot ulandi") + bosh menyu
        {
            let mut text = if first {
                format!("🟢 <b>Master yoqildi</b>\n🕒 {}\n🖥 {} · <code>{}</code>",
                    started.format("%d.%m.%Y %H:%M"), html_escape(&pc_name()), state.config.self_ip)
            } else {
                format!("🤖 <b>Bot ulandi</b>\n🖥 {} · <code>{}</code>", html_escape(&pc_name()), state.config.self_ip)
            };
            if waited {
                text.push_str(&format!("\n🌐 Internet {} da ulandi", chrono::Local::now().format("%H:%M")));
            }
            text.push_str("\n\n");
            text.push_str(&main_menu_text(&state.slaves.lock().unwrap(), *state.vol.lock().unwrap()));
            for id in botcfg::admin_ids() {
                let kb = {
                    let w = state.wl.lock().unwrap();
                    programs_keyboard(&load_program_list(), &w, rooms::sel_monitor(), rooms::sel_exam())
                };
                match bot.send_message(ChatId(id as i64), text.clone())
                    .parse_mode(ParseMode::Html).reply_markup(kb).await {
                    Ok(_) => write_log(&format!("Bot: 'Master yoqildi' xabari yuborildi ({})", id)),
                    Err(e) => write_log(&format!("Bot: xabar yuborilmadi ({}): {}", id, e)),
                }
            }
        }
        first = false;

        let s1 = state.clone();
        let s2 = state.clone();
        let handler = dptree::entry()
            .branch(Update::filter_message().endpoint(
                move |bot: Bot, msg: Message| {
                    let s = s1.clone();
                    async move { handle_message(bot, msg, s).await }
                }
            ))
            .branch(Update::filter_callback_query().endpoint(
                move |bot: Bot, q: CallbackQuery| {
                    let s = s2.clone();
                    async move { handle_callback(bot, q, s).await }
                }
            ));
        let mut disp = Dispatcher::builder(bot, handler).build();
        // Token o'zgarsa — dispetcherni to'xtatamiz, tsikl yangi token bilan qayta boshlaydi
        let stop = disp.shutdown_token();
        let mut rx2 = rx.clone();
        let waiter = tokio::spawn(async move {
            if rx2.changed().await.is_ok() {
                loop {
                    match stop.shutdown() {
                        Ok(f) => { f.await; break; }
                        Err(_) => tokio::time::sleep(std::time::Duration::from_millis(300)).await,
                    }
                }
            }
        });
        disp.dispatch().await;
        waiter.abort();
        write_log("Bot: to'xtadi (token o'zgardi)");
    }
}
