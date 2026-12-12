// =============================================
// KUTILAYOTGAN SLAVE YANGILANISHI
// =============================================
// Slave.exe yuborilganda master uni saqlab qo'yadi (slave_pending.exe).
// Har bir slave 30 soniyada ro'yxatdan o'tganda o'z Slave.exe xeshini ("ver")
// yuboradi. Xesh yangisiga teng bo'lmasa — master unga yangilanishni yuboradi.
// Shunday qilib o'sha paytda o'chiq bo'lgan kompyuterlar yonganda o'zi yangilanadi.
// Bitta kompyuterga ko'pi bilan 5 daqiqada bir marta urinadi.

use super::*;

const RETRY_SECS: u64 = 300;

struct Pending {
    hash: String,
    bytes: warp::hyper::body::Bytes,
    tried: HashMap<String, u64>,
}

static P: OnceLock<Mutex<Option<Pending>>> = OnceLock::new();

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0)
}
fn exe_path() -> std::path::PathBuf { install_dir().join("slave_pending.exe") }

/// Kutilayotgan yangilanish shuncha kundan keyin eskirgan hisoblanadi va o'chiriladi
/// (aks holda keyinroq qo'lda o'rnatilgan yangi Slave'ni eski nusxa bilan almashtirib yuborardi).
const MAX_AGE_DAYS: u64 = 14;

fn age_days() -> Option<u64> {
    fs::metadata(exe_path()).ok()?.modified().ok()?
        .elapsed().ok().map(|d| d.as_secs() / 86_400)
}

fn cell() -> &'static Mutex<Option<Pending>> {
    P.get_or_init(|| {
        if let Some(d) = age_days() {
            if d >= MAX_AGE_DAYS {
                let _ = fs::remove_file(exe_path());
                write_log(&format!("Kutilayotgan yangilanish eskirgan ({} kun) — o'chirildi", d));
            }
        }
        let p = fs::read(exe_path()).ok().filter(|b| b.len() > 1024).map(|b| {
            let mut h = Sha256::new();
            h.update(&b);
            Pending { hash: hex::encode(h.finalize()), bytes: b.into(), tried: HashMap::new() }
        });
        Mutex::new(p)
    })
}

/// Master ishga tushganda: saqlangan yangilanishni yuklab qo'yish
pub fn init() { let _ = cell(); }

/// Yangi Slave.exe yuborildi. `pushing` — hozir to'g'ridan-to'g'ri yuborilayotgan IP'lar
/// (ularga 5 daqiqa qayta urinmaymiz).
pub fn set(bytes: &warp::hyper::body::Bytes, hash: &str, pushing: &[String]) {
    let _ = fs::create_dir_all(install_dir());
    let _ = fs::write(exe_path(), &bytes[..]);
    let t = now();
    let tried = pushing.iter().map(|ip| (ip.clone(), t)).collect();
    *cell().lock().unwrap() = Some(Pending { hash: hash.to_string(), bytes: bytes.clone(), tried });
}

/// To'g'ridan-to'g'ri yuborish yetib bormagan kompyuterlar: keyingi ulanishda darhol yuboriladi
pub fn retry_now(ips: &[String]) {
    if let Some(p) = cell().lock().unwrap().as_mut() {
        for ip in ips { p.tried.remove(ip); }
    }
}

/// Ro'yxatdan o'tishda chaqiriladi. Slave eski bo'lsa — yangilanishni yuboradi.
pub fn check(ip: &str, ver: Option<&str>, secret: &str) {
    if ip == rooms::master() { return; }
    let (hash, bytes) = {
        let mut g = cell().lock().unwrap();
        let Some(p) = g.as_mut() else { return };
        if ver.map(|v| v.eq_ignore_ascii_case(&p.hash)).unwrap_or(false) {
            p.tried.remove(ip);
            return;
        }
        let t = now();
        if p.tried.get(ip).map(|&last| t.saturating_sub(last) < RETRY_SECS).unwrap_or(false) {
            return;
        }
        p.tried.insert(ip.to_string(), t);
        (p.hash.clone(), p.bytes.clone())
    };
    let (ip, sec) = (ip.to_string(), secret.to_string());
    tokio::spawn(async move {
        let ok = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120)).build().unwrap()
            .post(format!("http://{}:{}/update", ip, MASTER_PORT))
            .header("X-Secret", &sec).header("X-Hash", &hash)
            .body(bytes).ssend().await
            .map(|r| r.status().is_success()).unwrap_or(false);
        write_log(&format!("KECHIKKAN YANGILANISH: {} — {}", ip, if ok { "yuborildi" } else { "yetib bormadi" }));
        if ok { events::add(&ip, "yangilash", "📥 Slave yangilandi (yonganidan keyin)"); }
    });
}
