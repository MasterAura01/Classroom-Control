// =============================================
// HODISALAR VA KOMPYUTERLAR HOLATI (master)
// =============================================
// - O'quvchi kompyuterlari "nima yopildi" degan hodisalarni /event orqali yuboradi;
//   master'ning o'zidagi hodisalar ham shu yerga tushadi. Oxirgi 300 tasi
//   events.json da saqlanadi.
// - Har bir slave har 30 soniyada ro'yxatdan o'tadi: shundan "onlayn" va
//   "klaviaturasi bloklanganmi" ma'lum bo'ladi (tez — ping kerak emas).

use super::*;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MEvent {
    pub t: u64,
    pub ip: String,
    pub kind: String,
    pub text: String,
}

static STORE: OnceLock<Mutex<VecDeque<MEvent>>> = OnceLock::new();
/// ip -> (oxirgi ko'rilgan vaqt, klaviatura bloklanganmi)
static SEEN: OnceLock<Mutex<HashMap<String, (u64, bool)>>> = OnceLock::new();
static STARTED: OnceLock<u64> = OnceLock::new();

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0)
}

fn path() -> std::path::PathBuf { install_dir().join("events.json") }

fn store() -> &'static Mutex<VecDeque<MEvent>> {
    STORE.get_or_init(|| Mutex::new(
        fs::read_to_string(path()).ok()
            .and_then(|c| serde_json::from_str(&c).ok())
            .unwrap_or_default()))
}

fn seen_map() -> &'static Mutex<HashMap<String, (u64, bool)>> {
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn init() {
    let _ = STARTED.set(now());
    let _ = store();
}

fn save(q: &VecDeque<MEvent>) {
    if let Ok(j) = serde_json::to_string(q) {
        let _ = fs::create_dir_all(install_dir());
        let _ = fs::write(path(), j);
    }
}

pub fn add(ip: &str, kind: &str, text: &str) {
    add_at(ip, kind, text, now());
}

fn add_at(ip: &str, kind: &str, text: &str, t: u64) {
    let mut q = store().lock().unwrap();
    q.push_back(MEvent { t, ip: ip.to_string(), kind: kind.to_string(), text: text.to_string() });
    while q.len() > 300 { q.pop_front(); }
    save(&q);
}

/// Slave yuborgan hodisalar
pub fn add_from(ip: &str, list: &[serde_json::Value]) {
    for e in list.iter().take(100) {
        let kind = e["kind"].as_str().unwrap_or("info");
        let text: String = e["text"].as_str().unwrap_or("").chars().take(200).collect();
        if text.is_empty() { continue; }
        let t = e["t"].as_u64().unwrap_or_else(now);
        add_at(ip, kind, &text, t);
    }
}

/// Master'ning o'zidagi (nazorat) hodisalarini olib qo'yish
pub fn drain_local(master_ip: &str) {
    for e in take_events() {
        add_at(master_ip, &e.kind, &e.text, e.t);
    }
}

/// Tanlangan xonadagi so'nggi hodisalar (yangisi birinchi)
pub fn recent(n: usize) -> Vec<MEvent> {
    let q = store().lock().unwrap();
    q.iter().rev()
        .filter(|e| e.kind == "dars" || rooms::in_selection(&e.ip))
        .take(n).cloned().collect()
}

/// Bugun (00:00 dan) tanlangan xonada nechta dastur yopildi
pub fn today_closed() -> usize {
    let midnight = chrono::Local::now().date_naive().and_hms_opt(0, 0, 0)
        .and_then(|d| d.and_local_timezone(chrono::Local).single())
        .map(|d| d.timestamp() as u64).unwrap_or(0);
    let q = store().lock().unwrap();
    q.iter().filter(|e| e.t >= midnight
        && matches!(e.kind.as_str(), "taqiq" | "blok" | "niqob")
        && rooms::in_selection(&e.ip)).count()
}

/// So'nggi 10 daqiqada shu kompyuterda qoidabuzarlik bo'lganmi
pub fn warn(ip: &str) -> bool {
    let from = now().saturating_sub(600);
    let q = store().lock().unwrap();
    q.iter().rev().take_while(|e| e.t >= from)
        .any(|e| e.ip == ip && matches!(e.kind.as_str(), "taqiq" | "niqob" | "imtihon"))
}

/// Slave ro'yxatdan o'tdi
pub fn seen(ip: &str, blocked: Option<bool>) {
    let mut m = seen_map().lock().unwrap();
    let prev = m.get(ip).map(|x| x.1).unwrap_or(false);
    m.insert(ip.to_string(), (now(), blocked.unwrap_or(prev)));
}

/// Bajarilgan buyruq klaviatura blokiga tegishli bo'lsa — holatni yangilash
pub fn note_block(ip: &str, action: &str) {
    match action {
        "block_input_on" => set_blocked(ip, true),
        "block_input_off" => set_blocked(ip, false),
        _ => {}
    }
}

pub fn set_blocked(ip: &str, b: bool) {
    let mut m = seen_map().lock().unwrap();
    let t = m.get(ip).map(|x| x.0).unwrap_or(0);
    m.insert(ip.to_string(), (t, b));
}

pub fn is_blocked(ip: &str) -> bool {
    seen_map().lock().unwrap().get(ip).map(|x| x.1).unwrap_or(false)
}

/// Onlaynmi: 90 soniya ichida ro'yxatdan o'tgan. Master endigina yoqilgan bo'lsa
/// (hali hech kim ro'yxatdan o'tib ulgurmagan) — bor deb hisoblaymiz.
pub fn online(ip: &str, master_ip: &str) -> bool {
    if ip == master_ip { return true; }
    let n = now();
    match seen_map().lock().unwrap().get(ip) {
        Some((t, _)) if *t > 0 => n.saturating_sub(*t) <= 90,
        _ => n.saturating_sub(*STARTED.get().unwrap_or(&0)) < 100,
    }
}

pub fn time_str(t: u64) -> String {
    chrono::DateTime::from_timestamp(t as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

pub fn icon(kind: &str) -> &'static str {
    match kind {
        "taqiq" => "🎮", "blok" => "🚫", "niqob" => "🎭", "imtihon" => "🎓",
        "dars" => "▶️", "qulf" => "🔒", "yangilash" => "📥", _ => "ℹ️",
    }
}
