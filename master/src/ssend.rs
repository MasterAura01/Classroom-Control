// =============================================
// IMZOLANGAN SO'ROV: `.send()` o'rniga `.ssend()`
// =============================================
// Slave'ga ketadigan har bir so'rovga master kaliti bilan imzo qo'yiladi
// (usul, manzil, tana, X-Name, X-Hash, vaqt, nonce). Slave imzosiz so'rovni bajarmaydi.

use std::future::Future;
use std::pin::Pin;

pub trait SignedSend {
    fn ssend(self) -> Pin<Box<dyn Future<Output = reqwest::Result<reqwest::Response>> + Send>>;
}

impl SignedSend for reqwest::RequestBuilder {
    fn ssend(self) -> Pin<Box<dyn Future<Output = reqwest::Result<reqwest::Response>> + Send>> {
        let (client, req) = self.build_split();
        Box::pin(async move {
            let mut req = req?;
            let path_q = match req.url().query() {
                Some(q) => format!("{}?{}", req.url().path(), q),
                None => req.url().path().to_string(),
            };
            let hv = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let (name, hash) = (hv("X-Name"), hv("X-Hash"));
            let body: Vec<u8> = req.body().and_then(|b| b.as_bytes()).map(|b| b.to_vec()).unwrap_or_default();
            let method = req.method().as_str().to_string();
            // Katta fayllar (Slave.exe, 50 MB gacha) xeshi — asosiy oqimni bloklamasin
            let heads = tokio::task::spawn_blocking(move || {
                shared::sign::sign_request(&method, &path_q, &body, &name, &hash)
            }).await.unwrap_or_default();
            for (k, v) in heads {
                if let Ok(v) = reqwest::header::HeaderValue::from_str(&v) {
                    req.headers_mut().insert(k, v);
                }
            }
            client.execute(req).await
        })
    }
}
