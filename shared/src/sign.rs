// =============================================
// BUYRUQLARNI IMZOLASH (Ed25519)
// =============================================
// - Master birinchi ishga tushganda kalit juftligini yaratadi:
//   C:\ProgramData\ClassroomControlKey\master.key (faqat Administratorlar/SYSTEM).
//   Bu papka Master o'chirilganda ham qoladi — qayta o'rnatilsa, slave'lar uni taniydi.
// - Slave'da faqat OCHIQ kalit turadi (master.pub). U bilan imzo qo'yib bo'lmaydi,
//   faqat tekshiriladi. Shuning uchun Slave.exe ni ochib ko'rgan o'quvchi ham
//   buyruq yubora olmaydi.
// - Slave ochiq kalitni masterga birinchi ulanganda eslab qoladi (keyin o'zgarmaydi).
//   Slave.exe qo'lda qayta o'rnatilsa — kalit qaytadan olinadi.
// - Har bir buyruqda: vaqt + tasodifiy nonce + usul + manzil + tana xeshi imzolanadi.
//   Vaqt oralig'i ±90 soniya, bir xil nonce ikki marta qabul qilinmaydi (qayta yuborish
//   hujumi). Slave soati master soatiga imzolangan javob orqali tenglashtiriladi.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

const WINDOW_MS: i64 = 90_000;

pub fn key_dir() -> PathBuf { PathBuf::from("C:\\ProgramData\\ClassroomControlKey") }
fn master_key_path() -> PathBuf { key_dir().join("master.key") }
fn pinned_path() -> PathBuf { crate::install_dir().join("master.pub") }

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn rand_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    if getrandom::getrandom(&mut b).is_err() {
        // juda kam uchraydi — vaqt + jarayon bilan to'ldiramiz
        let mut h = Sha256::new();
        h.update(now_ms().to_le_bytes());
        h.update(std::process::id().to_le_bytes());
        b = h.finalize()[..n.min(32)].to_vec();
    }
    hex::encode(b)
}

/// Faqat Administratorlar va SYSTEM o'qiy oladigan fayl
fn write_private(path: &std::path::Path, data: &str) -> bool {
    if let Some(d) = path.parent() { let _ = fs::create_dir_all(d); }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, data).is_err() { return false; }
    let ps = tmp.to_string_lossy().to_string();
    let _ = std::process::Command::new("icacls")
        .args([ps.as_str(), "/inheritance:r",
               "/grant:r", "*S-1-5-32-544:F", "/grant:r", "*S-1-5-18:F"])
        .creation_flags(crate::CREATE_NO_WINDOW).output();
    let _ = fs::remove_file(path);
    fs::rename(&tmp, path).is_ok()
}

/// Imzolanadigan matn
fn request_msg(ts: &str, nonce: &str, method: &str, path_q: &str, body: &[u8], name: &str, hash: &str) -> Vec<u8> {
    let bh = hex::encode(Sha256::digest(body));
    format!("CC1\n{}\n{}\n{}\n{}\n{}\n{}\n{}", ts, nonce, method.to_uppercase(), path_q, bh, name, hash).into_bytes()
}
fn reply_msg(ch: &str, body: &[u8]) -> Vec<u8> {
    format!("CCR\n{}\n{}", ch, hex::encode(Sha256::digest(body))).into_bytes()
}

// ---------------------------------------------
// MASTER: imzo qo'yish
// ---------------------------------------------
static MKEY: OnceLock<Option<SigningKey>> = OnceLock::new();

fn master_key() -> Option<&'static SigningKey> {
    MKEY.get_or_init(|| {
        if let Some(k) = fs::read_to_string(master_key_path()).ok()
            .and_then(|s| hex::decode(s.trim()).ok())
            .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok()) {
            return Some(SigningKey::from_bytes(&k));
        }
        let mut seed = [0u8; 32];
        if getrandom::getrandom(&mut seed).is_err() {
            crate::write_log("IMZO: tasodifiy son olinmadi — kalit yaratilmadi");
            return None;
        }
        if !write_private(&master_key_path(), &hex::encode(seed)) {
            crate::write_log("IMZO: kalitni saqlab bo'lmadi (master admin huquqida ishlayaptimi?)");
            return None;
        }
        crate::write_log("IMZO: yangi master kaliti yaratildi");
        Some(SigningKey::from_bytes(&seed))
    }).as_ref()
}

/// Master ishga tushganda chaqiriladi (kalitni oldindan tayyorlash)
pub fn master_init() -> bool { master_key().is_some() }

/// Ochiq kalit (hex) — slave'larga yuboriladi
pub fn master_pub_hex() -> String {
    master_key().map(|k| hex::encode(k.verifying_key().to_bytes())).unwrap_or_default()
}

/// So'rov uchun sarlavhalar: X-TS, X-Nonce, X-Sig
pub fn sign_request(method: &str, path_q: &str, body: &[u8], name: &str, hash: &str) -> Vec<(&'static str, String)> {
    let Some(k) = master_key() else { return Vec::new() };
    let ts = now_ms().to_string();
    let nonce = rand_hex(16);
    let sig = k.sign(&request_msg(&ts, &nonce, method, path_q, body, name, hash));
    vec![("X-TS", ts), ("X-Nonce", nonce), ("X-Sig", hex::encode(sig.to_bytes()))]
}

/// Ro'yxatdan o'tish javobiga imzo (slave'ning `ch` so'zi bilan — eski javobni qayta yuborib bo'lmaydi)
pub fn sign_reply(ch: &str, body: &[u8]) -> String {
    master_key().map(|k| hex::encode(k.sign(&reply_msg(ch, body)).to_bytes())).unwrap_or_default()
}

// ---------------------------------------------
// SLAVE: tekshirish
// ---------------------------------------------
static PINNED: OnceLock<Mutex<Option<VerifyingKey>>> = OnceLock::new();
static OFFSET: AtomicI64 = AtomicI64::new(0);
static NONCES: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();

// Ko'rilgan nonce'lar faylda ham saqlanadi: Slave qayta ishga tushsa ham eski buyruq qayta o'tmasin.
fn nonce_path() -> PathBuf { crate::install_dir().join("nonces.txt") }

fn nonces() -> &'static Mutex<HashMap<String, i64>> {
    NONCES.get_or_init(|| {
        let now = now_ms() + OFFSET.load(Ordering::Relaxed);
        let mut m: HashMap<String, i64> = HashMap::new();
        if let Ok(c) = fs::read_to_string(nonce_path()) {
            for line in c.lines() {
                let mut it = line.split_whitespace();
                if let (Some(n), Some(t)) = (it.next(), it.next().and_then(|t| t.parse::<i64>().ok())) {
                    if (now - t).abs() <= 2 * WINDOW_MS { m.insert(n.to_string(), t); }
                }
            }
        }
        Mutex::new(m)
    })
}

fn persist_nonce(n: &HashMap<String, i64>, nonce: &str, seen: i64) {
    use std::io::Write;
    let path = nonce_path();
    // Fayl 256 KB dan oshsa — faqat hali amal qiladiganlar bilan qayta yoziladi
    let big = fs::metadata(&path).map(|m| m.len() > 256 * 1024).unwrap_or(false);
    if big {
        let body: String = n.iter().map(|(k, v)| format!("{} {}\n", k, v)).collect();
        let tmp = path.with_extension("tmp");
        if fs::write(&tmp, body).is_ok() { let _ = fs::rename(&tmp, &path); }
        return;
    }
    if let Some(d) = path.parent() { let _ = fs::create_dir_all(d); }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {}", nonce, seen);
    }
}

fn parse_pub(h: &str) -> Option<VerifyingKey> {
    let b = hex::decode(h.trim()).ok()?;
    VerifyingKey::from_bytes(&<[u8; 32]>::try_from(b.as_slice()).ok()?).ok()
}

fn pinned() -> &'static Mutex<Option<VerifyingKey>> {
    PINNED.get_or_init(|| Mutex::new(
        fs::read_to_string(pinned_path()).ok().and_then(|s| parse_pub(&s))))
}

/// Slave qo'lda qayta o'rnatilganda: eski kalitni unutish
pub fn forget_pinned() {
    let _ = fs::remove_file(pinned_path());
    *pinned().lock().unwrap() = None;
}

/// Ro'yxatdan o'tish javobini tekshirish. Kalit hali eslanmagan bo'lsa — `pk` ni eslab qoladi.
/// Javob to'g'ri bo'lsa — soatni master'ga tenglashtiradi. true = javobga ishonsa bo'ladi.
pub fn verify_reply(ch: &str, body: &[u8], sig_hex: &str) -> bool {
    let v: serde_json::Value = match serde_json::from_slice(body) { Ok(v) => v, Err(_) => return false };
    let mut g = pinned().lock().unwrap();
    if g.is_none() {
        let Some(pk) = v["pk"].as_str().and_then(parse_pub) else {
            return false; // eski master (imzosiz)
        };
        *g = Some(pk);
        let hx = hex::encode(pk.to_bytes());
        if write_private(&pinned_path(), &hx) {
            crate::write_log(&format!("IMZO: master kaliti eslab qolindi ({}…)", &hx[..12]));
        } else {
            crate::write_log("IMZO: master kalitini faylga yozib bo'lmadi (faqat shu seansda eslanadi)");
        }
    }
    let key = g.unwrap();
    drop(g);
    let ok = hex::decode(sig_hex.trim()).ok()
        .and_then(|b| <[u8; 64]>::try_from(b.as_slice()).ok())
        .map(|b| key.verify(&reply_msg(ch, body), &Signature::from_bytes(&b)).is_ok())
        .unwrap_or(false);
    if ok {
        if let Some(t) = v["t"].as_i64() {
            OFFSET.store(t - now_ms(), Ordering::Relaxed);
        }
    }
    ok
}

/// Buyruqni tekshirish
pub fn verify_request(method: &str, path_q: &str, body: &[u8], name: &str, hash: &str,
                      ts: &str, nonce: &str, sig_hex: &str) -> Result<(), &'static str> {
    let Some(key) = *pinned().lock().unwrap() else { return Err("master kaliti hali yo'q") };
    let t: i64 = ts.parse().map_err(|_| "imzo yo'q")?;
    if nonce.len() < 16 || nonce.len() > 64 { return Err("nonce noto'g'ri"); }
    let now = now_ms() + OFFSET.load(Ordering::Relaxed);
    if (now - t).abs() > WINDOW_MS { return Err("vaqt mos emas"); }
    let sig = hex::decode(sig_hex.trim()).ok()
        .and_then(|b| <[u8; 64]>::try_from(b.as_slice()).ok())
        .map(|b| Signature::from_bytes(&b))
        .ok_or("imzo noto'g'ri")?;
    key.verify(&request_msg(ts, nonce, method, path_q, body, name, hash), &sig)
        .map_err(|_| "imzo noto'g'ri")?;
    // Bir xil so'rovni qayta yuborish (replay) — rad etiladi
    let mut n = nonces().lock().unwrap();
    n.retain(|_, &mut seen| (now - seen).abs() <= 2 * WINDOW_MS);
    if n.contains_key(nonce) { return Err("takroriy so'rov"); }
    if n.len() > 20_000 { return Err("juda ko'p so'rov"); }
    n.insert(nonce.to_string(), now);
    persist_nonce(&n, nonce, now);
    Ok(())
}
