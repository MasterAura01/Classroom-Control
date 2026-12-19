#![windows_subsystem = "windows"]

use shared::*;
use std::collections::HashMap;
use warp::Filter;

/// SlaveHelper — foydalanuvchi sessiyasida ishlaydi.
/// Screenshot, block_input, mute, volume, ask_room kabi GUI operatsiyalarni bajaradi.
/// Faqat localhost:HELPER_PORT da tinglaydi (tashqaridan kira olmaydi).

#[tokio::main]
async fn main() {
    let exe = std::env::current_exe().unwrap_or_default();
    let target = install_dir().join("SlaveHelper.exe");

    // Agar o'rnatilmagan joydan ishga tushirilsa — o'rnatish
    if exe != target {
        write_log("SlaveHelper: o'rnatish uchun Slave.exe orqali ishga tushiring");
        return;
    }

    if resolve_instances("SlaveHelper.exe") {
        return; // Allaqachon ishlayapti
    }

    write_log(&format!("=== HELPER STARTED (port={}) ===", HELPER_PORT));
    // Klaviatura bloki foydalanuvchi sessiyasida bo'lishi kerak — qayta yoqilgach tiklaymiz
    restore_input_block();

    // Ekran rasmi
    let screen = warp::get()
        .and(warp::path("screen"))
        .and(warp::query::<HashMap<String, String>>())
        .and_then(|q: HashMap<String, String>| async move {
            let w = q.get("w").and_then(|v| v.parse::<u32>().ok()).unwrap_or(800);
            let ql = q.get("q").and_then(|v| v.parse::<u8>().ok()).unwrap_or(60);
            let jpg = tokio::task::spawn_blocking(move || capture_screen_jpeg(w, ql))
                .await.ok().flatten();
            let resp = match jpg {
                Some(j) => warp::http::Response::builder()
                    .header("Content-Type", "image/jpeg")
                    .body(j),
                None => warp::http::Response::builder().status(503).body(Vec::new()),
            };
            Ok::<_, warp::Rejection>(resp.unwrap_or_default())
        });

    // GUI komandalar (block_input, mute, volume, message)
    let command = warp::post()
        .and(warp::path("command"))
        .and(warp::body::bytes())
        .and_then(|b: warp::hyper::body::Bytes| async move {
            let c: SlaveCommand = match serde_json::from_slice(&b) {
                Ok(c) => c,
                Err(_) => return Ok::<_, warp::Rejection>(
                    warp::reply::with_status("bad request", warp::http::StatusCode::BAD_REQUEST)),
            };
            tokio::task::spawn_blocking(move || handle_gui_command(&c)).await.ok();
            Ok(warp::reply::with_status("ok", warp::http::StatusCode::OK))
        });

    // Xona tanlash (identify)
    let identify = warp::post()
        .and(warp::path("identify"))
        .and(warp::body::bytes())
        .and_then(|b: warp::hyper::body::Bytes| async move {
            let v: serde_json::Value = serde_json::from_slice(&b).unwrap_or_default();
            let label = v["label"].as_str().unwrap_or("").to_string();
            let room = tokio::task::spawn_blocking(move || ask_room(&label))
                .await.unwrap_or(0);
            Ok::<_, warp::Rejection>(warp::reply::json(&serde_json::json!({ "room": room })))
        });

    // Fayl saqlash
    let file = warp::post()
        .and(warp::path("file"))
        .and(warp::header::optional::<String>("X-Name"))
        .and(warp::body::bytes())
        .and_then(|name: Option<String>, b: warp::hyper::body::Bytes| async move {
            let name = name.and_then(|h| hex_to_name(&h)).unwrap_or_else(|| "fayl".into());
            let data = b.to_vec();
            let res = tokio::task::spawn_blocking(move || save_to_desktop(&name, &data))
                .await.unwrap_or_else(|e| Err(format!("{}", e)));
            Ok::<_, warp::Rejection>(match res {
                Ok(_) => warp::reply::with_status("ok", warp::http::StatusCode::OK),
                Err(_) => warp::reply::with_status("error", warp::http::StatusCode::INTERNAL_SERVER_ERROR),
            })
        });

    // Old oynani kichiklashtirish
    let minimize = warp::post()
        .and(warp::path("minimize"))
        .and_then(|| async move {
            tokio::task::spawn_blocking(minimize_foreground).await.ok();
            Ok::<_, warp::Rejection>(warp::reply::with_status("ok", warp::http::StatusCode::OK))
        });

    // Old oyna nomi
    let foreground = warp::get()
        .and(warp::path("foreground"))
        .and_then(|| async move {
            let name = tokio::task::spawn_blocking(get_foreground_process)
                .await.unwrap_or_default();
            Ok::<_, warp::Rejection>(warp::reply::json(&name))
        });

    // To'liq tozalashning foydalanuvchi qismi (bufer, fon rasm, sozlamalar, ovoz)
    let reset_user = warp::post()
        .and(warp::path("reset_user"))
        .and_then(|| async move {
            tokio::task::spawn_blocking(reset_user_session_parts).await.ok();
            Ok::<_, warp::Rejection>(warp::reply::with_status("ok", warp::http::StatusCode::OK))
        });

    // Faqat Slave biladigan belgi bilan kelgan so'rovlar qabul qilinadi
    let auth = warp::header::optional::<String>("x-local")
        .and_then(|h: Option<String>| async move {
            if h.as_deref() == Some(helper_token().as_str()) {
                Ok(())
            } else {
                Err(warp::reject::custom(Forbidden))
            }
        })
        .untuple_one();

    let routes = auth
        .and(screen
            .or(reset_user)
            .or(command)
            .or(identify)
            .or(file)
            .or(minimize)
            .or(foreground))
        .recover(|e: warp::Rejection| async move {
            let code = if e.find::<Forbidden>().is_some() {
                warp::http::StatusCode::FORBIDDEN
            } else {
                warp::http::StatusCode::NOT_FOUND
            };
            Ok::<_, std::convert::Infallible>(warp::reply::with_status("", code))
        });

    // Faqat localhost — tashqaridan kira olmaydi
    warp::serve(routes).run(([127, 0, 0, 1], HELPER_PORT)).await;
}

#[derive(Debug)]
struct Forbidden;
impl warp::reject::Reject for Forbidden {}

fn handle_gui_command(c: &SlaveCommand) {
    match c.action.as_str() {
        "block_input_on" => { save_block_flag(true); let _ = block_input_permanent(); },
        "block_input_off" => { save_block_flag(false); let _ = unblock_input(); },
        "mute" => { let _ = set_mute(true); },
        "unmute" => { let _ = set_mute(false); },
        "volume" => {
            if let Some(v) = c.value { let _ = set_volume(v as u8); }
        },
        "identify" => {
            if let Some(t) = c.program.clone() { show_big_label(&t, c.value.unwrap_or(15) as u32); }
        },
        "message" => {
            if let Some(msg) = c.program.clone() {
                // Oyna o'quvchi "OK" bosguncha yopilmaydi — javobni kutdirmaymiz
                std::thread::spawn(move || show_teacher_message(&msg));
            }
        },
        other => write_log(&format!("Helper: noma'lum GUI komanda: {}", other)),
    }
}
