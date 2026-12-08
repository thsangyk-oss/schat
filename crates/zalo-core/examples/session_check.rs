//! Diagnose a saved session without modifying it: prints Zalo's verdict for `profile/me-v2`
//! before and after `getServerInfo`. Usage: `session_check <path/to/session.json>`.
//! Never prints keys or cookies.

use zalo_core::{login, session::Session};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("đường dẫn session.json");
    let mut s = Session::new(false, false, false)?;
    s.load_from_file(&path)?;
    println!("expired marker: {}", s.is_expired_marked());
    s.clear_expired(); // in memory only; the file is never written
    println!("login present: {}, zpw_sek present: {}", s.login.is_some(), s.effective_zpw_sek().is_some());
    println!("profile host: {}", s.domains.profile);
    println!("status (as saved): {:?}", s.session_status().await);
    match login::get_server_info(&s).await {
        Ok(resp) => {
            println!("getServerInfo error_code: {:?}", resp.get("error_code"));
            if let Some(d) = resp.get("data") {
                s.apply_server_info(d);
            }
        }
        Err(e) => println!("getServerInfo failed: {e:#}"),
    }
    println!("profile host after server info: {}", s.domains.profile);
    println!("status (after server info): {:?}", s.session_status().await);
    println!("secret_key len: {:?}, session_key set: {}, imei len: {}", s.secret_key.as_ref().map(|k| k.len()), s.session_key.is_some(), s.imei.len());
    match zalo_core::chat::get_last_msgs(&s, &[]).await {
        Ok(v) => println!("get_last_msgs error_code: {:?} keys: {:?}", v.get("error_code"), v.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>())),
        Err(e) => match e.downcast_ref::<zalo_core::session::SessionError>() { Some(se) => println!("get_last_msgs SessionError code={} msg={}", se.code, se.message), None => println!("get_last_msgs other error (type hidden)") },
    }
    Ok(())
}
