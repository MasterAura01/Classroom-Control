use std::path::PathBuf;
pub mod sign;
use std::fs;
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use sysinfo::System;
use tokio::time::{sleep, Duration};
use serde::{Deserialize, Serialize};

use windows::Win32::Foundation::{CloseHandle, HWND, HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eRender, eConsole};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Com::{CoInitializeEx, CoCreateInstance, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::BlockInput;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, ShowWindow, SW_MINIMIZE, IsWindowVisible,
    MessageBoxW, MB_OK, MB_ICONWARNING, MB_SYSTEMMODAL,
    MB_YESNOCANCEL, MB_ICONQUESTION, MB_TOPMOST, MB_SETFOREGROUND, IDYES, IDNO,
    SetWindowsHookExW, UnhookWindowsHookEx, CallNextHookEx, GetMessageW, PostThreadMessageW,
    SetTimer, HHOOK, MSG, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_QUIT, WM_TIMER,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_NAME_WIN32,
    GetCurrentThreadId,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::{
    OpenInputDesktop, CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
};
use windows::core::PCWSTR;

pub const CREATE_NO_WINDOW: u32 = 0x08000000;
pub const MASTER_PORT: u16 = 8080;
pub const SLAVE_PORT: u16 = 8082;
pub const HELPER_PORT: u16 = 8083; // SlaveHelper — faqat localhost (GUI operatsiyalar)

// =============================================
// MASTER IP DISCOVERY (UDP broadcast + multicast)
// =============================================
pub const DISCOVERY_PORT: u16 = 8081;
pub const MULTICAST_ADDR: &str = "239.255.67.67"; // Classroom Control multicast guruhi

/// Master IP'sini broadcast VA multicast orqali e'lon qiladi.
/// Ikkalasi ham yuboriladi — broadcast mahalliy subnet uchun, multicast router orqali ham o'tadi.
pub fn broadcast_master_ip() -> Result<String, String> {
    use std::net::UdpSocket;

    let my_ip = local_ip_address::local_ip()
        .map(|ip| ip.to_string())
        .map_err(|e| format!("IP aniqlanmadi: {}", e))?;

    let socket = UdpSocket::bind("0.0.0.0:0")
        .map_err(|e| format!("Socket: {}", e))?;
    socket.set_broadcast(true)
        .map_err(|e| format!("Broadcast: {}", e))?;

    let msg = format!("CLASSROOM_MASTER_IP={}", my_ip);

    // 1) Broadcast — mahalliy subnet uchun
    let _ = socket.send_to(msg.as_bytes(), format!("255.255.255.255:{}", DISCOVERY_PORT));

    // 2) Multicast — router orqali ham o'tadi
    let _ = socket.send_to(msg.as_bytes(), format!("{}:{}", MULTICAST_ADDR, DISCOVERY_PORT));

    Ok(my_ip)
}

/// Master'ni topish: broadcast VA multicast ikkalasini ham tinglaydi.
/// Uzluksiz ishlaydi — master qachon yonsa ham topadi.
pub async fn discover_master_ip(secs: u64) -> Option<String> {
    use tokio::net::UdpSocket;
    use tokio::time::{timeout, Duration};

    let socket = match UdpSocket::bind(format!("0.0.0.0:{}", DISCOVERY_PORT)).await {
        Ok(s) => s,
        Err(e) => {
            write_log(&format!("Discovery bind xato: {}", e));
            return None;
        }
    };

    // Multicast guruhiga qo'shilish
    let mcast: std::net::Ipv4Addr = MULTICAST_ADDR.parse().unwrap();
    let any = std::net::Ipv4Addr::UNSPECIFIED;
    if let Err(e) = socket.join_multicast_v4(mcast, any) {
        write_log(&format!("Multicast join xato: {} (broadcast bilan davom etiladi)", e));
    }

    let mut buf = [0u8; 256];
    let result = timeout(Duration::from_secs(secs), socket.recv_from(&mut buf)).await;

    match result {
        Ok(Ok((n, _))) => {
            let msg = String::from_utf8_lossy(&buf[..n]);
            if let Some(ip) = msg.strip_prefix("CLASSROOM_MASTER_IP=") {
                return Some(ip.trim().to_string());
            }
        }
        Ok(Err(e)) => write_log(&format!("Discovery recv xato: {}", e)),
        Err(_) => write_log(&format!("Discovery timeout ({}s)", secs)),
    }
    None
}


// =============================================
// COMPILE-TIME CONFIG (embedded)
// Build: 2026-12-10 00:34
// =============================================
include!("secrets.rs");




// =============================================
// FAYL YO'LLARI
// =============================================
pub fn install_dir() -> PathBuf { PathBuf::from("C:\\ProgramData\\ClassroomControl") }
pub fn whitelist_path() -> PathBuf { install_dir().join("whitelist.txt") }
pub fn log_path() -> PathBuf { install_dir().join("control.log") }

// =============================================
// LOGGING (thread-safe + rotation)
// =============================================
static LOG_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

pub fn write_log(msg: &str) {
    let _ = fs::create_dir_all(install_dir());
    let mutex = LOG_MUTEX.get_or_init(|| Mutex::new(()));
    let _guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    
    let path = log_path();
    
    // 10 MB rotation
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > 10 * 1024 * 1024 {
            let old = install_dir().join("control.log.old");
            let _ = fs::remove_file(&old);
            for _ in 0..3 {
                if fs::rename(&path, &old).is_ok() { break; }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    
    let line = format!("[{}] {}\n", chrono::Local::now().format("%H:%M:%S"), msg);
    let _ = fs::OpenOptions::new().create(true).append(true).open(&path)
        .and_then(|mut f| f.write_all(line.as_bytes()));
}

// =============================================
// UTILS
// =============================================
pub fn is_admin() -> bool {
    std::process::Command::new("powershell")
        .args(["-NoProfile","-Command",
        "([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)"])
        .creation_flags(CREATE_NO_WINDOW).output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_lowercase() == "true")
        .unwrap_or(false)
}

pub fn get_mac_address() -> String {
    if let Ok(out) = std::process::Command::new("getmac")
        .args(["/fo", "csv", "/nh"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        let s = String::from_utf8_lossy(&out.stdout);
        for line in s.lines() {
            let l = line.trim();
            if l.is_empty() || l.contains("disconnected") || l.starts_with("\"N/A\"") {
                continue;
            }
            if let Some(mac) = l.trim_start_matches('"').split('"').next() {
                if mac.len() >= 17 {
                    return mac.replace('-', ":");
                }
            }
        }
    }
    "00:00:00:00:00:00".to_string()
}

pub fn pc_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "UNKNOWN".into())
}

// =============================================
// EXE CACHE (find_exe tezligi uchun)
// =============================================

pub fn find_exe(names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(out) = std::process::Command::new("where")
            .arg(name)
            .creation_flags(CREATE_NO_WINDOW).output()
        {
            let s = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = s.lines().next() {
                let p = line.trim();
                if !p.is_empty() && std::path::Path::new(p).exists() {
                    return Some(p.to_string());
                }
            }
        }
        for base in ["C:\\Program Files", "C:\\Program Files (x86)"] {
            if let Ok(entries) = fs::read_dir(base) {
                for e in entries.flatten() {
                    let candidate = e.path().join(name);
                    if candidate.exists() {
                        return Some(candidate.to_string_lossy().into_owned());
                    }
                    if let Ok(sub) = fs::read_dir(e.path()) {
                        for s in sub.flatten() {
                            let c2 = s.path().join(name);
                            if c2.exists() {
                                return Some(c2.to_string_lossy().into_owned());
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

// =============================================
// SYSTEM PROCESSES
// =============================================
pub fn system_processes() -> Vec<&'static str> {
    vec![
        "system","smss.exe","csrss.exe","wininit.exe","winlogon.exe",
        "services.exe","lsass.exe","svchost.exe","fontdrvhost.exe",
        "dwm.exe","explorer.exe","taskhostw.exe","sihost.exe",
        "ctfmon.exe","conhost.exe","runtimebroker.exe",
        "shellexperiencehost.exe","startmenuexperiencehost.exe",
        "searchui.exe","searchhost.exe","searchapp.exe",
        "textinputhost.exe","applicationframehost.exe",
        "dllhost.exe","msmpeng.exe","securityhealthservice.exe",
        "nissrv.exe","registry","memory compression",
        "audiodg.exe","spoolsv.exe",
        "wudfhost.exe","wmiprvse.exe","useroobebroker.exe",
        "logonui.exe","userinit.exe","backgroundtaskhost.exe",
        "master.exe","slave.exe","slave_new.exe","slavehelper.exe",
        // powershell.exe / cmd.exe / taskmgr.exe bu yerda YO'Q: o'quvchi ular orqali
        // nazoratni aylanib o'tardi. Dasturning o'zi chaqirganlari "bola jarayon"
        // sifatida monitor_processes da baribir o'tkazib yuboriladi.
        "reg.exe","schtasks.exe",
        "taskkill.exe","shutdown.exe","msg.exe","ipconfig.exe",
        "powercfg.exe","nircmd.exe","getmac.exe","where.exe",
        "securityhealthsystray.exe","searchindexer.exe",
        "lockapp.exe","smartscreen.exe","systemsettings.exe",
        "windowsinternal.composableshell.experiences.textinput.inputapp.exe",
    ]
}

pub fn load_whitelist() -> HashSet<String> {
    let mut set: HashSet<String> = system_processes().iter().map(|s| s.to_string()).collect();
    if let Ok(c) = fs::read_to_string(whitelist_path()) {
        for line in c.lines() {
            let l = line.trim().to_lowercase();
            if !l.is_empty() && !l.starts_with('#') { set.insert(l); }
        }
    }
    set
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct PersistentState {
    pub exam: bool,
    pub volume: u8,
    pub sleep: bool,
    pub monitor: bool,
}

pub fn state_path() -> PathBuf { install_dir().join("state.json") }

pub fn load_state() -> PersistentState {
    let mut s: PersistentState = fs::read_to_string(state_path()).ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default();
    if s.volume == 0 { s.volume = 100; }
    s
}

pub fn save_state(s: &PersistentState) {
    let _ = fs::create_dir_all(install_dir());
    if let Ok(json) = serde_json::to_string_pretty(s) {
        // Avval vaqtinchalik faylga, keyin almashtirish: elektr o'chsa state.json buzilmaydi
        let tmp = state_path().with_extension("json.tmp");
        if fs::write(&tmp, &json).is_ok() && fs::rename(&tmp, state_path()).is_err() {
            let _ = fs::write(state_path(), json);
        }
    }
}
/// Xuddi shu joydan (install_dir) ishlayotgan BOSHQA nusxa bormi?
/// O'zimizni (PID) va boshqa papkadan ishlayotgan o'rnatuvchini hisobga olmaymiz.
/// Bir nechta Windows hisobi bir vaqtda ochiq bo'lsa ("Сменить пользователя"):
/// har bir hisob — alohida sessiya. Dastur bitta nusxada ishlaydi va u
/// EKRAN OLDIDAGI (faol) sessiyada bo'lishi kerak — aks holda klaviatura bloki,
/// imtihon nazorati, "qaysi xonada?" oynasi orqa fondagi hisobga ta'sir qiladi.
///
/// Qoida:
///   - boshqa nusxa orqa fondagi sessiyada, biz faol sessiyada — uni yopamiz, o'rnini olamiz;
///   - boshqa nusxa faol sessiyada (biz orqa fonda) — biz chiqamiz;
///   - ikkalasi bir sessiyada — eskisi qoladi, yangisi chiqadi.
/// Qaytaradi: true — biz chiqishimiz kerak.
pub fn resolve_instances(exe_name: &str) -> bool {
    let me_pid = sysinfo::get_current_pid().ok();
    let my_path = std::env::current_exe().ok()
        .map(|p| p.to_string_lossy().to_lowercase());
    let target = exe_name.to_lowercase();
    let active = unsafe { WTSGetActiveConsoleSessionId() };
    let mut sys = System::new();
    sys.refresh_processes();

    let my_sess = me_pid.and_then(|p| session_of(usize::from(p) as u32));
    let my_key = (
        me_pid.and_then(|p| sys.process(p)).map(|p| p.start_time()).unwrap_or(u64::MAX),
        me_pid.map(usize::from).unwrap_or(usize::MAX),
    );

    let mut to_kill: Vec<sysinfo::Pid> = Vec::new();
    for (pid, p) in sys.processes() {
        if Some(*pid) == me_pid { continue; }
        if p.name().to_lowercase() != target { continue; }
        // Boshqaruv oynasini ochuvchi yordamchi jarayonlar (--panel) hisobga olinmaydi
        if p.cmd().iter().any(|a| a.starts_with("--panel")) { continue; }
        let same_exe = match (&my_path, p.exe()) {
            (Some(mp), Some(pe)) => pe.to_string_lossy().to_lowercase() == *mp,
            _ => true,
        };
        if !same_exe { continue; }

        let sess = session_of(usize::from(*pid) as u32);
        if sess == my_sess {
            // bir sessiyada ikkita — eskisi qoladi
            if (p.start_time(), usize::from(*pid)) < my_key {
                return true; // jimgina — qo'riqchi har daqiqada shu yerga keladi
            }
            continue; // u yangiroq — o'zi chiqadi
        }
        if my_sess == Some(active) {
            to_kill.push(*pid);
        } else {
            return true; // ekrandagi sessiyada boshqa nusxa bor
        }
    }

    if !to_kill.is_empty() {
        for pid in &to_kill {
            if let Some(p) = sys.process(*pid) {
                let _ = p.kill();
                write_log(&format!("{}: orqa fondagi sessiyadagi nusxa (PID {}) yopildi — endi ekrandagi hisobda ishlayman",
                    exe_name, pid));
            }
        }
        // Eski nusxa to'liq yopilib, port (8080) bo'shashini kutamiz
        for _ in 0..30 {
            sys.refresh_processes();
            if to_kill.iter().all(|p| sys.process(*p).is_none()) { break; }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
    false
}

/// Avtoishga tushirish vazifasi: Windows'ga KIM kirsa ham (o'qituvchi yoki o'quvchi hisobi)
/// dastur o'sha foydalanuvchi nomidan, eng yuqori huquq bilan ishga tushadi.
/// Shuningdek: batareyada ham ishlaydi, 72 soatlik cheklov yo'q, ikkinchi nusxa ochilmaydi.
pub fn install_task(task_name: &str, target: &std::path::Path) {
    // S-1-5-32-545 = "Users" guruhi (barcha hisoblar unga kiradi; nomi tilga bog'liq emas)
    // QO'RIQCHI: kirgandan keyin har 1 daqiqada qayta ishga tushirishga urinadi —
    // o'quvchi Task Manager'dan yopsa ham, 1 daqiqada qaytadi (ishlab turgan bo'lsa,
    // yangi nusxa darhol, jimgina chiqib ketadi).
    // Ishga tushish: (1) hisobga kirganda; (2) hisobga QAYTILGANDA ("Сменить пользователя"
    // bilan qaytish — ConsoleConnect). Nusxalarni dasturning o'zi tartibga soladi
    // (resolve_instances), shuning uchun vazifa parallel nusxaga ruxsat beradi.
    let script = format!(
        "$a = New-ScheduledTaskAction -Execute '{exe}'; \
         $t1 = New-ScheduledTaskTrigger -AtLogOn; \
         try {{ $t1.Repetition = (New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Minutes 1)).Repetition }} catch {{ }}; \
         try {{ \
           $c = Get-CimClass -Namespace ROOT\\Microsoft\\Windows\\TaskScheduler -ClassName MSFT_TaskSessionStateChangeTrigger; \
           $t2 = New-CimInstance -CimClass $c -ClientOnly -Property @{{ StateChange = 1; Enabled = $true }}; \
           $tr = @($t1, $t2) \
         }} catch {{ $tr = @($t1) }}; \
         $p = New-ScheduledTaskPrincipal -GroupId 'S-1-5-32-545' -RunLevel Highest; \
         $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries \
              -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances Parallel; \
         Register-ScheduledTask -TaskName '{name}' -Action $a -Trigger $tr -Principal $p -Settings $s \
              -Force -ErrorAction Stop | Out-Null",
        exe = target.display(), name = task_name);
    match std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW).output()
    {
        Ok(o) if o.status.success() =>
            write_log(&format!("Vazifa yaratildi: {} (barcha hisoblar, hisobga qaytilganda ham, batareyada ham, vaqt cheklovsiz)", task_name)),
        Ok(o) => write_log(&format!("XATO: vazifa yaratilmadi ({}): {}", task_name,
            String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => write_log(&format!("XATO: powershell: {}", e)),
    }

    // Navbatda qotib qolgan eski ishga tushirish bo'lsa — to'xtatib, qaytadan
    let _ = std::process::Command::new("schtasks").args(["/end", "/tn", task_name])
        .creation_flags(CREATE_NO_WINDOW).output();
    let _ = std::process::Command::new("schtasks").args(["/run", "/tn", task_name])
        .creation_flags(CREATE_NO_WINDOW).output();
}

/// Slave Service uchun — SYSTEM sifatida, kompyuter yonganda (AtStartup)
/// Win+L qilsangiz ham, hisob almashtirsangiz ham, doimo ishlaydi.
pub fn install_task_system(task_name: &str, target: &std::path::Path) {
    let script = format!(
        "$a = New-ScheduledTaskAction -Execute '{exe}'; \
         $t = New-ScheduledTaskTrigger -AtStartup; \
         try {{ $t.Repetition = (New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Minutes 1)).Repetition }} catch {{ }}; \
         $p = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest; \
         $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries \
              -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 \
              -RestartInterval (New-TimeSpan -Minutes 1); \
         Register-ScheduledTask -TaskName '{name}' -Action $a -Trigger $t -Principal $p -Settings $s \
              -Force -ErrorAction Stop | Out-Null",
        exe = target.display(), name = task_name);
    match std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW).output()
    {
        Ok(o) if o.status.success() =>
            write_log(&format!("SYSTEM vazifa yaratildi: {}", task_name)),
        Ok(o) => write_log(&format!("XATO: SYSTEM vazifa yaratilmadi ({}): {}", task_name,
            String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => write_log(&format!("XATO: powershell: {}", e)),
    }
    let _ = std::process::Command::new("schtasks").args(["/end", "/tn", task_name])
        .creation_flags(CREATE_NO_WINDOW).output();
    let _ = std::process::Command::new("schtasks").args(["/run", "/tn", task_name])
        .creation_flags(CREATE_NO_WINDOW).output();
}

/// Helper uchun — foydalanuvchi sessiyasida, hisobga kirganda va qaytganda.
/// Screenshot, mute, block_input kabi GUI operatsiyalar uchun.
pub fn install_helper_task(task_name: &str, target: &std::path::Path) {
    let script = format!(
        "$a = New-ScheduledTaskAction -Execute '{exe}'; \
         $t1 = New-ScheduledTaskTrigger -AtLogOn; \
         try {{ $t1.Repetition = (New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Minutes 1)).Repetition }} catch {{ }}; \
         try {{ \
           $c = Get-CimClass -Namespace ROOT\\Microsoft\\Windows\\TaskScheduler -ClassName MSFT_TaskSessionStateChangeTrigger; \
           $t2 = New-CimInstance -CimClass $c -ClientOnly -Property @{{ StateChange = 1; Enabled = $true }}; \
           $tr = @($t1, $t2) \
         }} catch {{ $tr = @($t1) }}; \
         $p = New-ScheduledTaskPrincipal -GroupId 'S-1-5-32-545' -RunLevel Highest; \
         $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries \
              -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances Parallel; \
         Register-ScheduledTask -TaskName '{name}' -Action $a -Trigger $tr -Principal $p -Settings $s \
              -Force -ErrorAction Stop | Out-Null",
        exe = target.display(), name = task_name);
    match std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW).output()
    {
        Ok(o) if o.status.success() =>
            write_log(&format!("Helper vazifa yaratildi: {}", task_name)),
        Ok(o) => write_log(&format!("XATO: Helper vazifa yaratilmadi ({}): {}", task_name,
            String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => write_log(&format!("XATO: powershell: {}", e)),
    }
    let _ = std::process::Command::new("schtasks").args(["/end", "/tn", task_name])
        .creation_flags(CREATE_NO_WINDOW).output();
    // Eski nusxa to'liq yopilishini kutamiz — aks holda yangisi "allaqachon ishlayapti" deb darhol chiqib ketadi
    let _ = std::process::Command::new("taskkill").args(["/F", "/IM", "SlaveHelper.exe"])
        .creation_flags(CREATE_NO_WINDOW).output();
    std::thread::sleep(std::time::Duration::from_millis(2000));
    let _ = std::process::Command::new("schtasks").args(["/run", "/tn", task_name])
        .creation_flags(CREATE_NO_WINDOW).output();
}

/// O'rnatish: eski ishlab turgan nusxani to'xtatib, faylni ustiga yozish.
/// Muvaffaqiyatsiz bo'lsa log + ekranga xabar.
/// O'rnatilgandan keyin eski o'rnatuvchi nusxalarni o'chiradi:
/// ishga tushirilgan fayl va C:\Users\*\Downloads, Desktop (va "Telegram Desktop") dagi
/// shu nomli eski .exe lar. O'tkazib yuboriladi: o'rnatish papkasi, `target\` (dasturchi
/// yig'ish papkasi) va flesh/olinadigan disk (boshqa kompyuterlarga o'rnatish uchun kerak).
pub fn cleanup_installers(launched: &std::path::Path, exe_name: &str) {
    let base = exe_name.trim_end_matches(".exe").to_lowercase(); // "master" | "slave"
    let name_ok = |f: &str| {
        let f = f.to_lowercase();
        f.ends_with(".exe") && !f.contains("helper")
            && (f == format!("{}.exe", base) || f.starts_with(&format!("{} (", base))
                || f.starts_with(&format!("{}_", base)) || f.starts_with(&format!("{}-", base)))
    };
    let skip = |p: &std::path::Path| {
        let s = p.to_string_lossy().to_lowercase();
        if s.starts_with(&install_dir().to_string_lossy().to_lowercase()) { return true; }
        if s.contains("\\target\\") { return true; }
        // Olinadigan disk (fleshka) — tegmaymiz
        if let Some(d) = s.get(..3).filter(|d| d.ends_with(":\\")) {
            let w: Vec<u16> = d.encode_utf16().chain(std::iter::once(0)).collect();
            let t = unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(w.as_ptr())) };
            if t != 3 { return true; } // 3 = DRIVE_FIXED (oddiy qattiq disk)
        } else { return true; } // tarmoq yo'li va h.k.
        false
    };
    let mut found: Vec<PathBuf> = Vec::new();
    if launched.file_name().and_then(|n| n.to_str()).map(|n| name_ok(n)).unwrap_or(false) {
        found.push(launched.to_path_buf());
    }
    if let Ok(users) = fs::read_dir("C:\\Users") {
        for u in users.flatten() {
            for sub in ["Downloads", "Desktop", "Downloads\\Telegram Desktop", "OneDrive\\Desktop"] {
                if let Ok(rd) = fs::read_dir(u.path().join(sub)) {
                    for e in rd.flatten() {
                        let p = e.path();
                        let big = e.metadata().map(|m| m.is_file() && m.len() > 500_000).unwrap_or(false);
                        if big && p.file_name().and_then(|n| n.to_str()).map(|n| name_ok(n)).unwrap_or(false)
                            && !found.iter().any(|x| x.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy())) {
                            found.push(p);
                        }
                    }
                }
            }
        }
    }
    for p in found {
        if skip(&p) { continue; }
        let same = p.to_string_lossy().eq_ignore_ascii_case(&launched.to_string_lossy());
        if !same && fs::remove_file(&p).is_ok() {
            write_log(&format!("Eski o'rnatuvchi o'chirildi: {}", p.display()));
            continue;
        }
        // Ishlab turgan fayl o'zini o'chira olmaydi — jarayon tugagach o'chiriladi
        let _ = std::process::Command::new("cmd")
            .args(["/C", &format!("ping -n 4 127.0.0.1 >nul & del /F /Q \"{}\"", p.display())])
            .creation_flags(CREATE_NO_WINDOW).spawn();
        write_log(&format!("Eski o'rnatuvchi o'chiriladi: {}", p.display()));
    }
}

pub fn install_copy(exe: &std::path::Path, target: &std::path::Path, exe_name: &str) -> bool {
    let _ = fs::create_dir_all(install_dir());
    let my_pid = std::process::id();
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/IM", exe_name, "/FI", &format!("PID ne {}", my_pid)])
        .creation_flags(CREATE_NO_WINDOW).output();

    let mut last_err = String::new();
    for _ in 0..10 {
        match fs::copy(exe, target) {
            Ok(_) => {
                write_log(&format!("O'rnatildi: {} -> {}", exe.display(), target.display()));
                return true;
            }
            Err(e) => {
                last_err = e.to_string();
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    write_log(&format!("XATO: {} yangilanmadi: {}", target.display(), last_err));
    let text: Vec<u16> = format!(
        "{} yangilanmadi — eski nusxa band.\n\nKompyuterni qayta yoqing va dasturni yana ishga tushiring.\n\n{}",
        exe_name, last_err)
        .encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "Classroom Control".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(HWND(0 as _), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONWARNING | MB_SYSTEMMODAL);
    }
    false
}
/// Oddiy ogohlantirish oynasi (foydalanuvchiga xabar)
pub fn message_box(text: &str) {
    let t: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "Classroom Control".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(HWND(0 as _), PCWSTR(t.as_ptr()), PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONWARNING | MB_SYSTEMMODAL);
    }
}

// =============================================
// HODISALAR: "Parta 4 — Roblox yopildi" (slave -> master -> panel/bot)
// =============================================
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Event {
    /// unix vaqt (soniya)
    pub t: u64,
    /// taqiq | blok | niqob | imtihon | ...
    pub kind: String,
    pub text: String,
}

static EVENTS: OnceLock<Mutex<Vec<Event>>> = OnceLock::new();
static EVENT_LAST: OnceLock<Mutex<std::collections::HashMap<String, u64>>> = OnceLock::new();

fn events_q() -> &'static Mutex<Vec<Event>> { EVENTS.get_or_init(|| Mutex::new(Vec::new())) }

/// Hodisa qo'shish. Bir xil hodisa 60 soniyada bir martadan ko'p yozilmaydi
/// (o'quvchi o'yinni qayta-qayta ochsa, ro'yxat to'lib ketmasin).
pub fn push_event(kind: &str, text: &str) {
    let now = now_secs();
    let key = format!("{}|{}", kind, text);
    {
        let mut last = EVENT_LAST.get_or_init(|| Mutex::new(std::collections::HashMap::new())).lock().unwrap();
        if let Some(t) = last.get(&key) { if now.saturating_sub(*t) < 60 { return; } }
        if last.len() > 500 { last.clear(); }
        last.insert(key, now);
    }
    let mut q = events_q().lock().unwrap();
    q.push(Event { t: now, kind: kind.to_string(), text: text.to_string() });
    if q.len() > 200 { let n = q.len() - 200; q.drain(0..n); }
}

/// Navbatdagi hodisalarni olish (master'ga yuborish uchun)
pub fn take_events() -> Vec<Event> { std::mem::take(&mut *events_q().lock().unwrap()) }

/// Yuborilmagan hodisalarni navbatga qaytarish
pub fn return_events(mut v: Vec<Event>) {
    let mut q = events_q().lock().unwrap();
    v.append(&mut q);
    if v.len() > 200 { let n = v.len() - 200; v.drain(0..n); }
    *q = v;
}

/// Dastur qaysi taqiq toifasiga kiradi (masalan "🎮 O'yinlar")
pub fn category_title(name: &str) -> Option<&'static str> {
    BLOCK_CATEGORIES.iter().find(|(_, _, items)| items.iter().any(|e|
        if e.ends_with(".exe") { name == *e } else { name.contains(e) }
    )).map(|(_, t, _)| *t)
}

/// Klaviatura bloki hozir qo'yilganmi
pub fn input_block_active() -> bool { block_flag_path().exists() }

/// "roblox_player.exe" -> "Roblox_player"
pub fn short_name(name: &str) -> String {
    let s = name.strip_suffix(".exe").unwrap_or(name);
    let mut c = s.chars();
    match c.next() { Some(f) => f.to_uppercase().collect::<String>() + c.as_str(), None => String::new() }
}

// =============================================
// NAZORAT HOLATINI ESLAB QOLISH
// =============================================
// Master o'chiq bo'lsa ham (o'qituvchi kelmagan kun) kompyuter qayta yoqilganda
// nazorat oxirgi holatida ishlayveradi. Master ulanganda uning holati ustun.
fn monitor_flag_path() -> PathBuf { install_dir().join("monitor.flag") }

pub fn save_monitor_flag(on: bool) {
    if on {
        let _ = fs::create_dir_all(install_dir());
        let _ = fs::write(monitor_flag_path(), "1");
    } else {
        let _ = fs::remove_file(monitor_flag_path());
    }
}

pub fn load_monitor_flag() -> bool { monitor_flag_path().exists() }

// =============================================
// KLAVIATURA BLOKINI ESLAB QOLISH
// =============================================
// Kompyuter qayta yoqilsa, Slave yangilansa yoki hisob almashsa — blok qayta tushadi.
// Ehtiyot: 3 soatdan eski blok qo'yilmaydi (o'qituvchi yechishni unutgan bo'lsa).

const BLOCK_MAX_SECS: u64 = 3 * 3600;

fn block_flag_path() -> PathBuf { install_dir().join("input_block.flag") }

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0)
}

pub fn save_block_flag(on: bool) {
    if on {
        let _ = fs::create_dir_all(install_dir());
        let _ = fs::write(block_flag_path(), now_secs().to_string());
    } else {
        let _ = fs::remove_file(block_flag_path());
    }
}

/// Dastur ishga tushganda: blok eslab qolingan bo'lsa — qayta qo'yamiz
pub fn restore_input_block() {
    let Ok(t) = fs::read_to_string(block_flag_path()) else { return };
    let since = t.trim().parse::<u64>().unwrap_or(0);
    if now_secs().saturating_sub(since) > BLOCK_MAX_SECS {
        let _ = fs::remove_file(block_flag_path());
        write_log("Klaviatura bloki 3 soatdan eski — qo'yilmadi");
        return;
    }
    write_log("Klaviatura bloki tiklandi (qayta ishga tushishdan oldin yoqilgan edi)");
    let _ = block_input_permanent();
}

// =============================================
// O'QITUVCHIDAN XABAR (ekranda)
// =============================================
pub fn show_teacher_message(text: &str) {
    let t: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "O'qituvchidan xabar".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(HWND(0 as _), PCWSTR(t.as_ptr()), PCWSTR(title.as_ptr()),
            MB_OK | windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION
                | MB_TOPMOST | MB_SETFOREGROUND | MB_SYSTEMMODAL);
    }
    write_log("Xabar ko'rsatildi");
}

// =============================================
// KOMPYUTER RAQAMI: butun ekranda katta yozuv (o'qituvchi qaysi kompyuter ekanini ko'radi)
// =============================================
static BIG_TEXT: Mutex<String> = Mutex::new(String::new());

unsafe extern "system" fn big_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::Graphics::Gdi as gdi;
    use windows::Win32::UI::WindowsAndMessaging as wm;
    match msg {
        wm::WM_PAINT => {
            let mut ps = gdi::PAINTSTRUCT::default();
            let dc = gdi::BeginPaint(hwnd, &mut ps);
            let mut rc = windows::Win32::Foundation::RECT::default();
            let _ = wm::GetClientRect(hwnd, &mut rc);
            let bg = gdi::CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00402010)); // to'q ko'k (BGR)
            gdi::FillRect(dc, &rc, bg);
            let _ = gdi::DeleteObject(bg);
            gdi::SetBkMode(dc, gdi::TRANSPARENT);
            gdi::SetTextColor(dc, windows::Win32::Foundation::COLORREF(0x00FFFFFF));
            let text = BIG_TEXT.lock().unwrap().clone();
            let mut lines = text.lines();
            let first = lines.next().unwrap_or("").to_string();
            let rest: Vec<&str> = lines.collect();
            let h = rc.bottom - rc.top;
            let face: Vec<u16> = "Segoe UI".encode_utf16().chain(std::iter::once(0)).collect();
            // Katta yozuv: ekran balandligining ~45%, uzun nom bo'lsa kichrayadi
            let len = first.chars().count().max(1) as i32;
            let w = rc.right - rc.left;
            let mut fh = (h * 45) / 100;
            let max_by_w = (w * 9 / 10) * 10 / (len * 6); // taxminan belgi eni = 0.6*balandlik
            if fh * 6 / 10 * len > w * 9 / 10 { fh = max_by_w; }
            let font = gdi::CreateFontW(fh, 0, 0, 0, 800, 0, 0, 0, 1, 0, 0, 5, 0, PCWSTR(face.as_ptr()));
            let old = gdi::SelectObject(dc, font);
            let mut r1 = windows::Win32::Foundation::RECT { left: rc.left, top: rc.top, right: rc.right, bottom: rc.top + h * 7 / 10 };
            let mut t1: Vec<u16> = first.encode_utf16().collect();
            gdi::DrawTextW(dc, &mut t1, &mut r1, gdi::DT_CENTER | gdi::DT_VCENTER | gdi::DT_SINGLELINE);
            gdi::SelectObject(dc, old);
            let _ = gdi::DeleteObject(font);
            let small = gdi::CreateFontW(h / 14, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, PCWSTR(face.as_ptr()));
            let old2 = gdi::SelectObject(dc, small);
            let sub = if rest.is_empty() { String::new() } else { rest.join("   ") };
            let mut r2 = windows::Win32::Foundation::RECT { left: rc.left, top: rc.top + h * 7 / 10, right: rc.right, bottom: rc.bottom };
            let mut t2: Vec<u16> = sub.encode_utf16().collect();
            gdi::DrawTextW(dc, &mut t2, &mut r2, gdi::DT_CENTER | gdi::DT_TOP | gdi::DT_SINGLELINE);
            gdi::SelectObject(dc, old2);
            let _ = gdi::DeleteObject(small);
            let _ = gdi::EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        wm::WM_TIMER | wm::WM_LBUTTONDOWN | wm::WM_KEYDOWN => {
            let _ = wm::DestroyWindow(hwnd);
            LRESULT(0)
        }
        wm::WM_DESTROY => { wm::PostQuitMessage(0); LRESULT(0) }
        _ => wm::DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Butun ekranda katta yozuv (birinchi qator — juda katta, qolganlari — kichik).
/// `secs` soniyadan keyin yoki bosilganda yopiladi. Bloklamaydi.
pub fn show_big_label(text: &str, secs: u32) {
    let text = text.to_string();
    let secs = secs.clamp(3, 60);
    std::thread::spawn(move || unsafe {
        use windows::Win32::UI::WindowsAndMessaging as wm;
        *BIG_TEXT.lock().unwrap() = text;
        let hinst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let cls: Vec<u16> = "CCBigLabel".encode_utf16().chain(std::iter::once(0)).collect();
        let wc = wm::WNDCLASSW {
            lpfnWndProc: Some(big_wnd_proc),
            hInstance: HINSTANCE(hinst.0),
            lpszClassName: PCWSTR(cls.as_ptr()),
            hCursor: wm::LoadCursorW(None, wm::IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        wm::RegisterClassW(&wc); // ikkinchi marta xato qaytaradi — zarar yo'q
        let x = wm::GetSystemMetrics(wm::SM_XVIRTUALSCREEN);
        let y = wm::GetSystemMetrics(wm::SM_YVIRTUALSCREEN);
        // Faqat asosiy monitor: raqam bitta ekranda katta ko'rinsin
        let w = wm::GetSystemMetrics(wm::SM_CXSCREEN);
        let h = wm::GetSystemMetrics(wm::SM_CYSCREEN);
        let _ = (x, y);
        let title: Vec<u16> = "Classroom Control".encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = wm::CreateWindowExW(
            wm::WS_EX_TOPMOST | wm::WS_EX_TOOLWINDOW,
            PCWSTR(cls.as_ptr()), PCWSTR(title.as_ptr()),
            wm::WS_POPUP | wm::WS_VISIBLE,
            0, 0, w, h, None, None, HINSTANCE(hinst.0), None);
        if hwnd.0 == 0 { write_log("Raqam oynasi ochilmadi"); return; }
        let _ = wm::SetForegroundWindow(hwnd);
        SetTimer(hwnd, 1, secs * 1000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND(0), 0, 0).as_bool() {
            let _ = wm::TranslateMessage(&msg);
            wm::DispatchMessageW(&msg);
        }
        write_log("Kompyuter raqami ko'rsatildi");
    });
}

// =============================================
// EKRAN RASMI
// =============================================
static DPI_ONCE: std::sync::Once = std::sync::Once::new();

/// Barcha monitorlar bitta rasmda (JPEG). Eni `max_w` dan katta bo'lsa — kichraytiriladi.
/// Qulf ekranida / UAC oynasida — None.
pub fn capture_screen_jpeg(max_w: u32, quality: u8) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi as gdi;
    use windows::Win32::UI::WindowsAndMessaging as wm;
    // Ekran 125%/150% masshtabda bo'lsa ham, to'liq o'lchamda olish uchun
    DPI_ONCE.call_once(|| unsafe { let _ = wm::SetProcessDPIAware(); });
    unsafe {
        let x = wm::GetSystemMetrics(wm::SM_XVIRTUALSCREEN);
        let y = wm::GetSystemMetrics(wm::SM_YVIRTUALSCREEN);
        let w = wm::GetSystemMetrics(wm::SM_CXVIRTUALSCREEN);
        let h = wm::GetSystemMetrics(wm::SM_CYVIRTUALSCREEN);
        if w <= 0 || h <= 0 { return None; }

        let screen = gdi::GetDC(HWND(0 as _));
        if screen.is_invalid() { return None; }
        let mem = gdi::CreateCompatibleDC(screen);
        let bmp = gdi::CreateCompatibleBitmap(screen, w, h);
        let old = gdi::SelectObject(mem, bmp);
        let copied = gdi::BitBlt(mem, 0, 0, w, h, screen, x, y, gdi::SRCCOPY | gdi::CAPTUREBLT).is_ok();

        let mut bi = gdi::BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<gdi::BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h; // yuqoridan pastga
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = gdi::BI_RGB.0;
        let mut buf = vec![0u8; w as usize * h as usize * 4];
        let lines = if copied {
            gdi::GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, gdi::DIB_RGB_COLORS)
        } else { 0 };

        gdi::SelectObject(mem, old);
        let _ = gdi::DeleteObject(bmp);
        let _ = gdi::DeleteDC(mem);
        gdi::ReleaseDC(HWND(0 as _), screen);

        if lines <= 0 { return None; }
        encode_bgra_jpeg(&buf, w as u32, h as u32, max_w, quality)
    }
}

/// BGRA rasmni kichraytirib (o'rtacha qiymat bilan) JPEG qilish
pub fn encode_bgra_jpeg(buf: &[u8], w: u32, h: u32, max_w: u32, quality: u8) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || buf.len() < (w * h * 4) as usize { return None; }
    let max_w = max_w.clamp(64, 4096);
    let (tw, th) = if w > max_w {
        (max_w, ((h as u64 * max_w as u64) / w as u64).max(1) as u32)
    } else { (w, h) };
    let (tw, th) = (tw.min(65535), th.min(65535));

    let pixels: Vec<u8> = if (tw, th) == (w, h) {
        buf[..(w * h * 4) as usize].to_vec()
    } else {
        let mut out = vec![0u8; (tw * th * 4) as usize];
        for ty in 0..th {
            let y0 = (ty as u64 * h as u64 / th as u64) as u32;
            let y1 = (((ty + 1) as u64 * h as u64 / th as u64) as u32).max(y0 + 1).min(h);
            for tx in 0..tw {
                let x0 = (tx as u64 * w as u64 / tw as u64) as u32;
                let x1 = (((tx + 1) as u64 * w as u64 / tw as u64) as u32).max(x0 + 1).min(w);
                let mut acc = [0u32; 3];
                for sy in y0..y1 {
                    let row = (sy * w) as usize * 4;
                    for sx in x0..x1 {
                        let i = row + sx as usize * 4;
                        acc[0] += buf[i] as u32;
                        acc[1] += buf[i + 1] as u32;
                        acc[2] += buf[i + 2] as u32;
                    }
                }
                let n = (y1 - y0) * (x1 - x0);
                let o = ((ty * tw + tx) * 4) as usize;
                out[o] = (acc[0] / n) as u8;
                out[o + 1] = (acc[1] / n) as u8;
                out[o + 2] = (acc[2] / n) as u8;
                out[o + 3] = 255;
            }
        }
        out
    };
    let mut jpg: Vec<u8> = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpg, quality.clamp(20, 95))
        .encode(&pixels, tw as u16, th as u16, jpeg_encoder::ColorType::Bgra)
        .ok()?;
    Some(jpg)
}

/// Kompyuter ekranida so'rash: "Bu kompyuter qaysi xonada?"
/// Qaytaradi: 1, 2 yoki 0 (o'tkazib yuborildi)
pub fn ask_room(label: &str) -> u8 {
    let text: Vec<u16> = format!(
        "Bu kompyuter qaysi xonada?\n\n{}\n\n\
         HA (Да)  —  1-xona\n\
         YO'Q (Нет)  —  2-xona\n\
         BEKOR (Отмена)  —  o'tkazib yuborish", label)
        .encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "Classroom Control — xona".encode_utf16().chain(std::iter::once(0)).collect();
    let r = unsafe {
        MessageBoxW(HWND(0 as _), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()),
            MB_YESNOCANCEL | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND | MB_SYSTEMMODAL)
    };
    if r == IDYES { 1 } else if r == IDNO { 2 } else { 0 }
}

pub fn save_whitelist(set: &HashSet<String>) {
    let sys: HashSet<&str> = system_processes().into_iter().collect();
    let user: Vec<String> = set.iter().filter(|n| !sys.contains(n.as_str())).cloned().collect();
    let _ = fs::write(whitelist_path(), user.join("\n"));
}
pub fn auto_programs_path() -> PathBuf { install_dir().join("programs_auto.txt") }

pub fn load_program_list() -> Vec<String> {
    let mut list: Vec<String> = vec![
        "chrome.exe".into(), "winword.exe".into(), "excel.exe".into(),
        "powerpnt.exe".into(), "notepad.exe".into(), "calc.exe".into(),
    ];
    for fname in ["programs.txt", "programs_auto.txt"] {
        if let Ok(c) = fs::read_to_string(install_dir().join(fname)) {
            for line in c.lines() {
                let l = line.trim().to_lowercase();
                if !l.is_empty() && !l.starts_with('#') && !list.contains(&l) {
                    list.push(l);
                }
            }
        }
    }
    list
}

const SCAN_PS: &str = r#"
$sh = New-Object -ComObject WScript.Shell
$d = @("$env:ProgramData\Microsoft\Windows\Start Menu\Programs")
$d += (Resolve-Path 'C:\Users\*\AppData\Roaming\Microsoft\Windows\Start Menu\Programs' -ErrorAction SilentlyContinue).Path
$skipDir = 'Administrative Tools|Windows Tools|System Tools|Accessibility|Windows Kits|Maintenance|Windows PowerShell|Startup'
$keepWin = '^(mspaint|notepad|wordpad|write|snippingtool|calc)\.exe$'
Get-ChildItem $d -Recurse -Filter *.lnk -ErrorAction SilentlyContinue |
  Where-Object { $_.DirectoryName -notmatch $skipDir } |
  ForEach-Object { try { $sh.CreateShortcut($_.FullName).TargetPath } catch {} } |
  Where-Object { $_ -like '*.exe' } |
  Where-Object { ($_ -notlike 'C:\Windows\*') -or ([IO.Path]::GetFileName($_).ToLower() -match $keepWin) } |
  ForEach-Object { [IO.Path]::GetFileName($_).ToLower() } | Sort-Object -Unique
"#;

pub fn scan_installed_programs() -> Vec<String> {
    const SKIP: &[&str] = &["unins", "setup", "install", "update", "crash", "report",
        "helper", "service", "repair", "diagnos", "feedback", "elevat", "register",
        "proxy", "server", "bootstrap", "setlang", "appcert", "appverif", "msoasb",
        "msoev", "ocpubmgr", "officec2r", "integrator", "msosync", "licens", "activat",
        "debug", "dbgview", "recovery", "cleanmgr", "charmap", "tabtip", "agent",
        // keraksiz yozuvlar: yordam, hujjat, sayt havolalari, fon yordamchilari
        "readme", "help", "manual", "document", "website", "changelog", "release",
        "notif", "tray", "telemetry", "watchdog", "migrat", "remove", "config",
        "monitor", "launcherhelper", "update", "upgrade", "sandbox", "host.exe"];
    const BLOCK: &[&str] = &["cmd.exe", "powershell.exe", "powershell_ise.exe", "pwsh.exe",
        "regedit.exe", "mmc.exe", "msconfig.exe", "taskmgr.exe", "control.exe",
        "explorer.exe", "rundll32.exe", "msiexec.exe", "wscript.exe", "cscript.exe",
        "conhost.exe", "slave.exe", "master.exe", "slavehelper.exe"];
    let out = match std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", SCAN_PS])
        .creation_flags(CREATE_NO_WINDOW).output() {
        Ok(o) => o,
        Err(e) => { write_log(&format!("Dastur qidirish xato: {}", e)); return Vec::new(); }
    };
    let sys = system_processes();
    let mut list: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_lowercase())
        .filter(|n| n.ends_with(".exe") && n.len() <= 50)
        .filter(|n| !BLOCK.contains(&n.as_str()) && !sys.contains(&n.as_str()))
        .filter(|n| !SKIP.iter().any(|s| n.contains(s)))
        .collect();
    list.sort();
    list.dedup();
    write_log(&format!("Dastur qidirish: {} ta topildi", list.len()));
    list
}

pub fn save_auto_programs(list: &[String]) {
    let _ = fs::create_dir_all(install_dir());
    let _ = fs::write(auto_programs_path(), list.join("\n"));
}

pub fn refresh_program_list() -> Vec<String> {
    let found = scan_installed_programs();
    if !found.is_empty() { save_auto_programs(&rank_by_usage(found)); }
    load_program_list()
}

// =============================================
// DASTURLAR QACHON ISHLATILGANI (ro'yxatni tartiblash va keraksizlarini yashirish)
// =============================================
// Slave har 30 soniyada qaysi dasturlar ochiqligini sanaydi (usage.json: dastur -> necha marta ko'rildi).
// "Qidirish" natijasida: ko'p ishlatilgani tepada, deyarli ishlatilmagani yashiriladi.
// Kerakli dasturni qo'lda qo'shish: programs.txt (har qatorda bittadan) — u doim ko'rinadi.
const USAGE_TICK_SECS: u64 = 30;
const USAGE_MIN_TOTAL: u64 = 600;   // ~5 soat kuzatilmaguncha hech narsa yashirilmaydi (ma'lumot kam)
const USAGE_MIN_SEEN: u64 = 10;     // ~5 daqiqa ham ochilmagan dastur — yashiriladi

#[derive(Serialize, Deserialize, Default, Clone)]
struct Usage {
    total: u64,
    apps: std::collections::HashMap<String, u64>,
}

fn usage_path() -> PathBuf { install_dir().join("usage.json") }

fn load_usage() -> Usage {
    fs::read_to_string(usage_path()).ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default()
}

fn save_usage(u: &Usage) {
    let _ = fs::create_dir_all(install_dir());
    if let Ok(json) = serde_json::to_string(u) {
        let tmp = usage_path().with_extension("json.tmp");
        if fs::write(&tmp, &json).is_ok() && fs::rename(&tmp, usage_path()).is_err() {
            let _ = fs::write(usage_path(), json);
        }
    }
}

/// Ro'yxatni ishlatilishi bo'yicha tartiblaydi; yetarli kuzatuv bo'lsa — deyarli ishlatilmaganlarni tashlaydi.
fn rank_by_usage(mut found: Vec<String>) -> Vec<String> {
    let u = load_usage();
    let seen = |n: &String| u.apps.get(n).copied().unwrap_or(0);
    if u.total >= USAGE_MIN_TOTAL {
        found.retain(|n| seen(n) >= USAGE_MIN_SEEN);
    }
    found.sort_by(|a, b| seen(b).cmp(&seen(a)).then_with(|| a.cmp(b)));
    found
}

/// Slave ishga tushganda boshlanadi: har 30 soniyada ochiq dasturlarni sanaydi (barcha hisoblar, SYSTEM'dan ko'rinadi).
pub async fn usage_loop() {
    let mut u = load_usage();
    let sys_list = system_processes();
    let mut sys = System::new();
    let mut n = 0u32;
    loop {
        sleep(Duration::from_secs(USAGE_TICK_SECS)).await;
        sys.refresh_processes();
        let mut names: HashSet<String> = HashSet::new();
        for p in sys.processes().values() {
            let nm = p.name().to_lowercase();
            if nm.ends_with(".exe") && !sys_list.contains(&nm.as_str()) { names.insert(nm); }
        }
        u.total += 1;
        for nm in names { *u.apps.entry(nm).or_insert(0) += 1; }
        n += 1;
        if n % 10 == 0 {
            // juda kam ishlatilgan "shovqin"ni vaqti-vaqti bilan tozalaymiz (fayl o'smasin)
            if u.apps.len() > 3000 { u.apps.retain(|_, v| *v >= 2); }
            save_usage(&u);
        }
    }
}

// =============================================
// SLAVE COMMAND (renamed from Command!)
// =============================================
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SlaveCommand {
    pub action: String,
    pub program: Option<String>,
    pub value: Option<u64>,
}

// =============================================
// COM INIT (har bir oqim uchun bir marta)
// =============================================
// COM oqimga bog'langan: ovoz buyrug'i turli oqimlarda (tokio, spawn_blocking)
// bajarilishi mumkin, shuning uchun har bir oqim o'zi ishga tushiradi.
thread_local! {
    static COM_READY: std::cell::Cell<bool> = std::cell::Cell::new(false);
}

fn init_com() {
    COM_READY.with(|ready| {
        if !ready.get() {
            unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
            ready.set(true);
        }
    });
}

// =============================================
// OVOZ
// =============================================
pub fn set_volume(percent: u8) -> Result<(), String> {
    init_com();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("Enumerator: {}", e))?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("Device: {}", e))?;
        let vol: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("Activate: {}", e))?;
        vol.SetMasterVolumeLevelScalar((percent as f32 / 100.0).clamp(0.0, 1.0), std::ptr::null())
            .map_err(|e| format!("SetVolume: {}", e))?;
    }
    Ok(())
}

pub fn set_mute(mute: bool) -> Result<(), String> {
    init_com();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("Enumerator: {}", e))?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("Device: {}", e))?;
        let vol: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("Activate: {}", e))?;
        vol.SetMute(mute, std::ptr::null()).map_err(|e| format!("Mute: {}", e))?;
    }
    Ok(())
}

// =============================================
// INPUT BLOCK (doimiy bloklash)
// =============================================
/// Blokni ushlab turgan oqim ID si (None — blok yo'q)
static BLOCK_THREAD: OnceLock<Mutex<Option<u32>>> = OnceLock::new();

fn block_thread() -> &'static Mutex<Option<u32>> {
    BLOCK_THREAD.get_or_init(|| Mutex::new(None))
}

/// Past darajadagi ilgak: klaviatura va sichqoncha (touchpad ham) hodisalarini yutib yuboradi
unsafe extern "system" fn swallow_input(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 { return LRESULT(1); }
    CallNextHookEx(HHOOK(0), code, w, l)
}

/// Klaviatura + sichqoncha + touchpad blok.
/// Alohida DOIMIY oqimda ishlaydi: Windows blokni uni yoqqan oqim yopilganda yechib yuboradi,
/// shuning uchun oqim "Ochish" buyrug'igacha yashaydi.
/// Favqulodda chiqish: Ctrl+Alt+Del bosilsa (xavfsiz ish stoli ochiladi) — blok butunlay yechiladi.
pub fn block_input_permanent() -> Result<(), String> {
    let mut slot = block_thread().lock().unwrap();
    if slot.is_some() {
        write_log("INPUT: allaqachon bloklangan");
        return Ok(());
    }
    let (tx, rx) = std::sync::mpsc::channel::<u32>();
    std::thread::spawn(move || unsafe {
        let tid = GetCurrentThreadId();
        let _ = BlockInput(true);
        let hmod = GetModuleHandleW(PCWSTR::null())
            .map(|h| HINSTANCE(h.0)).unwrap_or_default();
        let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(swallow_input), hmod, 0);
        let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(swallow_input), hmod, 0);
        write_log(&format!("INPUT BLOCKED (BlockInput + ilgaklar: klaviatura={}, sichqoncha={})",
            kb.is_ok(), ms.is_ok()));
        let _ = tx.send(tid);

        let _ = SetTimer(HWND(0), 1, 500, None);
        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, HWND(0), 0, 0);
            if r.0 <= 0 { break; } // WM_QUIT ("Ochish" buyrug'i) yoki xato
            if msg.message == WM_TIMER {
                // Ctrl+Alt+Del: Windows xavfsiz ish stoliga o'tadi va uni ochib bo'lmaydi
                match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
                    Ok(h) => { let _ = CloseDesktop(h); }
                    Err(_) => {
                        write_log("INPUT: Ctrl+Alt+Del bosildi — blok yechildi");
                        break;
                    }
                }
            }
        }
        if let Ok(h) = kb { let _ = UnhookWindowsHookEx(h); }
        if let Ok(h) = ms { let _ = UnhookWindowsHookEx(h); }
        let _ = BlockInput(false);
        {
            let mut slot = block_thread().lock().unwrap();
            if *slot == Some(tid) { *slot = None; }
        }
        write_log("INPUT UNBLOCKED (blok oqimi tugadi)");
    });
    match rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(tid) => *slot = Some(tid),
        Err(_) => return Err("Blok oqimi ishga tushmadi".into()),
    }
    drop(slot);

    std::thread::spawn(|| {
        let text: Vec<u16> = "Diqqat! O'qituvchi klaviatura va sichqonchani blokladi.\n\n\
            Davom etish uchun o'qituvchini kuting."
            .encode_utf16().chain(std::iter::once(0)).collect();
        let title: Vec<u16> = "Classroom Control"
            .encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            MessageBoxW(HWND(0 as _), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONWARNING | MB_SYSTEMMODAL);
        }
    });

    Ok(())
}

pub fn unblock_input() -> Result<(), String> {
    let tid = block_thread().lock().unwrap().take();
    if let Some(tid) = tid {
        // Blok oqimiga "to'xta" xabari: u ilgaklarni olib tashlab, BlockInput(false) qiladi
        unsafe { let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)); }
    }
    unsafe { let _ = BlockInput(false); }
    write_log("INPUT UNBLOCKED (buyruq)");
    Ok(())
}

pub fn unfreeze_on_start() {
    unsafe { let _ = BlockInput(false); }
    write_log("Startup: unfreeze (safety)");
}

// =============================================
// SOFT FREEZE / CLEAN STATE (barcha Windows)
// =============================================


// =============================================
// TO'LIQ TOZALASH VA TIKLASH
// =============================================

pub fn full_reset_enabled() -> bool {
    install_dir().join("full_reset.flag").exists()
}

pub fn set_full_reset_mode(enable: bool) {
    let flag = install_dir().join("full_reset.flag");
    if enable {
        let _ = fs::create_dir_all(install_dir());
        let _ = fs::write(&flag, "1");
        write_log("FULL RESET MODE: ENABLED");
    } else {
        let _ = fs::remove_file(&flag);
        write_log("FULL RESET MODE: DISABLED");
    }
}

pub fn perform_full_reset() {
    write_log("=== TO'LIQ TOZALASH BOSHLANMOQDA ===");

    // Brauzerlarni yopish
    for b in ["chrome.exe","msedge.exe","firefox.exe","opera.exe","brave.exe","vivaldi.exe"] {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/IM", b])
            .creation_flags(CREATE_NO_WINDOW).output();
    }
    std::thread::sleep(std::time::Duration::from_millis(1000));

    let skip_users = ["public", "default", "default user", "all users"];

    if let Ok(users) = fs::read_dir("C:\\Users") {
        for user_entry in users.flatten() {
            let uname = user_entry.file_name().to_string_lossy().to_lowercase();
            if skip_users.contains(&uname.as_str()) { continue; }
            let u = user_entry.path();

            // 1. Papkalarni tozalash
            let folders = [
                "Desktop", "Downloads", "Documents", "Videos", "Music", "Pictures",
                "AppData\\Local\\Temp",
                "AppData\\Roaming\\Microsoft\\Windows\\Recent",
                "AppData\\Roaming\\Microsoft\\Office\\Recent",
            ];
            for folder in &folders {
                let dir = u.join(folder);
                if let Ok(items) = fs::read_dir(&dir) {
                    for item in items.flatten() {
                        let fname = item.file_name().to_string_lossy().to_lowercase();
                        if fname == "desktop.ini" { continue; }
                        let p = item.path();
                        if p.is_dir() { let _ = fs::remove_dir_all(&p); }
                        else { let _ = fs::remove_file(&p); }
                    }
                }
            }

            // 2. Brauzerlarni to'liq tozalash
            let browser_paths = [
                "AppData\\Local\\Google\\Chrome\\User Data\\Default",
                "AppData\\Local\\Microsoft\\Edge\\User Data\\Default",
                "AppData\\Local\\BraveSoftware\\Brave-Browser\\User Data\\Default",
                "AppData\\Local\\Vivaldi\\User Data\\Default",
                "AppData\\Roaming\\Opera Software\\Opera Stable",
            ];
            for bp in &browser_paths {
                let bdir = u.join(bp);
                if let Ok(items) = fs::read_dir(&bdir) {
                    for item in items.flatten() {
                        let p = item.path();
                        if p.is_dir() { let _ = fs::remove_dir_all(&p); }
                        else { let _ = fs::remove_file(&p); }
                    }
                }
            }
            // Firefox
            let ff = u.join("AppData\\Roaming\\Mozilla\\Firefox\\Profiles");
            if let Ok(profiles) = fs::read_dir(&ff) {
                for profile in profiles.flatten() {
                    let pp = profile.path();
                    for fname in ["places.sqlite","cookies.sqlite","formhistory.sqlite",
                                  "logins.json","key4.db","cert9.db","sessionstore.jsonlz4"] {
                        let _ = fs::remove_file(pp.join(fname));
                    }
                    let _ = fs::remove_dir_all(pp.join("cache2"));
                    let _ = fs::remove_dir_all(pp.join("startupCache"));
                }
            }
        }
    }

    // 2b. Umumiy ish stoli (C:\Users\Public\Desktop) — Acronis, MyTestStudent va boshqa
    //     o'rnatuvchilar qoldirgan yorliqlar shu yerda; barcha hisoblarda ko'rinadi
    if let Ok(items) = fs::read_dir("C:\\Users\\Public\\Desktop") {
        for item in items.flatten() {
            let fname = item.file_name().to_string_lossy().to_lowercase();
            if fname == "desktop.ini" { continue; }
            let p = item.path();
            if p.is_dir() { let _ = fs::remove_dir_all(&p); }
            else { let _ = fs::remove_file(&p); }
        }
    }

    // 3. Windows Temp va Prefetch
    for dir in ["C:\\Windows\\Temp", "C:\\Windows\\Prefetch"] {
        if let Ok(items) = fs::read_dir(dir) {
            for item in items.flatten() {
                let p = item.path();
                if p.is_dir() { let _ = fs::remove_dir_all(&p); }
                else { let _ = fs::remove_file(&p); }
            }
        }
    }

    // 4. Hosts tozalash
    let hosts = "C:\\Windows\\System32\\drivers\\etc\\hosts";
    if let Ok(existing) = fs::read_to_string(hosts) {
        let clean: String = existing.lines()
            .filter(|l| !l.contains("Classroom Control") && !l.contains("0.0.0.0"))
            .collect::<Vec<_>>().join("\n");
        let _ = fs::write(hosts, clean);
    }
    let _ = std::process::Command::new("ipconfig")
        .arg("/flushdns")
        .creation_flags(CREATE_NO_WINDOW).output();
    // Imtihon brauzer bloklari ham (aks holda AI bloki imtihondan keyin ham qolib ketardi)
    remove_exam_browser_policies();
    remove_strict_sites();

    // 5-6-8. Bufer, fon rasm, Windows sozlamalari, ovoz — bular foydalanuvchi
    // sessiyasiga tegishli. Slave SYSTEM (0-sessiya) bo'lsa Helper'ga topshiriladi.
    run_user_session_reset();

    // 7. Ish stoli shortcutlar
    reset_desktop_shortcuts();

    write_log("=== TO'LIQ TOZALASH YAKUNLANDI ===");

    // One-shot: bayroqni o'chirish (keyingi restartda qayta ishlamasin)
    let flag = install_dir().join("full_reset.flag");
    if flag.exists() {
        let _ = fs::remove_file(&flag);
        write_log("FULL RESET: bir martalik rejim tugadi (flag o'chirildi)");
    }
}

/// Foydalanuvchi sessiyasida bajariladigan tozalash: bufer, fon rasm, sozlamalar, ovoz.
/// SYSTEM sessiyasida (HKCU, bufer, ovoz boshqa) bu ishlamaydi — shuning uchun Helper chaqiradi.
pub fn reset_user_session_parts() {
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", "Set-Clipboard -Value ''"])
        .creation_flags(CREATE_NO_WINDOW).output();
    reset_wallpaper_default();
    reset_windows_settings();
}

/// Slave va Helper o'rtasidagi maxfiy belgi. Helper faqat shu belgi bilan kelgan so'rovlarga
/// javob beradi — kompyuterdagi boshqa dastur 8083 portga to'g'ridan-to'g'ri murojaat qila olmaydi.
pub fn helper_token() -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(format!("ClassroomHelper|{}", DEFAULT_HTTP_SECRET).as_bytes()))
}

/// Helper'ga (127.0.0.1:HELPER_PORT) oddiy HTTP so'rov — qo'shimcha kutubxonasiz.
fn ask_helper_reset() -> bool {
    use std::io::{Read, Write};
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], HELPER_PORT));
    let mut s = match std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(3)) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(60)));
    let req = format!(
        "POST /reset_user HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Local: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        helper_token());
    if s.write_all(req.as_bytes()).is_err() { return false; }
    let mut buf = String::new();
    let _ = s.read_to_string(&mut buf);
    buf.starts_with("HTTP/1.1 200")
}

fn run_user_session_reset() {
    let in_session0 = sysinfo::get_current_pid().ok()
        .and_then(|p| session_of(usize::from(p) as u32)) == Some(0);
    if in_session0 {
        if ask_helper_reset() {
            write_log("RESET: foydalanuvchi qismi Helper orqali bajarildi");
        } else {
            write_log("RESET: Helper javob bermadi — bufer, fon rasm, sozlamalar, ovoz tiklanmadi");
        }
    } else {
        reset_user_session_parts();
    }
}

fn reset_wallpaper_default() {
    // Windows standart ko'k fon rasm yo'llari (Win10 va Win11)
    let candidates = [
        "C:\\Windows\\Web\\Wallpaper\\Windows\\img0.jpg",   // Win 10/11 standart
        "C:\\Windows\\Web\\Wallpaper\\Windows\\img19.jpg",  // Win 11 yangi
        "C:\\Windows\\Web\\Wallpaper\\Theme1\\img1.jpg",
        "C:\\Windows\\Web\\4K\\Wallpaper\\Windows\\img0_3840x2160.jpg",
    ];

    let wp = candidates.iter()
        .find(|p| std::path::Path::new(p).exists())
        .unwrap_or(&"");

    if wp.is_empty() {
        write_log("RESET: Standart wallpaper topilmadi, qora qoladi");
        return;
    }

    // Registry ga yozish
    let _ = std::process::Command::new("reg")
        .args(["add", "HKCU\\Control Panel\\Desktop",
               "/v", "Wallpaper", "/t", "REG_SZ",
               "/d", wp, "/f"])
        .creation_flags(CREATE_NO_WINDOW).output();

    // Darhol qo'llash
    let script = format!(
        r#"Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public class WP {{ [DllImport("user32.dll")] public static extern bool SystemParametersInfo(int a, int b, string c, int d); }}
'@; [WP]::SystemParametersInfo(20, 0, '{}', 3)"#,
        wp
    );
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW).output();

    write_log(&format!("RESET: Wallpaper tiklandi: {}", wp));
}

fn make_shortcut(target: &str, lnk_path: &str, description: &str) {
    let script = format!(
        r#"$ws=New-Object -ComObject WScript.Shell; $s=$ws.CreateShortcut('{}'); $s.TargetPath='{}'; $s.Description='{}'; $s.Save()"#,
        lnk_path, target, description
    );
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW).output();
}

fn reset_desktop_shortcuts() {
    // Yorliqlar faqat UMUMIY ish stoliga — barcha hisoblarda bir xil ko'rinadi.
    // (Har bir foydalanuvchining Desktop'i tozalashda bo'shatiladi, takror yorliq bo'lmasin.)
    let mut desktops: Vec<std::path::PathBuf> = Vec::new();
    let public = std::path::PathBuf::from("C:\\Users\\Public\\Desktop");
    let _ = fs::create_dir_all(&public);
    desktops.push(public);

    for desktop in &desktops {
        let d = desktop.to_string_lossy();

        // 1. Chrome
        let chrome = find_exe(&["chrome.exe"]);
        if let Some(ref path) = chrome {
            make_shortcut(path, &format!("{}\\Google Chrome.lnk", d), "Google Chrome");
        }

        // 2. Edge
        let edge_paths = [
            "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
            "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
        ];
        for ep in &edge_paths {
            if std::path::Path::new(ep).exists() {
                make_shortcut(ep, &format!("{}\\Microsoft Edge.lnk", d), "Microsoft Edge");
                break;
            }
        }

        // 4. Word
        let word = find_exe(&["WINWORD.EXE", "winword.exe"]);
        if let Some(ref path) = word {
            make_shortcut(path, &format!("{}\\Microsoft Word.lnk", d), "Microsoft Word");
        }

        // 5. Excel
        let excel = find_exe(&["EXCEL.EXE", "excel.exe"]);
        if let Some(ref path) = excel {
            make_shortcut(path, &format!("{}\\Microsoft Excel.lnk", d), "Microsoft Excel");
        }

        // 6. PowerPoint
        let ppt = find_exe(&["POWERPNT.EXE", "powerpnt.exe"]);
        if let Some(ref path) = ppt {
            make_shortcut(path, &format!("{}\\Microsoft PowerPoint.lnk", d), "Microsoft PowerPoint");
        }

        // 7. Paint — Windows da doim bor
        let paint_paths = [
            "C:\\Windows\\System32\\mspaint.exe",
            "C:\\Windows\\SysWOW64\\mspaint.exe",
        ];
        for pp in &paint_paths {
            if std::path::Path::new(pp).exists() {
                make_shortcut(pp, &format!("{}\\Paint.lnk", d), "Paint");
                break;
            }
        }
    }

    // "Bu kompyuter" va "Korzina" ikonkalari — har bir kirgan foydalanuvchi uchun
    for root in user_hive_roots() {
        let key = format!("{}\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\HideDesktopIcons\\NewStartPanel", root);
        for guid in ["{20D04FE0-3AEA-1069-A2D8-08002B30309D}", "{645FF040-5081-101B-9F08-00AA002F954E}"] {
            let _ = std::process::Command::new("reg")
                .args(["add", &key, "/v", guid, "/t", "REG_DWORD", "/d", "0", "/f"])
                .creation_flags(CREATE_NO_WINDOW).output();
        }
    }

    // Explorer ni yangilash (ish stoli ikonkalar ko'rinishi uchun)
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command",
            "Stop-Process -Name explorer -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 800; Start-Process explorer"])
        .creation_flags(CREATE_NO_WINDOW).output();

    write_log("RESET: Ish stoli shortcutlar tiklandi");
}

fn reset_windows_settings() {
    let cmds = [
        // Ekran saqlagich o'chirish
        r#"reg add "HKCU\Control Panel\Desktop" /v ScreenSaveActive /t REG_SZ /d 0 /f"#,
        r#"reg add "HKCU\Control Panel\Desktop" /v SCRNSAVE.EXE /t REG_SZ /d "" /f"#,
        r#"reg add "HKCU\Control Panel\Desktop" /v ScreenSaverIsSecure /t REG_SZ /d 0 /f"#,
        // Sichqoncha standart
        r#"reg add "HKCU\Control Panel\Mouse" /v MouseSpeed /t REG_SZ /d 1 /f"#,
        r#"reg add "HKCU\Control Panel\Mouse" /v MouseThreshold1 /t REG_SZ /d 6 /f"#,
        r#"reg add "HKCU\Control Panel\Mouse" /v MouseThreshold2 /t REG_SZ /d 10 /f"#,
        // Hidden files o'chirish (standart)
        r#"reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced" /v Hidden /t REG_DWORD /d 2 /f"#,
        r#"reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced" /v ShowSuperHidden /t REG_DWORD /d 0 /f"#,
        // Taskbar — standart
        r#"reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced" /v TaskbarSmallIcons /t REG_DWORD /d 0 /f"#,
    ];
    for cmd in &cmds {
        let _ = std::process::Command::new("cmd")
            .args(["/c", cmd])
            .creation_flags(CREATE_NO_WINDOW).output();
    }

    // Ovoz — 50%, ovozsiz rejim o'chiq (nircmd kerak emas)
    if let Err(e) = set_mute(false) { write_log(&format!("RESET: unmute xato: {}", e)); }
    if let Err(e) = set_volume(50) { write_log(&format!("RESET: ovoz xato: {}", e)); }

    write_log("RESET: Windows sozlamalar tiklandi");
}

// =============================================
// EXAM MODE
// =============================================
const AI_SITES: &[&str] = &[
    "chatgpt.com","chat.openai.com","openai.com","oaiusercontent.com",
    "claude.ai","anthropic.com",
    "gemini.google.com","bard.google.com","aistudio.google.com","notebooklm.google.com",
    "copilot.microsoft.com","copilot.cloud.microsoft","perplexity.ai",
    "you.com","poe.com","character.ai","pi.ai",
    "deepseek.com","chat.deepseek.com",
    "grok.com","x.ai","meta.ai","mistral.ai","chat.mistral.ai",
    "kimi.com","kimi.moonshot.cn","qwen.ai","chat.qwen.ai","qianwen.com",
    "chat.z.ai","duck.ai","phind.com","blackbox.ai","huggingface.co",
    "alice.yandex.ru","giga.chat","gigachat.ru",
];

/// Brauzer siyosati (URLBlocklist) uchun qo'shimcha — sayt ichidagi AI bo'limlari.
/// Format: host/yo'l?parametr — https://chromium.org/administrators/url-blocklist-filter-format
const AI_URLS_EXTRA: &[&str] = &[
    // Google "Режим ИИ" / AI Mode — google.com/search?...&udm=50
    "google.com/search?udm=50", "google.uz/search?udm=50", "google.ru/search?udm=50",
    "bing.com/chat", "bing.com/copilotsearch", "x.com/i/grok", "duckduckgo.com/?ia=chat",
    "ya.ru/alice", "ya.ru/neuro", "yandex.ru/neuro", "yandex.uz/neuro",
];

const AI_PROCESSES: &[&str] = &[
    "chatgpt.exe","claude.exe","copilot.exe","gemini.exe",
    "ollama.exe","lmstudio.exe","chatbox.exe","jan.exe",
];

/// hosts qatori bizniki (AI blok)mi? Faqat sayt nomi TO'LIQ mos kelsa ("myou.com" ga tegmaydi).
fn hosts_line_is_ours(line: &str) -> bool {
    if line.contains("Classroom Control") { return true; }
    let body = line.split('#').next().unwrap_or("");
    body.split_whitespace().skip(1).any(|h| {
        let h = h.to_lowercase();
        let h = h.strip_prefix("www.").unwrap_or(&h);
        AI_SITES.iter().any(|s| h == *s)
    })
}

pub fn block_ai_sites() {
    let hosts = "C:\\Windows\\System32\\drivers\\etc\\hosts";
    
    let existing = fs::read_to_string(hosts).unwrap_or_default();
    let clean: String = existing.lines()
        .filter(|l| !hosts_line_is_ours(l))
        .collect::<Vec<_>>().join("\n");
    
    let mut c = clean;
    if !c.is_empty() && !c.ends_with('\n') { c.push('\n'); }
    c.push_str("# Classroom Control — EXAM MODE\n");
    for s in AI_SITES {
        c.push_str(&format!("0.0.0.0 {}\n0.0.0.0 www.{}\n", s, s));
    }
    
    let _ = fs::write(hosts, c);
    let _ = std::process::Command::new("ipconfig").arg("/flushdns")
        .creation_flags(CREATE_NO_WINDOW).output();
    write_log("AI sites BLOCKED");
    apply_exam_browser_policies();
}

pub fn unblock_ai_sites() {
    let hosts = "C:\\Windows\\System32\\drivers\\etc\\hosts";
    let existing = fs::read_to_string(hosts).unwrap_or_default();
    let clean: String = existing.lines()
        .filter(|l| !hosts_line_is_ours(l))
        .collect::<Vec<_>>().join("\n");
    let _ = fs::write(hosts, clean);
    let _ = std::process::Command::new("ipconfig").arg("/flushdns")
        .creation_flags(CREATE_NO_WINDOW).output();
    write_log("AI sites UNBLOCKED");
    remove_exam_browser_policies();
}

// =============================================
// IMTIHON: BRAUZER SIYOSATLARI (Chrome, Edge, Yandex)
// =============================================
// hosts fayl yetarli emas: Google "Режим ИИ", "Спросить Gemini" tugmasi,
// Edge Copilot — bular google.com / bing.com ichida ishlaydi.
// Shuning uchun brauzerning rasmiy korporativ siyosatlari yoziladi:
//   - URLBlocklist: AI saytlar va AI bo'limlar ochilmaydi (yangi tab ham, inkognito ham);
//   - AI tugmalari (AI Mode, Gemini, Copilot yon paneli) o'chiriladi;
//   - DNS-over-HTTPS o'chiriladi — hosts blok chetlab o'tilmasin.
// Imtihon o'chirilganda faqat O'ZIMIZ yozgan qiymatlar olib tashlanadi / eski holiga qaytadi.

const BROWSER_POLICY_ROOTS: &[&str] = &[
    "HKLM\\SOFTWARE\\Policies\\Google\\Chrome",
    "HKLM\\SOFTWARE\\Policies\\Microsoft\\Edge",
    "HKLM\\SOFTWARE\\Policies\\YandexBrowser",
    "HKLM\\SOFTWARE\\Policies\\BraveSoftware\\Brave",
];

/// (qaysi brauzer — kalit nomida bo'lishi kerak, nom, turi, qiymat)
const EXAM_POLICY_VALUES: &[(&str, &str, &str, &str)] = &[
    ("Google", "GenAiDefaultSettings", "REG_DWORD", "2"),   // Chrome'dagi barcha AI funksiyalar
    ("Google", "AIModeSettings", "REG_DWORD", "1"),         // "Режим ИИ" tugmasi
    ("Google", "GeminiSettings", "REG_DWORD", "1"),         // "Спросить Gemini"
    ("Edge", "HubsSidebarEnabled", "REG_DWORD", "0"),       // Copilot yon paneli
    ("Edge", "Microsoft365CopilotChatIconEnabled", "REG_DWORD", "0"),
    ("Brave", "BraveAIChatEnabled", "REG_DWORD", "0"),       // Brave Leo
    ("", "DnsOverHttpsMode", "REG_SZ", "off"),
];

fn exam_policy_record() -> PathBuf { install_dir().join("exam_policies.txt") }

fn reg_run(args: &[&str]) -> Option<String> {
    std::process::Command::new("reg").args(args)
        .creation_flags(CREATE_NO_WINDOW).output().ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
}

/// `reg query` qatoridan (nom, turi, qiymat). DWORD qiymat o'nlik songa o'tkaziladi.
fn parse_reg_line(line: &str) -> Option<(String, String, String)> {
    let mut it = line.split_whitespace();
    let name = it.next()?.to_string();
    let ty = it.next()?.to_string();
    if !ty.starts_with("REG_") { return None; }
    let mut data = it.collect::<Vec<_>>().join(" ");
    if ty == "REG_DWORD" {
        if let Ok(v) = u32::from_str_radix(data.trim_start_matches("0x"), 16) { data = v.to_string(); }
    }
    Some((name, ty, data))
}

/// "HKLM\..." -> "HKEY_LOCAL_MACHINE\..." (.reg fayl uchun)
fn reg_long_root(key: &str) -> String {
    match key.strip_prefix("HKLM\\") {
        Some(rest) => format!("HKEY_LOCAL_MACHINE\\{}", rest),
        None => key.to_string(),
    }
}

fn reg_file_value(ty: &str, data: &str) -> Option<String> {
    match ty {
        "REG_DWORD" => data.parse::<u32>().ok().map(|v| format!("dword:{:08x}", v)),
        "REG_SZ" => Some(format!("\"{}\"", data.replace('\\', "\\\\").replace('"', "\\\""))),
        _ => None,
    }
}

/// Bir nechta o'zgarishni bitta `reg import` bilan yozish (yuzlab reg.exe o'rniga — tez)
/// sections: (kalit, [(nom, qiymat yoki None = o'chirish)])
fn reg_import(sections: &[(String, Vec<(String, Option<String>)>)]) -> bool {
    let mut text = String::from("Windows Registry Editor Version 5.00\r\n");
    for (key, vals) in sections {
        if vals.is_empty() { continue; }
        text.push_str(&format!("\r\n[{}]\r\n", reg_long_root(key)));
        for (name, val) in vals {
            match val {
                Some(v) => text.push_str(&format!("\"{}\"={}\r\n", name, v)),
                None => text.push_str(&format!("\"{}\"=-\r\n", name)),
            }
        }
    }
    let path = install_dir().join("exam_policies.reg");
    let _ = fs::create_dir_all(install_dir());
    // .reg fayl UTF-16LE + BOM bo'lishi kerak
    let mut bytes: Vec<u8> = vec![0xFF, 0xFE];
    for u in text.encode_utf16() { bytes.extend_from_slice(&u.to_le_bytes()); }
    if fs::write(&path, bytes).is_err() { return false; }
    let ok = std::process::Command::new("reg")
        .args(["import", &path.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW).output()
        .map(|o| o.status.success()).unwrap_or(false);
    let _ = fs::remove_file(&path);
    ok
}

/// Kalitdagi barcha qiymatlar: (nom, turi, qiymat)
fn reg_values(key: &str) -> Vec<(String, String, String)> {
    reg_run(&["query", key])
        .map(|o| o.lines().filter_map(parse_reg_line).collect())
        .unwrap_or_default()
}

pub fn apply_exam_browser_policies() {
    if exam_policy_record().exists() { return; } // allaqachon qo'yilgan
    let mut urls: Vec<String> = AI_SITES.iter().map(|s| s.to_string()).collect();
    urls.extend(AI_URLS_EXTRA.iter().map(|s| s.to_string()));

    let mut rec: Vec<String> = Vec::new();
    let mut sections: Vec<(String, Vec<(String, Option<String>)>)> = Vec::new();
    for &root in BROWSER_POLICY_ROOTS {
        // 1) URLBlocklist — mavjud ro'yxat oxiriga qo'shamiz (1, 2, 3 ... ketma-ket bo'lishi shart)
        let list_key = format!("{}\\URLBlocklist", root);
        let existing = reg_values(&list_key);
        let mut n: u32 = existing.iter().filter_map(|(nm, _, _)| nm.parse::<u32>().ok()).max().unwrap_or(0);
        let mut list_vals = Vec::new();
        for u in &urls {
            if existing.iter().any(|(_, _, d)| d.eq_ignore_ascii_case(u)) { continue; }
            n += 1;
            list_vals.push((n.to_string(), reg_file_value("REG_SZ", u)));
            rec.push(format!("L|{}|{}", list_key, n));
        }
        sections.push((list_key, list_vals));

        // 2) AI tugmalarini o'chirish (oldingi qiymat eslab qolinadi)
        let current = reg_values(root);
        let mut vals = Vec::new();
        for &(filter, name, ty, data) in EXAM_POLICY_VALUES {
            if !root.contains(filter) { continue; }
            let prev = current.iter().find(|(nm, _, _)| nm.eq_ignore_ascii_case(name))
                .map(|(_, t, d)| format!("{}|{}", t, d)).unwrap_or_default();
            vals.push((name.to_string(), reg_file_value(ty, data)));
            rec.push(format!("V|{}|{}|{}", root, name, prev));
        }
        sections.push((root.to_string(), vals));
    }
    if reg_import(&sections) {
        let _ = fs::write(exam_policy_record(), rec.join("\n"));
        write_log(&format!("Brauzer siyosatlari: AI bloklandi ({} ta yozuv)", rec.len()));
    } else {
        write_log("XATO: brauzer siyosatlari yozilmadi (reg import)");
    }
}

pub fn remove_exam_browser_policies() {
    if remove_policy_record(&exam_policy_record()) {
        write_log("Brauzer siyosatlari: imtihon bloklari olib tashlandi");
    }
}

/// Ro'yxat qiymatlari 1, 2, 3... uzluksiz bo'lishi shart (brauzer birinchi bo'shliqda to'xtaydi).
/// Biror yozuv olib tashlangach — qolganlarini qayta raqamlaymiz.
fn compact_list(key: &str) {
    let mut vals: Vec<(u32, String)> = reg_values(key).into_iter()
        .filter_map(|(n, t, d)| if t == "REG_SZ" { n.parse::<u32>().ok().map(|i| (i, d)) } else { None })
        .collect();
    vals.sort_by_key(|(i, _)| *i);
    if vals.iter().enumerate().all(|(k, (i, _))| *i == k as u32 + 1) { return; }
    let mut v: Vec<(String, Option<String>)> = vals.iter().map(|(i, _)| (i.to_string(), None)).collect();
    for (k, (_, d)) in vals.iter().enumerate() {
        v.push(((k + 1).to_string(), reg_file_value("REG_SZ", d)));
    }
    let _ = reg_import(&[(key.to_string(), v)]);
}

/// Yozuv fayli bo'yicha o'zimiz qo'ygan siyosatlarni olib tashlash. true — olib tashlandi.
fn remove_policy_record(record: &std::path::Path) -> bool {
    let Ok(text) = fs::read_to_string(record) else { return false };
    let mut sections: Vec<(String, Vec<(String, Option<String>)>)> = Vec::new();
    let mut add = |key: &str, name: &str, val: Option<String>| {
        match sections.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => v.push((name.to_string(), val)),
            None => sections.push((key.to_string(), vec![(name.to_string(), val)])),
        }
    };
    for line in text.lines() {
        let parts: Vec<&str> = line.splitn(5, '|').collect();
        match parts.as_slice() {
            &["L", key, name] => add(key, name, None),
            // oldin boshqa qiymat bor edi — qaytaramiz; bo'lmasa o'chiramiz
            &["V", key, name, ty, data] => add(key, name, reg_file_value(ty, data)),
            &["V", key, name, ..] => add(key, name, None),
            _ => {}
        }
    }
    let list_keys: Vec<String> = sections.iter()
        .filter(|(k, _)| k.ends_with("URLBlocklist") || k.ends_with("URLAllowlist"))
        .map(|(k, _)| k.clone()).collect();
    if reg_import(&sections) {
        for k in &list_keys { compact_list(k); }
        let _ = fs::remove_file(record);
        true
    } else {
        write_log("XATO: brauzer siyosatlari olib tashlanmadi (reg import)");
        false
    }
}

// =============================================
// IMTIHON: FAQAT RUXSAT ETILGAN SAYTLAR (masalan, eMaktab)
// =============================================
// URLBlocklist "*" — hamma sayt yopiq; URLAllowlist — faqat ro'yxatdagilar ochiladi
// (subdomenlar bilan: "emaktab.uz" -> login.emaktab.uz ham). Boshqaruv oynasi uchun
// 127.0.0.1 / localhost doim ochiq.

fn strict_record() -> PathBuf { install_dir().join("strict_policies.txt") }

/// Hozir qo'yilgan saytlar ro'yxati (qo'yilmagan bo'lsa — None)
pub fn strict_sites_applied() -> Option<Vec<String>> {
    let text = fs::read_to_string(strict_record()).ok()?;
    Some(text.lines().filter_map(|l| l.strip_prefix("S|")).map(|s| s.to_string()).collect())
}

pub fn apply_strict_sites(sites: &[String]) {
    if strict_sites_applied().is_some() { remove_policy_record(&strict_record()); }
    let mut allow: Vec<String> = sites.iter().map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty()).collect();
    for a in ["127.0.0.1", "localhost"] {
        if !allow.iter().any(|x| x == a) { allow.push(a.to_string()); }
    }

    let mut rec: Vec<String> = sites.iter().map(|s| format!("S|{}", s.trim().to_lowercase())).collect();
    let mut sections: Vec<(String, Vec<(String, Option<String>)>)> = Vec::new();
    for &root in BROWSER_POLICY_ROOTS {
        for (sub, items) in [("URLBlocklist", vec!["*".to_string()]), ("URLAllowlist", allow.clone())] {
            let key = format!("{}\\{}", root, sub);
            let existing = reg_values(&key);
            let mut n: u32 = existing.iter().filter_map(|(nm, _, _)| nm.parse::<u32>().ok()).max().unwrap_or(0);
            let mut vals = Vec::new();
            for u in &items {
                if existing.iter().any(|(_, _, d)| d.eq_ignore_ascii_case(u)) { continue; }
                n += 1;
                vals.push((n.to_string(), reg_file_value("REG_SZ", u)));
                rec.push(format!("L|{}|{}", key, n));
            }
            sections.push((key, vals));
        }
    }
    if reg_import(&sections) {
        let _ = fs::write(strict_record(), rec.join("\n"));
        write_log(&format!("Faqat ruxsat etilgan saytlar YOQILDI: {}", sites.join(", ")));
    } else {
        write_log("XATO: 'faqat ruxsat etilgan saytlar' yozilmadi (reg import)");
    }
}

pub fn remove_strict_sites() {
    if remove_policy_record(&strict_record()) {
        write_log("Faqat ruxsat etilgan saytlar O'CHIRILDI");
    }
}

/// Imtihon bloklari hozir qo'yilganmi (kompyuter imtihon paytida o'chirilgan bo'lishi mumkin)
pub fn exam_artifacts_present() -> bool {
    exam_policy_record().exists()
        || fs::read_to_string("C:\\Windows\\System32\\drivers\\etc\\hosts")
            .map(|h| h.contains("Classroom Control")).unwrap_or(false)
}

pub fn kill_ai_processes() {
    let mut sys = System::new_all();
    sys.refresh_processes();
    for (pid, p) in sys.processes() {
        let n = p.name().to_lowercase();
        if AI_PROCESSES.iter().any(|a| n.contains(a)) {
            let _ = p.kill_with(sysinfo::Signal::Kill);
            write_log(&format!("Killed AI: {} ({})", n, pid));
        }
    }
}

pub fn get_foreground_process() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0 == 0 { return None; }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 { return None; }
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut size = 260u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()), &mut size).is_ok();
        let _ = CloseHandle(h);
        if ok { Some(String::from_utf16_lossy(&buf[..size as usize]).to_lowercase()) }
        else { None }
    }
}

pub fn minimize_foreground() {
    unsafe {
        let h = GetForegroundWindow();
        if h.0 != 0 && IsWindowVisible(h).as_bool() {
            let _ = ShowWindow(h, SW_MINIMIZE);
        }
    }
}

pub async fn exam_monitor(enabled: Arc<Mutex<bool>>) {
    let system_safe = vec![
        "explorer.exe", "dwm.exe", "svchost.exe", "csrss.exe",
        "winlogon.exe", "lsass.exe", "services.exe", "wininit.exe",
        "ctfmon.exe", "sihost.exe", "taskhostw.exe", "fontdrvhost.exe",
        "searchui.exe", "searchhost.exe", "searchapp.exe",
        "applicationframehost.exe", "runtimebroker.exe",
        "textinputhost.exe", "conhost.exe", "dllhost.exe",
        "rundll32.exe", "smss.exe", "taskmgr.exe", "userinit.exe",
    ];
    
    // Faqat AI'si siyosat bilan o'chiriladigan brauzerlar (Chrome, Edge, Brave).
    // Firefox/Opera/Vivaldi'da Google "Режим ИИ" ni yopib bo'lmaydi — imtihonda ular yig'iladi.
    let allowed = vec![
        "chrome.exe", "msedge.exe", "brave.exe",
        "slave.exe", "master.exe",
        "winword.exe", "excel.exe", "powerpnt.exe",
    ];
    
    let mut last = std::time::Instant::now();
    loop {
        sleep(Duration::from_millis(500)).await;
        if !*enabled.lock().unwrap() { continue; }
        
        if let Some(p) = get_foreground_process() {
            let fname = p.rsplit('\\').next().unwrap_or(&p).to_lowercase();
            let lp = p.to_lowercase();
            if system_safe.iter().any(|s| fname == *s) && genuine_exe(&lp, &fname) { continue; }
            if allowed.iter().any(|s| fname == *s) && genuine_exe(&lp, &fname) { continue; }
            
            if last.elapsed() > Duration::from_secs(2) {
                write_log(&format!("EXAM VIOLATION: {} | {}", fname, p));
                push_event("imtihon", &format!("imtihonda boshqa oyna: {}", short_name(&fname)));
                minimize_foreground();
                last = std::time::Instant::now();
            }
        }
    }
}

// =============================================
// POWER (uyqu)
// =============================================
pub fn disable_sleep() -> Result<String, String> {
    let cmds = [
        ("standby-timeout-ac", "0"), ("standby-timeout-dc", "0"),
        ("monitor-timeout-ac", "0"), ("monitor-timeout-dc", "0"),
        ("hibernate-timeout-ac", "0"), ("hibernate-timeout-dc", "0"),
        ("disk-timeout-ac", "0"), ("disk-timeout-dc", "0"),
    ];
    for (k, v) in cmds {
        let _ = std::process::Command::new("powercfg").args(["/change", k, v])
            .creation_flags(CREATE_NO_WINDOW).output();
    }
    let _ = std::process::Command::new("powercfg")
        .args(["/setactive", "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c"])
        .creation_flags(CREATE_NO_WINDOW).output();
    write_log("SLEEP DISABLED");
    Ok("Uyqu o'chirildi".into())
}

pub fn enable_sleep() -> Result<String, String> {
    let cmds = [
        ("standby-timeout-ac", "30"), ("standby-timeout-dc", "15"),
        ("monitor-timeout-ac", "15"), ("monitor-timeout-dc", "10"),
    ];
    for (k, v) in cmds {
        let _ = std::process::Command::new("powercfg").args(["/change", k, v])
            .creation_flags(CREATE_NO_WINDOW).output();
    }
    write_log("SLEEP ENABLED");
    Ok("Uyqu yoqildi".into())
}

// =============================================
// MONITOR (500ms, path bilan)
// =============================================
/// O'quvchi nazoratni aylanib o'tishi mumkin bo'lgan Windows vositalari —
/// ular C:\Windows ichida bo'lsa ham ruxsatsiz yopiladi.
const BYPASS_TOOLS: &[&str] = &[
    "cmd.exe", "powershell.exe", "powershell_ise.exe", "pwsh.exe",
    "taskmgr.exe", "regedit.exe", "mmc.exe", "msconfig.exe",
    "wscript.exe", "cscript.exe", "mshta.exe", "resmon.exe",
];

/// Windows'ning o'z jarayonimi? (yopib bo'lmaydi — tovush/Wi-Fi paneli, Start, drayverlar...)
/// `controllable` — o'qituvchi botdan boshqaradigan dasturlar (notepad, mspaint, calc...):
/// ular C:\Windows ichida bo'lsa ham nazorat qilinadi.
fn is_system_exe(path: &str, name: &str, controllable: &HashSet<String>) -> bool {
    // Yo'lni o'qib bo'lmadi = boshqa sessiya / tizim xizmati; tegmaymiz
    if path.is_empty() { return true; }
    if controllable.contains(name) || BYPASS_TOOLS.contains(&name) { return false; }
    path.starts_with("c:\\windows\\")                       // System32, SystemApps, DriverStore...
        || path.contains("\\windowsapps\\microsoftwindows.")   // Win11 Widgets, Start qismlari
        || path.contains("\\microsoft\\edgewebview\\")          // Start/Widgets ichidagi WebView2
        || path.contains("\\common files\\microsoft shared\\")
}

const BLOCKED_PATTERNS: &[&str] = &[
    "setup", "install", "steam", "epicgames", "origin", "uplay",
    "battlenet", "goggalaxy", "utorrent", "bittorrent", "qbittorrent",
    "pcsx2", "dolphin", "rpcs3", "yuzu", "retroarch",
    "cheatengine", "processhacker", "procexp", "autoruns",
    "virtualbox", "vmware", "vmplayer",
];

/// Master boshqaruv oynasi (alohida Edge profili "ClassroomControlPanel") — yopilmasin
pub const PANEL_PROFILE_DIR: &str = "ClassroomControlPanel";

fn is_panel_window(sys: &System, p: &sysinfo::Process) -> bool {
    let marker = PANEL_PROFILE_DIR.to_lowercase();
    let mut cur = Some(p);
    for _ in 0..6 {
        let Some(pp) = cur else { return false };
        if pp.name().to_lowercase() != "msedge.exe" { return false; }
        if pp.cmd().iter().any(|a| a.to_lowercase().contains(&marker)) { return true; }
        cur = pp.parent().and_then(|pid| sys.process(pid));
    }
    false
}

/// Jarayon qaysi Windows sessiyasida (0 — xizmatlar, 1+ — foydalanuvchi)
/// Shu nomli jarayon (istalgan sessiyada) ishlayaptimi?
pub fn process_running(name: &str) -> bool {
    let mut sys = System::new();
    sys.refresh_processes();
    sys.processes().values().any(|p| p.name().eq_ignore_ascii_case(name))
}

/// Bu jarayon 0-sessiyada (xizmat, SYSTEM) ishlayaptimi? Ekran, klaviatura bloki va oyna u yerda yo'q.
pub fn in_session_zero() -> bool {
    session_of(std::process::id()) == Some(0)
}

fn session_of(pid: u32) -> Option<u32> {
    let mut s = 0u32;
    unsafe { ProcessIdToSessionId(pid, &mut s).ok()?; }
    Some(s)
}

fn is_descendant_of(sys: &System, p: &sysinfo::Process, me: sysinfo::Pid) -> bool {
    let mut cur = p.parent();
    for _ in 0..8 {
        match cur {
            Some(pid) if pid == me => return true,
            Some(pid) => cur = sys.process(pid).and_then(|pp| pp.parent()),
            None => return false,
        }
    }
    false
}

// =============================================
// NAZORAT REJIMI: YUMSHOQ (faqat taqiqlanganlar yopiladi) / QATTIQ (faqat ruxsat berilganlar)
// =============================================
/// Taqiqlanadigan dasturlar toifalari: (id, nomi, ro'yxat).
/// ".exe" bilan tugagan yozuv — aniq nom; qolganlari — nom ichida uchrasa (masalan "roblox").
pub const BLOCK_CATEGORIES: &[(&str, &str, &[&str])] = &[
    ("games", "🎮 O'yinlar", &[
        "steam.exe", "steamwebhelper.exe", "epicgameslauncher.exe", "roblox", "minecraft", "tlauncher",
        "battle.net", "galaxyclient.exe", "eadesktop.exe", "origin.exe", "ubisoftconnect.exe", "upc.exe",
        "riotclient", "valorant", "leagueclient", "dota2.exe", "cs2.exe", "csgo.exe", "gta5.exe",
        "gtavlauncher.exe", "fortnite", "pubg", "genshinimpact.exe", "brawlhalla", "wot.exe",
        "worldoftanks", "standoff", "solitaire.exe", "freecell.exe", "spider.exe", "pinball",
        "angrybirds", "plantsvszombies", "subwaysurf", "candycrush", "geometrydash", "terraria.exe",
        "among us.exe", "fallguys", "rocketleague", "warthunder", "aces.exe", "cheatengine",
    ]),
    ("messengers", "💬 Messenjerlar", &[
        "telegram.exe", "whatsapp.exe", "discord.exe", "viber.exe", "signal.exe", "imo.exe",
        "skype.exe", "messenger.exe", "instagram.exe", "tiktok",
    ]),
    ("ai", "🤖 AI ilovalar", &[
        "chatgpt.exe", "claude.exe", "copilot.exe", "deepseek", "perplexity", "gemini", "ollama",
        "lm studio", "lmstudio", "jan.exe", "gpt4all",
    ]),
    ("remote", "🖥 Masofadan ulanish", &[
        "anydesk.exe", "teamviewer.exe", "rustdesk.exe", "ammyy", "aeroadmin.exe", "radmin",
        "supremo.exe", "ultraviewer", "parsec.exe", "remoting_host.exe", "getscreen", "assistant.exe",
    ]),
    ("browsers", "🌐 Boshqa brauzerlar va VPN", &[
        "firefox.exe", "opera.exe", "browser.exe", "vivaldi.exe", "tor.exe", "firefox_portable",
        "psiphon", "hotspotshield", "protonvpn", "windscribe", "openvpn", "outline", "v2ray",
        "nekoray", "hiddify", "cloudflare warp.exe", "urban vpn", "planet vpn", "turbovpn",
    ]),
    ("other", "🎵 Musiqa, torrent, emulyatorlar", &[
        "spotify.exe", "utorrent", "bittorrent", "qbittorrent", "pcsx2", "dolphin.exe", "rpcs3",
        "yuzu", "ryujinx", "retroarch", "bluestacks", "hd-player.exe", "nox.exe", "ldplayer",
        "memu", "virtualbox", "vmware",
    ]),
];

/// None — qattiq rejim (faqat ruxsat berilganlar ishlaydi); Some(ro'yxat) — yumshoq
/// (faqat ro'yxatdagilar yopiladi). Master'dan keladi, faylda eslab qolinadi.
static SOFT_BLOCK: OnceLock<Mutex<Option<Vec<String>>>> = OnceLock::new();

fn soft_path() -> PathBuf { install_dir().join("soft_mode.json") }

fn soft_block() -> &'static Mutex<Option<Vec<String>>> {
    SOFT_BLOCK.get_or_init(|| Mutex::new(
        fs::read_to_string(soft_path()).ok()
            .and_then(|c| serde_json::from_str::<Option<Vec<String>>>(&c).ok())
            .flatten()))
}

/// Rejimni o'rnatish (o'zgarmagan bo'lsa — hech narsa qilmaydi)
pub fn set_soft_block(v: Option<Vec<String>>) {
    let mut cur = soft_block().lock().unwrap();
    if *cur == v { return; }
    write_log(&match &v {
        Some(l) => format!("Nazorat rejimi: YUMSHOQ ({} ta taqiqlangan nom)", l.len()),
        None => "Nazorat rejimi: QATTIQ (faqat ruxsat berilganlar)".to_string(),
    });
    let _ = fs::create_dir_all(install_dir());
    let _ = fs::write(soft_path(), serde_json::to_string(&v).unwrap_or_default());
    *cur = v;
}

fn soft_matches(list: &[String], name: &str) -> bool {
    list.iter().any(|e| if e.ends_with(".exe") { name == e } else { name.contains(e.as_str()) })
}

// =============================================
// NIQOBLANGAN DASTURLAR: o'yin.exe -> chrome.exe
// =============================================
// Har bir .exe ichida "asl nomi" yozilgan (OriginalFilename / InternalName).
// Fayl qayta nomlansa ham u o'zgarmaydi: o'yinni chrome.exe deb nomlasa,
// ichida baribir "game.exe" turadi. Qoida:
//   - C:\Windows ichida — ishonamiz;
//   - asl nomi bor va mos keladi — ishonamiz;
//   - asl nomi bor, lekin boshqa — NIQOB;
//   - asl nomi yo'q: Program Files ichida — ishonamiz, boshqa joyda (Ish stoli,
//     Yuklanmalar, fleshka...) — NIQOB.
// Natija fayl (yo'l, hajm, o'zgargan vaqt) bo'yicha eslab qolinadi — tez ishlaydi.

static GENUINE_CACHE: OnceLock<Mutex<std::collections::HashMap<(String, u64, u64), bool>>> = OnceLock::new();

/// .exe ichidagi asl nomlar (kichik harflarda). Versiya ma'lumoti yo'q bo'lsa — None.
fn exe_original_names(path: &str) -> Option<Vec<String>> {
    use windows::Win32::Storage::FileSystem as fsw;
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let size = fsw::GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
        if size == 0 { return None; }
        let mut data = vec![0u8; size as usize];
        fsw::GetFileVersionInfoW(PCWSTR(wide.as_ptr()), 0, size, data.as_mut_ptr() as *mut _).ok()?;

        let query = |sub: &str| -> Option<(*mut std::ffi::c_void, u32)> {
            let q: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
            let mut p: *mut std::ffi::c_void = std::ptr::null_mut();
            let mut len = 0u32;
            if fsw::VerQueryValueW(data.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut p, &mut len).as_bool()
                && !p.is_null() && len > 0 { Some((p, len)) } else { None }
        };

        let mut langs: Vec<(u16, u16)> = Vec::new();
        if let Some((p, len)) = query("\\VarFileInfo\\Translation") {
            let arr = std::slice::from_raw_parts(p as *const u16, (len as usize / 4) * 2);
            for c in arr.chunks(2) { if c.len() == 2 { langs.push((c[0], c[1])); } }
        }
        langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);

        let mut names: Vec<String> = Vec::new();
        for (l, c) in langs {
            for key in ["OriginalFilename", "InternalName"] {
                if let Some((p, len)) = query(&format!("\\StringFileInfo\\{:04x}{:04x}\\{}", l, c, key)) {
                    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p as *const u16, len as usize));
                    let s = s.trim_end_matches('\0').trim().to_lowercase();
                    if !s.is_empty() && !names.contains(&s) { names.push(s); }
                }
            }
        }
        if names.is_empty() { None } else { Some(names) }
    }
}

/// Jarayon haqiqatan shu nomdagi dasturmi (path va name — kichik harflarda)
pub fn genuine_exe(path: &str, name: &str) -> bool {
    if path.is_empty() { return true; } // yo'lni o'qib bo'lmadi (himoyalangan tizim jarayoni)
    if path.starts_with("c:\\windows\\") { return true; }

    let meta = fs::metadata(path).ok();
    let key = (
        path.to_string(),
        meta.as_ref().map(|m| m.len()).unwrap_or(0),
        meta.as_ref().and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs()).unwrap_or(0),
    );
    let cache = GENUINE_CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    if let Some(v) = cache.lock().unwrap().get(&key) { return *v; }

    let stem = name.strip_suffix(".exe").unwrap_or(name);
    let ok = match exe_original_names(path) {
        Some(names) => names.iter().any(|n| {
            let n = n.trim_end_matches(".mui");
            n == name || n == stem || n.strip_suffix(".exe") == Some(stem)
        }),
        None => path.starts_with("c:\\program files"),
    };
    if !ok {
        write_log(&format!("NIQOB aniqlandi: {} | {}", name, path));
    }
    let mut c = cache.lock().unwrap();
    if c.len() > 5000 { c.clear(); }
    c.insert(key, ok);
    ok
}

pub async fn monitor_processes(wl: Arc<Mutex<HashSet<String>>>, en: Arc<Mutex<bool>>) {
    let mut sys = System::new_all();
    let me = sysinfo::get_current_pid().ok();
    let mut controllable: HashSet<String> = load_program_list().into_iter().collect();
    let mut tick: u32 = 0;
    loop {
        sleep(Duration::from_millis(500)).await;
        if !*en.lock().unwrap() { continue; }
        // Dasturlar ro'yxatini ~30 soniyada bir yangilaymiz
        tick = tick.wrapping_add(1);
        if tick % 60 == 0 {
            controllable = load_program_list().into_iter().collect();
        }
        sys.refresh_processes();
        let w = wl.lock().unwrap().clone();
        let soft = soft_block().lock().unwrap().clone();

        for (pid, p) in sys.processes() {
            let name = p.name().to_lowercase();
            let path = p.exe().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();

            if name == "slave.exe" || name == "master.exe" || name == "slavehelper.exe" { continue; }
            if let Some(me) = me { if is_descendant_of(&sys, p, me) { continue; } }
            // Ruxsat berilgan nom — lekin haqiqatan o'sha dasturmi? (o'yinni "chrome.exe" deb
            // qayta nomlash orqali aldashning oldini olish)
            let disguised = w.contains(&name) && !genuine_exe(&path, &name);
            if w.contains(&name) && !disguised { continue; }
            let banned = match &soft {
                // YUMSHOQ: faqat taqiqlanganlar (va niqoblanganlar) yopiladi
                Some(list) => {
                    if !disguised && !soft_matches(list, &name) { continue; }
                    !disguised
                }
                // QATTIQ: ruxsat berilmagan hamma narsa (tizimnikidan tashqari)
                None => {
                    if !disguised && is_system_exe(&path, &name, &controllable) { continue; }
                    false
                }
            };
            if name == "msedge.exe" && is_panel_window(&sys, p) { continue; }
            // 0-sessiya = Windows xizmatlari (ovoz/video drayveri, antivirus, printer...).
            // O'quvchi ularni ochmaydi — ularga tegilmaydi.
            if session_of(usize::from(*pid) as u32) == Some(0) { continue; }

            let killed = p.kill_with(sysinfo::Signal::Kill) == Some(true);
            if killed {
                if disguised {
                    push_event("niqob", &format!("niqob ushlandi: {} (boshqa dastur shu nom bilan)", name));
                } else if banned {
                    push_event("taqiq", &format!("{} yopildi{}", short_name(&name),
                        category_title(&name).map(|c| format!(" · {}", c)).unwrap_or_default()));
                } else {
                    push_event("blok", &format!("{} yopildi (ruxsat berilmagan)", short_name(&name)));
                }
                let kind = if disguised { "NIQOBLANGAN (boshqa dastur shu nom bilan)" }
                    else if banned { "TAQIQLANGAN" }
                    else if BLOCKED_PATTERNS.iter().any(|b| name.contains(b)) { "BLOCKED PATTERN" }
                    else { "BLOCKED" };
                write_log(&format!("{}: {} | {}", kind, name, path));
            }
        }
    }
}

// =============================================
// REGISTRY: barcha foydalanuvchilar
// =============================================
/// Hozir tizimga kirgan barcha foydalanuvchilarning registry ildizlari (HKU\S-1-5-21-...).
/// HKCU faqat Slave ishlayotgan hisobni bildiradi — o'quvchini emas.
fn user_hive_roots() -> Vec<String> {
    let mut roots = Vec::new();
    if let Ok(o) = std::process::Command::new("reg").args(["query", "HKU"])
        .creation_flags(CREATE_NO_WINDOW).output()
    {
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            if let Some(sid) = line.trim().strip_prefix("HKEY_USERS\\") {
                if sid.starts_with("S-1-5-21-") && !sid.ends_with("_Classes") {
                    roots.push(format!("HKU\\{}", sid));
                }
            }
        }
    }
    if roots.is_empty() { roots.push("HKCU".into()); }
    roots
}

/// DisallowRun yoziladigan joylar: butun kompyuter (HKLM) + har bir kirgan foydalanuvchi.
fn explorer_policy_keys() -> Vec<String> {
    let tail = "Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\Explorer";
    let mut keys = vec![format!("HKLM\\{}", tail)];
    for r in user_hive_roots() { keys.push(format!("{}\\{}", r, tail)); }
    keys
}

fn clear_disallow_run() {
    for key in explorer_policy_keys() {
        let _ = std::process::Command::new("reg")
            .args(["delete", &key, "/v", "DisallowRun", "/f"])
            .creation_flags(CREATE_NO_WINDOW).output();
        let _ = std::process::Command::new("reg")
            .args(["delete", &format!("{}\\DisallowRun", key), "/f"])
            .creation_flags(CREATE_NO_WINDOW).output();
    }
}

fn exe_block_flag() -> PathBuf { install_dir().join("exe_block.flag") }

/// EXE blok yoqilganmi (keyin tizimga kirgan o'quvchilarga qayta qo'llash uchun)
pub fn exe_block_enabled() -> bool { exe_block_flag().exists() }

// =============================================
// EXE BLOKLASH (Registry DisallowRun)
// =============================================
pub fn block_exe_installers() -> Result<(), String> {
    let blocked = vec![
        // O'rnatuvchilar
        "setup.exe", "install.exe", "installer.exe", "installer_x64.exe",
        "setup_x64.exe", "setup32.exe", "setup64.exe", "unarc.exe",
        "unpack.exe", "extract.exe", "7z.exe", "winrar.exe",
        // O'yin platformalari
        "steam.exe", "steamwebhelper.exe", "steamservice.exe",
        "epicgameslauncher.exe", "epicwebhelper.exe",
        "origin.exe", "eadesktop.exe", "eabackgroundservice.exe",
        "uplay.exe", "ubisoftconnect.exe", "upc.exe",
        "battlenet.exe", "blizzard.exe", "goggalaxy.exe", "itch.exe",
        // Torrent
        "utorrent.exe", "bittorrent.exe", "qbittorrent.exe",
        "deluge.exe", "transmission.exe", "vuze.exe",
        // Virtual mashina
        "vmware.exe", "vmplayer.exe", "virtualbox.exe", "vboxheadless.exe",
        // Emulatorlar
        "pcsx2.exe", "dolphin.exe", "rpcs3.exe", "yuzu.exe",
        "retroarch.exe", "mame.exe", "ppsspp.exe",
        // Cheat
        "cheatengine.exe", "cheatengine-x86_64.exe",
        "processhacker.exe", "procexp.exe", "procexp64.exe",
        "autoruns.exe", "autoruns64.exe",
    ];

    let keys = explorer_policy_keys();
    for key in &keys {
        let _ = std::process::Command::new("reg")
            .args(["add", key, "/v", "DisallowRun", "/t", "REG_DWORD", "/d", "1", "/f"])
            .creation_flags(CREATE_NO_WINDOW).output();

        let subkey = format!("{}\\DisallowRun", key);
        let _ = std::process::Command::new("reg")
            .args(["delete", &subkey, "/f"])
            .creation_flags(CREATE_NO_WINDOW).output();
        let _ = std::process::Command::new("reg")
            .args(["add", &subkey, "/f"])
            .creation_flags(CREATE_NO_WINDOW).output();

        for (i, exe) in blocked.iter().enumerate() {
            let _ = std::process::Command::new("reg")
                .args(["add", &subkey, "/v", &(i + 1).to_string(), "/t", "REG_SZ", "/d", exe, "/f"])
                .creation_flags(CREATE_NO_WINDOW).output();
        }
    }
    let _ = fs::create_dir_all(install_dir());
    let _ = fs::write(exe_block_flag(), "1");

    write_log(&format!("BLOCKED {} EXE (registry, {} ta joyda)", blocked.len(), keys.len()));
    Ok(())
}

pub fn unblock_exe_installers() -> Result<(), String> {
    clear_disallow_run();
    let _ = fs::remove_file(exe_block_flag());
    write_log("UNBLOCKED all EXE");
    Ok(())
}

// =============================================
// FIREWALL (Windows Defender Firewall qoidalari)
// =============================================
fn firewall_rules(role: &str) -> Vec<(String, &'static str, u16)> {
    let mut v = vec![(format!("ClassroomControl-{}-TCP", role), "TCP", MASTER_PORT)];
    if role == "Slave" {
        v.push(("ClassroomControl-Slave-HTTP".to_string(), "TCP", SLAVE_PORT));
        // Master'ni topish uchun UDP e'lonlar (broadcast + multicast)
        v.push((format!("ClassroomControl-{}-UDP", role), "UDP", DISCOVERY_PORT));
    }
    v
}

/// Kiruvchi ulanishlarga ruxsat: faqat shu dastur uchun va faqat mahalliy tarmoqdan.
/// Har ishga tushganda qayta yoziladi (yo'qolgan yoki buzilgan qoida tiklanadi).
pub fn ensure_firewall(role: &str) {
    let program = install_dir().join(format!("{}.exe", role));
    for (name, proto, port) in firewall_rules(role) {
        let _ = std::process::Command::new("netsh")
            .args(["advfirewall", "firewall", "delete", "rule", &format!("name={}", name)])
            .creation_flags(CREATE_NO_WINDOW).output();
        let res = std::process::Command::new("netsh")
            .args(["advfirewall", "firewall", "add", "rule",
                &format!("name={}", name), "dir=in", "action=allow",
                &format!("protocol={}", proto), &format!("localport={}", port),
                "remoteip=localsubnet", "profile=any", "enable=yes",
                &format!("program={}", program.display())])
            .creation_flags(CREATE_NO_WINDOW).output();
        match res {
            Ok(o) if o.status.success() => write_log(&format!("Firewall: {} {} ochildi", proto, port)),
            Ok(o) => write_log(&format!("XATO: firewall {} {}: {}", proto, port,
                String::from_utf8_lossy(&o.stdout).trim())),
            Err(e) => write_log(&format!("XATO: netsh: {}", e)),
        }
    }
}

fn remove_firewall() {
    for role in ["Master", "Slave"] {
        for (name, _, _) in firewall_rules(role) {
            let _ = std::process::Command::new("netsh")
                .args(["advfirewall", "firewall", "delete", "rule", &format!("name={}", name)])
                .creation_flags(CREATE_NO_WINDOW).output();
        }
    }
}

// =============================================
// UNINSTALL (to'liq o'chirish)
// =============================================
pub fn uninstall_self() -> Result<String, String> {
    let exe_path = std::env::current_exe().unwrap_or_default();
    let exe_name = exe_path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "Slave.exe".into());
    let is_master = exe_name.to_lowercase().contains("master");
    let task_name = if is_master { "ClassroomMaster" } else { "ClassroomSlave" };

    write_log(&format!("=== UNINSTALL BOSHLANDI: {} ({}) ===", task_name, exe_name));

    // 1. Task Scheduler o'chirish
    let _ = std::process::Command::new("schtasks")
        .args(["/delete", "/tn", task_name, "/f"])
        .creation_flags(CREATE_NO_WINDOW).output();

    // 1b. Helper (faqat Slave'da): vazifa, jarayon va Defender istisnosi
    if !is_master {
        let _ = std::process::Command::new("schtasks")
            .args(["/delete", "/tn", "ClassroomHelper", "/f"])
            .creation_flags(CREATE_NO_WINDOW).output();
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/IM", "SlaveHelper.exe"])
            .creation_flags(CREATE_NO_WINDOW).output();
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command",
                &format!("Remove-MpPreference -ExclusionPath '{}' -ErrorAction SilentlyContinue",
                    install_dir().join("SlaveHelper.exe").display())])
            .creation_flags(CREATE_NO_WINDOW).output();
    }

    // 2. Defender exclusion olib tashlash
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command",
            &format!("Remove-MpPreference -ExclusionPath '{}' -ErrorAction SilentlyContinue",
                exe_path.display())])
        .creation_flags(CREATE_NO_WINDOW).output();

    // 3. Registry DisallowRun tozalash (barcha foydalanuvchilar)
    clear_disallow_run();
    let _ = fs::remove_file(exe_block_flag());

    // 3b. Firewall qoidalarini olib tashlash
    remove_firewall();

    // 3c. Start menyudagi "Classroom Control" yorlig'i (master)
    if is_master {
        let _ = fs::remove_file("C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Classroom Control.lnk");
    }

    // 4. Hosts tozalash
    unblock_ai_sites();

    // 5. Batch fayl — o'z-o'zini o'chirish
    let bat = std::env::temp_dir().join(format!("cc_uninstall_{}.bat", task_name));
    let content = format!(
        "@echo off\r\n\
        timeout /t 5 >nul\r\n\
        taskkill /F /IM \"{}\" >nul 2>&1\r\n\
        taskkill /F /IM SlaveHelper.exe >nul 2>&1\r\n\
        schtasks /delete /tn ClassroomHelper /f >nul 2>&1\r\n\
        timeout /t 2 >nul\r\n\
        rmdir /S /Q \"{}\" >nul 2>&1\r\n\
        schtasks /delete /tn \"{}\" /f >nul 2>&1\r\n\
        reg delete \"HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\Explorer\\DisallowRun\" /f >nul 2>&1\r\n\
        reg delete \"HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\Explorer\\DisallowRun\" /f >nul 2>&1\r\n\
        del \"%~f0\"\r\n",
        exe_name,
        install_dir().display(),
        task_name,
    );
    fs::write(&bat, content).map_err(|e| e.to_string())?;
    let _ = std::process::Command::new("cmd.exe")
        .args(["/c", &bat.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW).spawn();

    write_log(&format!("=== UNINSTALL: batch tayyor (5s) ==="));
    Ok(format!("Uninstall: {} — 5 soniyada o'chadi", task_name))
}

// =============================================
// APPLY COMMAND (shared)
// =============================================
pub fn apply_command(
    cmd: &SlaveCommand,
    wl: &Arc<Mutex<HashSet<String>>>,
    en: &Arc<Mutex<bool>>,
    exam: &Arc<Mutex<bool>>,
) {
    match cmd.action.as_str() {
        "allow" => if let Some(p) = &cmd.program {
            let mut w = wl.lock().unwrap();
            w.insert(p.to_lowercase());
            save_whitelist(&w);
        },
        "deny" => if let Some(p) = &cmd.program {
            let mut w = wl.lock().unwrap();
            w.remove(&p.to_lowercase());
            save_whitelist(&w);
        },
        "allowall" => {
            let mut w = wl.lock().unwrap();
            for p in load_program_list() { w.insert(p); }
            save_whitelist(&w);
        },
        "denyall" => {
            // Tizim jarayonlari ro'yxatda qolishi shart (aks holda Defender va b. yopishga urinadi)
            let sys = system_processes();
            let mut w = wl.lock().unwrap();
            w.retain(|n| sys.contains(&n.as_str()));
            save_whitelist(&w);
        },
        "on" => { *en.lock().unwrap() = true; save_monitor_flag(true); },
        "off" => { *en.lock().unwrap() = false; save_monitor_flag(false); },
        "shutdown" => {
            let _ = std::process::Command::new("shutdown").args(["/s","/t","30"])
                .creation_flags(CREATE_NO_WINDOW).spawn();
        }
        "restart" => {
            let _ = std::process::Command::new("shutdown").args(["/r","/t","30"])
                .creation_flags(CREATE_NO_WINDOW).spawn();
        }


        "cancel" => {
            let _ = std::process::Command::new("shutdown").args(["/a"])
                .creation_flags(CREATE_NO_WINDOW).output();
        }
        "volume" => if let Some(v) = cmd.value { if let Err(e) = set_volume(v as u8) { write_log(&format!("Ovoz xato: {}", e)); } },
        "mute" => { if let Err(e) = set_mute(true) { write_log(&format!("Mute xato: {}", e)); } },
        "unmute" => { if let Err(e) = set_mute(false) { write_log(&format!("Unmute xato: {}", e)); } },
        "block_input_on" => { save_block_flag(true); let _ = block_input_permanent(); },
        "block_input_off" => { save_block_flag(false); let _ = unblock_input(); },
        "identify" => {
            let t = cmd.program.clone().unwrap_or_default();
            if !t.trim().is_empty() { show_big_label(&t, cmd.value.unwrap_or(15) as u32); }
        }
        "message" => {
            let t = cmd.program.clone().unwrap_or_default();
            if !t.trim().is_empty() { std::thread::spawn(move || show_teacher_message(&t)); }
        }

        "exam_on" => {
            block_ai_sites();
            kill_ai_processes();
            *exam.lock().unwrap() = true;
        }
        "exam_off" => {
            unblock_ai_sites();
            *exam.lock().unwrap() = false;
        }

        "sleep_off" => { let _ = disable_sleep(); },
        "sleep_on" => { let _ = enable_sleep(); },
        "uninstall" => { let _ = uninstall_self(); },
        "strict_on" => {
            let sites: Vec<String> = cmd.program.as_deref().unwrap_or("")
                .lines().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            apply_strict_sites(&sites);
        }
        "strict_off" => { remove_strict_sites(); }
        "mode_soft" => {
            let list: Vec<String> = cmd.program.as_deref().unwrap_or("")
                .lines().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
            set_soft_block(Some(list));
        }
        "mode_strict" => { set_soft_block(None); }
        "exe_block_on" => { let _ = block_exe_installers(); }
        "exe_block_off" => { let _ = unblock_exe_installers(); },
        "full_reset_now" => { perform_full_reset(); *exam.lock().unwrap() = false; }
        "full_reset_on" => { set_full_reset_mode(true); }
        "full_reset_off" => { set_full_reset_mode(false); }
        _ => {}
    }
}

// =============================================
// FAYLNI ISH STOLIGA SAQLASH (botdan yuborilgan)
// =============================================
pub fn name_to_hex(s: &str) -> String {
    s.bytes().map(|b| format!("{:02x}", b)).collect()
}

pub fn hex_to_name(h: &str) -> Option<String> {
    if h.len() % 2 != 0 { return None; }
    let bytes: Option<Vec<u8>> = (0..h.len()).step_by(2)
        .map(|i| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()))
        .collect();
    String::from_utf8(bytes?).ok()
}

pub fn save_to_desktop(name: &str, data: &[u8]) -> Result<PathBuf, String> {
    let base = std::path::Path::new(name).file_name()
        .map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut clean: String = base.chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { '_' } else { c })
        .collect();
    clean = clean.trim().trim_end_matches('.').to_string();
    if clean.is_empty() { clean = "fayl".into(); }

    let p = std::path::Path::new(&clean);
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| clean.clone());
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();

    // Avval umumiy ish stoli (barcha hisoblarda ko'rinadi), bo'lmasa joriy foydalanuvchiniki
    let mut dirs = vec![PathBuf::from("C:\\Users\\Public\\Desktop")];
    if let Ok(up) = std::env::var("USERPROFILE") { dirs.push(PathBuf::from(up).join("Desktop")); }

    let mut last_err = String::from("ish stoli topilmadi");
    for dir in dirs {
        if fs::create_dir_all(&dir).is_err() { continue; }
        let mut target = dir.join(&clean);
        let mut n = 2;
        while target.exists() {
            target = dir.join(format!("{} ({}){}", stem, n, ext));
            n += 1;
        }
        match fs::write(&target, data) {
            Ok(_) => {
                write_log(&format!("Fayl ish stoliga saqlandi: {}", target.display()));
                return Ok(target);
            }
            Err(e) => last_err = format!("{}: {}", dir.display(), e),
        }
    }
    write_log(&format!("Fayl saqlanmadi: {}", last_err));
    Err(last_err)
}
