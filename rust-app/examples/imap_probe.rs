//! Read-only IMAP probe (debug/diagnostic, not part of the shipped CLI).
//!
//! Connects to imap.gmail.com, logs in, selects a mailbox, and reports the
//! EXISTS count plus the result sets of several SEARCH criteria, so an
//! operator can tell whether the folder is empty or a specific search
//! criterion is the problem. Reads env: PROBE_EMAIL, PROBE_APP_PASSWORD,
//! PROBE_MAILBOX (default INBOX).
use mail_assistant_pro::backend::imap::{self, ImapClient};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

#[tokio::main]
async fn main() {
    let email = std::env::var("PROBE_EMAIL").unwrap_or_default();
    let pass = std::env::var("PROBE_APP_PASSWORD").unwrap_or_default();
    let mailbox = std::env::var("PROBE_MAILBOX").unwrap_or_else(|_| "INBOX".into());
    if email.is_empty() || pass.is_empty() {
        eprintln!("set PROBE_EMAIL and PROBE_APP_PASSWORD");
        std::process::exit(2);
    }

    let mut c: ImapClient<TlsStream<TcpStream>> =
        match ImapClient::<TlsStream<TcpStream>>::connect("imap.gmail.com", 993).await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("connect failed: {e}");
                std::process::exit(1);
            }
        };
    match c.login(&email, &pass).await {
        Ok(_) => eprintln!("login: OK"),
        Err(e) => {
            eprintln!("login FAILED: {e}");
            std::process::exit(1);
        }
    }
    let sel = match c.select(&mailbox).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("select {mailbox} FAILED: {e}");
            std::process::exit(1);
        }
    };
    print_select(&mailbox, &sel);

    // Compare search criteria to localize the empty result.
    let criteria = vec![
        "ALL".to_owned(),
        "UNSEEN".to_owned(),
        imap::since_criteria(24.0),
        imap::since_criteria(168.0),
    ];
    for crit in &criteria {
        match c.search(crit).await {
            Ok(uids) => {
                let n = uids.len();
                let first = uids
                    .first()
                    .copied()
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let last = uids
                    .last()
                    .copied()
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                println!(
                    "SEARCH {:<22} -> {:>4} messages (first {} last {})",
                    crit, n, first, last
                );
            }
            Err(e) => {
                let c2 = crit.clone();
                println!("SEARCH {c2:<22} -> ERROR: {e}");
            }
        }
    }
    let _ = c.logout().await;
}

/// Print the key numbers from a SELECT response (`* N EXISTS` etc.).
fn print_select(mailbox: &str, r: &imap::ImapResponse) {
    println!("=== SELECT {mailbox} ===");
    for line in &r.untagged {
        if line.contains("EXISTS")
            || line.contains("RECENT")
            || line.starts_with("* FLAGS")
            || line.starts_with("* OK")
        {
            println!("  {line}");
        }
    }
}
