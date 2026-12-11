// =============================================
// BOT SOZLAMALARI VA PANEL KODI
// =============================================
// - Bot tokeni va adminlar ro'yxati panelning "Sozlamalar" sahifasidan
//   o'zgartiriladi va bot.json ga saqlanadi (faqat Administratorlar/SYSTEM o'qiy oladi).
//   bot.json bo'lmasa — secrets.rs dagi qiymatlar ishlatiladi.
// - Token o'zgarsa — bot qayta ulanadi (master qayta ishga tushmaydi).
// - Panelga kirish uchun administrator kodi: tuzli SHA-256 (panel_code.json).
//   5 marta xato — 60 soniya kutish. Kod esdan chiqsa — botga /kod yuboriladi.

use super::*;
use serde::{Deserialize, Serialize};
use std::hash::{BuildHasher, Hasher};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Admin {
    pub id: u64,
    #[serde(default)]
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct BotCfg {
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub admins: Vec<Admin>,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0)
}

/// Faqat Administratorlar (S-1-5-32-544) va SYSTEM (S-1-5-18) o'qiy oladigan fayl
fn write_private(path: &std::path::Path, data: &str) -> bool {
    let _ = fs::create_dir_all(install_dir());
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, data).is_err() { return false; }
    let ps = tmp.to_string_lossy().to_string();
    let _ = std::process::Command::new("icacls")
        .args([ps.as_str(), "/inheritance:r",
               "/grant:r", "*S-1-5-32-544:F", "/grant:r", "*S-1-5-18:F"])
        .creation_flags(CREATE_NO_WINDOW).output();
    fs::rename(&tmp, path).is_ok()
}

/// Tasodifiy hex qator (OT dan kalit oladigan RandomState + vaqt + hisoblagich)
pub fn rand_hex(n64: usize) -> String {
    static CTR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut s = String::new();
    for i in 0..n64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(nanos);
        h.write_u64(CTR.fetch_add(1, std::sync::atomic::Ordering::Relaxed) ^ (i as u64));
        h.write_u32(std::process::id());
        s.push_str(&format!("{:016x}", h.finish()));
    }
    s
}

// ---------------------------------------------
// Bot sozlamalari
// ---------------------------------------------
fn cfg_path() -> std::path::PathBuf { install_dir().join("bot.json") }

static CFG: OnceLock<Mutex<BotCfg>> = OnceLock::new();
static STATUS: OnceLock<Mutex<(String, String)>> = OnceLock::new(); // (holat, @bot_nomi)
static TX: OnceLock<tokio::sync::watch::Sender<u64>> = OnceLock::new();

fn defaults() -> BotCfg {
    let token = if DEFAULT_BOT_TOKEN.contains(':') { DEFAULT_BOT_TOKEN.to_string() } else { String::new() };
    let admins = DEFAULT_ADMIN_IDS.iter().filter(|&&id| id != 0)
        .map(|&id| Admin { id, name: String::new() }).collect();
    BotCfg { token, admins }
}

fn cfg() -> &'static Mutex<BotCfg> {
    CFG.get_or_init(|| {
        let c = fs::read_to_string(cfg_path()).ok()
            .and_then(|s| serde_json::from_str::<BotCfg>(&s).ok())
            .unwrap_or_else(defaults);
        Mutex::new(c)
    })
}

fn save(c: &BotCfg) -> bool {
    write_private(&cfg_path(), &serde_json::to_string_pretty(c).unwrap_or_default())
}

fn tx() -> &'static tokio::sync::watch::Sender<u64> {
    TX.get_or_init(|| tokio::sync::watch::channel(0u64).0)
}

/// Token o'zgarganini kutish uchun
pub fn subscribe() -> tokio::sync::watch::Receiver<u64> { tx().subscribe() }

pub fn token() -> String { cfg().lock().unwrap().token.clone() }
pub fn admins() -> Vec<Admin> { cfg().lock().unwrap().admins.clone() }
pub fn admin_ids() -> Vec<u64> { cfg().lock().unwrap().admins.iter().map(|a| a.id).collect() }
pub fn is_admin(id: u64) -> bool { cfg().lock().unwrap().admins.iter().any(|a| a.id == id) }

pub fn set_status(s: &str, name: &str) {
    *STATUS.get_or_init(|| Mutex::new(Default::default())).lock().unwrap() = (s.to_string(), name.to_string());
}
pub fn status() -> (String, String) {
    STATUS.get_or_init(|| Mutex::new(Default::default())).lock().unwrap().clone()
}

/// "123456789:AAE...xyz" -> "123456789:AAE…xyz"
pub fn masked() -> String {
    let t = token();
    match t.split_once(':') {
        Some((id, rest)) if rest.is_ascii() && rest.len() > 6 =>
            format!("{}:{}…{}", id, &rest[..3], &rest[rest.len() - 3..]),
        _ if t.is_empty() => String::new(),
        _ => "…".into(),
    }
}

fn valid_token(t: &str) -> bool {
    match t.split_once(':') {
        Some((id, rest)) => !id.is_empty() && id.len() <= 15 && id.bytes().all(|b| b.is_ascii_digit())
            && rest.len() >= 30 && rest.len() <= 60
            && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        None => false,
    }
}

/// Yangi token ("" — o'chirish). Xato bo'lsa — matni.
pub fn set_token(t: &str) -> Result<String, String> {
    let t = t.trim().to_string();
    if !t.is_empty() && !valid_token(&t) {
        return Err("Token noto'g'ri ko'rinishda. Namuna: 123456789:AAE…  (BotFather bergan to'liq qator)".into());
    }
    let mut c = cfg().lock().unwrap().clone();
    if c.token == t { return Ok("Token o'zgarmadi".into()); }
    c.token = t.clone();
    if !save(&c) { return Err("Faylga yozib bo'lmadi (master admin huquqida ishlayaptimi?)".into()); }
    *cfg().lock().unwrap() = c;
    tx().send_modify(|v| *v += 1);
    write_log(if t.is_empty() { "BOT: token o'chirildi (panel)" } else { "BOT: yangi token kiritildi (panel)" });
    Ok(if t.is_empty() { "Token o'chirildi. Bot to'xtadi.".into() } else { "Token saqlandi. Bot qayta ulanmoqda…".into() })
}

pub fn add_admin(id: u64, name: &str) -> Result<String, String> {
    if id == 0 { return Err("ID noto'g'ri".into()); }
    let name: String = name.trim().chars().take(40).collect();
    let mut c = cfg().lock().unwrap().clone();
    let text = if let Some(a) = c.admins.iter_mut().find(|a| a.id == id) {
        a.name = name;
        "Admin nomi yangilandi".to_string()
    } else {
        if c.admins.len() >= 20 { return Err("Ko'pi bilan 20 ta admin".into()); }
        c.admins.push(Admin { id, name });
        "Admin qo'shildi. U botga /start yozsin.".to_string()
    };
    if !save(&c) { return Err("Faylga yozib bo'lmadi".into()); }
    *cfg().lock().unwrap() = c;
    write_log(&format!("BOT: admin qo'shildi/yangilandi: {}", id));
    Ok(text)
}

pub fn remove_admin(id: u64) -> Result<String, String> {
    let mut c = cfg().lock().unwrap().clone();
    let before = c.admins.len();
    c.admins.retain(|a| a.id != id);
    if c.admins.len() == before { return Err("Bunday admin yo'q".into()); }
    if !save(&c) { return Err("Faylga yozib bo'lmadi".into()); }
    *cfg().lock().unwrap() = c;
    write_log(&format!("BOT: admin o'chirildi: {}", id));
    Ok("Admin o'chirildi".into())
}

// ---------------------------------------------
// Panel kodi (administrator kodi)
// ---------------------------------------------
#[derive(Serialize, Deserialize)]
struct CodeFile { salt: String, hash: String }

const SESSION_IDLE: u64 = 12 * 3600;
const MAX_FAILS: u32 = 5;
const LOCK_SECS: u64 = 60;

fn code_path() -> std::path::PathBuf { install_dir().join("panel_code.json") }

static SESS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
static FAILS: OnceLock<Mutex<(u32, u64)>> = OnceLock::new(); // (xatolar, qulf tugash vaqti)

fn sess() -> &'static Mutex<HashMap<String, u64>> { SESS.get_or_init(|| Mutex::new(HashMap::new())) }
fn fails() -> &'static Mutex<(u32, u64)> { FAILS.get_or_init(|| Mutex::new((0, 0))) }

fn hash_code(salt: &str, code: &str) -> String {
    let mut h: Vec<u8> = format!("{}:{}", salt, code).into_bytes();
    for _ in 0..20_000 {
        let mut s = Sha256::new();
        s.update(salt.as_bytes());
        s.update(&h);
        h = s.finalize().to_vec();
    }
    hex::encode(h)
}

fn load_code() -> Option<CodeFile> {
    fs::read_to_string(code_path()).ok().and_then(|s| serde_json::from_str(&s).ok())
}

pub fn has_code() -> bool { load_code().is_some() }

fn check_len(code: &str) -> Result<(), String> {
    let n = code.chars().count();
    if n < 4 { return Err("Kod kamida 4 ta belgi bo'lsin".into()); }
    if n > 64 { return Err("Kod juda uzun".into()); }
    Ok(())
}

fn store_code(code: &str) -> Result<(), String> {
    check_len(code)?;
    let salt = rand_hex(2);
    let f = CodeFile { hash: hash_code(&salt, code), salt };
    if write_private(&code_path(), &serde_json::to_string(&f).unwrap_or_default()) { Ok(()) }
    else { Err("Faylga yozib bo'lmadi".into()) }
}

fn new_session() -> String {
    let s = rand_hex(2);
    sess().lock().unwrap().insert(s.clone(), now());
    s
}

/// Sessiya to'g'rimi (va vaqtini yangilash)
pub fn session_ok(s: Option<&str>) -> bool {
    let Some(s) = s.filter(|s| !s.is_empty()) else { return false };
    let t = now();
    let mut m = sess().lock().unwrap();
    m.retain(|_, last| t.saturating_sub(*last) < SESSION_IDLE);
    match m.get_mut(s) { Some(last) => { *last = t; true } None => false }
}

pub fn logout(s: &str) { sess().lock().unwrap().remove(s); }

/// Qulf qancha soniya qoldi
pub fn locked_secs() -> u64 {
    let (_, until) = *fails().lock().unwrap();
    until.saturating_sub(now())
}

/// Birinchi marta: kod o'rnatish
pub fn setup(code: &str) -> Result<String, String> {
    if has_code() { return Err("Kod allaqachon o'rnatilgan".into()); }
    store_code(code)?;
    write_log("PANEL: administrator kodi o'rnatildi");
    Ok(new_session())
}

pub fn login(code: &str) -> Result<String, String> {
    let left = locked_secs();
    if left > 0 { return Err(format!("Ko'p marta xato kiritildi. {} soniyadan keyin urinib ko'ring.", left)); }
    let Some(f) = load_code() else { return Err("Kod o'rnatilmagan".into()) };
    if hash_code(&f.salt, code) == f.hash {
        *fails().lock().unwrap() = (0, 0);
        return Ok(new_session());
    }
    let mut g = fails().lock().unwrap();
    g.0 += 1;
    write_log(&format!("PANEL: noto'g'ri kod ({}-marta)", g.0));
    if g.0 >= MAX_FAILS {
        g.0 = 0;
        g.1 = now() + LOCK_SECS;
        return Err(format!("Kod noto'g'ri. {} soniya kutish kerak.", LOCK_SECS));
    }
    Err(format!("Kod noto'g'ri. Yana {} ta urinish qoldi.", MAX_FAILS - g.0))
}

pub fn change(old: &str, new: &str) -> Result<String, String> {
    let left = locked_secs();
    if left > 0 { return Err(format!("{} soniyadan keyin urinib ko'ring", left)); }
    let Some(f) = load_code() else { return Err("Kod o'rnatilmagan".into()) };
    if hash_code(&f.salt, old) != f.hash {
        let mut g = fails().lock().unwrap();
        g.0 += 1;
        if g.0 >= MAX_FAILS { g.0 = 0; g.1 = now() + LOCK_SECS; }
        return Err("Eski kod noto'g'ri".into());
    }
    store_code(new)?;
    write_log("PANEL: administrator kodi o'zgartirildi");
    Ok("Kod o'zgartirildi".into())
}

/// Botdan /kod: kodni o'chirish (keyingi ochilishda yangisi o'rnatiladi), hamma sessiyalar yopiladi
pub fn reset_code() -> bool {
    sess().lock().unwrap().clear();
    *fails().lock().unwrap() = (0, 0);
    let ok = fs::remove_file(code_path()).is_ok() || !code_path().exists();
    write_log("PANEL: administrator kodi bot orqali o'chirildi");
    ok
}
