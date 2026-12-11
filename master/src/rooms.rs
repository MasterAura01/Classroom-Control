// =============================================
// XONALAR (1-xona, 2-xona) — bitta master ikkala xonani boshqaradi
// =============================================
// - Har bir kompyuterning xonasi master'da, MAC bo'yicha saqlanadi (rooms.json).
//   O'quvchi kompyuterlarida hech narsa sozlanmaydi.
// - Xonasi belgilanmagan kompyuter "❓" bilan ko'rinadi va 1-xona qatorida ishlaydi.
// - Botda/panelda tanlangan xona (Hammasi / 1-xona / 2-xona) — "Hammaga" buyruqlari
//   faqat o'sha xonaga boradi.
// - Nazorat va imtihon holati har xonada alohida: 2-xonada imtihon — 1-xona erkin.
//   Slave har 30 soniyada o'z xonasining holatini oladi.

use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Rooms {
    /// nom kaliti (MAC yoki "master") -> 1 | 2
    #[serde(default)]
    pub assign: HashMap<String, u8>,
    /// [_, 1-xona, 2-xona]
    #[serde(default)]
    pub exam: [bool; 3],
    #[serde(default)]
    pub monitor: [bool; 3],
    /// 0 = Hammasi
    #[serde(default)]
    pub selected: u8,
}

static ROOMS: OnceLock<Mutex<Rooms>> = OnceLock::new();
static MASTER_IP: OnceLock<String> = OnceLock::new();

fn rooms_path() -> std::path::PathBuf { install_dir().join("rooms.json") }

fn rooms() -> &'static Mutex<Rooms> {
    ROOMS.get_or_init(|| Mutex::new(Rooms::default()))
}

fn save(r: &Rooms) {
    if let Ok(j) = serde_json::to_string_pretty(r) {
        let _ = fs::create_dir_all(install_dir());
        let _ = fs::write(rooms_path(), j);
    }
}

fn master_ip() -> &'static str {
    MASTER_IP.get().map(|s| s.as_str()).unwrap_or("")
}

/// Master ishga tushganda. Fayl yo'q bo'lsa (birinchi marta) — eski umumiy holat ikkala xonaga.
pub fn init(master: &str, exam0: bool, monitor0: bool) {
    let _ = MASTER_IP.set(master.to_string());
    let r: Rooms = fs::read_to_string(rooms_path()).ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_else(|| Rooms { exam: [exam0; 3], monitor: [monitor0; 3], ..Default::default() });
    *rooms().lock().unwrap() = r;
}

pub fn label(n: u8) -> &'static str {
    match n { 1 => "1-xona", 2 => "2-xona", _ => "Hammasi" }
}

/// 0 = belgilanmagan
pub fn room_of(ip: &str) -> u8 {
    let k = name_key(ip, master_ip());
    rooms().lock().unwrap().assign.get(&k).copied().unwrap_or(0)
}

/// Belgilanmagan kompyuter 1-xona qatorida ishlaydi
pub fn eff_room(ip: &str) -> u8 {
    match room_of(ip) { 0 => 1, r => r }
}

pub fn set_room(ip: &str, room: u8) {
    let k = name_key(ip, master_ip());
    let mut r = rooms().lock().unwrap();
    if room == 0 { r.assign.remove(&k); } else { r.assign.insert(k, room.min(2)); }
    save(&r);
    write_log(&format!("XONA: {} -> {}", ip, label(room)));
}

pub fn selected() -> u8 { rooms().lock().unwrap().selected }

pub fn set_selected(n: u8) {
    let mut r = rooms().lock().unwrap();
    r.selected = n.min(2);
    save(&r);
}

/// Kompyuter tanlangan xonadami (Hammasi — hamma)
pub fn in_selection(ip: &str) -> bool {
    let s = selected();
    s == 0 || eff_room(ip) == s
}

/// Master'ning o'zi tanlangan xonadami
pub fn master_selected() -> bool { in_selection(master_ip()) }

fn sel_rooms() -> Vec<usize> {
    match selected() { 0 => vec![1, 2], s => vec![s as usize] }
}

/// Tanlangan xona(lar)da nazorat yoqilganmi (Hammasi — ikkalasida ham)
pub fn sel_monitor() -> bool {
    let rs = sel_rooms();
    let r = rooms().lock().unwrap();
    rs.iter().all(|&i| r.monitor[i])
}

pub fn sel_exam() -> bool {
    let rs = sel_rooms();
    let r = rooms().lock().unwrap();
    rs.iter().all(|&i| r.exam[i])
}

/// "Hammaga" buyrug'idan keyin tanlangan xona(lar) holatini yangilash
pub fn note_action(action: &str) {
    let rs = sel_rooms();
    let mut r = rooms().lock().unwrap();
    let mut changed = false;
    for i in rs {
        match action {
            "on" => { r.monitor[i] = true; changed = true; }
            "off" => { r.monitor[i] = false; changed = true; }
            "exam_on" => { r.exam[i] = true; changed = true; }
            "exam_off" | "full_reset_now" => { r.exam[i] = false; changed = true; }
            _ => {}
        }
    }
    if changed { save(&r); }
}

/// Slave ro'yxatdan o'tganda: uning xonasidagi (imtihon, nazorat) holati
pub fn room_flags(ip: &str) -> (bool, bool) {
    let i = eff_room(ip) as usize;
    let r = rooms().lock().unwrap();
    (r.exam[i], r.monitor[i])
}

/// Botdagi xona tanlash qatori. `place`: "m" — bosh menyu, "c" — kompyuterlar menyusi
pub fn room_row(place: &str) -> Vec<InlineKeyboardButton> {
    let s = selected();
    (0..=2u8).map(|n| InlineKeyboardButton::callback(
        format!("{}{}", if s == n { "✅ " } else { "🏫 " }, label(n)),
        format!("room:{}:{}", n, place),
    )).collect()
}
